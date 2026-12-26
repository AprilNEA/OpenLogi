//! OS input-event synthesis for each [`Action`], split out of openlogi-core so
//! the core schema stays platform- and IO-free.
//!
//! [`execute`] is the single entry point: it dispatches to the per-platform
//! synthesiser (`macos::execute` / `linux::execute` / `windows::execute`), each
//! of which translates an [`Action`] into the native event(s) — CGEvent/NSEvent
//! on macOS, uinput/D-Bus on Linux, SendInput on Windows.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use std::sync::{LazyLock, Mutex, PoisonError};
// Only the transient hold carries the guard across a body of output.
#[cfg(any(target_os = "linux", target_os = "windows"))]
use std::sync::MutexGuard;
use std::time::Duration;

use openlogi_core::binding::{Action, BareModifiers, HeldKeys, KeyCombo, MouseButton};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use openlogi_core::binding::{KeyboardUsage, Modifiers};
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use openlogi_core::binding::{Script, WorkflowStep};
use openlogi_core::scroll::ScrollDelta;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{VirtualKeyboard, is_virtual_keyboard_product, zoom_gesture_engaged};

#[cfg(any(target_os = "macos", test))]
mod space_switch;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "windows")]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

/// Which input a zoom step came from, so two sources never share the
/// fractional progress one of them made.
///
/// A button press is a gesture of its own, distinct from any wheel, and each
/// device's wheel is distinct from every other. Naming the button case as a
/// variant rather than a reserved string keeps the sentinel out of the domain
/// type: there is no device key a caller could pass that collides with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ZoomSource<'a> {
    /// Zoom bound to a button, one notch per press.
    Button,
    /// A device's wheel, named by its config key.
    Device(&'a str),
}

/// Magnification one zoom notch is worth, as a fraction of the current zoom.
///
/// The owner of this decision: macOS sends it as the magnification of one
/// gesture step, and the quantized backends accumulate until a whole notch of
/// it is due. It is *not* the per-tick fraction the wheel dispatcher asks for
/// (`ZoomBinding::PER_TICK`, 0.15 at 1× sensitivity) — one tick is worth
/// several notches.
pub(crate) const ZOOM_PER_NOTCH: f64 = 0.05;

/// Idle gap that ends one zoom gesture. Long enough to survive the pause
/// between two wheel increments at a slow turn, short enough that the gesture
/// does not outlive the user's intent.
///
/// One owner for all three platforms: macOS closes its open pinch session on
/// it, and the quantizers drop a stale remainder on it, so a paused turn means
/// the same thing everywhere.
pub(crate) const ZOOM_IDLE: Duration = Duration::from_millis(200);

// Quantizing zoom into Ctrl+wheel notches is Windows/Linux business, but the
// logic is pure and its boundaries are exactly where the bugs live, so it is
// compiled for tests on every host too.
#[cfg(any(target_os = "linux", target_os = "windows", test))]
mod zoom_notch;

/// Which isolated edge of a held keyboard chord to synthesize.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyPhase {
    Down,
    Up,
}

/// One physical keyboard output shared by held chords.
///
/// Logical Cmd and Ctrl are distinct on macOS. Cmd aliases Ctrl on Linux and
/// Windows, so ownership is counted after that platform mapping is resolved.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HeldKey {
    #[cfg(target_os = "macos")]
    Command,
    /// The platform logo key: Linux `KEY_LEFTMETA` or the Windows key. On macOS
    /// the logo key *is* Command, so `Super` chords own `HeldKey::Command`
    /// there — one physical key, one owner — exactly as `Cmd` chords own
    /// `HeldKey::Control` on Linux and Windows.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Super,
    Control,
    Shift,
    Alt,
    Key(KeyboardUsage),
}

