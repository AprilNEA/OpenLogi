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

use openlogi_core::app::ProcessId;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use openlogi_core::binding::KeyboardUsage;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use openlogi_core::binding::Modifiers;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
use openlogi_core::binding::WorkflowStep;
use openlogi_core::binding::{Action, BareModifiers, HeldKeys, KeyCombo, MouseButton, Script};
use openlogi_core::scroll::ScrollDelta;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::{VirtualKeyboard, is_virtual_keyboard_product, zoom_gesture_engaged_by};
#[cfg(target_os = "macos")]
pub(crate) use macos::{microphone_changed, microphone_muted};

#[cfg(any(target_os = "macos", test))]
mod flick;
#[cfg(any(target_os = "macos", test))]
mod space_switch;

mod shell_commands;
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
mod shell_tree;
pub use shell_commands::ShellCommands;

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "windows")]
mod windows;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod text;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn serialize_microphone_toggle<T>(toggle: impl FnOnce() -> T) -> T {
    static TOGGLE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = TOGGLE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    toggle()
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
trait MicrophoneEndpoint {
    type Endpoint;
    type Error;

    fn default_endpoint(&mut self) -> Result<Self::Endpoint, Self::Error>;
    fn read_mute(&mut self, endpoint: &Self::Endpoint) -> Result<bool, Self::Error>;
    fn write_mute(&mut self, endpoint: &Self::Endpoint, muted: bool) -> Result<(), Self::Error>;

    fn toggle_mute(&mut self) -> Result<(), Self::Error> {
        let endpoint = self.default_endpoint()?;
        let muted = self.read_mute(&endpoint)?;
        self.write_mute(&endpoint, !muted)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyPhase {
    Down,
    Up,
}

/// Logical Cmd and Ctrl are distinct on macOS. Cmd aliases Ctrl on Linux and
/// Windows, so ownership is counted after that platform mapping is resolved.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum HeldKey {
    #[cfg(target_os = "macos")]
    Command,
    /// On macOS the logo key *is* Command, so `Super` chords own `HeldKey::Command`
    /// there — one physical key, one owner — exactly as `Cmd` chords own
    /// `HeldKey::Control` on Linux and Windows.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    Super,
    Control,
    Shift,
    Alt,
    Key(PressedKey),
}

/// On Linux the user's keyboard layout decides which key a usage presses, and
/// two usages can share one: QWERTZ has `7` and `/` on the same key. A hold owns
/// the key itself there, so the first of two such holds to end leaves it down.
#[cfg(target_os = "linux")]
type PressedKey = evdev::KeyCode;
#[cfg(any(target_os = "macos", target_os = "windows"))]
type PressedKey = KeyboardUsage;

/// Ungated even though [`HeldKey`] is not: `hold_transition` and
/// [`HeldChord`] name this type on every target, and a platform without a
/// synthesis backend still has to compile them, though only a backend reads
/// what it holds.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", target_os = "windows")),
    expect(dead_code, reason = "only a synthesis backend reads the hold")
)]
enum HeldChordKind {
    #[cfg(not(target_os = "linux"))]
    Chord(KeyCombo, HeldKeys),
    /// Resolved under the keyboard layout of the press, so a layout switched
    /// during the hold releases the keys that went down.
    #[cfg(target_os = "linux")]
    Chord {
        held: Vec<HeldKey>,
        tap: Option<HeldKey>,
    },
    Modifiers(BareModifiers),
}

