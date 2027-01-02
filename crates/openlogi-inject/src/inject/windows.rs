//! Windows helpers for synthesising OS-level input events via `SendInput`.
#![expect(
    unsafe_code,
    reason = "SendInput and the low-level keyboard hook are the Win32 APIs for synthetic input and for watching it"
)]

mod microphone;
mod text;

pub(super) use text::type_text;

use std::collections::VecDeque;
use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::Duration;

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput, VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_CONTROL, VK_D, VK_DELETE, VK_DIVIDE,
    VK_DOWN, VK_END, VK_HOME, VK_INSERT, VK_L, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_NEXT, VK_PRIOR,
    VK_RIGHT, VK_RWIN, VK_S, VK_SHIFT, VK_SNAPSHOT, VK_TAB, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE,
    VK_VOLUME_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{XBUTTON1, XBUTTON2};

use openlogi_core::binding::{
    Action, Effect, KeyCombo, KeyboardUsage, MediaKey, MouseButton, NativeAction, ScrollDirection,
    Shortcut,
};
use openlogi_core::scroll::ScrollDelta;

use super::{HeldKey, HeldOutput, KeyPhase, QuantizedScroll, ScrollQuantizer};

mod keyboard_layout;

use keyboard_layout::{ForegroundLayout, KeyboardLayout};

const WHEEL_DELTA: i32 = 120;
const WHEEL_DELTA_F64: f64 = 120.0;

/// Delay between pressing chord modifiers and pressing the chord key during
/// off-hook workflow execution so low-level hook apps (`mstsc.exe`,
/// `Windows365.exe`) observe the modifiers down before the key arrives.
const WORKFLOW_CHORD_MODIFIER_LEAD: Duration = Duration::from_millis(12);

/// Hold duration for the chord key during workflow execution before releasing
/// the key and its modifiers together in one atomic `SendInput` batch.
const WORKFLOW_CHORD_KEY_HOLD: Duration = Duration::from_millis(18);

/// First and longest wait before a workflow chord posts again the up edges
/// `SendInput` refused, as it does while the lock screen has the input desktop.
const WORKFLOW_RELEASE_RETRY_MIN: Duration = Duration::from_millis(50);
const WORKFLOW_RELEASE_RETRY_MAX: Duration = Duration::from_secs(1);

/// Held by a workflow chord from its first down edge to its last up edge, so
/// chords of overlapping workflows never see each other's modifiers. Only
/// workflow threads may wait for it: a chord sleeps while holding it.
static WORKFLOW_CHORD: Mutex<()> = Mutex::new(());

static SCROLL_QUANTIZER: LazyLock<Mutex<ScrollQuantizer>> =
    LazyLock::new(|| Mutex::new(ScrollQuantizer::default()));

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Key {
    vk: u16,
    /// 0 posts the virtual key alone.
    scan: u16,
    /// The E0 prefix belongs to the physical key, not just its virtual key:
    /// both Enter keys use VK_RETURN and scan code 1C.
    extended: bool,
}

impl Key {
    /// Only for a key [`posts_virtual_key_alone`] names. It is never right for an
    /// extended key, which needs both a scan code and its E0 prefix.
    fn plain(vk: u16) -> Self {
        debug_assert!(
            !is_extended_key(vk),
            "an extended key needs its scan code: build it with Key::for_vk or Key::for_usage"
        );
        Self {
            vk,
            scan: 0,
            extended: false,
        }
    }

    /// Preserve keypad Enter's E0 prefix before the usage is lost: its
    /// virtual key and scan code alone identify the main Return key.
    fn for_usage(usage: KeyboardUsage, layout: impl KeyboardLayout) -> Option<Self> {
        let vk = super::hid_usage_to_windows(usage.code())?;
        let mut key = Self::for_vk(vk, layout);
        key.extended |= usage.code() == 0x58;
        Some(key)
    }

    fn for_vk(vk: u16, layout: impl KeyboardLayout) -> Self {
        if posts_virtual_key_alone(vk) {
            return Self::plain(vk);
        }
        Self {
            vk,
            scan: layout.scan_code(vk),
            extended: is_extended_key(vk),
        }
    }
}

/// The dedicated arrow and editing clusters share their scan codes with the
/// numeric keypad, so a scan code on its own is ambiguous: `0x4d` is both the
/// dedicated Right arrow and the keypad's 6. A physical keyboard tells the two
/// apart with the extended prefix, so an injected key has to carry the prefix
/// too.
///
/// Keypad Enter is handled by [`Key::for_usage`] because VK_RETURN also names
/// the main Enter key. Keys the backend cannot reach are left out on purpose.
///
/// `VK_SNAPSHOT` is deliberately absent. A physical Print Screen key sends `E0
/// 37`, but `MapVirtualKeyW` answers `0x54` for it, a scan code no keyboard
/// sends; injecting that would put a code into the system that the hardware
/// never produces. Num Lock only remaps the keypad keys that double as
/// navigation keys, and Print Screen is not one of them, so the problem from
/// #1895 does not apply.
///
/// Adding a virtual key to the Windows backend means adding an arm here; a
/// renamed constant breaks the build instead of silently dropping the flag.
fn is_extended_key(vk: u16) -> bool {
    matches!(
        vk,
        VK_LEFT
            | VK_UP
            | VK_RIGHT
            | VK_DOWN
            | VK_HOME
            | VK_END
            | VK_PRIOR
            | VK_NEXT
            | VK_INSERT
            | VK_DELETE
            | VK_LWIN
            | VK_RWIN
            | windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RCONTROL
            | windows_sys::Win32::UI::Input::KeyboardAndMouse::VK_RMENU
            | VK_DIVIDE
    )
}

/// Every other key carries a scan code, as a physical press does, because an
/// app that reads keys by scan code ignores a key without one. Such apps
/// ignored letter shortcuts under a non-Latin layout (#2026) and a PageUp in
/// games (#2170). An app that reads the modifiers that way saw an injected
/// `Ctrl+A` as a bare `A` and typed it (#2347).
///
/// The keys here have no scan code this backend can post faithfully:
/// - Print Screen: see [`is_extended_key`].
/// - The browser and media keys: a physical press sends an `E0`-prefixed code,
///   and this backend models the prefix only for [`is_extended_key`]. Their
///   code without the prefix names a different key.
///
/// A virtual key added to this backend carries a scan code unless it is added
/// here.
fn posts_virtual_key_alone(vk: u16) -> bool {
    matches!(
        vk,
        VK_SNAPSHOT
            | VK_BROWSER_BACK
            | VK_BROWSER_FORWARD
            | VK_VOLUME_MUTE
            | VK_VOLUME_DOWN
            | VK_VOLUME_UP
            | VK_MEDIA_NEXT_TRACK
            | VK_MEDIA_PREV_TRACK
            | VK_MEDIA_PLAY_PAUSE
    )
}

pub(super) fn execute(action: &Action) {
    match action.effect() {
        Effect::None => {}
        Effect::Click(button) => super::click_mouse(button),
        Effect::Shortcut(shortcut) => press_shortcut(shortcut),
        Effect::Key(combo) | Effect::HeldKey(combo) => press_combo(combo),
        Effect::Scroll(direction) => dispatch_scroll(direction),
        Effect::Media(key) => dispatch_media(key),
        Effect::Native(native) => dispatch_native(native),
        Effect::Script(script) => super::dispatch_script(script),
        Effect::Text(text) => super::text::dispatch(text),
        Effect::AgentSide => {
            tracing::debug!(
                action = action.label(),
                "device action handled by hook/HID layer"
            );
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ShortcutKeys {
    Chord(KeyCombo),
    /// Browser navigation has a virtual key but no USB keyboard usage.
    VirtualKey(u16),
}

fn combo(shortcut: Shortcut) -> ShortcutKeys {
    let text = match shortcut {
        Shortcut::BrowserBack => return ShortcutKeys::VirtualKey(VK_BROWSER_BACK),
        Shortcut::BrowserForward => return ShortcutKeys::VirtualKey(VK_BROWSER_FORWARD),
        Shortcut::Copy => "Ctrl+C",
        Shortcut::Paste => "Ctrl+V",
        Shortcut::Cut => "Ctrl+X",
        Shortcut::Undo => "Ctrl+Z",
        // Ctrl+Y, not Ctrl+Shift+Z: matches the dominant Windows convention
        // (Office, most Win32/UWP apps) rather than the macOS ⌘⇧Z one.
        Shortcut::Redo => "Ctrl+Y",
        Shortcut::SelectAll => "Ctrl+A",
        Shortcut::Find => "Ctrl+F",
        Shortcut::Save => "Ctrl+S",
        Shortcut::NewTab => "Ctrl+T",
        Shortcut::CloseTab => "Ctrl+W",
        Shortcut::ReopenTab => "Ctrl+Shift+T",
        Shortcut::NextTab => "Ctrl+Tab",
        Shortcut::PrevTab => "Ctrl+Shift+Tab",
        Shortcut::ReloadPage => "Ctrl+R",
    };
    ShortcutKeys::Chord(super::parse_shortcut(text))
}

fn press_shortcut(shortcut: Shortcut) {
    match combo(shortcut) {
        ShortcutKeys::Chord(combo) => press_combo(&combo),
        ShortcutKeys::VirtualKey(vk) => post_vk(vk, &[]),
    }
}

/// `(vk, modifiers)`, or `None` when Windows has no clean synthesis for it.
fn native_chord(native: NativeAction) -> Option<(u16, &'static [u16])> {
    match native {
        NativeAction::MissionControl | NativeAction::AppExpose => Some((VK_TAB, &[VK_LWIN])),
        // Ctrl down before Win down matches Windows convention and Logi Options+.
        NativeAction::PreviousDesktop => Some((VK_LEFT, &[VK_LCONTROL, VK_LWIN])),
        NativeAction::NextDesktop => Some((VK_RIGHT, &[VK_LCONTROL, VK_LWIN])),
        NativeAction::ShowDesktop => Some((VK_D, &[VK_LWIN])),
        NativeAction::LaunchpadShow => Some((VK_LWIN, &[])),
        NativeAction::LockScreen => Some((VK_L, &[VK_LWIN])),
        // Win+PrtScn saves a full-screen capture straight to
        // `Pictures\Screenshots` with no further click, like ⌘⇧3 on macOS.
        NativeAction::Screenshot => Some((VK_SNAPSHOT, &[VK_LWIN])),
        // Win+Shift+S opens the snip overlay, which waits for a region, so
        // `Screenshot` must not use it (#1864).
        NativeAction::CaptureRegion => Some((VK_S, &[VK_LWIN, VK_LSHIFT])),
        // Suspending reliably needs `SetSuspendState` (powrprof.dll), which
        // hibernates instead when hibernation is enabled — no clean win from
        // a background agent, so the action is skipped on Windows for now.
        NativeAction::Sleep => None,
    }
}

fn dispatch_native(native: NativeAction) {
    let Some((vk, modifiers)) = native_chord(native) else {
        tracing::debug!("Sleep has no Windows synthesis yet — action skipped");
        return;
    };
    post_vk(vk, modifiers);
}

fn dispatch_media(key: MediaKey) {
    match key {
        MediaKey::PlayPause => post_vk(VK_MEDIA_PLAY_PAUSE, &[]),
        MediaKey::NextTrack => post_vk(VK_MEDIA_NEXT_TRACK, &[]),
        MediaKey::PrevTrack => post_vk(VK_MEDIA_PREV_TRACK, &[]),
        MediaKey::VolumeUp => post_vk(VK_VOLUME_UP, &[]),
        MediaKey::VolumeDown => post_vk(VK_VOLUME_DOWN, &[]),
        MediaKey::Mute => post_vk(VK_VOLUME_MUTE, &[]),
        MediaKey::MicrophoneMute => microphone::toggle(),
    }
}

pub(super) fn run_apple_script(_src: &str) {
    tracing::warn!("RunAppleScript is only supported on macOS");
}

pub(super) fn run_shell_command(cmd: &str) {
    super::run_to_end(shell_command(cmd), "shell command");
}

fn shell_command(cmd: &str) -> std::process::Command {
    let mut command = std::process::Command::new("cmd");
    // `args` would escape each `"` as `\"`, which `cmd.exe` does not understand:
    // a quoted command silently does nothing and still exits 0. `cmd.exe` strips
    // only the outer quotes added here and runs the rest as written, unless the
    // whole command is one executable name, like an unquoted path with spaces:
    // it keeps them then, which is why this can't use `/S`.
    command.raw_arg(format!("/C \"{cmd}\""));
    // Without this flag `cmd.exe` allocates and briefly flashes a visible
    // console window, since the agent itself is a console-less GUI/background
    // process and the child would otherwise get one of its own.
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

/// The `SendInput` down flag, up flag, and `mouseData`.
fn mouse_button_flags(button: MouseButton) -> Option<(u32, u32, i32)> {
    Some(match button {
        MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, 0),
        MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, 0),
        MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, 0),
        // Extra buttons share the X flag pair; mouseData carries which one.
        MouseButton::Back => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, i32::from(XBUTTON1)),
        MouseButton::Forward => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, i32::from(XBUTTON2)),
        // SendInput carries flags for buttons 1-5 only; the picker hides 6-9
        // here, so only a hand-edited config reaches this.
        MouseButton::Button6
        | MouseButton::Button7
        | MouseButton::Button8
        | MouseButton::Button9 => return None,
    })
}