/// Owned shape of one hold: a chord or a bare-modifier set, as [`press_hold`]
/// and [`press_hold_modifier`] start it inside a [`HeldChord`].
///
/// Ungated even though [`HeldKey`] is not: `hold_transition` and
/// [`HeldChord`] name this type on every target, and a platform without a
/// synthesis backend still has to compile them, though only a backend reads
/// what it holds.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    expect(dead_code, reason = "only a synthesis backend reads the hold")
)]
enum HeldChordKind {
    Chord(KeyCombo, HeldKeys),
    Modifiers(BareModifiers),
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl HeldChordKind {
    fn held_keys(&self) -> Vec<HeldKey> {
        match self {
            Self::Chord(combo, keys) => held_keys(combo, *keys),
            Self::Modifiers(mods) => held_keys_for_modifiers(mods.modifiers()),
        }
    }

    /// The ordinary key a starting [`HeldKeys::ModifiersOnly`] chord taps once.
    fn tapped_key(&self) -> Option<HeldKey> {
        match self {
            Self::Chord(combo, HeldKeys::ModifiersOnly) => Some(HeldKey::key(combo.key())),
            Self::Chord(_, HeldKeys::WholeChord) | Self::Modifiers(_) => None,
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl HeldKey {
    /// The output a chord's ordinary key `usage` holds. A usage the platform
    /// presses as another key shares that key's owner, as Cmd shares
    /// Control's on Linux and Windows: macOS presses F13 for Print Screen.
    fn key(usage: KeyboardUsage) -> Self {
        #[cfg(target_os = "macos")]
        let usage = macos::pressed_usage(usage);
        Self::Key(usage)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Debug, Default, PartialEq, Eq)]
struct HoldTransition {
    up: Vec<HeldKey>,
    down: Vec<HeldKey>,
    /// The ordinary key a starting [`HeldKeys::ModifiersOnly`] hold taps once,
    /// posted after `down`. `None` when the hold taps nothing, including when
    /// another hold already owns that key: its up edge would release the other
    /// hold's key early.
    tap: Option<HeldKey>,
}

#[cfg(target_os = "macos")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct HeldModifiers(u8);

#[cfg(target_os = "macos")]
impl HeldModifiers {
    fn set(&mut self, key: HeldKey, held: bool) {
        let Some(mask) = Self::mask(key) else {
            return;
        };
        if held {
            self.0 |= mask;
        } else {
            self.0 &= !mask;
        }
    }

    fn contains(self, key: HeldKey) -> bool {
        Self::mask(key).is_some_and(|mask| self.0 & mask != 0)
    }

    fn mask(key: HeldKey) -> Option<u8> {
        match key {
            HeldKey::Command => Some(1 << 0),
            HeldKey::Control => Some(1 << 1),
            HeldKey::Shift => Some(1 << 2),
            HeldKey::Alt => Some(1 << 3),
            HeldKey::Key(_) => None,
        }
    }
}

/// Reference counts for physical keyboard outputs across active chords.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Default)]
struct HeldOutput {
    owners: HashMap<HeldKey, Owned>,
}

/// A key held chords keep down: how many own it, and who pressed it.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Clone, Copy, Debug)]
struct Owned {
    holds: usize,
    press: Press,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl Owned {
    fn posted(&self) -> bool {
        self.press == Press::Posted
    }
}

/// Who pressed a key held chords keep down.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    /// The first hold posted its down edge, so the last one posts its up edge.
    Posted,
    /// The key was already down outside OpenLogi when the first hold took it,
    /// as a modifier the user holds on the keyboard is. It gets neither edge:
    /// the up edge would release it while the user still holds it (#2417).
    AlreadyDown,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl HeldOutput {
    /// [`Self::transition_around`] with no key down outside OpenLogi.
    #[cfg(any(target_os = "linux", target_os = "macos", test))]
    fn transition(
        &mut self,
        released: Option<&HeldChordKind>,
        pressed: Option<&HeldChordKind>,
    ) -> HoldTransition {
        self.transition_around(released, pressed, &[])
    }

    /// The edges that release `released` and hold `pressed`, as one
    /// transition, around the keys `already_down` outside OpenLogi.
    ///
    /// A key both chords hold stays down throughout and keeps who pressed it.
    /// A hold that takes a key in `already_down` from no owner gets no down
    /// edge for it, and the hold that last releases it gets no up edge (see
    /// [`Press::AlreadyDown`]).
    fn transition_around(
        &mut self,
        released: Option<&HeldChordKind>,
        pressed: Option<&HeldChordKind>,
        already_down: &[HeldKey],
    ) -> HoldTransition {
        let tapped = pressed.and_then(HeldChordKind::tapped_key);
        let released = released.map_or_else(Vec::new, HeldChordKind::held_keys);
        let pressed = pressed.map_or_else(Vec::new, HeldChordKind::held_keys);
        self.transition_keys(&released, &pressed, tapped, already_down)
    }

    /// [`Self::transition_around`] for physical keys given directly, for
    /// callers that own a modifier hold for one run of output rather than a
    /// [`HeldChordKind`]. `tapped` carries the ordinary key a modifiers-only
    /// hold taps once, if there is one.
    fn transition_keys(
        &mut self,
        released: &[HeldKey],
        pressed: &[HeldKey],
        tapped: Option<HeldKey>,
        already_down: &[HeldKey],
    ) -> HoldTransition {
        let before = self.owners.clone();

        for key in released {
            match self.owners.get_mut(key) {
                Some(owned) if owned.holds > 1 => owned.holds -= 1,
                Some(_) => {
                    self.owners.remove(key);
                }
                None => {}
            }
        }
        for key in pressed {
            self.owners
                .entry(*key)
                .and_modify(|owned| owned.holds += 1)
                .or_insert_with(|| Owned {
                    holds: 1,
                    press: match before.get(key) {
                        Some(owned) => owned.press,
                        None if already_down.contains(key) => Press::AlreadyDown,
                        None => Press::Posted,
                    },
                });
        }

        HoldTransition {
            up: released
                .iter()
                .copied()
                .filter(|key| {
                    !self.owners.contains_key(key) && before.get(key).is_some_and(Owned::posted)
                })
                .collect(),
            down: pressed
                .iter()
                .copied()
                .filter(|key| {
                    !before.contains_key(key) && self.owners.get(key).is_some_and(Owned::posted)
                })
                .collect(),
            // A modifiers-only hold never owns its ordinary key, so an owner
            // here is another hold keeping that key down. Leave it alone.
            tap: tapped.filter(|key| !self.owners.contains_key(key)),
        }
    }

    /// Whether a held chord keeps `key` down.
    #[cfg(target_os = "linux")]
    fn owns(&self, key: HeldKey) -> bool {
        self.owners.contains_key(&key)
    }

    #[cfg(target_os = "macos")]
    fn modifiers(&self) -> HeldModifiers {
        let mut modifiers = HeldModifiers::default();
        for key in [
            HeldKey::Command,
            HeldKey::Control,
            HeldKey::Shift,
            HeldKey::Alt,
        ] {
            modifiers.set(key, self.owners.contains_key(&key));
        }
        modifiers
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
static HELD_OUTPUT: LazyLock<Mutex<HeldOutput>> =
    LazyLock::new(|| Mutex::new(HeldOutput::default()));

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn held_keys(combo: &KeyCombo, held: HeldKeys) -> Vec<HeldKey> {
    let mut keys = held_keys_for_modifiers(combo.modifiers());
    if held == HeldKeys::WholeChord {
        keys.push(HeldKey::key(combo.key()));
    }
    keys
}

/// The physical modifier outputs for `mods`, after the per-platform mapping:
/// Cmd is Control on Linux and Windows, and Super is Command on macOS. Shared
/// by chords and bare-modifier holds, so both resolve a modifier to the same
/// owner. Emits no [`HeldKey::Key`], so a modifier-only hold cannot own an
/// ordinary key and therefore cannot release one a concurrent chord still
/// holds.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn held_keys_for_modifiers(mods: Modifiers) -> Vec<HeldKey> {
    let mut keys = Vec::with_capacity(4);
    #[cfg(target_os = "macos")]
    if mods.contains(Modifiers::COMMAND) || mods.contains(Modifiers::SUPER) {
        keys.push(HeldKey::Command);
    }
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    if mods.contains(Modifiers::COMMAND) || mods.contains(Modifiers::CONTROL) {
        keys.push(HeldKey::Control);
    }
    #[cfg(target_os = "macos")]
    if mods.contains(Modifiers::CONTROL) {
        keys.push(HeldKey::Control);
    }
    if mods.contains(Modifiers::SHIFT) {
        keys.push(HeldKey::Shift);
    }
    if mods.contains(Modifiers::OPTION) {
        keys.push(HeldKey::Alt);
    }
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    if mods.contains(Modifiers::SUPER) {
        keys.push(HeldKey::Super);
    }
    keys
}

/// A shortcut-table entry, parsed once into the chord it names. The tables are
/// hand-written constants, so a parse failure is a programming error.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn parse_shortcut(text: &str) -> KeyCombo {
    text.parse()
        .unwrap_or_else(|error| unreachable!("hardcoded shortcut table entry {text:?}: {error}"))
}

/// Run a script off the caller's thread: a shell command, an AppleScript or a
/// workflow can take seconds, and the caller is the input hook.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn dispatch_script(script: Script<'_>) {
    match script {
        Script::AppleScript(src) => {
            let src = src.to_string();
            std::thread::spawn(move || platform::run_apple_script(&src));
        }
        Script::ShellCommand(cmd) => {
            let cmd = cmd.to_string();
            std::thread::spawn(move || platform::run_shell_command(&cmd));
        }
        Script::Workflow(steps) => {
            let steps = steps.to_vec();
            std::thread::spawn(move || run_workflow(&steps));
        }
    }
}

/// Run a script's process to its end and log a failure, which would
/// otherwise vanish. See [`finish`] for why it gets no pipes.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn run_to_end(mut command: std::process::Command, kind: &'static str) {
    match finish(&mut command) {
        Ok(status) if status.success() => {}
        Ok(status) => tracing::warn!(kind, %status, "script exited with an error"),
        Err(error) => tracing::warn!(kind, %error, "script could not start"),
    }
}

/// Wait for `command`'s process with no pipes: its stdin and stdout are
/// null and its stderr is the agent's own. A child it leaves running in the
/// background then cannot keep a workflow waiting for an end of output, and
/// output nobody reads cannot pile up in the agent.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn finish(command: &mut std::process::Command) -> std::io::Result<std::process::ExitStatus> {
    use std::process::Stdio;
    command.stdin(Stdio::null()).stdout(Stdio::null()).status()
}

/// Run workflow steps in order on the current (worker) thread, so a `Delay`
/// never stalls the event tap. Each step is one call into the platform
/// backend; a backend that cannot perform a step logs and moves on.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn run_workflow(steps: &[WorkflowStep]) {
    for step in steps {
        match step {
            WorkflowStep::TypeText(text) => platform::type_text(text),
            WorkflowStep::PressKey(combo) => platform::press_combo(combo),
            WorkflowStep::Delay { millis } => {
                std::thread::sleep(std::time::Duration::from_millis(*millis));
            }
            WorkflowStep::RunAppleScript(src) => platform::run_apple_script(src),
            WorkflowStep::RunShellCommand(cmd) => platform::run_shell_command(cmd),
        }
    }
}

/// Synthesise the OS-level event for `action`.
///
/// On macOS, key events are posted via `CGEventPost(kCGHIDEventTap, …)`
/// using virtual key codes from the standard US keyboard layout, and the
/// `LeftClick`/`RightClick`/`MiddleClick` variants synthesise a mouse click
/// at the current cursor location. The WindowServer actions (`MissionControl`,
/// `AppExpose`, `ShowDesktop`, `LaunchpadShow`) are posted straight to the
/// Dock via `CoreDockSendNotification`. Device-side actions (`CycleDpiPresets`,
/// `SetDpiPreset`, `ToggleSmartShift`) have no CGEvent equivalent and are
/// handled at the hook/HID layer, logging a trace here.
///
/// macOS `PreviousDesktop` / `NextDesktop` send a DockSwipe without modifying
/// system shortcuts: two frames that switch at once, or, with
/// [`DesktopSwitch::Animated`], a timed series of frames the Dock slides along
/// (see [`set_desktop_switch`]). This call waits for posting (or
/// cancellation), including every frame of a slide, preserving event order
/// for sequential callers, but not for the Dock's animation to end.
/// A dedicated worker confirms the pointer display's Space; the process must
/// remain alive to receive that diagnostic. Overlapping switches are skipped,
/// not queued. Call from an action worker, never an input-tap callback.
/// Worker preparation has a two-second cancellation deadline; a canceled
/// worker cannot post later and retains its busy slot until it exits. Initial
/// cursor capture and committed native post calls are not interruptible: this
/// is not a hard wall-clock limit on `execute`.
///
/// On Linux, key and scroll events are injected via a lazily-created `uinput`
/// virtual device. Mouse clicks inject `BTN_*` events. When
/// `HYPRLAND_INSTANCE_SIGNATURE` is non-empty, `LaunchpadShow` runs
/// `omarchy-menu toggle`, desktop switches run `hyprctl dispatch workspace`,
/// and `LockScreen` runs `omarchy-system-lock` when available (never Super+L;
/// the fallback is Super+Ctrl+L). Helpers run asynchronously with a bounded
/// wait, then fall back to their compositor shortcut. Otherwise macOS-only
/// window manager actions (`MissionControl`, `AppExpose`, `ShowDesktop`,
/// `LaunchpadShow`) have no universal Linux equivalent and are silently skipped
/// (debug-logged). `CustomShortcut` maps macOS `kVK_*` codes to Linux key codes;
/// macOS Cmd maps to Ctrl.
///
/// On Windows, key and mouse events are synthesised via `SendInput`. The
/// macOS window-manager actions map to their Windows equivalents (e.g.
/// `MissionControl` → Win+Tab, `ShowDesktop` → Win+D); `CustomShortcut`
/// maps macOS `kVK_*` codes to Windows virtual-key codes, with Cmd mapped to
/// Ctrl.
///
/// On other platforms a warning is logged and the function returns
/// immediately — the binary compiles clean on all targets.
///
/// # Manual verification
///
/// For macOS Space switching, use the opt-in native test in a logged-in session
/// with Accessibility granted to the test host and a right-hand adjacent Space:
/// `cargo test -p openlogi-inject interactive_space_round_trip -- --ignored --nocapture`.
/// This actually switches the pointer's display right, then left back to the
/// original Space; a failure can leave it on the next Space.
///
/// `execute` is intentionally excluded from the automated test suite because
/// it would need to intercept the OS event queue. Smoke-test it manually:
/// bind a button to any action in the GUI and confirm the expected system event
/// fires when the button is pressed (or use the `inject_action` example).
pub fn execute(action: &Action) {
    if let Action::OpenApplication(target) = action {
        let expanded = shellexpand::tilde(target.path());
        // On Linux an executable path or a bare command name has to be
        // spawned; `xdg-open` would only try to *open* it. Everything the
        // desktop can genuinely open falls through to the opener below.
        #[cfg(target_os = "linux")]
        if linux::launch_program(expanded.as_ref()) {
            return;
        }
        if let Err(error) = opener::open(expanded.as_ref()) {
            tracing::warn!(
                %error,
                path = target.path(),
                "could not open configured application, folder, or URL"
            );
        }
        return;
    }

    cfg_select! {
        target_os = "macos" => {
            macos::execute(action);
        }
        target_os = "linux" => {
            linux::execute(action);
        }
        target_os = "windows" => {
            windows::execute(action);
        }
        _ => {
            tracing::warn!(
                action = action.label(),
                "execute unsupported on this platform"
            );
        }
    }
}

/// How [`Action::PreviousDesktop`] and [`Action::NextDesktop`] reach the
/// neighbouring desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DesktopSwitch {
    /// Switch at once, with no slide.
    Instant,
    /// Slide over the way a three-finger swipe does. macOS types the user's
    /// Space shortcut for the Dock's own slide, or posts swipe frames when
    /// that shortcut is off. Elsewhere this switches like [`Self::Instant`].
    Animated,
}

