//! Windows helpers for synthesising OS-level input events via `SendInput`.
#![expect(
    unsafe_code,
    reason = "SendInput and the low-level keyboard hook are the Win32 APIs for synthetic input and for watching it"
)]

mod microphone;
mod text;

pub(super) use text::type_text;

use std::mem::size_of;
use std::os::windows::process::CommandExt;
use std::sync::{LazyLock, Mutex};

use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT,
    SendInput, VK_A, VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_CONTROL, VK_D, VK_DELETE, VK_DIVIDE,
    VK_DOWN, VK_END, VK_HOME, VK_INSERT, VK_L, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN,
    VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_NEXT, VK_OEM_PERIOD,
    VK_PRIOR, VK_RIGHT, VK_RWIN, VK_S, VK_SHIFT, VK_SNAPSHOT, VK_TAB, VK_UP, VK_VOLUME_DOWN,
    VK_VOLUME_MUTE, VK_VOLUME_UP,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{XBUTTON1, XBUTTON2};

use openlogi_core::binding::{
    Action, Effect, KeyCombo, KeyboardUsage, MediaKey, MouseButton, NativeAction, ScrollDirection,
    Shortcut,
};
use openlogi_core::scroll::ScrollDelta;

use super::{HeldKey, HeldOutput, KeyPhase, QuantizedScroll, ScrollQuantizer};

mod keyboard_layout;

use keyboard_layout::ForegroundLayout;

const WHEEL_DELTA: i32 = 120;
const WHEEL_DELTA_F64: f64 = 120.0;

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
    fn for_usage(usage: KeyboardUsage, layout: ForegroundLayout) -> Option<Self> {
        let vk = super::hid_usage_to_windows(usage.code())?;
        let mut key = Self::for_vk(vk, layout);
        key.extended |= usage.code() == 0x58;
        Some(key)
    }

    fn for_vk(vk: u16, layout: ForegroundLayout) -> Self {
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
        NativeAction::EmojiPicker => Some((VK_OEM_PERIOD, &[VK_LWIN])),
        // Quick settings on Windows 11, the Action Center on Windows 10.
        NativeAction::QuickSettings => Some((VK_A, &[VK_LWIN])),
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

fn post_vk(vk: u16, modifiers: &[u16]) {
    let layout = ForegroundLayout::current();
    let key = Key::for_vk(vk, layout);
    super::with_held_output(|held| {
        let down = KeysDown::current(held);
        send_inputs(&chord_inputs(key, modifiers, layout, &down));
    });
}

/// The modifiers go through [`Key::for_vk`] like the key does, so each one
/// carries its scan code too (see [`posts_virtual_key_alone`]).
fn chord_inputs(
    key: Key,
    modifiers: &[u16],
    layout: ForegroundLayout,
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
                .chain(
                    held.owners
                        .keys()
                        .filter_map(|&key| held_key(key, layout).map(|key| key.vk)),
                )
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
    let layout = ForegroundLayout::current();
    let sent = super::with_held_output(|held| {
        let inputs = combo_inputs(combo, layout, &KeysDown::current(held))?;
        send_inputs(&inputs);
        Some(())
    });
    if sent.is_none() {
        tracing::warn!(
            usage = combo.key().code(),
            chord = %combo.rendered_label(),
            "CustomShortcut key has no Windows mapping yet; press ignored"
        );
    }
}

fn combo_inputs(combo: &KeyCombo, layout: ForegroundLayout, down: &KeysDown) -> Option<Vec<INPUT>> {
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
    let layout = ForegroundLayout::current();
    let keys: Vec<_> = keys
        .iter()
        .filter_map(|key| held_key(*key, layout))
        .collect();
    let mut inputs: Vec<_> = keys.iter().map(|key| key_input(*key, phase)).collect();
    if phase == KeyPhase::Up {
        inputs.reverse();
    }
    send_inputs(&inputs);
}

/// The release looks the scan code up again instead of reusing the press's.
/// The two differ only if the layout changes during the hold, and the
/// virtual key, which the system's key state is indexed by, stays the same.
fn held_key(key: HeldKey, layout: ForegroundLayout) -> Option<Key> {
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
    let Ok(input_count) = u32::try_from(inputs.len()) else {
        tracing::warn!(
            requested = inputs.len(),
            "too many SendInput events requested"
        );
        return;
    };
    let Ok(input_size) = i32::try_from(size_of::<INPUT>()) else {
        tracing::warn!("INPUT size does not fit the Win32 SendInput contract");
        return;
    };
    // SAFETY: inputs.as_ptr()/input_count describe a valid initialized INPUT slice; SendInput copies it and returns the count injected.
    let sent = unsafe { SendInput(input_count, inputs.as_ptr(), input_size) };
    if sent != input_count {
        tracing::warn!(
            requested = inputs.len(),
            sent,
            "SendInput accepted fewer events than requested"
        );
    }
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
    use std::sync::Mutex;

    use openlogi_core::binding::{KeyCombo, KeyboardUsage, NativeAction, Shortcut};
    use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetKeyState;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED,
        LLKHF_INJECTED, MSG, PM_REMOVE, PeekMessageW, SetWindowsHookExW, TranslateMessage,
        UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    };

    use super::{
        ForegroundLayout, HeldKey, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, Key, KeyPhase, KeysDown, ShortcutKeys, VK_A,
        VK_BROWSER_BACK, VK_BROWSER_FORWARD, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_HOME,
        VK_INSERT, VK_LCONTROL, VK_LEFT, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MEDIA_NEXT_TRACK,
        VK_MEDIA_PLAY_PAUSE, VK_MEDIA_PREV_TRACK, VK_MENU, VK_NEXT, VK_OEM_PERIOD, VK_PRIOR,
        VK_RIGHT, VK_RWIN, VK_S, VK_SHIFT, VK_SNAPSHOT, VK_UP, VK_VOLUME_DOWN, VK_VOLUME_MUTE,
        VK_VOLUME_UP, chord_inputs, combo, combo_inputs, combo_modifiers, held_key,
        is_extended_key, key_input, modifier_down_with, native_chord, send_inputs, shell_command,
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

    /// The check is the inverse lookup because the layout decides where `.` and
    /// `A` sit.
    #[test]
    fn system_panel_keys_carry_the_layouts_scan_code() {
        let layout = ForegroundLayout::current();
        for action in [NativeAction::EmojiPicker, NativeAction::QuickSettings] {
            let (vk, _) = native_chord(action).expect("both panels have a Windows chord");
            let key = Key::for_vk(vk, layout);
            assert_ne!(key.scan, 0, "{action:?} must carry a scan code");
            assert_eq!(
                layout.virtual_key(key.scan),
                vk,
                "{action:?} must carry the scan code of its own key"
            );
            assert!(!key.extended, "{action:?} must not use an extended key");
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
        assert_eq!(
            native_chord(NativeAction::EmojiPicker),
            Some((VK_OEM_PERIOD, &[VK_LWIN][..]))
        );
        assert_eq!(
            native_chord(NativeAction::QuickSettings),
            Some((VK_A, &[VK_LWIN][..]))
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