pub(super) fn post_mouse_edge(button: MouseButton, phase: KeyPhase) {
    let Some((down, up, data)) = mouse_button_flags(button) else {
        tracing::debug!(
            ?button,
            "mouse buttons past 5 cannot be synthesized on Windows"
        );
        return;
    };
    let flags = match phase {
        KeyPhase::Down => down,
        KeyPhase::Up => up,
    };
    send_inputs(&[mouse_input(flags, data)]);
}

fn post_vk(vk: u16, modifiers: &'static [u16]) {
    post_one_shot(OneShot::VirtualKey(vk, modifiers));
}

/// A tapped chord, kept as configured until it is sent so that it takes the
/// layout and the held keys of that moment.
#[derive(Debug)]
pub(super) enum OneShot {
    Combo(KeyCombo),
    VirtualKey(u16, &'static [u16]),
}

impl OneShot {
    fn inputs(&self, layout: impl KeyboardLayout, down: &KeysDown) -> Vec<INPUT> {
        match self {
            Self::Combo(combo) => combo_inputs(combo, layout, down).unwrap_or_else(|| {
                warn_unmapped(combo);
                Vec::new()
            }),
            Self::VirtualKey(vk, modifiers) => {
                chord_inputs(Key::for_vk(*vk, layout), modifiers, layout, down)
            }
        }
    }
}

/// The paced workflow chord's progress, kept in [`HeldOutput`] so its lock
/// orders it with one-shot chords. Only its own methods change it.
#[derive(Debug, Default)]
pub(super) enum WorkflowChord {
    #[default]
    Up,
    /// A one-shot chord sent now would arrive with the workflow's modifiers.
    /// The workflow thread sends these once its own chord is up, because the
    /// caller may be the input hook and cannot wait.
    Down(VecDeque<OneShot>),
    /// `SendInput` refused the release. It refuses one-shot chords as well, and
    /// keeping them would fire them all after, say, the screen is unlocked.
    Stuck,
}

impl WorkflowChord {
    fn press(&mut self) {
        *self = Self::Down(VecDeque::new());
    }

    fn refuse_release(&mut self) {
        *self = Self::Stuck;
    }

    /// Once the workflow's keys are up, the next one-shot chord to send. The
    /// workflow chord counts as up only when none is left, so a new one-shot
    /// chord cannot overtake those that waited.
    fn next_waiting(&mut self) -> Option<OneShot> {
        if let Self::Down(waiting) = self
            && let Some(chord) = waiting.pop_front()
        {
            return Some(chord);
        }
        *self = Self::Up;
        None
    }

    /// Returns `chord` if it can be sent now.
    fn admit(&mut self, chord: OneShot) -> Option<OneShot> {
        match self {
            Self::Up => Some(chord),
            Self::Down(waiting) => {
                waiting.push_back(chord);
                None
            }
            Self::Stuck => {
                tracing::warn!(?chord, "a workflow chord is still down; press ignored");
                None
            }
        }
    }
}

fn post_one_shot(chord: OneShot) {
    super::with_held_output_mut(|held| {
        if let Some(chord) = held.workflow_chord.admit(chord) {
            let down = KeysDown::current(held);
            send_inputs(&chord.inputs(ForegroundLayout::current(), &down));
        }
    });
}

/// The modifiers go through [`Key::for_vk`] like the key does, so each one
/// carries its scan code too (see [`posts_virtual_key_alone`]).
fn chord_inputs(
    key: Key,
    modifiers: &[u16],
    layout: impl KeyboardLayout,
    down: &KeysDown,
) -> Vec<INPUT> {
    if down.contains(key.vk) {
        return Vec::new();
    }
    let modifiers: Vec<Key> = modifiers
        .iter()
        .filter(|&&vk| !down.contains(vk))
        .map(|&vk| Key::for_vk(vk, layout))
        .collect();
    let mut inputs = Vec::with_capacity(modifiers.len() * 2 + 2);
    inputs.extend(
        modifiers
            .iter()
            .map(|&modifier| key_input(modifier, KeyPhase::Down)),
    );
    inputs.push(key_input(key, KeyPhase::Down));
    inputs.push(key_input(key, KeyPhase::Up));
    inputs.extend(
        modifiers
            .iter()
            .rev()
            .map(|&modifier| key_input(modifier, KeyPhase::Up)),
    );
    inputs
}

/// A tapped chord leaves these out of both of its edges. Its up edge would
/// otherwise release a modifier the user still holds on the keyboard, or any
/// key a held chord keeps down (#2413). A held ordinary key prevents the tap.
/// A held chord does the same through [`held_modifiers_down`] (#2417).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct KeysDown(Vec<u16>);

impl KeysDown {
    /// The system's async key state follows every keyboard and every injected edge,
    /// wherever the focus is. The high-order bit of `GetKeyState` would not do: it
    /// follows the calling thread's input queue, and the thread that taps a chord
    /// owns no window.
    ///
    /// It takes the held-chord owners, so only a caller under the lock that
    /// orders held-chord edges can read it. Send the chord under that same
    /// lock: a held chord that ended between the read and the send would
    /// leave its modifier out of the chord and up on the system.
    fn current(held: &HeldOutput) -> Self {
        let layout = ForegroundLayout::current();
        Self(
            [VK_LCONTROL, VK_LSHIFT, VK_LMENU, VK_LWIN]
                .into_iter()
                .filter(|&vk| modifier_down(vk))
                .chain(owned_vks(held, layout))
                .collect(),
        )
    }

    fn contains(&self, vk: u16) -> bool {
        self.0.contains(&vk)
    }

    fn held_keys(&self) -> Vec<HeldKey> {
        [
            HeldKey::Control,
            HeldKey::Shift,
            HeldKey::Alt,
            HeldKey::Super,
        ]
        .into_iter()
        .filter(|&key| modifier_vk(key).is_some_and(|vk| self.contains(vk)))
        .collect()
    }
}

fn owned_vks(held: &HeldOutput, layout: impl KeyboardLayout) -> impl Iterator<Item = u16> {
    held.owners
        .keys()
        .filter_map(move |&key| held_key(key, layout).map(|key| key.vk))
}

pub(super) fn held_modifiers_down(held: &HeldOutput) -> Vec<HeldKey> {
    KeysDown::current(held).held_keys()
}

/// Synthesis posts left-sided modifier virtual keys (`VK_LCONTROL`,
/// `VK_LSHIFT`, `VK_LMENU`, `VK_LWIN`), while `GetAsyncKeyState` for the
/// generic codes (`VK_CONTROL`, `VK_SHIFT`, `VK_MENU`) answers for either key
/// of the pair so holding Right Ctrl, Shift, or Alt still suppresses redundant
/// modifier edges (#2413, #2417). The Windows key has no generic code, so both
/// sides are checked explicitly.
fn modifier_down(vk: u16) -> bool {
    modifier_down_with(vk, async_key_down)
}

fn modifier_down_with(vk: u16, is_down: impl Fn(u16) -> bool) -> bool {
    match vk {
        VK_LCONTROL => is_down(VK_CONTROL),
        VK_LSHIFT => is_down(VK_SHIFT),
        VK_LMENU => is_down(VK_MENU),
        VK_LWIN => is_down(VK_LWIN) || is_down(VK_RWIN),
        _ => is_down(vk),
    }
}

fn async_key_down(vk: u16) -> bool {
    // SAFETY: `GetAsyncKeyState` takes a virtual-key code by value and has no
    // other precondition.
    (unsafe { GetAsyncKeyState(i32::from(vk)) }) < 0
}

fn dispatch_scroll(direction: ScrollDirection) {
    let (x, y) = direction.components(WHEEL_DELTA);
    send_scroll(QuantizedScroll { x, y });
}

pub(super) fn post_scroll(delta: ScrollDelta) {
    let ScrollDelta::WheelTicks { .. } = delta else {
        tracing::debug!("pixel scroll output is unsupported on Windows");
        return;
    };
    let Ok(mut quantizer) = SCROLL_QUANTIZER.lock() else {
        tracing::warn!("Windows scroll quantizer mutex poisoned");
        return;
    };
    let delta = quantizer.quantize(delta, WHEEL_DELTA_F64);
    drop(quantizer);

    send_scroll(delta);
}

fn send_scroll(delta: QuantizedScroll) {
    let mut inputs = Vec::with_capacity(2);
    if delta.y != 0 {
        inputs.push(mouse_input(MOUSEEVENTF_WHEEL, delta.y));
    }
    if delta.x != 0 {
        inputs.push(mouse_input(MOUSEEVENTF_HWHEEL, delta.x));
    }
    if !inputs.is_empty() {
        send_inputs(&inputs);
    }
}

pub(super) fn press_combo(combo: &KeyCombo) {
    post_one_shot(OneShot::Combo(combo.clone()));
}

fn warn_unmapped(combo: &KeyCombo) {
    tracing::warn!(
        usage = combo.key().code(),
        chord = %combo.rendered_label(),
        "CustomShortcut key has no Windows mapping yet; press ignored"
    );
}

/// Execution boundary for paced workflow chords so tests can drive
/// [`press_workflow_combo_with`] with a fake clock and keyboard layout, recorded
/// `SendInput` batches, and concurrent [`HeldOutput`] transitions between sleeps.
trait WorkflowPacer {
    type Layout: KeyboardLayout;

    fn layout(&self) -> Self::Layout;
    fn with_held_mut<R>(
        &mut self,
        f: impl FnOnce(&mut HeldOutput, &[HeldKey], &mut dyn FnMut(&[INPUT]) -> usize) -> R,
    ) -> R;
    fn sleep(&mut self, delay: Duration);
}

struct LiveWorkflowPacer;

impl WorkflowPacer for LiveWorkflowPacer {
    type Layout = ForegroundLayout;

    fn layout(&self) -> ForegroundLayout {
        ForegroundLayout::current()
    }

    fn with_held_mut<R>(
        &mut self,
        f: impl FnOnce(&mut HeldOutput, &[HeldKey], &mut dyn FnMut(&[INPUT]) -> usize) -> R,
    ) -> R {
        super::with_held_output_mut(|held| {
            let already_down = held_modifiers_down(held);
            let mut send = |inputs: &[INPUT]| send_inputs_counted(inputs);
            f(held, &already_down, &mut send)
        })
    }

