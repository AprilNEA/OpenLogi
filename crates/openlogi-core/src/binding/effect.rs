//! The `openlogi-inject` backends care about *mechanism*, not about one variant
//! per user-facing behaviour, so each backend matches on ~10-variant [`Effect`]
//! instead of re-deriving the full [`Action`] vocabulary three times.
//!
//! [`Shortcut`], [`MediaKey`], and [`NativeAction`] are semantic, not
//! mechanical: the same named shortcut is not the same chord on every OS
//! (`BrowserBack` is ⌘\[ on macOS, Alt+Left on Linux, and a dedicated
//! virtual key with no modifier on Windows), so each backend owns its own
//! lookup table from these enums to its platform's key/API. The
//! exhaustiveness check on those enums is what keeps all three backends
//! honest when a variant is added — a backend that forgets a case fails to
//! compile rather than silently no-op-ing.

use super::action::{Action, WorkflowStep};
use super::key_combo::KeyCombo;

/// What firing an [`Action`] should do, independent of platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effect<'a> {
    /// Suppress the input entirely: no OS event at all.
    None,
    /// Synthesise a physical mouse button click.
    Click(MouseButton),
    /// Fire a named shortcut.
    Shortcut(Shortcut),
    /// Press an already-resolved keyboard chord.
    Key(&'a KeyCombo),
    /// A user-recorded chord whose output is held by a lifecycle-aware
    /// runtime. A one-shot executor treats this as [`Effect::Key`] so direct
    /// dispatch remains balanced when no matching release can arrive.
    ///
    /// [`Action::HoldShortcut`] and [`Action::TapKeyHoldingModifiers`] both
    /// degrade to the same balanced chord tap here, so which keys are held lives
    /// in [`Action::held_chord`] rather than in this IR.
    HeldKey(&'a KeyCombo),
    /// Synthesise one scroll tick; each backend applies its own tick magnitude.
    Scroll(ScrollDirection),
    /// Fire a media/volume key.
    Media(MediaKey),
    /// A window-manager or power action with no shared cross-platform chord.
    Native(NativeAction),
    /// A power-user scripting escape hatch.
    Script(Script<'a>),
    /// Type this text via unicode input.
    Text(&'a str),
    /// Handled entirely by the agent/hook layer, or by the mouse itself: the
    /// firmware functions only a mouse's onboard flash runs. The injector logs
    /// and does nothing.
    ///
    /// [`Action::OpenApplication`] is included here even though
    /// `openlogi_inject::execute` does open it: that happens in the
    /// platform-independent dispatcher *before* a backend ever sees the action.
    ///
    /// [`Action::HoldModifier`] is here because the agent holds its modifiers
    /// for the lifetime of the press (`openlogi_inject::press_hold_modifier`),
    /// so a one-shot dispatch has nothing to post.
    AgentSide,
}

/// One of the four axis-aligned scroll actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScrollDirection {
    /// Scroll vertically upward.
    Up,
    /// Scroll vertically downward.
    Down,
    /// Scroll horizontally leftward.
    Left,
    /// Scroll horizontally rightward.
    Right,
}

impl ScrollDirection {
    /// Return horizontal and vertical components for the backend's distance.
    #[must_use]
    pub const fn components(self, distance: i32) -> (i32, i32) {
        match self {
            Self::Up => (0, distance),
            Self::Down => (0, -distance),
            Self::Left => (-distance, 0),
            Self::Right => (distance, 0),
        }
    }
}

/// A physical mouse button an [`Effect::Click`] should press.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MouseButton {
    /// Primary button.
    Left,
    /// Secondary button.
    Right,
    /// Wheel-click button.
    Middle,
    /// Extra "back" side button (button 4).
    Back,
    /// Extra "forward" side button (button 5).
    Forward,
    /// Extra button 6.
    Button6,
    /// Extra button 7.
    Button7,
    /// Extra button 8.
    Button8,
    /// Extra button 9.
    Button9,
}

/// A named shortcut whose chord is the same *concept* on every OS but not
/// the same keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, strum::VariantArray)]
pub enum Shortcut {
    /// Copy the selection.
    Copy,
    /// Paste from the clipboard.
    Paste,
    /// Cut the selection.
    Cut,
    /// Undo the last action.
    Undo,
    /// Redo the last undone action.
    Redo,
    /// Select all content.
    SelectAll,
    /// Open find/search.
    Find,
    /// Save the current document.
    Save,
    /// Navigate backward in browser history.
    BrowserBack,
    /// Navigate forward in browser history.
    BrowserForward,
    /// Open a new tab.
    NewTab,
    /// Close the current tab.
    CloseTab,
    /// Reopen the last closed tab.
    ReopenTab,
    /// Switch to the next tab.
    NextTab,
    /// Switch to the previous tab.
    PrevTab,
    /// Reload the current page.
    ReloadPage,
}

impl Shortcut {
    /// Every named shortcut, derived from the enum so it cannot go stale the way
    /// a hand-written array literal could.
    pub const ALL: &'static [Shortcut] = <Shortcut as strum::VariantArray>::VARIANTS;
}

/// Every backend reaches these through a dedicated OS mechanism — NX
/// system-defined keys on macOS, MPRIS/XF86 keys on Linux, dedicated media
/// virtual keys on Windows — rather than an ordinary keyboard chord.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MediaKey {
    /// Toggle play/pause.
    PlayPause,
    /// Skip to the next track.
    NextTrack,
    /// Go back to the previous track.
    PrevTrack,
    /// Increase system volume.
    VolumeUp,
    /// Decrease system volume.
    VolumeDown,
    /// Toggle system mute.
    Mute,
    /// Toggle the default microphone mute.
    MicrophoneMute,
}