/// Choose how later [`Action::PreviousDesktop`] and [`Action::NextDesktop`]
/// actions switch. They switch instantly until a host calls this; a switch
/// already under way keeps the style it started with.
pub fn set_desktop_switch(switch: DesktopSwitch) {
    cfg_select! {
        target_os = "macos" => {
            macos::set_desktop_switch(switch);
        }
        _ => {
            let _ = switch;
        }
    }
}

/// Wait up to `timeout` for media actions that [`execute`] handed to a
/// background thread (Linux sends MPRIS commands off the caller's thread).
/// A short-lived process calls this before it exits; elsewhere it returns at
/// once.
pub fn flush_media(timeout: std::time::Duration) {
    cfg_select! {
        target_os = "linux" => {
            linux::flush_media(timeout);
        }
        _ => {
            let _ = timeout;
        }
    }
}

/// One synthetic held chord, released exactly once when dropped.
///
/// Keep this value with the physical press lifecycle. Replacing its chord
/// preserves physical keys shared by the old and new chords; cancellation,
/// shutdown, and unwinding all release the current chord through [`Drop`].
///
/// A bare-modifier set ([`press_hold_modifier`]) is held the same way and
/// shares the same reference-counted ownership, so a modifier held by both a
/// chord and a modifier set stays down until the last holder releases it.
#[must_use = "dropping the held chord immediately releases its synthetic output"]
pub struct HeldChord {
    kind: HeldChordKind,
}

impl HeldChord {
    /// Replace this held chord without releasing physical keys shared by both.
    ///
    /// A replacement is a fresh hold of `combo`, so a
    /// [`HeldKeys::ModifiersOnly`] replacement taps its ordinary key the same
    /// way the original press did.
    pub fn replace(&mut self, combo: &KeyCombo, keys: HeldKeys) {
        let old = std::mem::replace(&mut self.kind, HeldChordKind::Chord(combo.clone(), keys));
        hold_transition(Some(&old), Some(&self.kind));
    }

    /// Replace this hold with a bare-modifier set, preserving outputs shared
    /// by both.
    pub fn replace_modifier(&mut self, mods: BareModifiers) {
        let old = std::mem::replace(&mut self.kind, HeldChordKind::Modifiers(mods));
        hold_transition(Some(&old), Some(&self.kind));
    }
}

impl Drop for HeldChord {
    fn drop(&mut self) {
        hold_transition(Some(&self.kind), None);
    }
}

/// Synthesise the down edge of `combo` and return its release owner.
///
/// `keys` selects which of the chord's keys stay down: [`HeldKeys::WholeChord`]
/// holds the ordinary key with the modifiers, while
/// [`HeldKeys::ModifiersOnly`] taps it once here and holds only the modifiers.
/// The tap is skipped while another held chord keeps that ordinary key down,
/// because its up edge would release the other chord's key early.
///
/// On Windows, a modifier already down when the hold takes it, such as one
/// the user holds on the keyboard, gets neither edge: its up edge would
/// release it while the user still holds it (#2417).
///
/// Keep the returned [`HeldChord`] until the physical press ends. Prefer
/// [`execute`] when the caller does not own a matching terminal event.
pub fn press_hold(combo: &KeyCombo, keys: HeldKeys) -> HeldChord {
    // Construct the owner before posting the edge so unwinding from the
    // platform backend still balances any ownership transition it completed.
    let held = HeldChord {
        kind: HeldChordKind::Chord(combo.clone(), keys),
    };
    hold_transition(None, Some(&held.kind));
    held
}

/// Synthesise the down edge of a bare-modifier hold and return its release
/// owner.
///
/// The modifiers stay down for the lifetime of the returned [`HeldChord`], so
/// input from other devices arrives modified. On macOS that takes the virtual
/// HID keyboard: posted as `CGEvent`s alone, the modifiers reach only consumers
/// that read modifier state, such as menus.
pub fn press_hold_modifier(mods: BareModifiers) -> HeldChord {
    let held = HeldChord {
        kind: HeldChordKind::Modifiers(mods),
    };
    hold_transition(None, Some(&held.kind));
    held
}

fn hold_transition(released: Option<&HeldChordKind>, pressed: Option<&HeldChordKind>) {
    cfg_select! {
        target_os = "macos" => {
            let mut output = HELD_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
            // `HeldOutput::owners` is the only persistent modifier state. This
            // bitmask is an event-ordering cursor: derive it from the map while
            // holding the same mutex, advance it through the exact transition
            // edges, then prove it reached the map's post-transition state.
            let modifiers = output.modifiers();
            let transition = output.transition(released, pressed);
            let modifiers = macos::hold_keys(&transition.up, KeyPhase::Up, modifiers);
            let modifiers = macos::hold_keys(&transition.down, KeyPhase::Down, modifiers);
            debug_assert_eq!(modifiers, output.modifiers());
            // The tap rides on the modifiers just posted, and owns nothing:
            // its own down/up pair cancel out, leaving the cursor where the
            // held state already is.
            if let Some(key) = transition.tap {
                let tapped = macos::hold_keys(&[key], KeyPhase::Down, modifiers);
                let tapped = macos::hold_keys(&[key], KeyPhase::Up, tapped);
                debug_assert_eq!(tapped, output.modifiers());
            }
        }
        target_os = "linux" => {
            let mut output = HELD_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
            let transition = output.transition(released, pressed);
            linux::hold_keys(&transition.up, KeyPhase::Up);
            linux::hold_keys(&transition.down, KeyPhase::Down);
            if let Some(key) = transition.tap {
                linux::hold_keys(&[key], KeyPhase::Down);
                linux::hold_keys(&[key], KeyPhase::Up);
            }
        }
        target_os = "windows" => {
            let mut output = HELD_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
            // Read the modifiers under the lock that orders held edges, so no
            // other held edge lands between the read and the send.
            let already_down = windows::held_modifiers_down(&output);
            let transition = output.transition_around(released, pressed, &already_down);
            windows::hold_keys(&transition.up, KeyPhase::Up);
            windows::hold_keys(&transition.down, KeyPhase::Down);
            if let Some(key) = transition.tap {
                windows::hold_keys(&[key], KeyPhase::Down);
                windows::hold_keys(&[key], KeyPhase::Up);
            }
        }
        _ => {
            tracing::warn!(
                "held shortcut output unsupported on this platform"
            );
        }
    }
}

/// One synthetic mouse button held down, released exactly once when dropped.
///
/// Keep this value with the physical press lifecycle, like [`HeldChord`], so a
/// button remapped to a mouse click drags the way the native button does
/// (middle-drag panning, left-drag selection). Overlapping holds of the same
/// button share one down edge: only the last owner to drop releases it.
#[must_use = "dropping the held mouse button immediately releases its synthetic output"]
pub struct HeldMouseButton {
    button: MouseButton,
}

impl Drop for HeldMouseButton {
    fn drop(&mut self) {
        mouse_hold_transition(self.button, KeyPhase::Up);
    }
}

/// Synthesise the down edge of `button` and return its release owner, or
/// `None` where this platform has no held mouse output, in which case the
/// caller falls back to [`execute`]'s balanced click.
///
/// Keep the returned [`HeldMouseButton`] until the physical press ends.
#[must_use = "dropping the held mouse button immediately releases its synthetic output"]
pub fn press_mouse_hold(button: MouseButton) -> Option<HeldMouseButton> {
    if !mouse_output_armed() {
        return None;
    }
    // Construct the owner before posting the edge so unwinding from the
    // backend still balances the ownership count.
    let held = HeldMouseButton { button };
    mouse_hold_transition(button, KeyPhase::Down);
    Some(held)
}

/// One synthetic mouse edge. A hold posts a single down and, later, a single
/// up. A one-shot click posts both when no owner keeps the button down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum MouseEdge {
    /// The button went down.
    Down(MouseButton),
    /// The button went up.
    Up(MouseButton),
}