    fn sleep(&mut self, delay: Duration) {
        std::thread::sleep(delay);
    }
}

/// Press `combo` from a workflow worker thread with phased modifier lead,
/// key hold, and one atomic key-up + modifier-up release batch.
///
/// Never call this on the input-hook thread: it sleeps between down edges so
/// low-level keyboard hook clients (`mstsc.exe`, `Windows365.exe`) reliably
/// observe the modifiers before the key arrives. While active, the chord owns
/// the keys it pressed in [`HeldOutput`] without holding the mutex across
/// sleeps, so a hold that starts or ends between phases and the chord never
/// release a key the other still holds.
pub(super) fn press_workflow_combo(combo: &KeyCombo) {
    if !press_workflow_combo_with(combo, &mut LiveWorkflowPacer) {
        warn_unmapped(combo);
    }
}

fn press_workflow_combo_with(combo: &KeyCombo, pacer: &mut impl WorkflowPacer) -> bool {
    let _chord = WORKFLOW_CHORD
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    // Read after the wait, during which the foreground window can change.
    let layout = pacer.layout();
    let Some(key) = Key::for_usage(combo.key(), layout) else {
        return false;
    };
    let mut owned = super::held_keys_for_modifiers(combo.modifiers());

    let phase = pacer.with_held_mut(|held, already_down, send| {
        // A held ordinary key prevents the chord, as it does a one-shot one.
        if owned_vks(held, layout).any(|vk| vk == key.vk) {
            return None;
        }
        held.workflow_chord.press();
        let mut down = held.claim_keys(&owned, already_down);
        let inputs = held_key_inputs(&down, layout, KeyPhase::Down);
        let sent = if inputs.is_empty() { 0 } else { send(&inputs) };
        let refused = down.split_off(sent);
        // Never pressed, so they get no up edge either.
        held.release_keys(&refused);
        Some((down, refused))
    });
    let Some((accepted, refused)) = phase else {
        return true;
    };
    if !refused.is_empty() {
        tracing::warn!("SendInput refused a workflow chord's modifiers; chord dropped");
        owned.retain(|modifier| !refused.contains(modifier));
        release_workflow_keys(owned, layout, pacer);
        return true;
    }
    if !accepted.is_empty() {
        pacer.sleep(WORKFLOW_CHORD_MODIFIER_LEAD);
    }

    // The key is claimed only once it goes down: a hold that starts during the
    // modifier lead must still press it, and then keeps the key to itself.
    let ordinary = HeldKey::key(combo.key());
    let pressed = pacer.with_held_mut(|held, _already_down, send| {
        if owned_vks(held, layout).any(|vk| vk == key.vk) {
            return false;
        }
        held.claim_keys(&[ordinary], &[]);
        let pressed = send(&[key_input(key, KeyPhase::Down)]) > 0;
        if !pressed {
            tracing::warn!("SendInput refused a workflow chord's key; chord dropped");
            held.release_keys(&[ordinary]);
        }
        pressed
    });
    if pressed {
        owned.push(ordinary);
        pacer.sleep(WORKFLOW_CHORD_KEY_HOLD);
    }
    release_workflow_keys(owned, layout, pacer);
    true
}

/// Give up a workflow chord's keys, posting the up edges of those no hold still
/// owns in one batch, last pressed first.
///
/// The keys whose up edge `SendInput` refuses are still down, so the chord
/// keeps owning them and tries again until they are up. It waits outside the
/// [`HeldOutput`] lock, so only workflow threads are held back.
///
/// The one-shot chords that waited for this one follow once its keys are up.
fn release_workflow_keys(
    mut owned: Vec<HeldKey>,
    layout: impl KeyboardLayout,
    pacer: &mut impl WorkflowPacer,
) {
    let mut retry = WORKFLOW_RELEASE_RETRY_MIN;
    loop {
        owned = pacer.with_held_mut(|held, _already_down, send| {
            let mut up = held.release_keys(&owned);
            if up.is_empty() {
                return up;
            }
            up.reverse();
            let mut refused = up.split_off(send(&held_key_inputs(&up, layout, KeyPhase::Up)));
            refused.reverse();
            held.claim_keys(&refused, &[]);
            if !refused.is_empty() {
                held.workflow_chord.refuse_release();
            }
            refused
        });
        if owned.is_empty() {
            break;
        }
        if retry == WORKFLOW_RELEASE_RETRY_MIN {
            tracing::warn!("SendInput refused a workflow chord's release; retrying");
        }
        pacer.sleep(retry);
        retry = (retry * 2).min(WORKFLOW_RELEASE_RETRY_MAX);
    }

    loop {
        // Any chord, this one included, may have moved the focus, so each
        // takes the layout of the window that will receive it.
        let layout = pacer.layout();
        let sent = pacer.with_held_mut(|held, already_down, send| {
            let Some(chord) = held.workflow_chord.next_waiting() else {
                return false;
            };
            let down = KeysDown(
                already_down
                    .iter()
                    .filter_map(|&key| modifier_vk(key))
                    .chain(owned_vks(held, layout))
                    .collect(),
            );
            let inputs = chord.inputs(layout, &down);
            if send(&inputs) != inputs.len() {
                tracing::warn!(?chord, "SendInput refused part of a waiting chord");
            }
            true
        });
        if !sent {
            break;
        }
    }
}

fn combo_inputs(
    combo: &KeyCombo,
    layout: impl KeyboardLayout,
    down: &KeysDown,
) -> Option<Vec<INPUT>> {
    let key = Key::for_usage(combo.key(), layout)?;
    Some(chord_inputs(key, &combo_modifiers(combo), layout, down))
}

fn combo_modifiers(combo: &KeyCombo) -> Vec<u16> {
    let mut keys = super::held_keys_for_modifiers(combo.modifiers());
    // Taps without Cmd press Shift before Control; held chords press Control first.
    if !combo.has_command() && keys.starts_with(&[HeldKey::Control, HeldKey::Shift]) {
        keys.swap(0, 1);
    }
    keys.into_iter().filter_map(modifier_vk).collect()
}

pub(super) fn hold_keys(keys: &[HeldKey], phase: KeyPhase) {
    let mut inputs = held_key_inputs(keys, ForegroundLayout::current(), phase);
    if phase == KeyPhase::Up {
        inputs.reverse();
    }
    send_inputs(&inputs);
}

/// One edge for each of `keys` under `layout`, in the order given.
fn held_key_inputs(keys: &[HeldKey], layout: impl KeyboardLayout, phase: KeyPhase) -> Vec<INPUT> {
    keys.iter()
        .filter_map(|&key| held_key(key, layout))
        .map(|key| key_input(key, phase))
        .collect()
}

/// The release looks the scan code up again instead of reusing the press's.
/// The two differ only if the layout changes during the hold, and the
/// virtual key, which the system's key state is indexed by, stays the same.
fn held_key(key: HeldKey, layout: impl KeyboardLayout) -> Option<Key> {
    let HeldKey::Key(usage) = key else {
        return modifier_vk(key).map(|vk| Key::for_vk(vk, layout));
    };
    let key = Key::for_usage(usage, layout);
    if key.is_none() {
        tracing::warn!(
            usage = usage.code(),
            "held shortcut usage has no Windows mapping — edge ignored"
        );
    }
    key
}

fn modifier_vk(key: HeldKey) -> Option<u16> {
    match key {
        HeldKey::Control => Some(VK_LCONTROL),
        HeldKey::Shift => Some(VK_LSHIFT),
        HeldKey::Alt => Some(VK_LMENU),
        HeldKey::Super => Some(VK_LWIN),
        HeldKey::Key(_) => None,
    }
}

fn send_inputs(inputs: &[INPUT]) {
    let sent = send_inputs_counted(inputs);
    if sent != inputs.len() {
        tracing::warn!(
            requested = inputs.len(),
            sent,
            "SendInput accepted fewer events than requested"
        );
    }
}

/// Post `inputs` and return how many of them `SendInput` accepted.
fn send_inputs_counted(inputs: &[INPUT]) -> usize {
    let Ok(input_count) = u32::try_from(inputs.len()) else {
        tracing::warn!(
            requested = inputs.len(),
            "too many SendInput events requested"
        );
        return 0;
    };
    let Ok(input_size) = i32::try_from(size_of::<INPUT>()) else {
        tracing::warn!("INPUT size does not fit the Win32 SendInput contract");
        return 0;
    };
    // SAFETY: inputs.as_ptr()/input_count describe a valid initialized INPUT slice; SendInput copies it and returns the count injected.
    let sent = unsafe { SendInput(input_count, inputs.as_ptr(), input_size) };
    usize::try_from(sent).unwrap_or(0)
}

#[expect(
    clippy::expect_used,
    reason = "the shared positive 32-bit marker fits every supported Windows pointer width"
)]
fn synthetic_marker() -> usize {
    usize::try_from(super::SYNTHETIC_EVENT_USER_DATA).expect("synthetic marker fits usize")
}

fn key_input(key: Key, phase: KeyPhase) -> INPUT {
    let mut flags = 0;
    if phase == KeyPhase::Up {
        flags |= KEYEVENTF_KEYUP;
    }
    if key.extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    // Without `KEYEVENTF_SCANCODE`, Windows posts `wVk` and hands `wScan` to
    // the receiving window in the message's `lParam`, so the scan code
    // changes only what an app that reads it sees.
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key.vk,
                wScan: key.scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: synthetic_marker(),
            },
        },
    }
}

