//! Editing the dictation toggle together with the bindings it owns.
//!
//! The toggle's button runs each application's shortcut: one that only its own
//! focused window hears is bound in that application's profile, a global one
//! in the default profile. A binding the toggle replaces is remembered in
//! [`DictationToggle::previous`] and put back once the toggle lets go of it.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{Config, DictationApp, DictationToggle};
use crate::binding::{Action, Binding, ButtonId};

/// A binding the dictation toggle replaced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DictationPrevious {
    /// The [`DictationApp::exe`] whose shortcut replaced it.
    pub exe: String,
    /// The device the binding is on.
    pub device: String,
    /// The application profile it is in; `None` is the default profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// What was bound there; `None` when the button inherited its binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<Binding>,
}

/// Why a dictation toggle cannot be saved. Each names the application that is
/// already there.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DictationError {
    /// The same application is listed twice.
    #[error("{0} is listed twice")]
    DuplicateApp(String),
    /// Two applications share one shortcut.
    #[error("the shortcut is already used by {0}")]
    DuplicateShortcut(String),
    /// Two applications would start from the default profile.
    #[error("{0} already starts from every other application")]
    SecondGlobal(String),
}

/// A binding a dictation toggle edit would replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictationConflict {
    /// The application profile it is in; `None` is the default profile.
    pub profile: Option<String>,
    /// What is bound there.
    pub binding: Binding,
    /// What would replace it.
    pub replacement: Action,
}

impl DictationToggle {
    /// Check the rules between applications.
    ///
    /// # Errors
    /// The first rule two of the applications break.
    pub fn validate(&self) -> Result<(), DictationError> {
        for (index, app) in self.apps.iter().enumerate() {
            for earlier in &self.apps[..index] {
                let other = || earlier.exe.clone();
                if earlier.exe.eq_ignore_ascii_case(&app.exe) {
                    return Err(DictationError::DuplicateApp(other()));
                }
                if earlier.shortcut == app.shortcut {
                    return Err(DictationError::DuplicateShortcut(other()));
                }
                if !earlier.focus && !app.focus {
                    return Err(DictationError::SecondGlobal(other()));
                }
            }
        }
        Ok(())
    }

    fn app(&self, exe: &str) -> Option<&DictationApp> {
        self.apps
            .iter()
            .find(|app| app.exe.eq_ignore_ascii_case(exe))
    }

    /// Whether `next` keeps `app` on the same button and in the same profile.
    fn keeps(&self, app: &DictationApp, next: &Self) -> bool {
        self.button == next.button
            && next
                .app(&app.exe)
                .is_some_and(|other| other.focus == app.focus)
    }
}

fn shortcut(app: &DictationApp) -> Binding {
    Binding::Single(Action::CustomShortcut(app.shortcut.clone()))
}

impl Config {
    /// The profile on `device` that starts `app`'s dictation.
    fn dictation_profile(&self, device: &str, app: &DictationApp) -> Option<String> {
        app.focus.then(|| {
            let exe = app.exe.to_lowercase();
            self.app_profile_for(device, &format!("\\{exe}"))
                .map_or_else(|| format!("exe:{exe}"), str::to_owned)
        })
    }

    fn profile_binding(
        &self,
        device: &str,
        profile: Option<&str>,
        button: ButtonId,
    ) -> Option<Binding> {
        let device = self.devices.get(device)?;
        match profile {
            Some(profile) => device
                .per_app_bindings
                .get(profile)?
                .get(&button)
                .cloned()
                .map(Binding::Single),
            None => device.bindings.get(&button).cloned(),
        }
    }

    fn set_profile_binding(
        &mut self,
        device: &str,
        profile: Option<&str>,
        button: ButtonId,
        binding: Option<Binding>,
    ) {
        match (profile, binding) {
            (Some(profile), binding) => {
                let action = binding.map(|binding| binding.click_action());
                self.set_per_app_binding(device, profile, button, action);
            }
            (None, Some(binding)) => self.set_binding(device, button, binding),
            (None, None) => {
                if let Some(device) = self.devices.get_mut(device) {
                    device.bindings.remove(&button);
                }
            }
        }
    }