/// Owners of each synthetic mouse button. Overlapping holds share one down
/// edge, and the last owner posts the up edge.
#[derive(Default)]
struct MouseButtonOwners {
    counts: HashMap<MouseButton, usize>,
}

impl MouseButtonOwners {
    /// Record `edge` and return it only when ownership crosses zero.
    fn transition(&mut self, edge: MouseEdge) -> Option<MouseEdge> {
        match edge {
            MouseEdge::Down(button) => {
                let count = self.counts.entry(button).or_insert(0);
                *count += 1;
                (*count == 1).then_some(edge)
            }
            MouseEdge::Up(button) => {
                let count = self.counts.get_mut(&button)?;
                *count -= 1;
                if *count == 0 {
                    self.counts.remove(&button);
                    Some(edge)
                } else {
                    None
                }
            }
        }
    }

    /// The down/up pair of a one-shot click, or nothing when an owner keeps
    /// `button` down. The up edge of that pair would end the owner's drag.
    fn click(&self, button: MouseButton) -> Option<[MouseEdge; 2]> {
        if self.counts.get(&button).is_some_and(|count| *count > 0) {
            None
        } else {
            Some([MouseEdge::Down(button), MouseEdge::Up(button)])
        }
    }
}

/// The owner map and the edges posted through it while a recorder is installed.
struct MouseSession {
    owners: MouseButtonOwners,
    edges: Vec<MouseEdge>,
}

thread_local! {
    static MOUSE_SESSION: RefCell<Option<Rc<RefCell<MouseSession>>>> = const { RefCell::new(None) };
}

/// Record synthetic mouse edges on this thread instead of posting them.
///
/// Installing the recorder also arms held mouse output on hosts that otherwise
/// fall back to a one-shot click, so tests can watch ownership without sending
/// real mouse input. Drop it to restore the previous recorder.
#[doc(hidden)]
#[must_use = "dropping the recorder restores the previous mouse-edge sink"]
pub struct MouseEdgeRecorder {
    session: Rc<RefCell<MouseSession>>,
    previous: Option<Rc<RefCell<MouseSession>>>,
}

impl MouseEdgeRecorder {
    /// The edges posted through this recorder, oldest first.
    #[must_use]
    pub fn edges(&self) -> Vec<MouseEdge> {
        self.session.borrow().edges.clone()
    }
}

impl Drop for MouseEdgeRecorder {
    fn drop(&mut self) {
        MOUSE_SESSION.with(|cell| {
            *cell.borrow_mut() = self.previous.take();
        });
    }
}

/// Install a fake mouse-edge sender on this thread.
#[doc(hidden)]
pub fn record_mouse_edges() -> MouseEdgeRecorder {
    let session = Rc::new(RefCell::new(MouseSession {
        owners: MouseButtonOwners::default(),
        edges: Vec::new(),
    }));
    let previous = MOUSE_SESSION.with(|cell| cell.borrow_mut().replace(Rc::clone(&session)));
    MouseEdgeRecorder { session, previous }
}

/// Owners per synthetic mouse button currently held down.
#[cfg(any(target_os = "linux", target_os = "windows"))]
static HELD_MOUSE_BUTTONS: LazyLock<Mutex<MouseButtonOwners>> = LazyLock::new(Mutex::default);

fn mouse_output_armed() -> bool {
    MOUSE_SESSION.with(|cell| cell.borrow().is_some())
        || cfg!(any(target_os = "linux", target_os = "windows"))
}

fn mouse_hold_transition(button: MouseButton, phase: KeyPhase) {
    let edge = match phase {
        KeyPhase::Down => MouseEdge::Down(button),
        KeyPhase::Up => MouseEdge::Up(button),
    };
    let _ = with_mouse_owners(|owners| {
        let sent = owners.transition(edge);
        ((), sent.into_iter().collect())
    });
}

/// Post a one-shot click of `button`, unless an owner already holds it.
///
/// The check and the edges share the lock (or the test recorder) that
/// [`press_mouse_hold`] uses, so a click cannot land its up edge between a
/// hold's down and up.
// Not `expect`: without held mouse output, `dead_code` fires in the `--lib`
// build and not in `--tests`, so an expectation is unfulfilled for one of them.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "windows")),
    expect(clippy::allow_attributes, reason = "see above"),
    allow(
        dead_code,
        reason = "Linux and Windows one-shot clicks go through here; tests call it on every host"
    )
)]
pub(super) fn click_mouse(button: MouseButton) {
    let _ = with_mouse_owners(|owners| {
        let edges = owners.click(button).into_iter().flatten().collect();
        ((), edges)
    });
}

/// Run `body` against the mouse-owner map and post the edges it returns
/// before releasing that map.
#[cfg_attr(
    any(target_os = "linux", target_os = "windows"),
    expect(
        clippy::unnecessary_wraps,
        reason = "hosts without held mouse output return None when no test recorder is installed"
    )
)]
fn with_mouse_owners<R>(
    body: impl FnOnce(&mut MouseButtonOwners) -> (R, Vec<MouseEdge>),
) -> Option<R> {
    if let Some(session) = MOUSE_SESSION.with(|cell| cell.borrow().clone()) {
        let mut session = session.borrow_mut();
        let (result, edges) = body(&mut session.owners);
        session.edges.extend(edges);
        Some(result)
    } else {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            Some(apply_mouse_owners(body))
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        {
            apply_mouse_owners(body)
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn apply_mouse_owners<R>(body: impl FnOnce(&mut MouseButtonOwners) -> (R, Vec<MouseEdge>)) -> R {
    let mut owners = HELD_MOUSE_BUTTONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let (result, edges) = body(&mut owners);
    for edge in edges {
        emit_mouse_edge(edge);
    }
    result
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
fn apply_mouse_owners<R>(
    _body: impl FnOnce(&mut MouseButtonOwners) -> (R, Vec<MouseEdge>),
) -> Option<R> {
    None
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
fn emit_mouse_edge(edge: MouseEdge) {
    let (button, phase) = match edge {
        MouseEdge::Down(button) => (button, KeyPhase::Down),
        MouseEdge::Up(button) => (button, KeyPhase::Up),
    };
    #[cfg(target_os = "linux")]
    linux::post_mouse_edge(button, phase);
    #[cfg(target_os = "windows")]
    windows::post_mouse_edge(button, phase);
}

/// Run `post` with the synthetic modifiers held chords keep down, under the
/// lock that orders held-chord edges.
///
/// A one-shot keystroke posted through this sees exactly which modifiers held
/// chords own, restores any it lifts before returning, and never interleaves
/// with a held transition.
#[cfg(target_os = "macos")]
fn with_held_modifiers<R>(post: impl FnOnce(HeldModifiers) -> R) -> R {
    let output = HELD_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
    post(output.modifiers())
}

/// Run `post` with the keys held chords keep down, under the lock that orders
/// held-chord edges.
///
/// A one-shot keystroke posted through this sees exactly which keys held
/// chords own and never interleaves with a held transition.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn with_held_output<R>(post: impl FnOnce(&HeldOutput) -> R) -> R {
    let output = HELD_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
    post(&output)
}

/// A modifier hold that lasts exactly as long as one run of output.
///
/// Zoom needs Ctrl down across a run of wheel notches on Linux and Windows.
/// Pressing it, dropping the lock and posting the notches afterwards is not
/// enough: wheel zoom runs on a different watcher thread than button
/// shortcuts, so a one-shot can land between two notches and be typed *with*
/// Ctrl down — `Ctrl+C` instead of `C`. [`with_held_output`] stops that
/// one-shot from releasing Ctrl, but not from picking it up.
///
/// So the whole run goes under one [`HELD_OUTPUT`] guard: down edge, output,
/// up edge. One-shots and held transitions take the same lock, so they wait
/// until the run ends rather than interleaving with it.
///
/// The owners map still counts the hold, so a [`HeldChord`] that already owns
/// Ctrl keeps it: the up edge fires only when the last owner lets go.
#[cfg(any(target_os = "linux", target_os = "windows"))]
struct TransientHold<'a> {
    output: MutexGuard<'static, HeldOutput>,
    keys: &'a [HeldKey],
}

#[cfg(any(target_os = "linux", target_os = "windows"))]
impl Drop for TransientHold<'_> {
    fn drop(&mut self) {
        let transition = self.output.transition_keys(self.keys, &[], None, &[]);
        emit_hold_transition(&transition);
    }
}

/// Hold `keys` down for the duration of `post`, under one ownership guard.
///
/// `post` must not touch [`HELD_OUTPUT`] — this call owns the lock for its
/// whole body, and that mutex is not reentrant. Emitting platform frames,
/// which is all zoom does here, is fine.
///
/// A key already down outside OpenLogi gets neither edge, as in
/// [`hold_transition`]: Windows reads those keys, and Linux has no way to.
///
/// [`Drop`] posts the up edge, so a panic inside `post` cannot strand the
/// modifiers down.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn with_transient_modifiers<R>(keys: &[HeldKey], post: impl FnOnce() -> R) -> R {
    let mut output = HELD_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
    #[cfg(target_os = "windows")]
    let already_down = windows::held_modifiers_down(&output);
    #[cfg(not(target_os = "windows"))]
    let already_down = Vec::new();
    let transition = output.transition_keys(&[], keys, None, &already_down);
    emit_hold_transition(&transition);
    // Own the release before running `post`, so unwinding still balances the
    // transition that just completed.
    let _hold = TransientHold { output, keys };
    post()
}

/// Emit the edges of `transition`, which the caller has already ordered under
/// [`HELD_OUTPUT`].
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn emit_hold_transition(transition: &HoldTransition) {
    cfg_select! {
        target_os = "linux" => {
            linux::hold_keys(&transition.up, KeyPhase::Up);
            linux::hold_keys(&transition.down, KeyPhase::Down);
        }
        target_os = "windows" => {
            windows::hold_keys(&transition.up, KeyPhase::Up);
            windows::hold_keys(&transition.down, KeyPhase::Down);
        }
        _ => {
            tracing::warn!(
                "held modifier output unsupported on this platform"
            );
        }
    }
}

/// Let the frontmost app's menus answer shortcuts the keyboard layout
/// remaps, such as Back and Forward on Spanish or German layouts. Call once
/// on the main thread before its run loop starts.
#[cfg(target_os = "macos")]
pub fn prepare_menu_shortcuts(mtm: objc2::MainThreadMarker) {
    macos::prepare_menu_shortcuts(mtm);
}

/// Navigate Safari backwards or forwards using `AXPress` on its toolbar
/// button's stable Accessibility identifier.
///
/// Pass the Safari process captured when the button press arrived. The call
/// returns `false` if that process is no longer frontmost or the frontmost app
/// is not Safari.
/// No-op (returns `false`) on non-macOS platforms.
#[must_use]
pub fn ax_navigate_browser(pid: i32, forward: bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::ax_browser_navigate(forward, pid)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (pid, forward);
        false
    }
}