fn mouse_input(flags: u32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: u32::from_ne_bytes(data.to_ne_bytes()),
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU16, Ordering};
    use std::time::Duration;

    use openlogi_core::binding::{
        BareModifiers, HeldKeys, KeyCombo, KeyboardUsage, NativeAction, Shortcut,
    };
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
        LLKHF_INJECTED, MSG, PM_REMOVE, PeekMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    };

    use super::super::HeldChordKind;
    use super::{
        ForegroundLayout, HeldKey, HeldOutput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, Key, KeyPhase, KeyboardLayout, KeysDown, OneShot,
        PoisonError, ShortcutKeys, VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_CONTROL, VK_DELETE,
        VK_DOWN, VK_END, VK_HOME, VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN,
        VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_NEXT, VK_PRIOR,
        VK_RIGHT, VK_RWIN, VK_S, VK_SHIFT, VK_SNAPSHOT, VK_TAB, VK_UP, VK_VOLUME_DOWN,
        VK_VOLUME_MUTE, VK_VOLUME_UP, WORKFLOW_CHORD, WORKFLOW_CHORD_KEY_HOLD,
        WORKFLOW_CHORD_MODIFIER_LEAD, WORKFLOW_RELEASE_RETRY_MAX, WORKFLOW_RELEASE_RETRY_MIN,
        WorkflowChord, WorkflowPacer, chord_inputs, combo, combo_inputs, combo_modifiers, held_key,
        is_extended_key, key_input, modifier_down_with, native_chord, post_vk, press_combo,
        press_workflow_combo_with, send_inputs, shell_command,
    };

    fn usage(label: &str) -> KeyboardUsage {
        label
            .parse::<KeyCombo>()
            .expect("test key must be valid")
            .key()
    }

    #[test]
    fn keypad_inputs_keep_their_identity_on_both_edges() {
        let layout = ForegroundLayout::current();
        // Set-1 scan codes: Enter shares 1C, slash shares 35, and keypad 1
        // shares 4F with End. Only the E0 bit distinguishes those pairs.
        for (label, vk, scan, extended) in [
            ("Enter", 0x0d, 0x1c, 0),
            ("NumpadEnter", 0x0d, 0x1c, KEYEVENTF_EXTENDEDKEY),
            ("NumpadDivide", 0x6f, 0x35, KEYEVENTF_EXTENDEDKEY),
            ("NumpadMultiply", 0x6a, 0x37, 0),
            ("NumpadMinus", 0x6d, 0x4a, 0),
            ("NumpadPlus", 0x6b, 0x4e, 0),
            ("Numpad1", 0x61, 0x4f, 0),
            ("End", 0x23, 0x4f, KEYEVENTF_EXTENDEDKEY),
            ("Numpad0", 0x60, 0x52, 0),
            ("NumpadDecimal", 0x6e, 0x53, 0),
        ] {
            let combo = label.parse::<KeyCombo>().expect("valid shortcut");
            let inputs =
                combo_inputs(&combo, layout, &KeysDown::default()).expect("shortcut inputs");
            assert_eq!(inputs.len(), 2, "{label}");
            for (input, key_up) in inputs.iter().zip([0, KEYEVENTF_KEYUP]) {
                // SAFETY: combo_inputs initialises the keyboard arm of each INPUT.
                let ki = unsafe { input.Anonymous.ki };
                assert_eq!(
                    (ki.wVk, ki.wScan, ki.dwFlags),
                    (vk, scan, extended | key_up),
                    "{label}"
                );
            }
            let held = held_key(HeldKey::Key(combo.key()), layout).expect("held key");
            for phase in [KeyPhase::Down, KeyPhase::Up] {
                // SAFETY: key_input constructs a keyboard INPUT.
                let ki = unsafe { key_input(held, phase).Anonymous.ki };
                assert_eq!((ki.wVk, ki.wScan), (vk, scan), "held {label}");
                assert_eq!(
                    ki.dwFlags,
                    extended
                        | if phase == KeyPhase::Up {
                            KEYEVENTF_KEYUP
                        } else {
                            0
                        },
                    "held {label}"
                );
            }
        }
    }

    /// Quotes must reach `cmd.exe` as written. `Command::args` escapes them and
    /// the command silently does nothing; `/C` without the outer quotes strips
    /// the wrong ones when a command has more than one quoted part, as this one
    /// does.
    #[test]
    fn shell_command_keeps_quotes_as_written() {
        let dir = std::env::temp_dir().join(format!("openlogi run {}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir must be writable");
        let marker = dir.join("marker.txt");
        let comspec = std::env::var("ComSpec").expect("Windows sets ComSpec");
        let cmd = format!("\"{comspec}\" /c echo done> \"{}\"", marker.display());

        let status = shell_command(&cmd).status().expect("cmd.exe must start");
        let written = std::fs::read_to_string(&marker).unwrap_or_default();
        std::fs::remove_dir_all(&dir).expect("temp dir must be removable");

        assert!(status.success());
        assert_eq!(written.trim(), "done");
    }

    /// An unquoted path with spaces must keep working: existing configs use it.
    /// `cmd.exe` keeps the outer quotes around one executable name, and `/S`
    /// would strip them and stop the command at the first space.
    #[test]
    fn shell_command_runs_unquoted_path_with_spaces() {
        let dir = std::env::temp_dir().join(format!("openlogi path {}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir must be writable");
        let root = std::env::var("SystemRoot").expect("Windows sets SystemRoot");
        let exe = dir.join("hostname.exe");
        std::fs::copy(format!(r"{root}\System32\hostname.exe"), &exe)
            .expect("hostname.exe must be copyable");

        let output = shell_command(&exe.display().to_string())
            .output()
            .expect("cmd.exe must start");
        std::fs::remove_dir_all(&dir).expect("temp dir must be removable");

        assert!(output.status.success());
    }

    /// Without that scan code, an app that matches shortcuts by scan code under a
    /// non-Latin layout ignores the key, although a physical press of it works
    /// (#2026).
    ///
    /// The check is the inverse lookup, so it holds on any host layout.
    /// Letters and digits have a virtual key on every layout Windows ships;
    /// some punctuation keys do not, so they are left out.
    #[test]
    fn letter_and_digit_keys_carry_the_layouts_scan_code() {
        let layout = ForegroundLayout::current();
        for label in ('A'..='Z').chain('0'..='9') {
            let key = Key::for_usage(usage(&label.to_string()), layout)
                .expect("letters and digits have a Windows virtual key");
            assert_ne!(key.scan, 0, "{label} must carry a scan code");
            assert_eq!(
                layout.virtual_key(key.scan),
                key.vk,
                "{label} must carry the scan code of the key that produces it"
            );
        }
    }

    /// Scancode set 1. An app that reads keys by scan code ignores a key without
    /// one, as games did with PageUp (#2170).
    #[test]
    fn fixed_keys_carry_their_hardware_scan_code() {
        let layout = ForegroundLayout::current();
        for (label, expected_scan) in [
            ("Enter", 0x1C),
            ("Escape", 0x01),
            ("Tab", 0x0F),
            ("Space", 0x39),
            ("Backspace", 0x0E),
            ("F5", 0x3F),
        ] {
            let key = Key::for_usage(usage(label), layout)
                .expect("fixed keys have a Windows virtual key");
            assert_eq!(
                key.scan, expected_scan,
                "{label} must carry its hardware scan code"
            );
        }
    }

    /// The hardware scan codes are the left keys'.
    const MODIFIERS_AND_THEIR_SCAN_CODES: &[(u16, HeldKey, u16)] = &[
        (VK_LCONTROL, HeldKey::Control, 0x1D),
        (VK_LSHIFT, HeldKey::Shift, 0x2A),
        (VK_LMENU, HeldKey::Alt, 0x38),
    ];

    /// A modifier posted with scan code 0 is lost on an app that reads modifiers by
    /// scan code, while the letter beside it, which carries its scan code, gets
    /// through: an injected `Ctrl+A` typed a bare `A` (#2347).
    #[test]
    fn modifiers_carry_their_hardware_scan_code() {
        let layout = ForegroundLayout::current();
        for &(vk, held, scan) in MODIFIERS_AND_THEIR_SCAN_CODES {
            let expected = Key {
                vk,
                scan,
                extended: false,
            };
            assert_eq!(
                Key::for_vk(vk, layout),
                expected,
                "modifier {vk:#x} must carry its hardware scan code"
            );
            assert_eq!(
                held_key(held, layout),
                Some(expected),
                "held modifier {vk:#x} must carry its hardware scan code"
            );
            // SAFETY: `key_input` fully initialises the `INPUT` it returns, so
            // reading the `ki` arm of the union is well-defined.
            let ki = unsafe { key_input(expected, KeyPhase::Down).Anonymous.ki };
            assert_eq!(ki.dwFlags & KEYEVENTF_EXTENDEDKEY, 0);
        }
    }

    /// The chords are the ones from #2347, and `Copy`, which the action list sends
    /// as `Ctrl+C`.
    #[test]
    fn every_edge_of_a_chord_carries_a_scan_code() {
        let layout = ForegroundLayout::current();
        let ShortcutKeys::Chord(copy) = combo(Shortcut::Copy) else {
            panic!("Copy is a chord on Windows");
        };
        let chords = ["Ctrl+Shift+R", "Alt+2", "Ctrl+A"]
            .map(|label| label.parse::<KeyCombo>().expect("test chord must be valid"));
        for chord in chords.iter().chain([&copy]) {
            let label = chord.rendered_label();
            let inputs = combo_inputs(chord, layout, &KeysDown::default())
                .expect("test chords have a Windows key");
            assert!(inputs.len() >= 4, "{label} must hold at least one modifier");
            for input in &inputs {
                // SAFETY: `combo_inputs` builds every `INPUT` with
                // `key_input`, which initialises the `ki` arm of the union.
                let ki = unsafe { input.Anonymous.ki };
                assert_ne!(
                    ki.wScan, 0,
                    "{label}: virtual key {:#x} must carry a scan code",
                    ki.wVk
                );
                assert_eq!(
                    ki.wScan,
                    layout.scan_code(ki.wVk),
                    "{label}: virtual key {:#x} must carry the layout's scan code",
                    ki.wVk
                );
            }
        }
    }

    /// Each edge's virtual key and whether it is a release.
    fn edges(inputs: &[INPUT]) -> Vec<(u16, bool)> {
        inputs
            .iter()
            .map(|input| {
                // SAFETY: the chord builders make every `INPUT` with
                // `key_input`, which initialises the `ki` arm of the union.
                let ki = unsafe { input.Anonymous.ki };
                (ki.wVk, ki.dwFlags & KEYEVENTF_KEYUP != 0)
            })
            .collect()
    }

    /// The chord's up edge would release the modifier while the user still holds it
    /// on the keyboard, and the next click would arrive without it (#2413).
    #[test]
    fn chord_leaves_modifiers_already_down_alone() {
        let layout = ForegroundLayout::current();
        let key = Key::for_vk(VK_RIGHT, layout);
        let modifiers = [VK_LCONTROL, VK_LWIN];
        let tap = |down: &[u16]| {
            edges(&chord_inputs(
                key,
                &modifiers,
                layout,
                &KeysDown(down.to_vec()),
            ))
        };

        assert_eq!(
            tap(&[]),
            [
                (VK_LCONTROL, false),
                (VK_LWIN, false),
                (VK_RIGHT, false),
                (VK_RIGHT, true),
                (VK_LWIN, true),
                (VK_LCONTROL, true),
            ]
        );
        assert_eq!(
            tap(&[VK_LCONTROL]),
            [
                (VK_LWIN, false),
                (VK_RIGHT, false),
                (VK_RIGHT, true),
                (VK_LWIN, true),
            ],
            "a held Ctrl must get neither edge"
        );
        assert_eq!(
            tap(&[VK_LWIN, VK_LCONTROL, VK_LSHIFT]),
            [(VK_RIGHT, false), (VK_RIGHT, true)],
            "a chord whose modifiers are all held taps only its key"
        );
    }

    /// The system reads C tapped alone with Ctrl held as Ctrl+C.
    #[test]
    fn shortcut_with_its_modifier_held_taps_the_key_alone() {
        let layout = ForegroundLayout::current();
        let ShortcutKeys::Chord(copy) = combo(Shortcut::Copy) else {
            panic!("Copy is a chord on Windows");
        };
        let c = Key::for_usage(copy.key(), layout)
            .expect("C has a Windows virtual key")
            .vk;
        let full =
            combo_inputs(&copy, layout, &KeysDown::default()).expect("Copy has a Windows key");
        assert_eq!(
            edges(&full),
            [
                (VK_LCONTROL, false),
                (c, false),
                (c, true),
                (VK_LCONTROL, true),
            ]
        );
        let inputs = combo_inputs(&copy, layout, &KeysDown(vec![VK_LCONTROL]))
            .expect("Copy has a Windows key");
        assert_eq!(edges(&inputs), [(c, false), (c, true)]);
    }

    #[test]
    fn a_one_shot_chord_leaves_a_held_ordinary_key_alone() {
        use crate::inject::{HeldChordKind, HeldKeys, HeldOutput};

        let layout = ForegroundLayout::current();
        let held = HeldChordKind::chord(&"Space".parse().expect("chord"), HeldKeys::WholeChord);
        let mut output = HeldOutput::default();
        output.transition(None, Some(&held));
        let chord = "Ctrl+Space".parse().expect("chord");
        assert!(
            combo_inputs(&chord, layout, &KeysDown::current(&output))
                .expect("Space")
                .is_empty()
        );
        let other = "Ctrl+C".parse().expect("chord");
        assert!(
            !combo_inputs(&other, layout, &KeysDown::current(&output))
                .expect("C")
                .is_empty()
        );
        output.transition(Some(&held), None);
        assert!(
            !combo_inputs(&chord, layout, &KeysDown::current(&output))
                .expect("Space")
                .is_empty()
        );
    }

    /// A hold leaves out the modifier the user holds and no other (#2417).
    #[test]
    fn modifiers_down_name_the_keys_a_hold_owns() {
        assert_eq!(
            KeysDown(vec![VK_LCONTROL, VK_LWIN]).held_keys(),
            [HeldKey::Control, HeldKey::Super]
        );
        assert_eq!(
            KeysDown(vec![VK_LSHIFT, VK_LMENU]).held_keys(),
            [HeldKey::Shift, HeldKey::Alt]
        );
        assert!(KeysDown::default().held_keys().is_empty());
    }

    #[test]
    fn combo_modifiers_use_left_sided_virtual_keys() {
        let all = "Ctrl+Shift+Alt+Super+A"
            .parse::<KeyCombo>()
            .expect("valid chord");
        assert_eq!(
            combo_modifiers(&all),
            [VK_LSHIFT, VK_LCONTROL, VK_LMENU, VK_LWIN]
        );
        for chord in ["Cmd+Shift+Alt+Super+A", "Cmd+Ctrl+Shift+Alt+Super+A"] {
            let combo = chord.parse::<KeyCombo>().expect("valid chord");
            assert_eq!(
                combo_modifiers(&combo),
                [VK_LCONTROL, VK_LSHIFT, VK_LMENU, VK_LWIN],
                "{chord}"
            );
        }
        let cmd = "Cmd+C".parse::<KeyCombo>().expect("valid chord");
        assert_eq!(combo_modifiers(&cmd), [VK_LCONTROL]);
        let rdp = "Ctrl+Alt+Home".parse::<KeyCombo>().expect("valid chord");
        assert_eq!(combo_modifiers(&rdp), [VK_LCONTROL, VK_LMENU]);
        let desktop = "Ctrl+Super+Left".parse::<KeyCombo>().expect("valid chord");
        assert_eq!(combo_modifiers(&desktop), [VK_LCONTROL, VK_LWIN]);
    }

    #[test]
    fn native_chords_use_left_modifiers_and_ctrl_before_win() {
        assert_eq!(
            native_chord(NativeAction::PreviousDesktop),
            Some((VK_LEFT, &[VK_LCONTROL, VK_LWIN][..]))
        );
        assert_eq!(
            native_chord(NativeAction::NextDesktop),
            Some((VK_RIGHT, &[VK_LCONTROL, VK_LWIN][..]))
        );
        assert_eq!(
            native_chord(NativeAction::CaptureRegion),
            Some((VK_S, &[VK_LWIN, VK_LSHIFT][..]))
        );

        let layout = ForegroundLayout::current();
        let (vk, modifiers) =
            native_chord(NativeAction::NextDesktop).expect("NextDesktop has a Windows chord");
        let inputs = chord_inputs(
            Key::for_vk(vk, layout),
            modifiers,
            layout,
            &KeysDown::default(),
        );
        assert_eq!(
            edges(&inputs),
            [
                (VK_LCONTROL, false),
                (VK_LWIN, false),
                (VK_RIGHT, false),
                (VK_RIGHT, true),
                (VK_LWIN, true),
                (VK_LCONTROL, true),
            ]
        );
    }

    /// Holding Right Ctrl, Shift, Alt, or Win suppresses redundant modifier edges
    /// too (#2413, #2417).
    #[test]
    fn modifier_down_checks_either_side() {
        assert!(modifier_down_with(VK_LCONTROL, |vk| vk == VK_CONTROL));
        assert!(!modifier_down_with(VK_LCONTROL, |vk| vk == VK_LCONTROL));
        assert!(modifier_down_with(VK_LSHIFT, |vk| vk == VK_SHIFT));
        assert!(!modifier_down_with(VK_LSHIFT, |vk| vk == VK_LSHIFT));
        assert!(modifier_down_with(VK_LMENU, |vk| vk == VK_MENU));
        assert!(!modifier_down_with(VK_LMENU, |vk| vk == VK_LMENU));
        assert!(modifier_down_with(VK_LWIN, |vk| vk == VK_LWIN));
        assert!(modifier_down_with(VK_LWIN, |vk| vk == VK_RWIN));
        assert!(!modifier_down_with(VK_LWIN, |_| false));
    }

    #[derive(Debug, PartialEq, Eq)]
    enum PacedEvent {
        Send(Vec<(u16, bool)>),
        Sleep(Duration),
    }

    struct FakeWorkflowPacer<F = fn(usize, &mut HeldOutput, &mut Vec<PacedEvent>)> {
        held: HeldOutput,
        physical_down: Vec<HeldKey>,
        events: Vec<PacedEvent>,
        sleeps: usize,
        send_results: Vec<usize>,
        layout: Arc<AtomicU16>,
        scans: Vec<u16>,
        /// Every send changes the layout, as a window switch can.
        switch_layout: bool,
        on_sleep: F,
    }

    /// Gives every key the same scan code.
    #[derive(Clone, Copy)]
    struct FakeLayout(u16);

    impl KeyboardLayout for FakeLayout {
        fn scan_code(self, _vk: u16) -> u16 {
            self.0
        }
    }

    impl FakeWorkflowPacer {
        fn new(physical_down: Vec<HeldKey>) -> Self {
            Self {
                physical_down,
                ..Self::with_on_sleep(|_, _, _| {})
            }
        }

        fn with_send_results(send_results: Vec<usize>) -> Self {
            Self {
                send_results,
                ..Self::new(Vec::new())
            }
        }
    }

    impl<F> FakeWorkflowPacer<F>
    where
        F: FnMut(usize, &mut HeldOutput, &mut Vec<PacedEvent>),
    {
        fn with_on_sleep(on_sleep: F) -> Self {
            Self {
                held: HeldOutput::default(),
                physical_down: Vec::new(),
                events: Vec::new(),
                sleeps: 0,
                send_results: Vec::new(),
                layout: Arc::new(AtomicU16::new(1)),
                scans: Vec::new(),
                switch_layout: false,
                on_sleep,
            }
        }
    }

    impl<F> WorkflowPacer for FakeWorkflowPacer<F>
    where
        F: FnMut(usize, &mut HeldOutput, &mut Vec<PacedEvent>),
    {
        type Layout = FakeLayout;

        fn layout(&self) -> FakeLayout {
            FakeLayout(self.layout.load(Ordering::SeqCst))
        }

        fn with_held_mut<R>(
            &mut self,
            f: impl FnOnce(&mut HeldOutput, &[HeldKey], &mut dyn FnMut(&[INPUT]) -> usize) -> R,
        ) -> R {
            let mut send = |inputs: &[INPUT]| {
                for input in inputs {
                    // SAFETY: all workflow inputs are constructed by `key_input`.
                    let ki = unsafe { input.Anonymous.ki };
                    assert_ne!(
                        ki.wScan, 0,
                        "workflow key {:#x} must carry a scan code",
                        ki.wVk
                    );
                    self.scans.push(ki.wScan);
                }
                if self.switch_layout {
                    self.layout.fetch_add(1, Ordering::SeqCst);
                }
                self.events.push(PacedEvent::Send(edges(inputs)));
                if self.send_results.is_empty() {
                    inputs.len()
                } else {
                    self.send_results.remove(0)
                }
            };
            f(&mut self.held, &self.physical_down, &mut send)
        }

        fn sleep(&mut self, delay: Duration) {
            self.events.push(PacedEvent::Sleep(delay));
            let sleep_index = self.sleeps;
            self.sleeps += 1;
            (self.on_sleep)(sleep_index, &mut self.held, &mut self.events);
        }
    }

    /// The production workflow executor sends `[mods DOWN]`, waits
    /// [`WORKFLOW_CHORD_MODIFIER_LEAD`], sends `[key DOWN]`, waits
    /// [`WORKFLOW_CHORD_KEY_HOLD`], and releases `[key UP, mods UP]` in one
    /// atomic `SendInput` batch. Removing either wait, flattening into one
    /// send, or splitting key-up from modifier-up fails this test.
    #[test]
    fn workflow_chord_execution() {
        let rdp = "Ctrl+Alt+Home"
            .parse::<KeyCombo>()
            .expect("valid RDP escape chord");
        let mut pacer = FakeWorkflowPacer::new(Vec::new());
        assert!(press_workflow_combo_with(&rdp, &mut pacer));
        assert_eq!(
            pacer.events,
            [
                PacedEvent::Send(vec![(VK_LCONTROL, false), (VK_LMENU, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_MODIFIER_LEAD),
                PacedEvent::Send(vec![(VK_HOME, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
                PacedEvent::Send(vec![(VK_HOME, true), (VK_LMENU, true), (VK_LCONTROL, true),]),
            ]
        );
    }

    /// A modifier-free key skips the modifier-lead sleep while still holding
    /// the key for [`WORKFLOW_CHORD_KEY_HOLD`] before releasing it.
    #[test]
    fn workflow_chord_skips_modifier_lead_without_modifiers_to_press() {
        let bare = "Home".parse::<KeyCombo>().expect("valid key");
        let mut pacer = FakeWorkflowPacer::new(Vec::new());
        assert!(press_workflow_combo_with(&bare, &mut pacer));
        assert_eq!(
            pacer.events,
            [
                PacedEvent::Send(vec![(VK_HOME, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
                PacedEvent::Send(vec![(VK_HOME, true)]),
            ]
        );
    }

    /// Paced workflow chords keep `KeysDown` filtering: modifiers already
    /// held physically are excluded from both the down batch and the atomic
    /// release batch (#2413).
    #[test]
    fn workflow_chord_preserves_modifiers_already_down() {
        let desktop = "Ctrl+Super+Left"
            .parse::<KeyCombo>()
            .expect("valid desktop switch chord");

        let mut partial = FakeWorkflowPacer::new(vec![HeldKey::Control]);
        assert!(press_workflow_combo_with(&desktop, &mut partial));
        assert_eq!(
            partial.events,
            [
                PacedEvent::Send(vec![(VK_LWIN, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_MODIFIER_LEAD),
                PacedEvent::Send(vec![(VK_LEFT, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
                PacedEvent::Send(vec![(VK_LEFT, true), (VK_LWIN, true)]),
            ]
        );

        let mut all_held = FakeWorkflowPacer::new(vec![HeldKey::Control, HeldKey::Super]);
        assert!(press_workflow_combo_with(&desktop, &mut all_held));
        assert_eq!(
            all_held.events,
            [
                PacedEvent::Send(vec![(VK_LEFT, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
                PacedEvent::Send(vec![(VK_LEFT, true)]),
            ]
        );
    }

    /// Paced workflow chords hold temporary ownership in [`HeldOutput`] across
    /// sleeps without locking across them:
    /// - A held binding ending during the wait must not lift a shared modifier
    ///   before the workflow's atomic release.
    /// - A held binding starting during the wait inherits `Press::Posted`, so
    ///   the workflow leaves that modifier down and the hold releases it later.
    #[test]
    fn workflow_hold_overlap() {
        let desktop = "Ctrl+Super+Left"
            .parse::<KeyCombo>()
            .expect("valid desktop switch chord");
        let held_ctrl = HeldChordKind::Modifiers(
            "Ctrl"
                .parse::<BareModifiers>()
                .expect("valid Ctrl modifier"),
        );

        // 1. A held Ctrl binding is already active and releases during the 12 ms wait.
        let mut pacer = FakeWorkflowPacer {
            physical_down: vec![HeldKey::Control],
            ..FakeWorkflowPacer::with_on_sleep(
                |sleep_index: usize, held: &mut HeldOutput, events: &mut Vec<PacedEvent>| {
                    if sleep_index == 0 {
                        let transition = held.transition_around(Some(&held_ctrl), None, &[]);
                        assert!(
                            transition.up.is_empty(),
                            "ending hold must not release Ctrl while workflow still owns it"
                        );
                        events.push(PacedEvent::Send(Vec::new()));
                    }
                },
            )
        };
        let initial = pacer.held.transition_around(None, Some(&held_ctrl), &[]);
        assert_eq!(initial.down, [HeldKey::Control]);
        assert!(press_workflow_combo_with(&desktop, &mut pacer));
        assert_eq!(
            pacer.events,
            [
                PacedEvent::Send(vec![(VK_LWIN, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_MODIFIER_LEAD),
                PacedEvent::Send(Vec::new()),
                PacedEvent::Send(vec![(VK_LEFT, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
                PacedEvent::Send(vec![(VK_LEFT, true), (VK_LWIN, true), (VK_LCONTROL, true),]),
            ]
        );

        // 2. A held Ctrl binding starts during the 12 ms wait while the workflow owns Ctrl.
        let mut pacer = FakeWorkflowPacer::with_on_sleep(
            |sleep_index: usize, held: &mut HeldOutput, _events: &mut Vec<PacedEvent>| {
                if sleep_index == 0 {
                    // System async key state reports Ctrl down because the workflow pressed it.
                    let transition =
                        held.transition_around(None, Some(&held_ctrl), &[HeldKey::Control]);
                    assert!(transition.down.is_empty());
                }
            },
        );
        assert!(press_workflow_combo_with(&desktop, &mut pacer));
        assert_eq!(
            pacer.events,
            [
                PacedEvent::Send(vec![(VK_LCONTROL, false), (VK_LWIN, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_MODIFIER_LEAD),
                PacedEvent::Send(vec![(VK_LEFT, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
                // Ctrl stays down because the concurrent hold still owns it.
                PacedEvent::Send(vec![(VK_LEFT, true), (VK_LWIN, true)]),
            ]
        );
        // Dropping the surviving hold releases Ctrl because it inherited Press::Posted.
        let final_release = pacer.held.transition_around(Some(&held_ctrl), None, &[]);
        assert_eq!(final_release.up, [HeldKey::Control]);
    }

    /// A workflow that starts while another one's chord is down posts nothing
    /// until that chord is up, so neither key arrives with the other's modifiers.
    #[test]
    fn workflow_chord_isolation() {
        let copy = "Ctrl+C".parse::<KeyCombo>().expect("valid chord");
        let switch = "Alt+Tab".parse::<KeyCombo>().expect("valid chord");

        std::thread::scope(|scope| {
            let mut overlapping = None;
            let mut pacer = FakeWorkflowPacer::with_on_sleep(
                |_: usize, _: &mut HeldOutput, _: &mut Vec<PacedEvent>| {
                    let overlapping = overlapping.get_or_insert_with(|| {
                        scope.spawn(|| {
                            let mut pacer = FakeWorkflowPacer::new(Vec::new());
                            assert!(press_workflow_combo_with(&switch, &mut pacer));
                            pacer.events
                        })
                    });
                    // The fake pacer never sleeps, so an unblocked chord is done by now.
                    std::thread::sleep(Duration::from_millis(50));
                    assert!(
                        !overlapping.is_finished(),
                        "a second chord ran while the first was down"
                    );
                },
            );
            assert!(press_workflow_combo_with(&copy, &mut pacer));
            assert_eq!(pacer.sleeps, 2);

            let events = overlapping
                .expect("the second workflow started")
                .join()
                .expect("the second workflow finished");
            assert_eq!(
                events,
                [
                    PacedEvent::Send(vec![(VK_LMENU, false)]),
                    PacedEvent::Sleep(WORKFLOW_CHORD_MODIFIER_LEAD),
                    PacedEvent::Send(vec![(VK_TAB, false)]),
                    PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
                    PacedEvent::Send(vec![(VK_TAB, true), (VK_LMENU, true)]),
                ]
            );
        });
    }

    /// A one-shot chord pressed while a workflow chord is down waits for its
    /// release, so neither arrives with the other's modifiers. The chords that
    /// waited keep their order and the keys a hold still has.
    #[test]
    fn workflow_one_shot_isolation() {
        let copy = "Ctrl+C".parse::<KeyCombo>().expect("valid chord");
        let c = Key::for_usage(copy.key(), FakeLayout(1)).expect("C").vk;
        let held_shift =
            HeldChordKind::Modifiers("Shift".parse::<BareModifiers>().expect("valid modifier"));

        let mut pacer = FakeWorkflowPacer::with_on_sleep(
            |sleep_index: usize, held: &mut HeldOutput, _: &mut Vec<PacedEvent>| {
                let one_shot = if sleep_index == 0 {
                    OneShot::Combo("Alt+Tab".parse().expect("valid chord"))
                } else {
                    held.transition_around(None, Some(&held_shift), &[]);
                    OneShot::VirtualKey(VK_S, &[VK_LWIN, VK_LSHIFT])
                };
                assert!(held.workflow_chord.admit(one_shot).is_none());
            },
        );
        assert!(press_workflow_combo_with(&copy, &mut pacer));
        assert_eq!(
            pacer.events,
            [
                PacedEvent::Send(vec![(VK_LCONTROL, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_MODIFIER_LEAD),
                PacedEvent::Send(vec![(c, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
                PacedEvent::Send(vec![(c, true), (VK_LCONTROL, true)]),
                PacedEvent::Send(vec![
                    (VK_LMENU, false),
                    (VK_TAB, false),
                    (VK_TAB, true),
                    (VK_LMENU, true),
                ]),
                PacedEvent::Send(vec![
                    (VK_LWIN, false),
                    (VK_S, false),
                    (VK_S, true),
                    (VK_LWIN, true),
                ]),
            ]
        );
        assert!(matches!(pacer.held.workflow_chord, WorkflowChord::Up));
    }

    /// A waiting chord such as Alt+Tab can switch windows, so the one after it
    /// takes the layout of the window that will receive it.
    #[test]
    fn workflow_waiting_chord_layout() {
        let home = "Home".parse::<KeyCombo>().expect("valid key");
        let mut pacer = FakeWorkflowPacer {
            switch_layout: true,
            ..FakeWorkflowPacer::with_on_sleep(
                |_: usize, held: &mut HeldOutput, _: &mut Vec<PacedEvent>| {
                    for _ in 0..2 {
                        let one_shot = OneShot::VirtualKey(VK_S, &[]);
                        assert!(held.workflow_chord.admit(one_shot).is_none());
                    }
                },
            )
        };
        assert!(press_workflow_combo_with(&home, &mut pacer));
        // Home keeps its layout for both edges; its two sends change it to 3.
        assert_eq!(pacer.scans, [1, 1, 3, 3, 4, 4]);
    }

    /// Every one-shot path asks the workflow chord first. F20 keeps a failure
    /// harmless, as it would post the key for real.
    #[test]
    fn one_shot_paths_wait_for_a_workflow_chord() {
        const VK_F20: u16 = 0x83;
        let set = |chord| {
            crate::inject::with_held_output_mut(|held| {
                std::mem::replace(&mut held.workflow_chord, chord)
            })
        };

        let mut pressed = WorkflowChord::default();
        pressed.press();
        set(pressed);
        press_combo(&"F20".parse().expect("valid key"));
        post_vk(VK_F20, &[]);
        let WorkflowChord::Down(mut waiting) = set(WorkflowChord::Up) else {
            panic!("the workflow chord is still down");
        };
        assert!(matches!(
            waiting.make_contiguous(),
            [OneShot::Combo(_), OneShot::VirtualKey(VK_F20, [])]
        ));
    }

    /// One-shot chords never outlast a refused release: they would all fire
    /// when the screen is unlocked.
    #[test]
    fn workflow_refused_release_drops_one_shots() {
        let copy = "Ctrl+C".parse::<KeyCombo>().expect("valid chord");
        let mut pacer = FakeWorkflowPacer {
            send_results: vec![1, 1, 0, 2],
            ..FakeWorkflowPacer::with_on_sleep(
                |_: usize, held: &mut HeldOutput, _: &mut Vec<PacedEvent>| {
                    let one_shot = OneShot::VirtualKey(VK_TAB, &[VK_LMENU]);
                    assert!(held.workflow_chord.admit(one_shot).is_none());
                },
            )
        };
        assert!(press_workflow_combo_with(&copy, &mut pacer));
        assert_eq!(pacer.sleeps, 3);
        assert!(matches!(
            pacer.events.last(),
            Some(PacedEvent::Send(edges)) if edges.last() == Some(&(VK_LCONTROL, true))
        ));
        assert!(matches!(pacer.held.workflow_chord, WorkflowChord::Up));
    }

    /// The user can switch windows while a chord waits for another one, so it
    /// takes the layout of the window that will receive it.
    #[test]
    fn workflow_layout_after_wait() {
        let copy = "Ctrl+C".parse::<KeyCombo>().expect("valid chord");
        let layout = Arc::new(AtomicU16::new(1));

        std::thread::scope(|scope| {
            let running_chord = WORKFLOW_CHORD
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let waiting = scope.spawn(|| {
                let mut pacer = FakeWorkflowPacer::new(Vec::new());
                pacer.layout = Arc::clone(&layout);
                assert!(press_workflow_combo_with(&copy, &mut pacer));
                pacer.scans
            });
            // Long enough for a lookup made before the wait to see the old layout.
            std::thread::sleep(Duration::from_millis(50));
            layout.store(2, Ordering::SeqCst);
            drop(running_chord);

            let scans = waiting.join().expect("the waiting workflow finished");
            assert_eq!(scans, [2; 4]);
        });
    }

    /// A hold of the chord's ordinary key that starts while the workflow has it
    /// down keeps it past the workflow's release. One that had the key first
    /// prevents the workflow's press, as it does a one-shot chord's.
    #[test]
    fn workflow_key_hold_overlap() {
        let left = "Left".parse::<KeyCombo>().expect("valid key");
        let hold = HeldChordKind::Chord(left.clone(), HeldKeys::WholeChord);
        let left_key = HeldKey::key(left.key());
        let workflow_events = [
            PacedEvent::Send(vec![(VK_LEFT, false)]),
            PacedEvent::Sleep(WORKFLOW_CHORD_KEY_HOLD),
        ];

        // The hold starts during the 18 ms wait and takes over the key.
        let mut pacer = FakeWorkflowPacer::with_on_sleep(
            |_: usize, held: &mut HeldOutput, _: &mut Vec<PacedEvent>| {
                let transition = held.transition_around(None, Some(&hold), &[]);
                assert!(transition.down.is_empty());
            },
        );
        assert!(press_workflow_combo_with(&left, &mut pacer));
        assert_eq!(pacer.events, workflow_events);
        let release = pacer.held.transition_around(Some(&hold), None, &[]);
        assert_eq!(release.up, [left_key]);

        // The hold was already down, so not even the modifiers are posted.
        let chord = "Ctrl+Left".parse::<KeyCombo>().expect("valid chord");
        let mut pacer = FakeWorkflowPacer::new(Vec::new());
        pacer.held.transition_around(None, Some(&hold), &[]);
        assert!(press_workflow_combo_with(&chord, &mut pacer));
        assert!(pacer.events.is_empty());
        let release = pacer.held.transition_around(Some(&hold), None, &[]);
        assert_eq!(release.up, [left_key]);

        // A hold that starts during the modifier lead presses the key itself,
        // so the workflow only takes its modifiers back.
        let mut pacer = FakeWorkflowPacer::with_on_sleep(
            |sleep_index: usize, held: &mut HeldOutput, _: &mut Vec<PacedEvent>| {
                if sleep_index == 0 {
                    let transition = held.transition_around(None, Some(&hold), &[]);
                    assert_eq!(transition.down, [left_key]);
                }
            },
        );
        assert!(press_workflow_combo_with(&chord, &mut pacer));
        assert_eq!(
            pacer.events,
            [
                PacedEvent::Send(vec![(VK_LCONTROL, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_MODIFIER_LEAD),
                PacedEvent::Send(vec![(VK_LCONTROL, true)]),
            ]
        );
    }

    /// A refused up edge leaves its key down, so the chord keeps owning exactly
    /// the refused keys and posts them again, in the same order, until
    /// `SendInput` accepts them.
    #[test]
    fn workflow_chord_retries_a_refused_release() {
        let rdp = "Ctrl+Alt+Home"
            .parse::<KeyCombo>()
            .expect("valid RDP escape chord");
        let release = vec![(VK_HOME, true), (VK_LMENU, true), (VK_LCONTROL, true)];

        // Refused outright, then only Home accepted, then the rest.
        let mut pacer = FakeWorkflowPacer::with_send_results(vec![2, 1, 0, 1, 2]);
        assert!(press_workflow_combo_with(&rdp, &mut pacer));
        assert_eq!(
            pacer.events[4..],
            [
                PacedEvent::Send(release.clone()),
                PacedEvent::Sleep(WORKFLOW_RELEASE_RETRY_MIN),
                PacedEvent::Send(release),
                PacedEvent::Sleep(WORKFLOW_RELEASE_RETRY_MIN * 2),
                PacedEvent::Send(vec![(VK_LMENU, true), (VK_LCONTROL, true)]),
            ]
        );
        assert!(pacer.held.owners.is_empty());

        // The modifiers of a chord that never got its key down retry as well.
        let mut pacer = FakeWorkflowPacer::with_send_results(vec![1, 0, 1]);
        assert!(press_workflow_combo_with(&rdp, &mut pacer));
        assert_eq!(
            pacer.events,
            [
                PacedEvent::Send(vec![(VK_LCONTROL, false), (VK_LMENU, false)]),
                PacedEvent::Send(vec![(VK_LCONTROL, true)]),
                PacedEvent::Sleep(WORKFLOW_RELEASE_RETRY_MIN),
                PacedEvent::Send(vec![(VK_LCONTROL, true)]),
            ]
        );
        assert!(pacer.held.owners.is_empty());

        // A long refusal, such as a locked session, settles at the longest wait.
        let mut results = vec![2, 1];
        results.extend([0; 8]);
        let mut pacer = FakeWorkflowPacer::with_send_results(results);
        assert!(press_workflow_combo_with(&rdp, &mut pacer));
        assert_eq!(
            pacer.events[pacer.events.len() - 2],
            PacedEvent::Sleep(WORKFLOW_RELEASE_RETRY_MAX)
        );
        assert!(pacer.held.owners.is_empty());
    }

    /// A rejected or partial modifier-down send cancels the workflow chord
    /// before the ordinary key can fire bare, balances any modifiers that were
    /// accepted, and rolls back `HeldOutput` ownership. A rejected key-down
    /// similarly releases the modifiers immediately without a stray key-up.
    #[test]
    fn workflow_chord_send_failure() {
        let rdp = "Ctrl+Alt+Home"
            .parse::<KeyCombo>()
            .expect("valid RDP escape chord");

        // 1. Modifier batch completely rejected: no Home-down, no sleeps, clean ownership.
        let mut rejected = FakeWorkflowPacer::with_send_results(vec![0]);
        assert!(press_workflow_combo_with(&rdp, &mut rejected));
        assert_eq!(
            rejected.events,
            [PacedEvent::Send(vec![
                (VK_LCONTROL, false),
                (VK_LMENU, false),
            ])]
        );
        assert_eq!(
            rejected
                .held
                .claim_keys(&[HeldKey::Control, HeldKey::Alt], &[]),
            [HeldKey::Control, HeldKey::Alt],
            "failed modifier batch must roll back HeldOutput ownership"
        );

        // 2. Partial modifier batch (only Ctrl accepted): immediately balances Ctrl-up, no Home-down.
        let mut partial = FakeWorkflowPacer::with_send_results(vec![1, 1]);
        assert!(press_workflow_combo_with(&rdp, &mut partial));
        assert_eq!(
            partial.events,
            [
                PacedEvent::Send(vec![(VK_LCONTROL, false), (VK_LMENU, false)]),
                PacedEvent::Send(vec![(VK_LCONTROL, true)]),
            ]
        );
        assert_eq!(
            partial
                .held
                .claim_keys(&[HeldKey::Control, HeldKey::Alt], &[]),
            [HeldKey::Control, HeldKey::Alt]
        );

        // 3. Modifiers succeed, Home-down rejected: immediately releases Alt-up + Ctrl-up without Home-up.
        let mut key_rejected = FakeWorkflowPacer::with_send_results(vec![2, 0, 2]);
        assert!(press_workflow_combo_with(&rdp, &mut key_rejected));
        assert_eq!(
            key_rejected.events,
            [
                PacedEvent::Send(vec![(VK_LCONTROL, false), (VK_LMENU, false)]),
                PacedEvent::Sleep(WORKFLOW_CHORD_MODIFIER_LEAD),
                PacedEvent::Send(vec![(VK_HOME, false)]),
                PacedEvent::Send(vec![(VK_LMENU, true), (VK_LCONTROL, true)]),
            ]
        );
        assert_eq!(
            key_rejected
                .held
                .claim_keys(&[HeldKey::Control, HeldKey::Alt], &[]),
            [HeldKey::Control, HeldKey::Alt]
        );
    }

    #[test]
    fn keys_without_a_faithful_scan_code_post_the_virtual_key_alone() {
        let layout = ForegroundLayout::current();
        for vk in [
            VK_SNAPSHOT,
            VK_BROWSER_BACK,
            VK_BROWSER_FORWARD,
            VK_VOLUME_MUTE,
            VK_VOLUME_DOWN,
            VK_VOLUME_UP,
            VK_MEDIA_NEXT_TRACK,
            VK_MEDIA_PREV_TRACK,
            VK_MEDIA_PLAY_PAUSE,
        ] {
            assert_eq!(
                Key::for_vk(vk, layout),
                Key {
                    vk,
                    scan: 0,
                    extended: false
                },
                "virtual key {vk:#x} must be posted alone"
            );
        }
        assert_eq!(
            Key::for_usage(usage("PrintScreen"), layout),
            Some(Key {
                vk: VK_SNAPSHOT,
                scan: 0,
                extended: false,
            }),
            "Print Screen in a shortcut must be posted alone"
        );
    }

    /// Dropping the scan code is the bug in #2026.
    #[test]
    fn key_input_posts_the_scan_code_beside_the_virtual_key() {
        let key = Key {
            vk: u16::from(b'V'),
            scan: 0x2F,
            extended: false,
        };
        // SAFETY: `key_input` initialises the `ki` arm of the union it
        // returns, so reading that arm is well-defined.
        let (down, up) = unsafe {
            (
                key_input(key, KeyPhase::Down).Anonymous.ki,
                key_input(key, KeyPhase::Up).Anonymous.ki,
            )
        };
        assert_eq!((down.wVk, down.wScan, down.dwFlags), (key.vk, key.scan, 0));
        assert_eq!(
            (up.wVk, up.wScan, up.dwFlags),
            (key.vk, key.scan, KEYEVENTF_KEYUP)
        );
    }

    /// `Redo` differs from macOS/Linux by design, and
    /// `BrowserBack`/`BrowserForward` have no `KeyCombo` representation on Windows
    /// at all.
    #[test]
    fn combo_table_pins_representative_shortcuts() {
        assert_eq!(
            combo(Shortcut::Copy),
            ShortcutKeys::Chord("Ctrl+C".parse().unwrap())
        );
        assert_eq!(
            combo(Shortcut::Redo),
            ShortcutKeys::Chord("Ctrl+Y".parse().unwrap())
        );
        assert_eq!(
            combo(Shortcut::NextTab),
            ShortcutKeys::Chord("Ctrl+Tab".parse().unwrap())
        );
        assert_eq!(
            combo(Shortcut::BrowserBack),
            ShortcutKeys::VirtualKey(VK_BROWSER_BACK)
        );
        assert_eq!(
            combo(Shortcut::BrowserForward),
            ShortcutKeys::VirtualKey(VK_BROWSER_FORWARD)
        );
        // An unresolved row makes a `Shortcut` silently no-op instead of pressing
        // anything (see `press_combo`'s warn-and-drop path). Iterates `Shortcut::ALL`
        // rather than a hand-copied list, so a newly added variant is checked here
        // automatically. The two raw-vk exceptions are pinned individually above.
        for &shortcut in Shortcut::ALL {
            let ShortcutKeys::Chord(chord) = combo(shortcut) else {
                continue;
            };
            let key = chord.key().code();
            assert!(
                super::super::hid_usage_to_windows(key).is_some(),
                "{shortcut:?} table entry has no Windows virtual-key mapping"
            );
        }
    }

    /// The expected codes are the hardware ones (scancode set 1), and they are what
    /// `MapVirtualKeyW` answers on every layout this backend can run on: measured
    /// identical on `00000804` (zh-CN) and `00000409` (en-US).
    const EXTENDED_KEYS_AND_THEIR_SCAN_CODES: &[(u16, u16)] = &[
        (VK_LEFT, 0x4B),
        (VK_UP, 0x48),
        (VK_RIGHT, 0x4D),
        (VK_DOWN, 0x50),
        (VK_HOME, 0x47),
        (VK_END, 0x4F),
        (VK_PRIOR, 0x49),
        (VK_NEXT, 0x51),
        (VK_INSERT, 0x52),
        (VK_DELETE, 0x53),
        (VK_LWIN, 0x5B),
    ];

    /// A key missing from [`is_extended_key`] loses its Shift whenever Num Lock is
    /// on (#1895); a key carrying the wrong scan code is read as a different key
    /// entirely.
    #[test]
    fn extended_keys_carry_their_hardware_scan_code() {
        let layout = ForegroundLayout::current();
        for &(vk, expected_scan) in EXTENDED_KEYS_AND_THEIR_SCAN_CODES {
            assert!(
                is_extended_key(vk),
                "virtual key {vk:#x} has to be treated as an extended key"
            );
            assert_eq!(
                layout.scan_code(vk),
                expected_scan,
                "virtual key {vk:#x} has to resolve to its hardware scan code"
            );
            // SAFETY: `key_input` fully initialises the `INPUT` it returns, so
            // reading the `ki` arm of the union is well-defined.
            let ki = unsafe {
                key_input(Key::for_vk(vk, layout), KeyPhase::Down)
                    .Anonymous
                    .ki
            };
            assert_ne!(
                ki.dwFlags & KEYEVENTF_EXTENDEDKEY,
                0,
                "virtual key {vk:#x} must set KEYEVENTF_EXTENDEDKEY"
            );
            assert_eq!(
                ki.wScan, expected_scan,
                "virtual key {vk:#x} must carry its scan code"
            );
        }
    }

    #[test]
    fn key_input_sets_extended_flag_and_scan_code() {
        let key = Key::for_vk(VK_RIGHT, ForegroundLayout::current());
        // SAFETY: `key_input` fully initialises the `INPUT` it returns, so
        // reading the `ki` arm of the union is well-defined.
        let (down_ki, up_ki) = unsafe {
            let down = key_input(key, KeyPhase::Down);
            let up = key_input(key, KeyPhase::Up);
            (down.Anonymous.ki, up.Anonymous.ki)
        };
        assert_eq!(down_ki.wVk, VK_RIGHT);
        assert_ne!(
            down_ki.dwFlags & KEYEVENTF_EXTENDEDKEY,
            0,
            "extended key press must set KEYEVENTF_EXTENDEDKEY"
        );
        assert_eq!(down_ki.dwFlags & KEYEVENTF_KEYUP, 0);
        assert_eq!(down_ki.wScan, 0x4D);

        assert_ne!(
            up_ki.dwFlags & KEYEVENTF_EXTENDEDKEY,
            0,
            "extended key release must set KEYEVENTF_EXTENDEDKEY"
        );
        assert_ne!(up_ki.dwFlags & KEYEVENTF_KEYUP, 0);
        assert_eq!(up_ki.wScan, down_ki.wScan);
    }

    const SHORTCUT_NAVIGATION_KEYS: &[(&str, u16)] = &[
        ("PageUp", VK_PRIOR),
        ("PageDown", VK_NEXT),
        ("Home", VK_HOME),
        ("End", VK_END),
        ("Insert", VK_INSERT),
        ("Delete", VK_DELETE),
        ("Left", VK_LEFT),
        ("Up", VK_UP),
        ("Right", VK_RIGHT),
        ("Down", VK_DOWN),
    ];

    /// A `CustomShortcut` key resolves through [`Key::for_usage`] and a
    /// `HoldShortcut` key through [`held_key`], not through [`Key::for_vk`],
    /// so the navigation keys need their flag and scan code on those paths
    /// too. A game that reads keys by scan code ignored a PageUp bound to a
    /// mouse button while it went out with scan code 0, although letter keys
    /// worked (#2170).
    #[test]
    fn shortcut_navigation_keys_carry_their_hardware_scan_code() {
        let layout = ForegroundLayout::current();
        for &(label, vk) in SHORTCUT_NAVIGATION_KEYS {
            let (_, scan) = EXTENDED_KEYS_AND_THEIR_SCAN_CODES
                .iter()
                .copied()
                .find(|&(extended, _)| extended == vk)
                .expect("every navigation key is an extended key");
            let expected = Key {
                vk,
                scan,
                extended: true,
            };
            let key = Key::for_usage(usage(label), layout)
                .expect("navigation keys have a Windows virtual key");
            assert_eq!(
                key, expected,
                "{label} in a custom shortcut must carry its hardware scan code"
            );
            assert_eq!(
                held_key(HeldKey::Key(usage(label)), layout),
                Some(expected),
                "{label} in a held shortcut must carry its hardware scan code"
            );
            // SAFETY: `key_input` fully initialises the `INPUT` it returns, so
            // reading the `ki` arm of the union is well-defined.
            let ki = unsafe { key_input(key, KeyPhase::Down).Anonymous.ki };
            assert_ne!(
                ki.dwFlags & KEYEVENTF_EXTENDEDKEY,
                0,
                "{label} must set KEYEVENTF_EXTENDEDKEY"
            );
        }
    }

    /// Marking `B` extended would make Windows read it as a different key.
    #[test]
    fn key_input_does_not_flag_keys_that_are_not_extended() {
        let layout = ForegroundLayout::current();
        let vk = u16::from(b'B');
        // SAFETY: `key_input` fully initialises the `INPUT` it returns.
        let ki = unsafe {
            key_input(Key::for_vk(vk, layout), KeyPhase::Down)
                .Anonymous
                .ki
        };
        assert_eq!(ki.wVk, vk);
        assert_eq!(ki.wScan, layout.scan_code(vk));
        assert_eq!(ki.dwFlags & KEYEVENTF_EXTENDEDKEY, 0);
    }

    /// `Key::plain` refuses an extended key in a debug build, so a call site that
    /// skips `for_vk` trips this assertion before it can ship. It is a
    /// `debug_assert!`, so the test is gated on `debug_assertions` too: under
    /// `cargo test --release` the assertion is compiled out and there is nothing to
    /// panic.
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "needs its scan code")]
    fn plain_key_refuses_an_extended_virtual_key() {
        let _ = Key::plain(VK_RIGHT);
    }

    /// The control of the #1895 regression test has to be the pre-fix form: the
    /// virtual key with no scan code and no extended flag. `key_input` cannot
    /// produce it, so the control builds its own `INPUT`; if that ever starts
    /// carrying the flag, the control stops proving anything and the guard
    /// below goes quiet.
    #[test]
    fn pre_fix_control_carries_no_flag_and_no_scan_code() {
        // SAFETY: `pre_fix_input` fully initialises the `INPUT` it returns.
        let down = unsafe { pre_fix_input(VK_RIGHT, false).Anonymous.ki };
        assert_eq!(down.wVk, VK_RIGHT);
        assert_eq!(down.wScan, 0);
        assert_eq!(down.dwFlags, 0, "the control must not be flagged");
        // SAFETY: as above.
        let up = unsafe { pre_fix_input(VK_RIGHT, true).Anonymous.ki };
        assert_eq!(up.dwFlags, KEYEVENTF_KEYUP);
    }

    #[derive(Clone, Copy, Debug)]
    struct Observed {
        vk: u32,
        scan: u32,
        flags: u32,
        up: bool,
    }

    static OBSERVED: Mutex<Vec<Observed>> = Mutex::new(Vec::new());

    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_NUMLOCK, VK_RSHIFT};

    /// The low-level keyboard hook is the only way to watch an injected key without
    /// an application window in the way.
    unsafe extern "system" fn keyboard_hook(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if code == HC_ACTION.cast_signed()
            && (wparam == WM_KEYDOWN as WPARAM || wparam == WM_KEYUP as WPARAM)
        {
            // SAFETY: for a keyboard hook with `HC_ACTION`, `lparam` points at a
            // `KBDLLHOOKSTRUCT` that stays valid for the duration of the call.
            let data = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
            let observed = Observed {
                vk: data.vkCode,
                // The hook encodes the `0xe0` prefix in bit `0x200` of the scan
                // code; only the scan code itself is compared here.
                scan: data.scanCode & 0xFF,
                flags: data.flags,
                up: wparam == WM_KEYUP as WPARAM,
            };
            if let Ok(mut events) = OBSERVED.lock() {
                events.push(observed);
            }
        }
        // SAFETY: a null hook handle is what the API expects for a low-level
        // hook.
        unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
    }

    /// Drain the message queue so the hook callback runs.
    fn pump_messages() {
        let mut msg = MSG::default();
        // SAFETY: `PeekMessageW` fills `msg` when it returns true.
        while unsafe { PeekMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) } != 0 {
            // SAFETY: both calls take the message `PeekMessageW` just filled in.
            unsafe {
                TranslateMessage(&raw const msg);
                DispatchMessageW(&raw const msg);
            }
        }
    }

    /// Windows splits the generic `VK_SHIFT` into the left and the right one,
    /// and an injected generic Shift arrives as the left one, so the check has
    /// to cover all three. The hook reports `vkCode` as a `u32`, which is why
    /// the codes are spelled here and not taken from the `u16` constants.
    fn is_shift(vk: u32) -> bool {
        vk == u32::from(VK_SHIFT) || vk == u32::from(VK_LSHIFT) || vk == u32::from(VK_RSHIFT)
    }

    /// The state comes from the observed key events, not from `GetKeyState`:
    /// the high-order bit of that call reports the calling thread's input
    /// queue, and the test thread owns no focused window, so it does not follow
    /// an injected Shift.
    fn shift_down_at(events: &[Observed], index: usize) -> bool {
        let mut downs = 0usize;
        let mut ups = 0usize;
        for event in &events[..index] {
            if is_shift(event.vk) {
                if event.up {
                    ups += 1;
                } else {
                    downs += 1;
                }
            }
        }
        downs > ups
    }

    /// The low-order bit of `GetKeyState` is the toggle state, which the system
    /// keeps globally; the high-order bit is the calling thread's input queue,
    /// which is why it cannot be used to read the Shift modifier.
    fn num_lock_on() -> bool {
        // SAFETY: `GetKeyState` takes a virtual-key code and has no other
        // precondition.
        (unsafe { GetKeyState(i32::from(VK_NUMLOCK)) }.cast_unsigned() & 1) != 0
    }

    /// Hands the original state back, so the test leaves the machine the way it
    /// found it.
    fn set_num_lock(on: bool) -> bool {
        let original = num_lock_on();
        if original == on {
            return original;
        }
        send_inputs(&[
            key_input(Key::plain(VK_NUMLOCK), KeyPhase::Down),
            key_input(Key::plain(VK_NUMLOCK), KeyPhase::Up),
        ]);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(num_lock_on(), on, "could not switch Num Lock");
        original
    }

    /// The keyboard `INPUT` this backend built before #1895. The production key
    /// constructors cannot produce it. The regression test injects this form as the
    /// control, so the assertion below is not vacuous.
    fn pre_fix_input(vk: u16, key_up: bool) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    wScan: 0,
                    dwFlags: if key_up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        }
    }

    fn inject_shift_right(build: impl Fn(u16, bool) -> INPUT) -> Vec<Observed> {
        OBSERVED.lock().expect("event log poisoned").clear();
        send_inputs(&[build(VK_SHIFT, false), build(VK_RIGHT, false)]);
        for _ in 0..200 {
            pump_messages();
            let seen = OBSERVED.lock().expect("event log poisoned");
            if seen
                .iter()
                .any(|event| event.vk == u32::from(VK_RIGHT) && !event.up)
            {
                break;
            }
            drop(seen);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        send_inputs(&[build(VK_RIGHT, true), build(VK_SHIFT, true)]);
        OBSERVED.lock().expect("event log poisoned").clone()
    }

    fn arrow_index(events: &[Observed]) -> usize {
        events
            .iter()
            .position(|event| event.vk == u32::from(VK_RIGHT) && !event.up)
            .expect("the injected arrow is not in the key event log")
    }

    /// The end-to-end guard for #1895.
    ///
    /// Windows releases the Shift around a key it cannot identify by scan code —
    /// the "Shift temporarily cancels Num Lock" behaviour — so the arrow has to
    /// carry the extended prefix the dedicated arrow cluster sends. The system-wide
    /// keyboard hook sees injected keys whether or not an application window has
    /// focus.
    ///
    /// The pre-fix injection runs first, as the control: that form has to lose
    /// the Shift, which is what gives the assertion below its meaning. If
    /// Windows ever stops cancelling the Shift around an unidentified key, the
    /// control fails and the guard needs a rethink.
    ///
    /// The behaviour only shows with Num Lock on; the injected keys reach whichever
    /// window has focus.
    #[test]
    #[ignore = "sends real keystrokes to the focused window and toggles Num Lock; requires explicit interactive execution"]
    fn extended_key_keeps_the_shift_modifier() {
        let original_num_lock = set_num_lock(true);

        // SAFETY: `SetWindowsHookExW` with a null module handle installs a
        // low-level hook whose callback lives in this process.
        let hook = unsafe {
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), std::ptr::null_mut(), 0)
        };
        assert!(!hook.is_null(), "could not install the keyboard hook");

        let layout = ForegroundLayout::current();
        let control = inject_shift_right(pre_fix_input);
        let fixed = inject_shift_right(|vk, up| {
            key_input(
                Key::for_vk(vk, layout),
                if up { KeyPhase::Up } else { KeyPhase::Down },
            )
        });

        // SAFETY: `hook` came from `SetWindowsHookExW` and is removed once.
        unsafe { UnhookWindowsHookEx(hook) };
        set_num_lock(original_num_lock);

        let control_arrow = arrow_index(&control);
        assert!(
            !shift_down_at(&control, control_arrow),
            "the pre-fix injection is expected to lose the shift modifier; if \
             Windows no longer cancels the shift around a key it cannot \
             identify, this control has to go: {control:?}"
        );

        // This is the assertion that fails when the extended flag goes away.
        let fixed_arrow = arrow_index(&fixed);
        assert!(
            shift_down_at(&fixed, fixed_arrow),
            "the shift modifier has to still be down when the arrow arrives: {fixed:?}"
        );
        let arrow = fixed[fixed_arrow];
        assert_ne!(
            arrow.flags & LLKHF_INJECTED,
            0,
            "the arrow has to be the injected one"
        );
        assert_ne!(
            arrow.flags & LLKHF_EXTENDED,
            0,
            "the arrow has to carry the extended bit, or Windows reads it as a keypad key"
        );
        assert_eq!(
            arrow.scan,
            u32::from(layout.scan_code(VK_RIGHT)),
            "the arrow has to carry its scan code"
        );
    }
}