    /// The bindings on `device` that [`Self::set_dictation_toggle`] would
    /// replace and that the user, not the toggle, put there.
    #[must_use]
    pub fn dictation_conflicts(
        &self,
        device: &str,
        next: &DictationToggle,
    ) -> Vec<DictationConflict> {
        let current = self.app_settings.dictation_toggle.as_ref();
        next.apps
            .iter()
            .filter(|app| {
                !current.is_some_and(|current| {
                    current
                        .app(&app.exe)
                        .is_some_and(|old| current.keeps(old, next))
                })
            })
            .filter_map(|app| {
                let profile = self.dictation_profile(device, app);
                let binding = self.profile_binding(device, profile.as_deref(), next.button)?;
                let own = current.is_some_and(|current| {
                    current.button == next.button
                        && current.apps.iter().any(|old| shortcut(old) == binding)
                });
                (!own && binding != shortcut(app)).then(|| DictationConflict {
                    profile,
                    binding,
                    replacement: Action::CustomShortcut(app.shortcut.clone()),
                })
            })
            .collect()
    }

    /// Replace the dictation toggle and bring the bindings along: an
    /// application it no longer starts gets its old binding back, a changed
    /// shortcut is replaced wherever the button runs it, and a new application
    /// is bound on `device` and on every device the toggle already bound.
    /// `next.previous` is ignored.
    pub fn set_dictation_toggle(&mut self, device: &str, mut next: DictationToggle) {
        next.previous.clear();
        let old = self.app_settings.dictation_toggle.take();
        let mut devices = vec![device.to_owned()];
        if let Some(old) = &old {
            for previous in &old.previous {
                if self.devices.contains_key(&previous.device)
                    && !devices.contains(&previous.device)
                {
                    devices.push(previous.device.clone());
                }
            }
            for app in &old.apps {
                let replaced = old.previous.iter().filter(|previous| {
                    previous.exe.eq_ignore_ascii_case(&app.exe)
                        && self.devices.contains_key(&previous.device)
                });
                let replaced: Vec<_> = replaced.cloned().collect();
                if old.keeps(app, &next) {
                    next.previous.extend(replaced);
                    if let Some(new) = next.app(&app.exe).cloned()
                        && new.shortcut != app.shortcut
                    {
                        for device in &devices {
                            self.replace_dictation_shortcut(device, old.button, app, &new);
                        }
                    }
                    continue;
                }
                for previous in replaced {
                    let profile = previous.profile.as_deref();
                    // A binding the user changed since is theirs.
                    if self.profile_binding(&previous.device, profile, old.button)
                        == Some(shortcut(app))
                    {
                        self.set_profile_binding(
                            &previous.device,
                            profile,
                            old.button,
                            previous.binding.clone(),
                        );
                    }
                }
            }
        }
        for app in &next.apps {
            let kept = old
                .as_ref()
                .is_some_and(|old| old.app(&app.exe).is_some_and(|was| old.keeps(was, &next)));
            if kept {
                continue;
            }
            for device in &devices {
                let profile = self.dictation_profile(device, app);
                let binding = self.profile_binding(device, profile.as_deref(), next.button);
                if binding == Some(shortcut(app)) {
                    continue;
                }
                next.previous.push(DictationPrevious {
                    exe: app.exe.clone(),
                    device: device.clone(),
                    profile: profile.clone(),
                    binding,
                });
                self.set_profile_binding(
                    device,
                    profile.as_deref(),
                    next.button,
                    Some(shortcut(app)),
                );
            }
        }
        self.app_settings.dictation_toggle = Some(next);
    }