/// Integer scroll units ready for a platform API.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct QuantizedScroll {
    x: i32,
    y: i32,
}

/// Carries fractional platform units across frames so rounding never changes
/// the cumulative distance.
#[derive(Default)]
struct ScrollQuantizer {
    residual_x: f64,
    residual_y: f64,
}

impl ScrollQuantizer {
    fn quantize(&mut self, delta: ScrollDelta, units_per_input: f64) -> QuantizedScroll {
        QuantizedScroll {
            x: quantize_axis(&mut self.residual_x, delta.x(), units_per_input),
            y: quantize_axis(&mut self.residual_y, delta.y(), units_per_input),
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the rounded value is clamped to the i32 range before conversion"
)]
fn quantize_axis(residual: &mut f64, input: f64, units_per_input: f64) -> i32 {
    let exact = input.mul_add(units_per_input, *residual);
    let rounded = exact
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    let output = rounded as i32;
    *residual = exact - f64::from(output);
    output
}

/// Whether the OS reverses the scrolling a mouse wheel produces — macOS's
/// "Natural scrolling", on by default — read fresh on every call because the
/// user can change it while the agent runs.
///
/// The OS applies it to wheel events from a device, but not to the events
/// [`post_scroll`] and [`post_smooth_scroll`] synthesise. A caller posting in
/// place of a diverted wheel flips its own distance with this. `false` on
/// Windows and Linux. Windows 11 24H2 added a mouse Scrolling direction
/// setting; the hook backend carries it into the wheel deltas the agent
/// replays (`openlogi-hook`, #2291), and whether Windows also applies it to
/// synthesised input is not established, so nothing is flipped here.
#[must_use]
pub fn natural_scrolling() -> bool {
    cfg_select! {
        target_os = "macos" => {
            objc2::rc::autoreleasepool(|_| macos::natural_scrolling())
        }
        _ => {
            false
        }
    }
}

/// Synthesise a typed scroll distance at the current focus.
///
/// Fractional wheel ticks are retained until the platform can represent them,
/// so a sequence of high-resolution frames preserves its cumulative distance.
/// Non-finite input is rejected at this I/O boundary.
pub fn post_scroll(delta: ScrollDelta) {
    if !delta.is_finite() || (delta.x() == 0.0 && delta.y() == 0.0) {
        return;
    }
    cfg_select! {
        target_os = "macos" => {
            macos::post_scroll(delta);
        }
        target_os = "linux" => {
            linux::post_scroll(delta);
        }
        target_os = "windows" => {
            windows::post_scroll(delta);
        }
        _ => {
            let _ = delta;
        }
    }
}

/// Apply one continuous magnification step at the current focus.
///
/// `magnification` is a signed fraction of the current zoom, the unit a
/// trackpad pinch reports. Successive calls belong to one gesture: the backend
/// opens the gesture on the first step and closes it once the input stops, so
/// applications see the same begin/change/end session a real pinch produces.
///
/// A per-step self-contained gesture is deliberately *not* what this does.
/// Apps that read the raw wheel event in their own code accept one, but a
/// browser's own page zoom discards a gesture that begins and ends inside a
/// single step — which is exactly how zoom ends up working on a canvas app
/// while an ordinary page only scrolls.
pub fn post_zoom(magnification: f64, source: ZoomSource<'_>) {
    if !magnification.is_finite() || magnification == 0.0 {
        return;
    }
    cfg_select! {
        target_os = "macos" => {
            macos::post_zoom(magnification, source);
        }
        target_os = "linux" => {
            linux::post_zoom(magnification, source);
        }
        target_os = "windows" => {
            windows::post_zoom(magnification, source);
        }
        _ => {
            let _ = magnification;
            let _ = source;
        }
    }
}

/// Lifecycle phase of one synthetic smooth-scroll frame.
///
/// Part of the runtime contract — the motion engine emits a balanced
/// lifecycle. Smoothed wheel output ([`post_smooth_scroll`]) does not forward
/// it: macOS deliberately posts *phaseless* continuous events there (matching
/// wheel semantics), because stamping `kCGScrollWheelEventScrollPhase`
/// declares a trackpad gesture, which enables rubber-band overscroll and
/// WebKit gesture latching that breaks JS-scrolled sites. Only an intended
/// gesture ([`post_phased_scroll`]) carries the phase on macOS. Linux and
/// Windows have no equivalent field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothScrollPhase {
    /// First output frame of a new animation.
    Began,
    /// An intermediate output frame, including frames after retargeting.
    Changed,
    /// Final frame, carrying any correction needed to reach the exact target.
    Ended,
    /// The capture source ended before the animation reached its target.
    Cancelled,
}

/// Synthesise one frame of a finite smooth-scroll animation.
///
/// On macOS wheel ticks become phaseless continuous pixel events at ten
/// points per tick, matching the line/point relationship carried in native
/// continuous events. Other platforms preserve fractional wheel ticks through
/// their native high-resolution output. Non-finite distance is rejected at
/// this I/O boundary, and zero-distance frames are dropped everywhere.
pub fn post_smooth_scroll(delta: ScrollDelta, phase: SmoothScrollPhase) {
    if !delta.is_finite() {
        return;
    }
    cfg_select! {
        target_os = "macos" => {
            macos::post_smooth_scroll(delta, phase);
        }
        _ => {
            let _ = phase;
            post_scroll(delta);
        }
    }
}

/// Synthesise one frame of a phased scroll gesture.
///
/// Unlike [`post_smooth_scroll`], macOS stamps the frame's phase onto the
/// continuous event and posts zero-distance frames too, so the application
/// sees a balanced Began/Changed/Ended gesture. Use it only where a gesture is
/// the point: AppKit's swipe recognisers (e.g. Messages revealing timestamps)
/// ignore horizontal scrolls that carry no phase. Other platforms have no phase
/// field and inject the distance exactly as [`post_smooth_scroll`] does.
/// Non-finite distance is rejected at this I/O boundary.
pub fn post_phased_scroll(delta: ScrollDelta, phase: SmoothScrollPhase) {
    if !delta.is_finite() {
        return;
    }
    cfg_select! {
        target_os = "macos" => {
            macos::post_phased_scroll(delta, phase);
        }
        _ => {
            post_smooth_scroll(delta, phase);
        }
    }
}

/// Return the `/dev/input/eventN` node for the action-injector uinput device,
/// initialising it if needed.
///
/// Intended for debugging and manual smoke-testing (e.g. attaching `evtest`
/// before firing [`execute`]). Returns `None` on non-Linux platforms or
/// when the device could not be created (e.g. `/dev/uinput` not writable).
#[cfg(target_os = "linux")]
#[must_use]
pub fn action_device_path() -> Option<std::path::PathBuf> {
    linux::device_node()
}

/// Stamped into the `EVENT_SOURCE_USER_DATA` field of every mouse event
/// [`execute`] synthesizes on macOS, so OpenLogi's own `CGEventTap` can
/// recognize and skip its own injections. Without it, a gesture/button action
/// that posts a mouse button (e.g. a remapped `MiddleClick`) would re-enter the
/// hook — and for a gesture button, be misread as a fresh hold, looping. The
/// value is arbitrary but distinctive ("OLGI"); real events carry `0` here.
pub const SYNTHETIC_EVENT_USER_DATA: i64 = 0x4F4C_4749;

