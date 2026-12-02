//! One button that starts an application's dictation and ends it from any
//! window.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use openlogi_core::binding::Action;
use openlogi_core::config::{DictationApp, DictationToggle};
use openlogi_hook::PointerTarget;
use tracing::{info, warn};

use super::button::PressControl;

/// The configured toggle, published by the orchestrator and read per press.
pub type SharedDictationToggle = Arc<RwLock<Option<DictationToggle>>>;

/// What the microphone and the windows look like to a toggle press.
trait Desktop {
    /// Lower-case executable names of the recording applications.
    fn recording(&mut self) -> Option<Vec<String>>;
    fn foreground_window_of(&mut self, exe: &str) -> Option<PointerTarget>;
    fn top_window_of(&mut self, exe: &str) -> Option<PointerTarget>;
    fn focus(&mut self, window: PointerTarget) -> bool;
    fn send(&mut self, app: &DictationApp);
}

struct Native;

impl Desktop for Native {
    fn recording(&mut self) -> Option<Vec<String>> {
        openlogi_hook::recording_applications()
    }

    fn foreground_window_of(&mut self, exe: &str) -> Option<PointerTarget> {
        openlogi_hook::foreground_window_of(exe)
    }

    fn top_window_of(&mut self, exe: &str) -> Option<PointerTarget> {
        openlogi_hook::top_window_of(exe)
    }

    fn focus(&mut self, window: PointerTarget) -> bool {
        openlogi_hook::pointer_target_is_focused(window) || openlogi_hook::focus_window(window)
    }

    fn send(&mut self, app: &DictationApp) {
        openlogi_inject::execute(&Action::CustomShortcut(app.shortcut.clone()));
    }
}

/// Decides what a press of the toggle button does. The microphone says
/// whether dictation runs, so ending it by keyboard, or the application
/// ending it alone, leaves nothing stale here. Only the window dictation
/// started in is remembered.
pub(super) struct DictationToggles {
    config: SharedDictationToggle,
    started_in: HashMap<String, PointerTarget>,
}

impl DictationToggles {
    pub(super) fn new(config: SharedDictationToggle) -> Self {
        Self {
            config,
            started_in: HashMap::new(),
        }
    }

    /// End the dictation that is running, if `action` on `control` is a
    /// toggle press and one runs. `false` leaves the press to run as bound.
    pub(super) fn stop(&mut self, control: &PressControl, action: &Action) -> bool {
        self.stop_on(&mut Native, control, action)
    }

    /// Remember the window a toggle press started dictation in.
    pub(super) fn started(&mut self, control: &PressControl, action: &Action) {
        self.started_on(&mut Native, control, action);
    }

    fn toggle_for(&self, control: &PressControl, action: &Action) -> Option<DictationToggle> {
        let (PressControl::Button(button), Action::CustomShortcut(combo)) = (control, action)
        else {
            return None;
        };
        self.config
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .filter(|toggle| {
                toggle.enabled
                    && toggle.button == *button
                    && toggle.apps.iter().any(|app| app.shortcut == *combo)
            })
            .cloned()
    }

    fn stop_on(
        &mut self,
        desktop: &mut impl Desktop,
        control: &PressControl,
        action: &Action,
    ) -> bool {
        let Some(toggle) = self.toggle_for(control, action) else {
            return false;
        };
        let Some(recording) = desktop.recording() else {
            return false;
        };
        let Some(app) = toggle
            .apps
            .iter()
            .find(|app| recording.contains(&app.exe.to_lowercase()))
        else {
            return false;
        };
        let exe = app.exe.to_lowercase();
        if app.focus {
            let started_in = self.started_in.remove(&exe);
            let focused = started_in.is_some_and(|window| desktop.focus(window))
                || desktop
                    .top_window_of(&exe)
                    .is_some_and(|window| desktop.focus(window));
            if !focused {
                warn!(%exe, "dictation is running but its window cannot be activated — press ignored");
                return true;
            }
        }
        info!(%exe, "dictation is running → ending it");
        desktop.send(app);
        true
    }