    /// Replace `old`'s shortcut on `button` in every profile of `device`.
    fn replace_dictation_shortcut(
        &mut self,
        device: &str,
        button: ButtonId,
        old: &DictationApp,
        new: &DictationApp,
    ) {
        let profiles: Vec<Option<String>> = self
            .app_profiles(device)
            .map(|profile| Some(profile.to_owned()))
            .chain([None])
            .collect();
        for profile in profiles {
            let profile = profile.as_deref();
            if self.profile_binding(device, profile, button) == Some(shortcut(old)) {
                self.set_profile_binding(device, profile, button, Some(shortcut(new)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUSE: &str = "serial:mouse";
    const HAPTIC: ButtonId = ButtonId::HapticPanel;

    fn key(chord: &str) -> Action {
        Action::CustomShortcut(chord.parse().expect("valid shortcut"))
    }

    fn app(exe: &str, chord: &str, focus: bool) -> DictationApp {
        DictationApp {
            exe: exe.to_owned(),
            shortcut: chord.parse().expect("valid shortcut"),
            focus,
        }
    }

    fn toggle(apps: Vec<DictationApp>) -> DictationToggle {
        DictationToggle {
            enabled: true,
            button: HAPTIC,
            apps,
            previous: Vec::new(),
        }
    }

    fn both() -> DictationToggle {
        toggle(vec![
            app("claude.exe", "Ctrl+D", true),
            app("handy.exe", "Ctrl+Space", false),
        ])
    }

    fn at(config: &Config, profile: Option<&str>, button: ButtonId) -> Option<Action> {
        config
            .profile_binding(MOUSE, profile, button)
            .map(|binding| binding.click_action())
    }

    const CLAUDE: Option<&str> = Some("exe:claude.exe");

    /// A mouse whose button already does something in both profiles.
    fn occupied() -> Config {
        let mut config = Config::default();
        config.set_binding(MOUSE, HAPTIC, Binding::Single(Action::Paste));
        config.set_per_app_binding(MOUSE, "exe:claude.exe", HAPTIC, Some(Action::Copy));
        config
    }

    #[test]
    fn adding_applications_binds_their_profiles_and_removing_restores_them() {
        let mut config = occupied();
        config.set_dictation_toggle(MOUSE, both());
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(key("Ctrl+D")));
        assert_eq!(at(&config, None, HAPTIC), Some(key("Ctrl+Space")));
        config.set_dictation_toggle(MOUSE, toggle(Vec::new()));
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(Action::Copy));
        assert_eq!(at(&config, None, HAPTIC), Some(Action::Paste));
    }

    #[test]
    fn removing_restores_an_inherited_binding_by_dropping_the_override() {
        let mut config = Config::default();
        config.set_dictation_toggle(MOUSE, both());
        config.set_dictation_toggle(MOUSE, toggle(Vec::new()));
        assert_eq!(at(&config, CLAUDE, HAPTIC), None);
        assert_eq!(at(&config, None, HAPTIC), None);
    }

    #[test]
    fn a_whole_gesture_binding_comes_back() {
        let gesture = Binding::Gesture(
            [(crate::binding::GestureDirection::Up, Action::Copy)]
                .into_iter()
                .collect(),
        );
        let mut config = Config::default();
        config.set_binding(MOUSE, HAPTIC, gesture.clone());
        config.set_dictation_toggle(MOUSE, both());
        config.set_dictation_toggle(MOUSE, toggle(Vec::new()));
        assert_eq!(config.stored_bindings(MOUSE).get(&HAPTIC), Some(&gesture));
    }

    #[test]
    fn a_binding_changed_since_is_not_overwritten_by_the_restore() {
        let mut config = occupied();
        config.set_dictation_toggle(MOUSE, both());
        config.set_per_app_binding(MOUSE, "exe:claude.exe", HAPTIC, Some(Action::Undo));
        config.set_dictation_toggle(MOUSE, toggle(Vec::new()));
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(Action::Undo));
    }

    #[test]
    fn a_shortcut_already_bound_is_adopted_and_stays_when_removed() {
        let mut config = Config::default();
        config.set_per_app_binding(MOUSE, "exe:claude.exe", HAPTIC, Some(key("Ctrl+D")));
        config.set_dictation_toggle(MOUSE, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        config.set_dictation_toggle(MOUSE, toggle(Vec::new()));
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(key("Ctrl+D")));
    }

    #[test]
    fn a_changed_shortcut_follows_into_every_profile_and_still_restores() {
        let mut config = occupied();
        config.set_dictation_toggle(MOUSE, both());
        config.set_per_app_binding(MOUSE, "exe:ms-teams.exe", HAPTIC, Some(key("Ctrl+Space")));
        let mut next = both();
        next.apps[1] = app("handy.exe", "Ctrl+Alt+H", false);
        config.set_dictation_toggle(MOUSE, next);
        for profile in [None, Some("exe:ms-teams.exe")] {
            assert_eq!(at(&config, profile, HAPTIC), Some(key("Ctrl+Alt+H")));
        }
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(key("Ctrl+D")));
        config.set_dictation_toggle(MOUSE, toggle(Vec::new()));
        assert_eq!(at(&config, None, HAPTIC), Some(Action::Paste));
    }

    #[test]
    fn another_button_takes_the_shortcuts_and_the_old_one_gets_its_own_back() {
        let mut config = occupied();
        config.set_dictation_toggle(MOUSE, both());
        let mut next = both();
        next.button = ButtonId::Forward;
        config.set_dictation_toggle(MOUSE, next);
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(Action::Copy));
        assert_eq!(at(&config, None, HAPTIC), Some(Action::Paste));
        assert_eq!(at(&config, CLAUDE, ButtonId::Forward), Some(key("Ctrl+D")));
        assert_eq!(
            at(&config, None, ButtonId::Forward),
            Some(key("Ctrl+Space"))
        );
    }