impl HeldChordKind {
    fn chord(combo: &KeyCombo, keys: HeldKeys) -> Self {
        cfg_select! {
            target_os = "linux" => { linux::held_chord(combo, keys, &linux::INJECTOR_LAYOUT) }
            _ => { Self::Chord(combo.clone(), keys) }
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl HeldChordKind {
    fn held_keys(&self) -> Vec<HeldKey> {
        match self {
            #[cfg(not(target_os = "linux"))]
            Self::Chord(combo, keys) => held_keys(combo, *keys),
            #[cfg(target_os = "linux")]
            Self::Chord { held, .. } => held.clone(),
            Self::Modifiers(mods) => held_keys_for_modifiers(mods.modifiers()),
        }
    }

    fn tapped_key(&self) -> Option<HeldKey> {
        match self {
            #[cfg(not(target_os = "linux"))]
            Self::Chord(combo, HeldKeys::ModifiersOnly) => Some(HeldKey::key(combo.key())),
            #[cfg(not(target_os = "linux"))]
            Self::Chord(_, HeldKeys::WholeChord) => None,
            #[cfg(target_os = "linux")]
            Self::Chord { tap, .. } => *tap,
            Self::Modifiers(_) => None,
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
impl HeldKey {
    /// A usage the platform presses as another key shares that key's owner, as Cmd
    /// shares Control's on Linux and Windows: macOS presses F13 for Print Screen.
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
    /// Posted after `down`. `None` also when another hold already owns that key:
    /// its up edge would release the other hold's key early.
    tap: Option<HeldKey>,
}

#[cfg(target_os = "macos")]
impl HeldKey {
    fn modifier(self) -> Modifiers {
        match self {
            Self::Command => Modifiers::COMMAND,
            Self::Control => Modifiers::CONTROL,
            Self::Shift => Modifiers::SHIFT,
            Self::Alt => Modifiers::OPTION,
            Self::Key(_) => Modifiers::empty(),
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[derive(Default)]
struct HeldOutput {
    owners: HashMap<HeldKey, Owned>,
}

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
    #[cfg(any(target_os = "linux", target_os = "macos", test))]
    fn transition(
        &mut self,
        released: Option<&HeldChordKind>,
        pressed: Option<&HeldChordKind>,
    ) -> HoldTransition {
        self.transition_around(released, pressed, &[])
    }

    /// A key both chords hold stays down throughout and keeps who pressed it.
    fn transition_around(
        &mut self,
        released: Option<&HeldChordKind>,
        pressed: Option<&HeldChordKind>,
        already_down: &[HeldKey],
    ) -> HoldTransition {
        let tapped = pressed.and_then(HeldChordKind::tapped_key);
        let released = released.map_or_else(Vec::new, HeldChordKind::held_keys);
        let pressed = pressed.map_or_else(Vec::new, HeldChordKind::held_keys);
        let before = self.owners.clone();

        for key in &released {
            match self.owners.get_mut(key) {
                Some(owned) if owned.holds > 1 => owned.holds -= 1,
                Some(_) => {
                    self.owners.remove(key);
                }
                None => {}
            }
        }
        for key in &pressed {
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
                .into_iter()
                .filter(|key| {
                    !self.owners.contains_key(key) && before.get(key).is_some_and(Owned::posted)
                })
                .collect(),
            down: pressed
                .into_iter()
                .filter(|key| {
                    !before.contains_key(key) && self.owners.get(key).is_some_and(Owned::posted)
                })
                .collect(),
            // A modifiers-only hold never owns its ordinary key, so an owner
            // here is another hold keeping that key down. Leave it alone.
            tap: tapped.filter(|key| !self.owners.contains_key(key)),
        }
    }

    #[cfg(target_os = "macos")]
    fn modifiers(&self) -> Modifiers {
        let mut modifiers = Modifiers::empty();
        for key in [
            HeldKey::Command,
            HeldKey::Control,
            HeldKey::Shift,
            HeldKey::Alt,
        ] {
            modifiers.set(key.modifier(), self.owners.contains_key(&key));
        }
        modifiers
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
static HELD_OUTPUT: LazyLock<Mutex<HeldOutput>> =
    LazyLock::new(|| Mutex::new(HeldOutput::default()));

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn held_keys(combo: &KeyCombo, held: HeldKeys) -> Vec<HeldKey> {
    let mut keys = held_keys_for_modifiers(combo.modifiers());
    if held == HeldKeys::WholeChord {
        keys.push(HeldKey::key(combo.key()));
    }
    keys
}

/// Shared by chords and bare-modifier holds, so both resolve a modifier to the
/// same owner. Emits no [`HeldKey::Key`], so a modifier-only hold cannot own an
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

/// The tables are hand-written constants, so a parse failure is a programming
/// error.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn parse_shortcut(text: &str) -> KeyCombo {
    text.parse()
        .unwrap_or_else(|error| unreachable!("hardcoded shortcut table entry {text:?}: {error}"))
}

/// Run `script` as [`execute`] does and call `ended` once it has ended, for a
/// caller that shows what it changed. Returns at once. `ended` is dropped
/// uncalled when the script's thread panics.
pub fn execute_script(script: Script<'_>, ended: impl FnOnce() + Send + 'static) {
    cfg_select! {
        any(target_os = "linux", target_os = "macos", target_os = "windows") => {
            dispatch_script(script, ended);
        }
        _ => {
            tracing::warn!(?script, "scripts unsupported on this platform");
            ended();
        }
    }
}

/// Off the caller's thread: a shell command, an AppleScript or a workflow can
/// take seconds, and the caller is the input hook.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn dispatch_script(script: Script<'_>, ended: impl FnOnce() + Send + 'static) {
    match script {
        Script::AppleScript(src) => {
            let src = src.to_string();
            std::thread::spawn(move || {
                platform::run_apple_script(&src);
                ended();
            });
        }
        Script::ShellCommand(cmd) => {
            let cmd = cmd.to_string();
            std::thread::spawn(move || {
                platform::run_shell_command(&cmd);
                ended();
            });
        }
        Script::Workflow(steps) => {
            let steps = steps.to_vec();
            std::thread::spawn(move || {
                run_workflow(&steps);
                ended();
            });
        }
    }
}

/// Logs a failure, which would otherwise vanish.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn run_to_end(mut command: std::process::Command, kind: &'static str) {
    match finish(&mut command) {
        Ok(status) if status.success() => {}
        Ok(status) => tracing::warn!(kind, %status, "script exited with an error"),
        Err(error) => tracing::warn!(kind, %error, "script could not start"),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn reap_in_background(mut child: std::process::Child) {
    std::thread::spawn(move || {
        if let Err(error) = child.wait() {
            tracing::warn!(%error, "could not reap child process");
        }
    });
}

/// No pipes: a child the command leaves running in the background then cannot
/// keep a workflow waiting for an end of output, and output nobody reads cannot
/// pile up in the agent.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn finish(command: &mut std::process::Command) -> std::io::Result<std::process::ExitStatus> {
    use std::process::Stdio;
    command.stdin(Stdio::null()).stdout(Stdio::null()).status()
}

/// Runs on the current (worker) thread, so a `Delay` never stalls the event
/// tap. A backend that cannot perform a step logs and moves on.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn run_workflow(steps: &[WorkflowStep]) {
    for step in steps {
        match step {
            WorkflowStep::TypeText(value) => {
                #[cfg(any(target_os = "linux", target_os = "windows"))]
                text::run(value);
                #[cfg(target_os = "macos")]
                platform::type_text(value);
            }
            WorkflowStep::PressKey(combo) => platform::press_combo(combo),
            WorkflowStep::Delay { millis } => {
                std::thread::sleep(std::time::Duration::from_millis(*millis));
            }
            WorkflowStep::RunAppleScript(src) => platform::run_apple_script(src),
            WorkflowStep::RunShellCommand(cmd) => platform::run_shell_command(cmd),
        }
    }
}

/// Wait for queued text actions, for example before a short-lived caller exits.
///
/// Returns false when the worker does not complete before `timeout`.
#[must_use]
pub fn flush_text(timeout: std::time::Duration) -> bool {
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    return text::flush(timeout);
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        let _ = timeout;
        true
    }
}

/// Device-side actions (`CycleDpiPresets`, `SetDpiPreset`, `ToggleSmartShift`)
/// are handled at the hook/HID layer and only logged here, as is an action the
/// platform or the desktop session has no equivalent for.
///
/// A macOS desktop switch waits for posting (or cancellation), including every
/// frame of a slide, preserving event order for sequential callers, but not for
/// the Dock's animation to end. A dedicated worker confirms the pointer
/// display's Space; the process must remain alive to receive that diagnostic.
/// Overlapping switches are skipped, not queued. Call from an action worker,
/// never an input-tap callback. Worker preparation has a two-second
/// cancellation deadline; a canceled worker cannot post later and retains its
/// busy slot until it exits. Initial cursor capture and committed native post
/// calls are not interruptible: this is not a hard wall-clock limit on
/// `execute`.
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
        // On Linux an executable path or a bare command name has to be spawned;
        // `xdg-open` would only try to *open* it.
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
    /// macOS types the user's Space shortcut for the Dock's own slide, or posts
    /// swipe frames when that shortcut is off. Elsewhere this switches like
    /// [`Self::Instant`].
    Animated,
}

/// Desktops switch instantly until a host calls this; a switch already under
/// way keeps the style it started with.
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

/// Linux sends MPRIS commands off the caller's thread, so a short-lived process
/// calls this before it exits; elsewhere it returns at once.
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

/// Keep this value with the physical press lifecycle. Replacing its chord
/// preserves physical keys shared by the old and new chords; cancellation,
/// shutdown, and unwinding all release the current chord through [`Drop`].
///
/// A bare-modifier set ([`press_hold_modifier`]) shares the same
/// reference-counted ownership, so a modifier held by both a chord and a
/// modifier set stays down until the last holder releases it.
#[must_use = "dropping the held chord immediately releases its synthetic output"]
pub struct HeldChord {
    kind: HeldChordKind,
}

impl HeldChord {
    /// A replacement is a fresh hold of `combo`, so a [`HeldKeys::ModifiersOnly`]
    /// replacement taps its ordinary key the same way the original press did.
    pub fn replace(&mut self, combo: &KeyCombo, keys: HeldKeys) {
        let old = std::mem::replace(&mut self.kind, HeldChordKind::chord(combo, keys));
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

/// Keep the returned [`HeldChord`] until the physical press ends. Prefer
/// [`execute`] when the caller does not own a matching terminal event.
pub fn press_hold(combo: &KeyCombo, keys: HeldKeys) -> HeldChord {
    // Construct the owner before posting the edge so unwinding from the
    // platform backend still balances any ownership transition it completed.
    let held = HeldChord {
        kind: HeldChordKind::chord(combo, keys),
    };
    hold_transition(None, Some(&held.kind));
    held
}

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

/// `None` where this platform has no held mouse output, in which case the
/// caller falls back to [`execute`]'s balanced click.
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

#[derive(Default)]
struct MouseButtonOwners {
    counts: HashMap<MouseButton, usize>,
}

impl MouseButtonOwners {
    /// `None` unless ownership crosses zero.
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

    /// Nothing when an owner keeps `button` down: the up edge of that pair would
    /// end the owner's drag.
    fn click(&self, button: MouseButton) -> Option<[MouseEdge; 2]> {
        if self.counts.get(&button).is_some_and(|count| *count > 0) {
            None
        } else {
            Some([MouseEdge::Down(button), MouseEdge::Up(button)])
        }
    }
}

struct MouseSession {
    owners: MouseButtonOwners,
    edges: Vec<MouseEdge>,
}

thread_local! {
    static MOUSE_SESSION: RefCell<Option<Rc<RefCell<MouseSession>>>> = const { RefCell::new(None) };
}

/// Installing the recorder also arms held mouse output on hosts that otherwise
/// fall back to a one-shot click, so tests can watch ownership without sending
/// real mouse input.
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
    with_mouse_owners(|owners| owners.transition(edge).into_iter().collect());
}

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
    with_mouse_owners(|owners| owners.click(button).into_iter().flatten().collect());
}

/// Posts the edges `body` returns before releasing the owner map.
fn with_mouse_owners(body: impl FnOnce(&mut MouseButtonOwners) -> Vec<MouseEdge>) {
    if let Some(session) = MOUSE_SESSION.with(|cell| cell.borrow().clone()) {
        let mut session = session.borrow_mut();
        let edges = body(&mut session.owners);
        session.edges.extend(edges);
    } else {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            let mut owners = HELD_MOUSE_BUTTONS
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            for edge in body(&mut owners) {
                emit_mouse_edge(edge);
            }
        }
    }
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

/// A one-shot keystroke posted through this sees exactly which modifiers held
/// chords own, restores any it lifts before returning, and never interleaves
/// with a held transition.
#[cfg(target_os = "macos")]
fn with_held_modifiers<R>(post: impl FnOnce(Modifiers) -> R) -> R {
    let output = HELD_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
    post(output.modifiers())
}

/// A one-shot keystroke posted through this sees exactly which keys held
/// chords own and never interleaves with a held transition.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn with_held_output<R>(post: impl FnOnce(&HeldOutput) -> R) -> R {
    let output = HELD_OUTPUT.lock().unwrap_or_else(PoisonError::into_inner);
    post(&output)
}

/// Let the frontmost app's menus answer shortcuts the keyboard layout
/// remaps, such as Back and Forward on Spanish or German layouts. Call once
/// on the main thread before its run loop starts.
#[cfg(target_os = "macos")]
pub fn prepare_menu_shortcuts(mtm: objc2::MainThreadMarker) {
    macos::prepare_menu_shortcuts(mtm);
}

/// Pass the Safari process captured when the button press arrived. The call
/// returns `false` if that process is no longer frontmost or the frontmost app
/// is not Safari.
#[must_use]
pub fn ax_navigate_browser(pid: ProcessId, forward: bool) -> bool {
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

/// On macOS this is "Natural scrolling", on by default, read fresh on every
/// call because the user can change it while the agent runs.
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

/// A trackpad gesture played by a held button's drag (a
/// [`HeldDrag`](openlogi_core::binding::HeldDrag)): content or the Dock
/// follows the hand from [`begin`](Self::begin) until it is released or
/// canceled. Every sample carries the instant its report arrived.
///
/// macOS only. Elsewhere [`begin`](Self::begin) returns `None`, and the
/// button keeps its click.
pub struct TrackpadDrag {
    #[cfg(target_os = "macos")]
    inner: macos::Drag,
}

impl TrackpadDrag {
    /// Begin `kind` with its first motion, in raw sensor counts (positive
    /// right and down), whose report arrived `at`. `None` where the platform
    /// cannot play it.
    #[must_use]
    pub fn begin(
        kind: openlogi_core::binding::HeldDrag,
        dx: f64,
        dy: f64,
        at: std::time::Instant,
    ) -> Option<Self> {
        cfg_select! {
            target_os = "macos" => {
                Some(Self { inner: macos::Drag::begin(kind, dx, dy, at) })
            }
            _ => {
                let _ = (kind, dx, dy, at);
                None
            }
        }
    }

    /// Follow further motion, in raw sensor counts, whose report arrived `at`.
    pub fn moved(&mut self, dx: f64, dy: f64, at: std::time::Instant) {
        cfg_select! {
            target_os = "macos" => {
                self.inner.moved(dx, dy, at);
            }
            _ => {
                let _ = (dx, dy, at);
            }
        }
    }

    /// The button was released `at`: finish the gesture as a trackpad lift
    /// does. A two-finger flick hands back the momentum glide it launched,
    /// which the caller keeps so it can stop it.
    #[must_use]
    pub fn release(self, at: std::time::Instant) -> Option<TrackpadGlide> {
        cfg_select! {
            target_os = "macos" => {
                self.inner.release(at).map(|inner| TrackpadGlide { inner })
            }
            _ => {
                let _ = at;
                None
            }
        }
    }

    /// The press ended without a release: end the gesture with no glide.
    pub fn cancel(self) {
        cfg_select! {
            target_os = "macos" => {
                self.inner.cancel();
            }
            _ => {}
        }
    }
}

/// A two-finger drag's momentum glide, running on its own. Dropping it leaves
/// it running to its natural stop.
pub struct TrackpadGlide {
    #[cfg(target_os = "macos")]
    inner: macos::Glide,
}

impl TrackpadGlide {
    /// End the glide. It has posted its last event when this returns.
    pub fn stop(self) {
        cfg_select! {
            target_os = "macos" => {
                self.inner.stop();
            }
            _ => {}
        }
    }

    /// Whether the glide is still posting frames.
    #[must_use]
    pub fn is_running(&self) -> bool {
        cfg_select! {
            target_os = "macos" => {
                self.inner.is_running()
            }
            _ => {
                false
            }
        }
    }
}

/// Smoothed wheel output ([`post_smooth_scroll`]) does not forward the phase:
/// macOS deliberately posts *phaseless* continuous events there (matching wheel
/// semantics), because stamping `kCGScrollWheelEventScrollPhase` declares a
/// trackpad gesture, which enables rubber-band overscroll and WebKit gesture
/// latching that breaks JS-scrolled sites. Only an intended gesture
/// ([`post_phased_scroll`]) carries the phase on macOS. Linux and Windows have
/// no equivalent field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SmoothScrollPhase {
    /// First output frame of a new animation.
    Began,
    /// Includes frames after retargeting.
    Changed,
    /// Carries any correction needed to reach the exact target.
    Ended,
    /// The capture source ended before the animation reached its target.
    Cancelled,
}

/// Posts smoothed wheel output without declaring a trackpad gesture. On macOS
/// pixel output keeps its fractional remainder separate from [`post_scroll`].
pub fn post_smooth_scroll(delta: ScrollDelta) {
    if !delta.is_finite() {
        return;
    }
    cfg_select! {
        target_os = "macos" => {
            macos::post_smooth_scroll(delta);
        }
        _ => {
            post_scroll(delta);
        }
    }
}

/// Unlike [`post_smooth_scroll`], macOS stamps the frame's phase onto the
/// continuous event and posts zero-distance frames too, so the application sees
/// a balanced Began/Changed/Ended gesture. Use it only where a gesture is the
/// point: AppKit's swipe recognisers (e.g. Messages revealing timestamps)
/// ignore horizontal scrolls that carry no phase.
pub fn post_phased_scroll(delta: ScrollDelta, phase: SmoothScrollPhase) {
    if !delta.is_finite() {
        return;
    }
    cfg_select! {
        target_os = "macos" => {
            macos::post_phased_scroll(delta, phase);
        }
        _ => {
            let _ = phase;
            post_smooth_scroll(delta);
        }
    }
}

/// For debugging and manual smoke-testing (e.g. attaching `evtest` before
/// firing [`execute`]). `None` when the device could not be created (e.g.
/// `/dev/uinput` not writable).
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
    #[test]
    fn concurrent_microphone_toggles_preserve_parity() {
        use std::sync::{
            Arc, Barrier,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };
        let value = Arc::new(AtomicBool::new(false));
        let start = Arc::new(Barrier::new(8));
        let overlapping = AtomicUsize::new(0);
        let active = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..8 {
                let value = Arc::clone(&value);
                let start = Arc::clone(&start);
                let active = &active;
                let overlapping = &overlapping;
                scope.spawn(move || {
                    start.wait();
                    for _ in 0..200 {
                        super::serialize_microphone_toggle(|| {
                            if active.fetch_add(1, Ordering::SeqCst) != 0 {
                                overlapping.fetch_add(1, Ordering::SeqCst);
                            }
                            let before = value.load(Ordering::SeqCst);
                            std::thread::yield_now();
                            value.store(!before, Ordering::SeqCst);
                            active.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                });
            }
        });
        assert_eq!(
            overlapping.load(Ordering::SeqCst),
            0,
            "read/write pairs must not overlap"
        );
        assert!(
            !value.load(Ordering::SeqCst),
            "an even number of toggles returns to unmuted"
        );
    }

    use openlogi_core::scroll::ScrollDelta;

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    use openlogi_core::binding::{HeldKeys, KeyCombo};

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    use super::{HeldChordKind, HeldKey, HeldOutput, HoldTransition};
    use super::{MouseButton, QuantizedScroll, ScrollQuantizer};

    /// A command's output comes back with its quotes as the shell got them:
    /// on Windows `cmd.exe` keeps the inner quotes of a JSON value.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn shell_output_answers_what_the_command_printed() {
        use std::time::Duration;
        #[cfg(windows)]
        let cmd = r#"echo {"label":"OK","progress":42}"#;
        #[cfg(not(windows))]
        let cmd = r#"echo '{"label":"OK","progress":42}'"#;
        let out = super::ShellCommands::default()
            .output(cmd, Duration::from_secs(10), 4096)
            .expect("the shell runs");
        assert_eq!(out.trim(), r#"{"label":"OK","progress":42}"#);
        let capped = super::ShellCommands::default()
            .output("echo 0123456789", Duration::from_secs(10), 4)
            .expect("runs");
        assert_eq!(capped, "0123");
    }

    /// The command the app suggests for a live key runs in this shell and
    /// prints the time: on Windows `cmd.exe` runs it, whose `date` would try to
    /// set the date instead of printing one.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn the_suggested_live_key_command_prints_the_time() {
        use std::time::Duration;
        let command = openlogi_core::config::LiveSource::example_command();
        let out = super::ShellCommands::default()
            .output(command, Duration::from_secs(10), 4096)
            .expect("the shell runs");
        let line = out.lines().next().unwrap_or_default();
        assert!(
            shows_a_time(line),
            "`{command}` printed {out:?}, not a time"
        );
    }

    /// Whether `line` shows a time of day in some locale's short format: a
    /// word of one or two digits, `:` or `.`, and two digits, with whatever
    /// day-period marker the locale puts around it.
    fn shows_a_time(line: &str) -> bool {
        let digits = |text: &str| text.chars().all(|c| c.is_ascii_digit());
        line.split_whitespace().any(|word| {
            word.split_once([':', '.']).is_some_and(|(hours, minutes)| {
                (1..=2).contains(&hours.len())
                    && minutes.len() == 2
                    && digits(hours)
                    && digits(minutes)
            })
        })
    }

    /// `time /t` prints the locale's short time: a 24-hour or a 12-hour clock,
    /// a day-period marker before or after it, `:` or `.` between hours and
    /// minutes. Each is a time; `cmd.exe`'s refusal to set a date is not.
    #[test]
    fn a_time_in_any_short_format_counts() {
        for time in [
            "14:23",
            "9:05",
            "02:23 PM",
            "2:23 PM",
            "14.23",
            "오후 2:23",
            "14:23\r",
        ] {
            assert!(shows_a_time(time), "{time:?} is a time");
        }
        for other in [
            "",
            "Eingegebenes Datum kann nicht übernommen werden.",
            "The system cannot accept the date entered.",
            "1:2",
            "123:45",
            "14:2x",
        ] {
            assert!(!shows_a_time(other), "{other:?} is not a time");
        }
    }

    /// A command that leaves a child running in the background with its
    /// output still open answers at once: the child ends with the shell.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn shell_output_ends_what_the_command_left_running() {
        use std::time::{Duration, Instant};
        #[cfg(windows)]
        let cmd = "start /b ping -n 30 127.0.0.1 & echo done";
        #[cfg(not(windows))]
        let cmd = "sleep 30 & echo done";
        let started = Instant::now();
        let out = super::ShellCommands::default()
            .output(cmd, Duration::from_secs(20), 4096)
            .expect("the shell finishes before its timeout");
        assert!(out.contains("done"), "{out}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// A command that outlives its timeout is killed and answers nothing.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn shell_output_gives_up_on_a_command_past_its_timeout() {
        use std::time::{Duration, Instant};
        #[cfg(windows)]
        let cmd = "ping -n 30 127.0.0.1 >nul";
        #[cfg(not(windows))]
        let cmd = "sleep 30";
        let started = Instant::now();
        assert_eq!(
            super::ShellCommands::default().output(cmd, Duration::from_millis(300), 4096),
            None
        );
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// Eight eighth-ticks must total exactly one Windows/Linux wheel detent (120
    /// raw units). This is deterministic model data, not a hardware capture.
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

    /// A session without a keymap: every key keeps its US position.
    #[cfg(target_os = "linux")]
    pub(super) struct NoLayout;

    #[cfg(target_os = "linux")]
    impl super::linux::LayoutLookup for NoLayout {
        fn layout_key(
            &self,
            _: char,
        ) -> Result<Option<super::linux::LayoutKey>, super::linux::LayoutUnknown> {
            Ok(None)
        }
    }

    /// The ordinary key of `combo` as a hold owns it.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn ordinary_key(combo: &KeyCombo) -> HeldKey {
        cfg_select! {
            target_os = "linux" => {
                tapping(combo).tapped_key().expect("the test key must be mapped")
            }
            _ => { HeldKey::Key(combo.key()) }
        }
    }

    /// A chord that does not depend on the layout of the machine under test.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    pub(super) fn held_chord(combo: &KeyCombo, keys: HeldKeys) -> HeldChordKind {
        cfg_select! {
            target_os = "linux" => { super::linux::held_chord(combo, keys, &NoLayout) }
            _ => { HeldChordKind::Chord(combo.clone(), keys) }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn whole(combo: &KeyCombo) -> HeldChordKind {
        held_chord(combo, HeldKeys::WholeChord)
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    fn tapping(combo: &KeyCombo) -> HeldChordKind {
        held_chord(combo, HeldKeys::ModifiersOnly)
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
                down: vec![HeldKey::Control, ordinary_key(&control_a)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(None, Some(&whole(&control_b))),
            HoldTransition {
                up: vec![],
                down: vec![ordinary_key(&control_b)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&control_a)), None),
            HoldTransition {
                up: vec![ordinary_key(&control_a)],
                down: vec![],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&control_b)), None),
            HoldTransition {
                up: vec![HeldKey::Control, ordinary_key(&control_b)],
                down: vec![],
                tap: None,
            }
        );
    }

    /// macOS presses F13 for Print Screen, so both holds own one key.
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
                down: vec![ordinary_key(&f13)],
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
                up: vec![ordinary_key(&f13)],
                down: vec![],
                tap: None,
            }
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
                down: vec![ordinary_key(&control_b)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_a)), None),
            HoldTransition {
                up: vec![ordinary_key(&command_a)],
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
                down: vec![HeldKey::Control, ordinary_key(&control_b)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_a)), None),
            HoldTransition {
                up: vec![HeldKey::Command, ordinary_key(&command_a)],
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
                down: vec![HeldKey::Command, ordinary_key(&super_a)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(None, Some(&whole(&command_b))),
            HoldTransition {
                up: vec![],
                down: vec![ordinary_key(&command_b)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&super_a)), None),
            HoldTransition {
                up: vec![ordinary_key(&super_a)],
                down: vec![],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_b)), None),
            HoldTransition {
                up: vec![HeldKey::Command, ordinary_key(&command_b)],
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
            vec![HeldKey::Command, ordinary_key(&chord)]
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
                down: vec![HeldKey::Super, ordinary_key(&super_a)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(None, Some(&whole(&command_b))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, ordinary_key(&command_b)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&super_a)), None),
            HoldTransition {
                up: vec![HeldKey::Super, ordinary_key(&super_a)],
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
                down: vec![ordinary_key(&command_b)],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_a)), None),
            HoldTransition {
                up: vec![ordinary_key(&command_a)],
                down: vec![],
                tap: None,
            }
        );
        assert_eq!(
            output.transition(Some(&whole(&command_b)), None),
            HoldTransition {
                up: vec![HeldKey::Command, ordinary_key(&command_b)],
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

        // The ordinary key is tapped once as the hold starts, not held, so it never
        // enters the ownership map.
        assert_eq!(
            output.transition(None, Some(&tapping(&control_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control],
                tap: Some(ordinary_key(&control_tab)),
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

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_whole_chord_hold_of_the_same_chord_still_owns_its_ordinary_key() {
        let control_tab = combo("Ctrl+Tab");
        let mut output = HeldOutput::default();

        assert_eq!(
            output.transition(None, Some(&whole(&control_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Control, ordinary_key(&control_tab)],
                tap: None,
            }
        );
    }

    /// The tap's up edge would release Tab under the first hold, which still owns
    /// it until its own release.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_modifiers_only_hold_skips_its_tap_while_another_hold_owns_the_key() {
        let shift_tab = combo("Shift+Tab");
        let alt_tab = combo("Alt+Tab");
        let tab = ordinary_key(&alt_tab);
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
        assert_eq!(
            output.transition(None, Some(&tapping(&alt_tab))),
            HoldTransition {
                up: vec![],
                down: vec![HeldKey::Alt],
                tap: Some(tab),
            }
        );
    }

    /// The skip is about ownership, not about another hold merely existing: a
    /// modifiers-only hold owns no ordinary key.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_modifiers_only_hold_never_blocks_another_hold_of_the_same_key() {
        let alt_tab = combo("Alt+Tab");
        let shift_tab = combo("Shift+Tab");
        let tab = ordinary_key(&alt_tab);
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

    /// The key is released first, so the replacement taps as a fresh hold does.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn replacing_a_whole_chord_hold_frees_the_key_for_the_tap() {
        let shift_tab = combo("Shift+Tab");
        let alt_tab = combo("Alt+Tab");
        let tab = ordinary_key(&alt_tab);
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
                up: vec![ordinary_key(&old)],
                down: vec![ordinary_key(&new)],
                tap: None,
            }
        );
    }

    /// The up edge would release the modifier while the user still holds it, and
    /// the next click would arrive without it (#2417).
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_hold_leaves_a_modifier_already_down_out_of_both_edges() {
        let chord = combo("Ctrl+Shift+Tab");
        let tab = ordinary_key(&chord);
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

    /// A replacement does not read the keyboard again, so no hold ever releases a
    /// modifier the user held when its first hold took it.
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
                up: vec![ordinary_key(&control_a)],
                down: vec![ordinary_key(&control_b)],
                tap: None,
            },
            "a replacement keeps the Ctrl it never pressed unpressed"
        );
        assert_eq!(
            output.transition(Some(&whole(&control_b)), None),
            HoldTransition {
                up: vec![ordinary_key(&control_b)],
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
                up: vec![HeldKey::Control, ordinary_key(&control_b)],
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

    /// Without one, the Windows backend drops the binding instead of pressing it.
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

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_script_reports_its_exit_status_and_a_failed_start() {
        let mut failing = std::process::Command::new("/bin/sh");
        failing.args(["-c", "exit 3"]);
        assert_eq!(super::finish(&mut failing).unwrap().code(), Some(3));
        let mut missing = std::process::Command::new("/nonexistent/openlogi-test");
        super::finish(&mut missing).unwrap_err();
    }

    /// A child the script leaves in the background keeps its stdout open: reading
    /// the output to its end would wait for every holder of the pipe.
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
                down: vec![HeldKey::Control, ordinary_key(&control_a)],
                tap: None,
            }
        );

        assert_eq!(
            output.transition(None, Some(&mod_input)),
            HoldTransition {
                up: vec![],
                down: vec![],
                tap: None,
            }
        );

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
                up: vec![HeldKey::Control, ordinary_key(&control_a)],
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
                up: vec![ordinary_key(&control_a)],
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
                tap: Some(ordinary_key(&alt_tab)),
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

    /// Regression for held remapped mouse clicks.
    #[test]
    fn a_one_shot_click_does_not_release_a_button_an_owner_holds() {
        let recorder = super::record_mouse_edges();
        let held = super::press_mouse_hold(MouseButton::Middle).expect("held output");

        super::click_mouse(MouseButton::Middle);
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