    fn started_on(&mut self, desktop: &mut impl Desktop, control: &PressControl, action: &Action) {
        let Some(toggle) = self.toggle_for(control, action) else {
            return;
        };
        for app in toggle.apps.iter().filter(|app| app.focus) {
            let exe = app.exe.to_lowercase();
            if let Some(window) = desktop.foreground_window_of(&exe) {
                self.started_in.insert(exe, window);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::ButtonId;

    use super::*;

    const FIRST: PointerTarget = PointerTarget::Window {
        process_id: 41,
        window_id: 7,
    };
    const SECOND: PointerTarget = PointerTarget::Window {
        process_id: 41,
        window_id: 9,
    };

    #[derive(Default)]
    struct Fake {
        recording: Option<Vec<String>>,
        foreground: Option<PointerTarget>,
        top: Option<PointerTarget>,
        refuses_focus: Vec<PointerTarget>,
        focused: Vec<PointerTarget>,
        sent: Vec<String>,
    }

    impl Desktop for Fake {
        fn recording(&mut self) -> Option<Vec<String>> {
            self.recording.clone()
        }

        fn foreground_window_of(&mut self, exe: &str) -> Option<PointerTarget> {
            self.foreground.filter(|_| exe == "claude.exe")
        }

        fn top_window_of(&mut self, exe: &str) -> Option<PointerTarget> {
            self.top.filter(|_| exe == "claude.exe")
        }

        fn focus(&mut self, window: PointerTarget) -> bool {
            self.focused.push(window);
            !self.refuses_focus.contains(&window)
        }

        fn send(&mut self, app: &DictationApp) {
            self.sent.push(app.exe.clone());
        }
    }

    fn shortcut(chord: &str) -> Action {
        Action::CustomShortcut(chord.parse().expect("valid shortcut"))
    }

    fn haptic() -> PressControl {
        PressControl::Button(ButtonId::HapticPanel)
    }

    fn app(exe: &str, chord: &str, focus: bool) -> DictationApp {
        DictationApp {
            exe: exe.to_owned(),
            shortcut: chord.parse().expect("valid shortcut"),
            focus,
        }
    }

    fn toggles() -> DictationToggles {
        DictationToggles::new(Arc::new(RwLock::new(Some(DictationToggle {
            enabled: true,
            button: ButtonId::HapticPanel,
            apps: vec![
                app("Claude.exe", "Ctrl+D", true),
                app("handy.exe", "Ctrl+Space", false),
            ],
            previous: Vec::new(),
        }))))
    }

    fn recording(exe: &str) -> Fake {
        Fake {
            recording: Some(vec![exe.to_owned()]),
            ..Fake::default()
        }
    }

    #[test]
    fn nothing_listed_recording_runs_the_press_as_bound() {
        for recording in [None, Some(vec![]), Some(vec!["ms-teams.exe".to_owned()])] {
            let mut desktop = Fake {
                recording,
                ..Fake::default()
            };
            assert!(!toggles().stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+D")));
            assert!(desktop.sent.is_empty());
        }
    }

    #[test]
    fn a_global_dictation_ends_from_any_window_without_changing_focus() {
        for pressed in ["Ctrl+D", "Ctrl+Space"] {
            let mut desktop = recording("handy.exe");
            assert!(toggles().stop_on(&mut desktop, &haptic(), &shortcut(pressed)));
            assert_eq!(desktop.sent, ["handy.exe"]);
            assert!(desktop.focused.is_empty());
        }
    }

    #[test]
    fn a_window_dictation_ends_in_the_window_it_started_in() {
        let mut toggles = toggles();
        let mut desktop = Fake {
            foreground: Some(FIRST),
            ..Fake::default()
        };
        toggles.started_on(&mut desktop, &haptic(), &shortcut("Ctrl+D"));
        let mut desktop = Fake {
            top: Some(SECOND),
            ..recording("claude.exe")
        };
        assert!(toggles.stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+Space")));
        assert_eq!(desktop.focused, [FIRST]);
        assert_eq!(desktop.sent, ["Claude.exe"]);
    }

    #[test]
    fn a_closed_or_unknown_start_window_falls_back_to_the_topmost_one() {
        let mut remembered = toggles();
        remembered.started_in.insert("claude.exe".into(), FIRST);
        for mut toggles in [remembered, toggles()] {
            let mut desktop = Fake {
                top: Some(SECOND),
                refuses_focus: vec![FIRST],
                ..recording("claude.exe")
            };
            assert!(toggles.stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+Space")));
            assert_eq!(desktop.focused.last(), Some(&SECOND));
            assert_eq!(desktop.sent, ["Claude.exe"]);
        }
    }

    #[test]
    fn an_unreachable_window_neither_gets_the_shortcut_nor_starts_another_dictation() {
        let mut desktop = Fake {
            top: Some(SECOND),
            refuses_focus: vec![SECOND],
            ..recording("claude.exe")
        };
        assert!(toggles().stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+Space")));
        assert!(desktop.sent.is_empty());
    }

    #[test]
    fn other_buttons_and_actions_are_left_alone() {
        for (control, action) in [
            (PressControl::Button(ButtonId::Back), shortcut("Ctrl+D")),
            (PressControl::Key(1), shortcut("Ctrl+D")),
            (haptic(), shortcut("Ctrl+Home")),
            (haptic(), Action::Copy),
        ] {
            let mut desktop = recording("handy.exe");
            assert!(!toggles().stop_on(&mut desktop, &control, &action));
        }
        let switched_off = toggles();
        if let Some(toggle) = switched_off.config.write().unwrap().as_mut() {
            toggle.enabled = false;
        }
        for mut off in [DictationToggles::new(Arc::default()), switched_off] {
            let mut desktop = recording("handy.exe");
            assert!(!off.stop_on(&mut desktop, &haptic(), &shortcut("Ctrl+Space")));
        }
    }
}