    #[test]
    fn changing_where_an_application_starts_moves_its_shortcut() {
        let mut config = occupied();
        config.set_dictation_toggle(MOUSE, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        config.set_dictation_toggle(MOUSE, toggle(vec![app("claude.exe", "Ctrl+D", false)]));
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(Action::Copy));
        assert_eq!(at(&config, None, HAPTIC), Some(key("Ctrl+D")));
    }

    #[test]
    fn only_the_users_own_bindings_conflict() {
        let mut config = occupied();
        let conflicts = config.dictation_conflicts(MOUSE, &both());
        let found: Vec<_> = conflicts
            .iter()
            .map(|conflict| (conflict.profile.as_deref(), conflict.binding.click_action()))
            .collect();
        assert_eq!(found, [(CLAUDE, Action::Copy), (None, Action::Paste)]);

        config.set_dictation_toggle(MOUSE, both());
        assert!(config.dictation_conflicts(MOUSE, &both()).is_empty());
        let mut next = both();
        next.apps[0] = app("claude.exe", "Ctrl+E", true);
        assert!(config.dictation_conflicts(MOUSE, &next).is_empty());
        assert!(
            Config::default()
                .dictation_conflicts(MOUSE, &both())
                .is_empty()
        );
    }

    #[test]
    fn rules_between_applications_name_the_one_already_there() {
        both().validate().expect("valid toggle");
        let first = app("claude.exe", "Ctrl+D", true);
        for (second, error) in [
            (
                app("Claude.exe", "Ctrl+E", true),
                DictationError::DuplicateApp("claude.exe".into()),
            ),
            (
                app("chrome.exe", "Ctrl+D", true),
                DictationError::DuplicateShortcut("claude.exe".into()),
            ),
        ] {
            assert_eq!(toggle(vec![first.clone(), second]).validate(), Err(error));
        }
        assert_eq!(
            toggle(vec![
                app("handy.exe", "Ctrl+Space", false),
                app("other.exe", "Ctrl+E", false)
            ])
            .validate(),
            Err(DictationError::SecondGlobal("handy.exe".into()))
        );
    }

    #[test]
    fn the_remembered_bindings_survive_the_file() {
        let mut config = occupied();
        config.set_dictation_toggle(MOUSE, both());
        let saved = config.app_settings.dictation_toggle.expect("a toggle");
        let body = toml::to_string_pretty(&saved).expect("serialize");
        assert_eq!(toml::from_str::<DictationToggle>(&body), Ok(saved));
    }
}