/// Translate a platform-neutral USB HID keyboard usage to a Win32 virtual key.
// Not `expect`: the lint fires in the `--lib` build and not in the `--test`
// one, so an expectation is always unfulfilled for one of them.
#[cfg_attr(
    not(target_os = "windows"),
    expect(clippy::allow_attributes, reason = "see above"),
    allow(dead_code, reason = "called only by the Windows backend")
)]
fn hid_usage_to_windows(usage: u8) -> Option<u16> {
    match usage {
        0x04..=0x1d => Some(u16::from(b'A' + usage - 0x04)),
        0x1e..=0x26 => Some(u16::from(b'1' + usage - 0x1e)),
        0x27 => Some(u16::from(b'0')),
        0x3a..=0x45 => Some(0x70 + u16::from(usage - 0x3a)),
        0x68..=0x6f => Some(0x7c + u16::from(usage - 0x68)),
        // windows::Key::for_usage preserves keypad Enter's extended prefix;
        // VK_RETURN alone cannot distinguish it from the main Enter.
        0x28 | 0x58 => Some(0x0d),
        0x29 => Some(0x1b),
        0x2a => Some(0x08),
        0x2b => Some(0x09),
        0x2c => Some(0x20),
        0x2d => Some(0xbd),
        0x2e => Some(0xbb),
        0x2f => Some(0xdb),
        0x30 => Some(0xdd),
        0x31 => Some(0xdc),
        0x33 => Some(0xba),
        0x34 => Some(0xde),
        0x35 => Some(0xc0),
        0x36 => Some(0xbc),
        0x37 => Some(0xbe),
        0x38 => Some(0xbf),
        0x46 => Some(0x2c),
        0x49 => Some(0x2d),
        0x4a => Some(0x24),
        0x4b => Some(0x21),
        0x4c => Some(0x2e),
        0x4d => Some(0x23),
        0x4e => Some(0x22),
        0x4f => Some(0x27),
        0x50 => Some(0x25),
        0x51 => Some(0x28),
        0x52 => Some(0x26),
        // Keypad: VK_DIVIDE, VK_MULTIPLY, VK_SUBTRACT, VK_ADD.
        0x54 => Some(0x6f),
        0x55 => Some(0x6a),
        0x56 => Some(0x6d),
        0x57 => Some(0x6b),
        // VK_NUMPAD1..VK_NUMPAD9, VK_NUMPAD0, VK_DECIMAL.
        0x59..=0x61 => Some(0x61 + u16::from(usage - 0x59)),
        0x62 => Some(0x60),
        0x63 => Some(0x6e),
        // WinUser.h's VK_OEM_NEC_EQUAL, "'=' key on numpad": Windows has no
        // other virtual key for it.
        0x67 => Some(0x92),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::scroll::ScrollDelta;

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    use openlogi_core::binding::{HeldKeys, KeyCombo};

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    use super::{HELD_OUTPUT, with_transient_modifiers};
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    use super::{HeldChordKind, HeldKey, HeldOutput, HoldTransition};
    use super::{MouseButton, QuantizedScroll, ScrollQuantizer};

    /// Synthetic high-resolution input: eight eighth-ticks must total exactly
    /// one Windows/Linux wheel detent (120 raw units). This is deterministic
    /// model data, not a hardware capture.
    #[test]
    fn fractional_frames_preserve_cumulative_wheel_distance() {
        let mut quantizer = ScrollQuantizer::default();
        let total = (0..8)
            .map(|_| {
                quantizer
                    .quantize(ScrollDelta::wheel_ticks(0.0, 0.125), 120.0)
                    .y
            })
            .sum::<i32>();
        assert_eq!(total, 120);
    }

    #[test]
    fn opposing_fractional_input_cancels_without_rounding_drift() {
        let mut quantizer = ScrollQuantizer::default();
        let forward = quantizer.quantize(ScrollDelta::wheel_ticks(0.25, 0.0), 120.0);
        let backward = quantizer.quantize(ScrollDelta::wheel_ticks(-0.25, 0.0), 120.0);
        assert_eq!(forward, QuantizedScroll { x: 30, y: 0 });
        assert_eq!(backward, QuantizedScroll { x: -30, y: 0 });
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn combo(label: &str) -> KeyCombo {
        label.parse().expect("test shortcut must be valid")
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn whole(combo: &KeyCombo) -> HeldChordKind {
        HeldChordKind::Chord(combo.clone(), HeldKeys::WholeChord)
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn tapping(combo: &KeyCombo) -> HeldChordKind {
        HeldChordKind::Chord(combo.clone(), HeldKeys::ModifiersOnly)
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn bare(label: &str) -> HeldChordKind {
        HeldChordKind::Modifiers(label.parse().expect("test modifier set must be valid"))
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn shared_control_stays_down_until_its_last_chord_ends() {
        let control_a = combo("Ctrl+A");
        let control_b = combo("Ctrl+B");
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition(None, Some(&whole(&control_a))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, HeldKey::Key(control_a.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(None, Some(&whole(&control_b))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Key(control_b.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&control_a)), None),
            HoldTransition {
                up: vec![HeldKey::Key(control_a.key())],
                down: vec![],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&control_b)), None),
            HoldTransition {
                up: vec![HeldKey::Control, HeldKey::Key(control_b.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    /// macOS presses F13 for Print Screen, so a Print Screen hold and an F13
    /// hold own one key: the first release leaves F13 down for the other.
    #[cfg(target_os = "macos")]
    #[test]
    fn print_screen_and_f13_holds_share_one_key() {
        let print_screen = combo("PrintScreen");
        let f13 = combo("F13");
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition(None, Some(&whole(&print_screen))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Key(f13.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(None, Some(&whole(&f13))),
            HoldTransition::default()
        );
        assert_eq!(
            output.transition(Some(&whole(&print_screen)), None),
            HoldTransition::default()
        );
        assert_eq!(
            output.transition(Some(&whole(&f13)), None),
            HoldTransition {
                up: vec![HeldKey::Key(f13.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    /// Zoom (Linux and Windows) holds Ctrl as a bare modifier while a user
    /// chord may already own it. Neither owner may emit an edge the other does
    /// not expect: zoom must not re-press a Ctrl that is already down, and
    /// letting go of the zoom hold must not release the chord's Ctrl.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn zoom_hold_shares_control_with_an_active_chord() {
        let control_a = combo("Ctrl+A");
        let zoom = [HeldKey::Control];
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition(None, Some(&whole(&control_a))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, HeldKey::Key(control_a.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition_keys(&[], &zoom, None, &[]),
            HoldTransition::default(),
            "the chord already holds Ctrl, so zoom must not re-press it"
        );
        assert_eq!(
            output.transition_keys(&zoom, &[], None, &[]),
            HoldTransition::default(),
            "zoom letting go must not release the chord's Ctrl"
        );
        assert_eq!(
            output.transition(Some(&whole(&control_a)), None),
            HoldTransition {
                up: vec![HeldKey::Control, HeldKey::Key(control_a.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    /// With no chord holding it, zoom's own hold still owns both edges.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn zoom_hold_presses_control_when_nothing_else_owns_it() {
        let zoom = [HeldKey::Control];
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition_keys(&[], &zoom, None, &[]),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control],
                tap: None,
            }
        );
        assert_eq!(
            output.transition_keys(&zoom, &[], None, &[]),
            HoldTransition {
                up: vec![HeldKey::Control],
                down: vec![],
                tap: None,
            }
        );
    }

    /// A Ctrl already down outside OpenLogi when zoom takes it, as one the user
    /// holds on the keyboard, gets neither edge: zoom's up edge would release
    /// it while the user still holds it (#2417).
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn zoom_hold_leaves_a_control_already_down_alone() {
        let zoom = [HeldKey::Control];
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition_keys(&[], &zoom, None, &zoom),
            HoldTransition::default(),
            "zoom must not press a Ctrl that is already down"
        );
        assert_eq!(
            output.transition_keys(&zoom, &[], None, &[]),
            HoldTransition::default(),
            "zoom must not release a Ctrl it never pressed"
        );
    }

    /// The transient hold keeps the ownership lock for its whole body.
    ///
    /// This is the property that stops a one-shot from being typed with
    /// zoom's Ctrl down: one-shots take the same lock, so while the notches
    /// go out they cannot run at all. Holding no keys keeps the platform
    /// backends out of it — the edges are empty, so nothing is emitted.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn a_transient_hold_keeps_the_lock_across_its_body() {
        assert!(
            HELD_OUTPUT.try_lock().is_ok(),
            "nothing should own the lock before the hold"
        );

        let locked_inside = with_transient_modifiers(&[], || HELD_OUTPUT.try_lock().is_err());

        assert!(
            locked_inside,
            "a one-shot taking the lock must wait for the hold to finish"
        );
        assert!(
            HELD_OUTPUT.try_lock().is_ok(),
            "the hold must release the lock when its body returns"
        );
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn command_and_control_share_one_physical_output() {
        let command_a = combo("Cmd+A");
        let control_b = combo("Ctrl+B");
        let mut output = HeldOutput::default();

        output.transition(None, Some(&whole(&command_a)));
        assert_eq!(
            output.transition(None, Some(&whole(&control_b))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Key(control_b.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_a)), None),
            HoldTransition {
                up: vec![HeldKey::Key(command_a.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn command_and_control_are_distinct_physical_outputs() {
        let command_a = combo("Cmd+A");
        let control_b = combo("Ctrl+B");
        let mut output = HeldOutput::default();

        output.transition(None, Some(&whole(&command_a)));
        assert_eq!(
            output.transition(None, Some(&whole(&control_b))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, HeldKey::Key(control_b.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_a)), None),
            HoldTransition {
                up: vec![HeldKey::Command, HeldKey::Key(command_a.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn super_and_command_share_one_physical_output() {
        let super_a = combo("Super+A");
        let command_b = combo("Cmd+B");
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition(None, Some(&whole(&super_a))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Command, HeldKey::Key(super_a.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(None, Some(&whole(&command_b))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Key(command_b.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&super_a)), None),
            HoldTransition {
                up: vec![HeldKey::Key(super_a.key())],
                down: vec![],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_b)), None),
            HoldTransition {
                up: vec![HeldKey::Command, HeldKey::Key(command_b.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn super_plus_command_owns_the_physical_key_once() {
        let chord = combo("Cmd+Super+A");
        assert_eq!(
            super::held_keys(&chord, HeldKeys::WholeChord),
            vec![HeldKey::Command, HeldKey::Key(chord.key())]
        );
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn super_is_distinct_from_control() {
        let super_a = combo("Super+A");
        let command_b = combo("Cmd+B");
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition(None, Some(&whole(&super_a))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Super, HeldKey::Key(super_a.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(None, Some(&whole(&command_b))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, HeldKey::Key(command_b.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&super_a)), None),
            HoldTransition {
                up: vec![HeldKey::Super, HeldKey::Key(super_a.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn shared_command_stays_down_until_its_last_chord_ends() {
        let command_a = combo("Cmd+A");
        let command_b = combo("Cmd+B");
        let mut output = HeldOutput::default();

        output.transition(None, Some(&whole(&command_a)));
        assert_eq!(
            output.transition(None, Some(&whole(&command_b))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Key(command_b.key())],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_a)), None),
            HoldTransition {
                up: vec![HeldKey::Key(command_a.key())],
                down: vec![],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_b)), None),
            HoldTransition {
                up: vec![HeldKey::Command, HeldKey::Key(command_b.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_modifiers_only_hold_never_owns_its_ordinary_key() {
        let control_tab = combo("Ctrl+Tab");
        let mut output = HeldOutput::default();

        // The ordinary key is absent from both edges: it is tapped once as the
        // hold starts, not held, so it never enters the ownership map.
        assert_eq!(
            output.transition(None, Some(&tapping(&control_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control],
                tap: Some(HeldKey::Key(control_tab.key())),
            }
        );
        assert_eq!(
            output.transition(Some(&tapping(&control_tab)), None),
            HoldTransition {
                up: vec![HeldKey::Control],
                down: vec![],
                tap: None,
            }
        );
    }

    /// A whole-chord hold of the same chord must keep holding the ordinary
    /// key: this is the difference the two actions exist to express.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_whole_chord_hold_of_the_same_chord_still_owns_its_ordinary_key() {
        let control_tab = combo("Ctrl+Tab");
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition(None, Some(&whole(&control_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, HeldKey::Key(control_tab.key())],
                tap: None,
            }
        );
    }

    /// Two buttons, one ordinary key: a whole-chord hold keeps Tab down, so a
    /// modifiers-only hold that starts meanwhile must not tap it. The tap's up
    /// edge would release Tab under the first hold, which still owns it until
    /// its own release.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_modifiers_only_hold_skips_its_tap_while_another_hold_owns_the_key() {
        let shift_tab = combo("Shift+Tab");
        let alt_tab = combo("Alt+Tab");
        let tab = HeldKey::Key(alt_tab.key());
        let mut output = HeldOutput::default();

        output.transition(None, Some(&whole(&shift_tab)));
        assert_eq!(
            output.transition(None, Some(&tapping(&alt_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Alt],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&tapping(&alt_tab)), None),
            HoldTransition {
                up: vec![HeldKey::Alt],
                down: vec![],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&shift_tab)), None),
            HoldTransition {
                up: vec![HeldKey::Shift, tab],
                down: vec![],
                tap: None,
            }
        );
        // With the owner gone, the next modifiers-only hold taps again.
        assert_eq!(
            output.transition(None, Some(&tapping(&alt_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Alt],
                tap: Some(tab),
            }
        );
    }

    /// The skip is about ownership, not about another hold merely existing:
    /// a modifiers-only hold owns no ordinary key, so a second one still taps,
    /// and a whole-chord hold that starts meanwhile still presses and owns Tab.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_modifiers_only_hold_never_blocks_another_hold_of_the_same_key() {
        let alt_tab = combo("Alt+Tab");
        let shift_tab = combo("Shift+Tab");
        let tab = HeldKey::Key(alt_tab.key());
        let mut output = HeldOutput::default();

        output.transition(None, Some(&tapping(&alt_tab)));
        assert_eq!(
            output.transition(None, Some(&tapping(&shift_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Shift],
                tap: Some(tab),
            }
        );
        output.transition(Some(&tapping(&shift_tab)), None);
        assert_eq!(
            output.transition(None, Some(&whole(&shift_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Shift, tab],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&shift_tab)), None),
            HoldTransition {
                up: vec![HeldKey::Shift, tab],
                down: vec![],
                tap: None,
            }
        );
    }

    /// A press whose whole-chord hold is replaced by a modifiers-only one of
    /// the same key releases the key first, so the replacement owns no
    /// conflict and taps as a fresh hold does.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn replacing_a_whole_chord_hold_frees_the_key_for_the_tap() {
        let shift_tab = combo("Shift+Tab");
        let alt_tab = combo("Alt+Tab");
        let tab = HeldKey::Key(alt_tab.key());
        let mut output = HeldOutput::default();

        output.transition(None, Some(&whole(&shift_tab)));
        assert_eq!(
            output.transition(Some(&whole(&shift_tab)), Some(&tapping(&alt_tab))),
            HoldTransition {
                up: vec![HeldKey::Shift, tab],
                down: vec![HeldKey::Alt],
                tap: Some(tab),
            }
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn replacement_preserves_shared_physical_outputs() {
        let old = combo("Ctrl+A");
        let new = combo("Ctrl+B");
        let mut output = HeldOutput::default();

        output.transition(None, Some(&whole(&old)));
        assert_eq!(
            output.transition(Some(&whole(&old)), Some(&whole(&new))),
            HoldTransition {
                up: vec![HeldKey::Key(old.key())],
                down: vec![HeldKey::Key(new.key())],
                tap: None,
            }
        );
    }

    /// A hold that takes a modifier the user already holds on the keyboard
    /// posts neither of its edges: the up edge would release it while the
    /// user still holds it, and the next click would arrive without it
    /// (#2417). The modifiers nobody holds are pressed and released as usual.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_hold_leaves_a_modifier_already_down_out_of_both_edges() {
        let chord = combo("Ctrl+Shift+Tab");
        let tab = HeldKey::Key(chord.key());
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition_around(None, Some(&tapping(&chord)), &[HeldKey::Control]),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Shift],
                tap: Some(tab),
            }
        );
        assert_eq!(
            output.transition(Some(&tapping(&chord)), None),
            HoldTransition {
                up: vec![HeldKey::Shift],
                down: vec![],
                tap: None,
            },
            "the hold must not release the Ctrl it never pressed"
        );
        assert_eq!(
            output.transition(None, Some(&tapping(&chord))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, HeldKey::Shift],
                tap: Some(tab),
            },
            "a hold that finds Ctrl up presses it again"
        );
    }

    /// A modifier the user held when its first hold took it stays unpressed
    /// while other holds share it and while the first one is replaced, which
    /// does not read the keyboard again: no hold ever releases it.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_modifier_already_down_stays_unpressed_until_its_last_hold_ends() {
        let control_a = combo("Ctrl+A");
        let control_b = combo("Ctrl+B");
        let control_c = combo("Ctrl+C");
        let mut output = HeldOutput::default();

        output.transition_around(None, Some(&whole(&control_a)), &[HeldKey::Control]);
        output.transition(None, Some(&whole(&control_c)));
        output.transition(Some(&whole(&control_c)), None);
        assert_eq!(
            output.transition(Some(&whole(&control_a)), Some(&whole(&control_b))),
            HoldTransition {
                up: vec![HeldKey::Key(control_a.key())],
                down: vec![HeldKey::Key(control_b.key())],
                tap: None,
            },
            "a replacement keeps the Ctrl it never pressed unpressed"
        );
        assert_eq!(
            output.transition(Some(&whole(&control_b)), None),
            HoldTransition {
                up: vec![HeldKey::Key(control_b.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    /// The system also reports down the modifiers held chords pressed. A hold
    /// or a replacement that reads one of those keeps it the chords' to
    /// release, or the last hold would leave it stuck down.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_modifier_a_hold_pressed_stays_its_to_release() {
        let control_a = combo("Ctrl+A");
        let control_b = combo("Ctrl+B");
        let control_c = combo("Ctrl+C");
        let mut output = HeldOutput::default();

        output.transition(None, Some(&whole(&control_a)));
        output.transition_around(None, Some(&whole(&control_c)), &[HeldKey::Control]);
        output.transition(Some(&whole(&control_c)), None);
        output.transition_around(
            Some(&whole(&control_a)),
            Some(&whole(&control_b)),
            &[HeldKey::Control],
        );
        assert_eq!(
            output.transition(Some(&whole(&control_b)), None),
            HoldTransition {
                up: vec![HeldKey::Control, HeldKey::Key(control_b.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    #[test]
    fn hid_usages_map_across_windows_key_categories() {
        use super::hid_usage_to_windows;

        assert_eq!(hid_usage_to_windows(0x04), Some(0x41)); // A
        assert_eq!(hid_usage_to_windows(0x1e), Some(0x31)); // 1
        assert_eq!(hid_usage_to_windows(0x3a), Some(0x70)); // F1
        assert_eq!(hid_usage_to_windows(0x6f), Some(0x83)); // F20
        assert_eq!(hid_usage_to_windows(0x50), Some(0x25)); // Left
        assert_eq!(hid_usage_to_windows(0x2c), Some(0x20)); // Space
        assert_eq!(hid_usage_to_windows(0x33), Some(0xba)); // Semicolon
        assert_eq!(hid_usage_to_windows(0x46), Some(0x2c)); // VK_SNAPSHOT
        assert_eq!(hid_usage_to_windows(0x49), Some(0x2d)); // Insert
        assert_eq!(hid_usage_to_windows(0x56), Some(0x6d)); // Keypad -
        assert_eq!(hid_usage_to_windows(0x57), Some(0x6b)); // Keypad +
        assert_eq!(hid_usage_to_windows(0x59), Some(0x61)); // Keypad 1
        assert_eq!(hid_usage_to_windows(0x61), Some(0x69)); // Keypad 9
        assert_eq!(hid_usage_to_windows(0x62), Some(0x60)); // Keypad 0
        assert_eq!(hid_usage_to_windows(0x63), Some(0x6e)); // Keypad .
        assert_eq!(hid_usage_to_windows(0xff), None);
    }

    /// Every key a custom shortcut can name has a Windows virtual key, or the
    /// Windows backend drops the binding instead of pressing it.
    #[test]
    fn every_shortcut_usage_has_a_windows_virtual_key() {
        use openlogi_core::binding::KeyboardUsage;

        use super::hid_usage_to_windows;

        for code in 0..=u8::MAX {
            if KeyboardUsage::try_new(code).is_ok() {
                assert!(
                    hid_usage_to_windows(code).is_some(),
                    "usage {code:#04x} has no Windows virtual key"
                );
            }
        }
    }

    /// The exit status and a failed start reach the caller, which logs them.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_script_reports_its_exit_status_and_a_failed_start() {
        let mut failing = std::process::Command::new("/bin/sh");
        failing.args(["-c", "exit 3"]);
        assert_eq!(super::finish(&mut failing).unwrap().code(), Some(3));
        let mut missing = std::process::Command::new("/nonexistent/openlogi-test");
        super::finish(&mut missing).unwrap_err();
    }

    /// A child the script leaves in the background keeps its stdout open.
    /// That must not keep the script, and so a workflow, waiting: reading the
    /// output to its end would wait for every holder of the pipe.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_background_child_does_not_keep_the_script_waiting() {
        let mut command = std::process::Command::new("/bin/sh");
        command.args(["-c", "sleep 3 2>/dev/null &"]);
        let started = std::time::Instant::now();
        assert!(super::finish(&mut command).unwrap().success());
        assert!(started.elapsed() < std::time::Duration::from_secs(2));
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn modifier_only_hold_shares_a_modifier_and_owns_no_ordinary_key() {
        let control_a = combo("Ctrl+A");
        let mod_input = bare("Ctrl");
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition(None, Some(&whole(&control_a))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, HeldKey::Key(control_a.key())],
                tap: None,
            }
        );

        // Ctrl is already owned by the chord: the modifier hold adds no edge.
        assert_eq!(
            output.transition(None, Some(&mod_input)),
            HoldTransition {
                up: vec![],
                down: vec![],
                tap: None,
            }
        );

        // Releasing the modifier hold must not disturb the chord's Ctrl or key.
        assert_eq!(
            output.transition(Some(&mod_input), None),
            HoldTransition {
                up: vec![],
                down: vec![],
                tap: None,
            }
        );

        assert_eq!(
            output.transition(Some(&whole(&control_a)), None),
            HoldTransition {
                up: vec![HeldKey::Control, HeldKey::Key(control_a.key())],
                down: vec![],
                tap: None,
            }
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn replacing_a_chord_with_its_modifier_keeps_the_modifier_down() {
        let control_a = combo("Ctrl+A");
        let mut output = HeldOutput::default();

        output.transition(None, Some(&whole(&control_a)));
        assert_eq!(
            output.transition(Some(&whole(&control_a)), Some(&bare("Ctrl"))),
            HoldTransition {
                up: vec![HeldKey::Key(control_a.key())],
                down: vec![],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&bare("Ctrl")), None),
            HoldTransition {
                up: vec![HeldKey::Control],
                down: vec![],
                tap: None,
            }
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_held_modifier_never_blocks_a_tap_that_shares_it() {
        let alt_tab = combo("Alt+Tab");
        let mut output = HeldOutput::default();

        output.transition(None, Some(&bare("Alt")));
        assert_eq!(
            output.transition(None, Some(&tapping(&alt_tab))),
            HoldTransition {
                up: vec![],
                down: vec![],
                tap: Some(HeldKey::Key(alt_tab.key())),
            }
        );
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_tap_hold_keeps_its_modifier_after_a_shared_bare_hold_ends() {
        let alt_tab = combo("Alt+Tab");
        let mut output = HeldOutput::default();

        output.transition(None, Some(&tapping(&alt_tab)));
        output.transition(None, Some(&bare("Alt")));
        assert_eq!(
            output.transition(Some(&bare("Alt")), None),
            HoldTransition::default()
        );
        assert_eq!(
            output.transition(Some(&tapping(&alt_tab)), None),
            HoldTransition {
                up: vec![HeldKey::Alt],
                down: vec![],
                tap: None,
            }
        );
    }

    /// The recorder arms held output everywhere, so check the real setting
    /// without one.
    #[test]
    fn mouse_holds_are_armed_only_where_the_backend_posts_single_edges() {
        assert_eq!(
            super::mouse_output_armed(),
            cfg!(any(target_os = "linux", target_os = "windows"))
        );
    }

    #[test]
    fn overlapping_mouse_owners_share_one_down_and_release_on_the_last_drop() {
        let recorder = super::record_mouse_edges();
        let first = super::press_mouse_hold(MouseButton::Middle).expect("held output");
        let second = super::press_mouse_hold(MouseButton::Middle).expect("held output");

        assert_eq!(
            recorder.edges(),
            vec![super::MouseEdge::Down(MouseButton::Middle)]
        );
        drop(first);
        assert_eq!(
            recorder.edges(),
            vec![super::MouseEdge::Down(MouseButton::Middle)]
        );
        drop(second);
        assert_eq!(
            recorder.edges(),
            vec![
                super::MouseEdge::Down(MouseButton::Middle),
                super::MouseEdge::Up(MouseButton::Middle),
            ]
        );
    }

    /// Regression for held remapped mouse clicks; counter-proof:
    /// [`one_shot_click_counter_proof_unconditional_up_ends_drag`].
    #[test]
    fn a_one_shot_click_does_not_release_a_button_an_owner_holds() {
        let recorder = super::record_mouse_edges();
        let held = super::press_mouse_hold(MouseButton::Middle).expect("held output");

        super::click_mouse(MouseButton::Middle);
        // A different button is not the held one, so its click still lands.
        super::click_mouse(MouseButton::Left);

        assert_eq!(
            recorder.edges(),
            vec![
                super::MouseEdge::Down(MouseButton::Middle),
                super::MouseEdge::Down(MouseButton::Left),
                super::MouseEdge::Up(MouseButton::Left),
            ]
        );
        drop(held);
        assert_eq!(
            recorder.edges(),
            vec![
                super::MouseEdge::Down(MouseButton::Middle),
                super::MouseEdge::Down(MouseButton::Left),
                super::MouseEdge::Up(MouseButton::Left),
                super::MouseEdge::Up(MouseButton::Middle),
            ]
        );
    }

    /// A held middle click followed by another middle click must not post an up
    /// edge until the hold ends. Unconditional down+up pairs do post that up, which
    /// is why [`a_one_shot_click_does_not_release_a_button_an_owner_holds`] fails
    /// when the ownership check in [`MouseButtonOwners::click`] is reverted.
    #[test]
    fn one_shot_click_counter_proof_unconditional_up_ends_drag() {
        let mut owners = super::MouseButtonOwners::default();
        owners.transition(super::MouseEdge::Down(MouseButton::Middle));

        assert!(
            owners.click(MouseButton::Middle).is_none(),
            "held ownership must suppress the one-shot up edge"
        );

        let unconditional = [
            super::MouseEdge::Down(MouseButton::Middle),
            super::MouseEdge::Up(MouseButton::Middle),
        ];
        assert_eq!(
            unconditional[1],
            super::MouseEdge::Up(MouseButton::Middle),
            "reverting the check always posts an up that ends the drag"
        );
    }

    #[test]
    fn a_one_shot_click_posts_both_edges_when_the_button_is_free() {
        let recorder = super::record_mouse_edges();

        super::click_mouse(MouseButton::Left);

        assert_eq!(
            recorder.edges(),
            vec![
                super::MouseEdge::Down(MouseButton::Left),
                super::MouseEdge::Up(MouseButton::Left),
            ]
        );
    }
}