/// A window-manager or power action with no shared cross-platform chord; a
/// debug-logged no-op where the OS has no equivalent at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NativeAction {
    /// Show all windows across spaces (macOS Mission Control).
    MissionControl,
    /// Show all windows of the frontmost app (macOS App Exposé).
    AppExpose,
    /// Switch to the previous desktop/space.
    PreviousDesktop,
    /// Switch to the next desktop/space.
    NextDesktop,
    /// Hide all windows to reveal the desktop.
    ShowDesktop,
    /// Open the application launcher.
    LaunchpadShow,
    /// Lock the screen.
    LockScreen,
    /// Capture a full-screen screenshot.
    Screenshot,
    /// Capture a selected screen region.
    CaptureRegion,
    /// Put the computer to sleep.
    Sleep,
}

/// A power-user scripting escape hatch, borrowed from its [`Action`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Script<'a> {
    /// Run an AppleScript source string. macOS-only; other backends warn.
    AppleScript(&'a str),
    /// Run a shell command string.
    ShellCommand(&'a str),
    /// Run an ordered sequence of workflow steps.
    Workflow(&'a [WorkflowStep]),
}

impl Action {
    /// Classify this action into the platform-neutral [`Effect`] IR.
    #[must_use]
    pub fn effect(&self) -> Effect<'_> {
        match self {
            Action::None => Effect::None,

            Action::LeftClick => Effect::Click(MouseButton::Left),
            Action::RightClick => Effect::Click(MouseButton::Right),
            Action::MiddleClick => Effect::Click(MouseButton::Middle),
            Action::MouseBack => Effect::Click(MouseButton::Back),
            Action::MouseForward => Effect::Click(MouseButton::Forward),
            Action::MouseButton6 => Effect::Click(MouseButton::Button6),
            Action::MouseButton7 => Effect::Click(MouseButton::Button7),
            Action::MouseButton8 => Effect::Click(MouseButton::Button8),
            Action::MouseButton9 => Effect::Click(MouseButton::Button9),

            Action::Copy => Effect::Shortcut(Shortcut::Copy),
            Action::Paste => Effect::Shortcut(Shortcut::Paste),
            Action::Cut => Effect::Shortcut(Shortcut::Cut),
            Action::Undo => Effect::Shortcut(Shortcut::Undo),
            Action::Redo => Effect::Shortcut(Shortcut::Redo),
            Action::SelectAll => Effect::Shortcut(Shortcut::SelectAll),
            Action::Find => Effect::Shortcut(Shortcut::Find),
            Action::Save => Effect::Shortcut(Shortcut::Save),

            Action::BrowserBack => Effect::Shortcut(Shortcut::BrowserBack),
            Action::BrowserForward => Effect::Shortcut(Shortcut::BrowserForward),
            Action::NewTab => Effect::Shortcut(Shortcut::NewTab),
            Action::CloseTab => Effect::Shortcut(Shortcut::CloseTab),
            Action::ReopenTab => Effect::Shortcut(Shortcut::ReopenTab),
            Action::NextTab => Effect::Shortcut(Shortcut::NextTab),
            Action::PrevTab => Effect::Shortcut(Shortcut::PrevTab),
            Action::ReloadPage => Effect::Shortcut(Shortcut::ReloadPage),

            Action::MissionControl => Effect::Native(NativeAction::MissionControl),
            Action::AppExpose => Effect::Native(NativeAction::AppExpose),
            Action::PreviousDesktop => Effect::Native(NativeAction::PreviousDesktop),
            Action::NextDesktop => Effect::Native(NativeAction::NextDesktop),
            Action::ShowDesktop => Effect::Native(NativeAction::ShowDesktop),
            Action::LaunchpadShow => Effect::Native(NativeAction::LaunchpadShow),

            Action::LockScreen => Effect::Native(NativeAction::LockScreen),
            Action::Screenshot => Effect::Native(NativeAction::Screenshot),
            Action::CaptureRegion => Effect::Native(NativeAction::CaptureRegion),
            Action::Sleep => Effect::Native(NativeAction::Sleep),

            Action::PlayPause => Effect::Media(MediaKey::PlayPause),
            Action::NextTrack => Effect::Media(MediaKey::NextTrack),
            Action::PrevTrack => Effect::Media(MediaKey::PrevTrack),
            Action::VolumeUp => Effect::Media(MediaKey::VolumeUp),
            Action::VolumeDown => Effect::Media(MediaKey::VolumeDown),
            Action::MuteVolume => Effect::Media(MediaKey::Mute),
            Action::MuteMicrophone => Effect::Media(MediaKey::MicrophoneMute),

            Action::CycleDpiPresets
            | Action::NextDpiPreset
            | Action::PreviousDpiPreset
            | Action::DpiShift
            | Action::GShift
            | Action::SetDpiPreset(_)
            | Action::ToggleSmartShift
            | Action::TogglePrecisionMode
            | Action::EasySwitchChannel1
            | Action::EasySwitchChannel2
            | Action::EasySwitchChannel3
            | Action::ShowActionsRing
            | Action::PreviousKeypadPage
            | Action::NextKeypadPage
            | Action::OpenApplication(_)
            | Action::HoldModifier(_)
            // Firmware functions of a mouse whose onboard flash holds its
            // bindings: the mouse runs them and the injector has nothing to
            // send. Classed with the agent-side actions so a binding of one
            // on another device stays the injector's logged no-op.
            | Action::ShowBatteryLevel
            | Action::NextOnboardProfile
            | Action::PreviousOnboardProfile
            | Action::CycleOnboardProfiles
            | Action::MouseButton(_) => Effect::AgentSide,

            Action::ScrollUp => Effect::Scroll(ScrollDirection::Up),
            Action::ScrollDown => Effect::Scroll(ScrollDirection::Down),
            Action::HorizontalScrollLeft => Effect::Scroll(ScrollDirection::Left),
            Action::HorizontalScrollRight => Effect::Scroll(ScrollDirection::Right),

            Action::CustomShortcut(combo) => Effect::Key(combo),
            Action::HoldShortcut(combo) | Action::TapKeyHoldingModifiers(combo) => {
                Effect::HeldKey(combo)
            }

            Action::TypeText(text) => Effect::Text(text),
            Action::RunAppleScript(src) => Effect::Script(Script::AppleScript(src)),
            Action::RunShellCommand(cmd) => Effect::Script(Script::ShellCommand(cmd)),
            Action::Workflow(steps) => Effect::Script(Script::Workflow(steps)),
        }
    }
}
