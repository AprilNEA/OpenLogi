//! Editing the dictation toggle together with the bindings it owns.
//!
//! The toggle's button runs each application's shortcut: one that only its own
//! focused window hears is bound in every profile the application runs under,
//! a global one in the default profile. A binding the toggle replaces is
//! remembered in [`DictationToggle::previous`] and put back once the toggle
//! lets go of it. [`Config::set_dictation_toggle`] is the one place that
//! decides those writes; [`Config::dictation_conflicts`] asks it on a copy.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{Config, DictationApp, DictationToggle};
use crate::app::{executable_fallback_key, executable_profile_keys};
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
    /// Two applications run under one profile, the second field, so the
    /// button there could start only one of them.
    #[error("{0} already runs under the profile {1}")]
    SharedProfile(String, String),
}

/// A binding the user made that a dictation toggle edit would replace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DictationConflict {
    /// The device the binding is on.
    pub device: String,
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
    /// The profiles on `device` that start `app`'s dictation: the default
    /// profile for a global shortcut, else every profile the application runs
    /// under, and the `exe:` one when only path profiles name it: a path
    /// profile names one installation, and another one runs under `exe:`.
    fn dictation_profiles(&self, device: &str, app: &DictationApp) -> Vec<Option<String>> {
        if !app.focus {
            return vec![None];
        }
        let exe = app.exe.to_ascii_lowercase();
        let keys = executable_profile_keys(self.app_profiles(device), &self.apps, &exe);
        let fallback = executable_fallback_key(&keys, &exe);
        keys.into_iter()
            .map(str::to_owned)
            .chain(fallback)
            .map(Some)
            .collect()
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

    /// The devices a toggle edit on `device` writes: that device, and every
    /// saved device the toggle already bound.
    fn dictation_devices(&self, device: &str) -> Vec<String> {
        let mut devices = vec![device.to_owned()];
        let previous = self
            .app_settings
            .dictation_toggle
            .iter()
            .flat_map(|toggle| &toggle.previous);
        for previous in previous {
            if self.devices.contains_key(&previous.device) && !devices.contains(&previous.device) {
                devices.push(previous.device.clone());
            }
        }
        devices
    }

    /// Check `next` against this config: the rules between its applications,
    /// and that no two of them run under one profile on a device it binds.
    fn validate_dictation(
        &self,
        devices: &[String],
        next: &DictationToggle,
    ) -> Result<(), DictationError> {
        next.validate()?;
        for device in devices {
            let mut taken: Vec<(Option<String>, &str)> = Vec::new();
            for app in &next.apps {
                for profile in self.dictation_profiles(device, app) {
                    if let Some((_, other)) = taken.iter().find(|(slot, _)| *slot == profile) {
                        return Err(DictationError::SharedProfile(
                            (*other).to_owned(),
                            profile.unwrap_or_default(),
                        ));
                    }
                    taken.push((profile, &app.exe));
                }
            }
        }
        Ok(())
    }

    /// The bindings the user made that [`Self::set_dictation_toggle`] would
    /// replace, on every device it writes.
    ///
    /// # Errors
    /// What [`Self::set_dictation_toggle`] refuses.
    pub fn dictation_conflicts(
        &self,
        device: &str,
        next: &DictationToggle,
    ) -> Result<Vec<DictationConflict>, DictationError> {
        self.clone().set_dictation_toggle(device, next.clone())
    }

    /// Replace the dictation toggle and bring the bindings along: an
    /// application it no longer starts gets its old binding back, a changed
    /// shortcut is replaced wherever the button runs it, and a new application
    /// is bound on `device` and on every device the toggle already bound.
    /// `next.previous` is ignored. Answers the bindings the user made that it
    /// replaced, which [`Self::dictation_conflicts`] asks about first.
    ///
    /// # Errors
    /// A rule `next` breaks; nothing changes then.
    pub fn set_dictation_toggle(
        &mut self,
        device: &str,
        mut next: DictationToggle,
    ) -> Result<Vec<DictationConflict>, DictationError> {
        let devices = self.dictation_devices(device);
        self.validate_dictation(&devices, &next)?;
        next.previous.clear();
        let old = self.app_settings.dictation_toggle.take();
        if let Some(old) = &old {
            self.let_go_of_dictation(old, &mut next, &devices);
        }
        let mut writes = Vec::new();
        for app in &next.apps {
            let kept = old
                .as_ref()
                .is_some_and(|old| old.app(&app.exe).is_some_and(|was| old.keeps(was, &next)));
            for device in &devices {
                // A kept application is already bound where it replaced
                // something; a device it has not reached yet still needs it.
                let bound = next.previous.iter().any(|previous| {
                    previous.exe.eq_ignore_ascii_case(&app.exe) && previous.device == *device
                });
                if kept && bound {
                    continue;
                }
                for profile in self.dictation_profiles(device, app) {
                    writes.push((device.clone(), profile, app.clone()));
                }
            }
        }
        let own = |binding: &Binding| {
            old.as_ref().is_some_and(|old| {
                old.button == next.button && old.apps.iter().any(|app| shortcut(app) == *binding)
            })
        };
        let mut conflicts = Vec::new();
        for (device, profile, app) in writes {
            let binding = self.profile_binding(&device, profile.as_deref(), next.button);
            if binding == Some(shortcut(&app)) {
                continue;
            }
            if let Some(binding) = binding.as_ref().filter(|binding| !own(binding)) {
                conflicts.push(DictationConflict {
                    device: device.clone(),
                    profile: profile.clone(),
                    binding: binding.clone(),
                    replacement: Action::CustomShortcut(app.shortcut.clone()),
                });
            }
            self.set_profile_binding(
                &device,
                profile.as_deref(),
                next.button,
                Some(shortcut(&app)),
            );
            next.previous.push(DictationPrevious {
                exe: app.exe,
                device,
                profile,
                binding,
            });
        }
        self.app_settings.dictation_toggle = Some(next);
        Ok(conflicts)
    }

    /// Put back what `old` replaced for each application `next` drops or
    /// moves, and carry the rest into `next`. A kept application whose
    /// shortcut changed gets the new one wherever the button ran the old one.
    fn let_go_of_dictation(
        &mut self,
        old: &DictationToggle,
        next: &mut DictationToggle,
        devices: &[String],
    ) {
        for app in &old.apps {
            let replaced: Vec<_> = old
                .previous
                .iter()
                .filter(|previous| {
                    previous.exe.eq_ignore_ascii_case(&app.exe)
                        && self.devices.contains_key(&previous.device)
                })
                .cloned()
                .collect();
            if old.keeps(app, next) {
                next.previous.extend(replaced);
                if let Some(new) = next.app(&app.exe).cloned()
                    && new.shortcut != app.shortcut
                {
                    for device in devices {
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
    use crate::app::AppPlatform;

    const MOUSE: &str = "serial:mouse";
    const HAPTIC: ButtonId = ButtonId::HapticPanel;
    const CLAUDE: Option<&str> = Some("exe:claude.exe");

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

    fn set(config: &mut Config, next: DictationToggle) {
        config
            .set_dictation_toggle(MOUSE, next)
            .expect("a valid toggle");
    }

    fn at(config: &Config, profile: Option<&str>, button: ButtonId) -> Option<Action> {
        config
            .profile_binding(MOUSE, profile, button)
            .map(|binding| binding.click_action())
    }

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
        set(&mut config, both());
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(key("Ctrl+D")));
        assert_eq!(at(&config, None, HAPTIC), Some(key("Ctrl+Space")));
        set(&mut config, toggle(Vec::new()));
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(Action::Copy));
        assert_eq!(at(&config, None, HAPTIC), Some(Action::Paste));
    }

    #[test]
    fn removing_restores_an_inherited_binding_by_dropping_the_override() {
        let mut config = Config::default();
        set(&mut config, both());
        set(&mut config, toggle(Vec::new()));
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
        set(&mut config, both());
        set(&mut config, toggle(Vec::new()));
        assert_eq!(config.stored_bindings(MOUSE).get(&HAPTIC), Some(&gesture));
    }

    #[test]
    fn a_binding_changed_since_is_not_overwritten_by_the_restore() {
        let mut config = occupied();
        set(&mut config, both());
        config.set_per_app_binding(MOUSE, "exe:claude.exe", HAPTIC, Some(Action::Undo));
        set(&mut config, toggle(Vec::new()));
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(Action::Undo));
    }

    #[test]
    fn a_shortcut_already_bound_is_adopted_and_stays_when_removed() {
        let mut config = Config::default();
        config.set_per_app_binding(MOUSE, "exe:claude.exe", HAPTIC, Some(key("Ctrl+D")));
        set(&mut config, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        set(&mut config, toggle(Vec::new()));
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(key("Ctrl+D")));
    }

    #[test]
    fn a_changed_shortcut_follows_into_every_profile_and_still_restores() {
        let mut config = occupied();
        set(&mut config, both());
        config.set_per_app_binding(MOUSE, "exe:ms-teams.exe", HAPTIC, Some(key("Ctrl+Space")));
        let mut next = both();
        next.apps[1] = app("handy.exe", "Ctrl+Alt+H", false);
        set(&mut config, next);
        for profile in [None, Some("exe:ms-teams.exe")] {
            assert_eq!(at(&config, profile, HAPTIC), Some(key("Ctrl+Alt+H")));
        }
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(key("Ctrl+D")));
        set(&mut config, toggle(Vec::new()));
        assert_eq!(at(&config, None, HAPTIC), Some(Action::Paste));
    }

    #[test]
    fn another_button_takes_the_shortcuts_and_the_old_one_gets_its_own_back() {
        let mut config = occupied();
        set(&mut config, both());
        let mut next = both();
        next.button = ButtonId::Forward;
        set(&mut config, next);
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
        set(&mut config, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        set(
            &mut config,
            toggle(vec![app("claude.exe", "Ctrl+D", false)]),
        );
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(Action::Copy));
        assert_eq!(at(&config, None, HAPTIC), Some(key("Ctrl+D")));
    }

    #[test]
    fn every_profile_the_application_runs_under_is_bound_and_restored() {
        let path = r"c:\apps\claude.exe";
        let mut config = Config::default();
        config.set_per_app_binding(MOUSE, path, HAPTIC, Some(Action::Copy));
        set(&mut config, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        assert_eq!(at(&config, Some(path), HAPTIC), Some(key("Ctrl+D")));
        assert_eq!(
            at(&config, CLAUDE, HAPTIC),
            Some(key("Ctrl+D")),
            "the exe: profile follows the application from any directory"
        );
        set(&mut config, toggle(Vec::new()));
        assert_eq!(at(&config, Some(path), HAPTIC), Some(Action::Copy));
        assert_eq!(at(&config, CLAUDE, HAPTIC), None);
    }

    #[test]
    fn dictation_other_install_path_boundary() {
        // A profile names an older installation; the current one runs from
        // another directory, under the `exe:` profile.
        let old_install = r"c:\users\me\appdata\local\anthropicclaude\app-1.0\claude.exe";
        let mut config = Config::default();
        config.set_per_app_binding(MOUSE, old_install, HAPTIC, Some(Action::Undo));
        set(&mut config, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        assert_eq!(at(&config, Some(old_install), HAPTIC), Some(key("Ctrl+D")));
        assert_eq!(
            at(&config, CLAUDE, HAPTIC),
            Some(key("Ctrl+D")),
            "the current installation starts dictation too"
        );
        set(&mut config, toggle(Vec::new()));
        assert_eq!(at(&config, Some(old_install), HAPTIC), Some(Action::Undo));
        assert_eq!(at(&config, CLAUDE, HAPTIC), None);
    }

    /// `claude.exe` as each platform's foreground application identifier:
    /// macOS and Linux report the path it runs from, Windows a lower-cased
    /// path in any directory, which the alias names by `exe:` file name.
    const MACOS_CLAUDE: &str = "/Applications/Claude.app/Contents/MacOS/claude.exe";
    const LINUX_CLAUDE: &str = "/opt/claude/claude.exe";
    const WINDOWS_CLAUDE: &str = r"c:\apps\claude.exe";

    #[test]
    fn dictation_alias_other_buttons_boundary() {
        // The alias names the application on every platform, and its profile
        // binds another button too.
        let mut config: Config = toml::from_str(&format!(
            "schema_version = 9\n[apps.claude]\nmacos = [{MACOS_CLAUDE:?}]\nlinux = [{LINUX_CLAUDE:?}]\nwindows = [\"exe:claude.exe\"]\n"
        ))
        .expect("an alias");
        config.set_per_app_binding(MOUSE, "app:claude", ButtonId::Forward, Some(Action::Copy));
        config.set_per_app_binding(MOUSE, "app:claude", HAPTIC, Some(Action::Undo));
        let foreground = match AppPlatform::CURRENT {
            AppPlatform::MacOs => MACOS_CLAUDE,
            AppPlatform::Linux => LINUX_CLAUDE,
            AppPlatform::Windows => WINDOWS_CLAUDE,
        };
        let running = |config: &Config| {
            config
                .effective_bindings(MOUSE, Some(foreground))
                .into_iter()
                .map(|(button, binding)| (button, binding.click_action()))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            running(&config),
            [(ButtonId::Forward, Action::Copy), (HAPTIC, Action::Undo)]
        );
        set(&mut config, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        assert_eq!(
            running(&config),
            [(ButtonId::Forward, Action::Copy), (HAPTIC, key("Ctrl+D"))]
        );
        assert_eq!(
            at(&config, CLAUDE, HAPTIC),
            None,
            "no profile shadows the alias"
        );
        set(&mut config, toggle(Vec::new()));
        assert_eq!(
            running(&config),
            [(ButtonId::Forward, Action::Copy), (HAPTIC, Action::Undo)]
        );
        assert_eq!(
            config.app_profiles(MOUSE).collect::<Vec<_>>(),
            ["app:claude"]
        );
    }

    #[test]
    fn two_applications_under_one_profile_are_refused_and_change_nothing() {
        // One alias lists both executables on every platform, so both run
        // under `app:claude`.
        let mut config: Config = toml::from_str(&format!(
            "schema_version = 9\n[apps.claude]\nmacos = [{MACOS_CLAUDE:?}, \"/Applications/Claude Dev.app/Contents/MacOS/claude-dev.exe\"]\nlinux = [{LINUX_CLAUDE:?}, \"/opt/claude/claude-dev.exe\"]\nwindows = [\"exe:claude.exe\", \"exe:claude-dev.exe\"]\n"
        ))
        .expect("an alias");
        config.set_per_app_binding(MOUSE, "app:claude", HAPTIC, Some(Action::Undo));
        let before = toml::to_string(&config).expect("serialize");
        let refused = config.set_dictation_toggle(
            MOUSE,
            toggle(vec![
                app("claude.exe", "Ctrl+D", true),
                app("claude-dev.exe", "Ctrl+E", true),
            ]),
        );
        assert_eq!(
            refused,
            Err(DictationError::SharedProfile(
                "claude.exe".into(),
                "app:claude".into()
            ))
        );
        assert_eq!(toml::to_string(&config).expect("serialize"), before);
    }

    #[test]
    fn another_mouse_the_toggle_bound_is_asked_about_too() {
        const OTHER: &str = "serial:other";
        let mut config = occupied();
        set(&mut config, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        config.set_binding(OTHER, HAPTIC, Binding::Single(Action::Paste));
        let conflicts = config.dictation_conflicts(OTHER, &both()).unwrap();
        let found: Vec<_> = conflicts
            .iter()
            .map(|conflict| (conflict.device.as_str(), conflict.profile.as_deref()))
            .collect();
        assert!(found.contains(&(OTHER, None)), "{found:?}");
        assert!(found.contains(&(MOUSE, None)), "{found:?}");
    }

    #[test]
    fn another_mouse_gets_the_applications_already_listed() {
        const OTHER: &str = "serial:other";
        let mut config = occupied();
        set(&mut config, toggle(vec![app("claude.exe", "Ctrl+D", true)]));
        config.set_binding(OTHER, HAPTIC, Binding::Single(Action::Paste));

        config
            .set_dictation_toggle(OTHER, both())
            .expect("a valid toggle");

        let on_other = |profile| {
            config
                .profile_binding(OTHER, profile, HAPTIC)
                .map(|binding| binding.click_action())
        };
        assert_eq!(on_other(CLAUDE), Some(key("Ctrl+D")));
        assert_eq!(on_other(None), Some(key("Ctrl+Space")));
        assert_eq!(at(&config, CLAUDE, HAPTIC), Some(key("Ctrl+D")));

        set(&mut config, toggle(Vec::new()));
        assert_eq!(
            config
                .profile_binding(OTHER, None, HAPTIC)
                .map(|binding| binding.click_action()),
            Some(Action::Paste)
        );
        assert_eq!(
            config
                .profile_binding(OTHER, CLAUDE, HAPTIC)
                .map(|binding| binding.click_action()),
            None
        );
    }

    #[test]
    fn only_the_users_own_bindings_conflict() {
        let mut config = occupied();
        let conflicts = config.dictation_conflicts(MOUSE, &both()).unwrap();
        let found: Vec<_> = conflicts
            .iter()
            .map(|conflict| {
                (
                    conflict.device.as_str(),
                    conflict.profile.as_deref(),
                    conflict.binding.click_action(),
                )
            })
            .collect();
        assert_eq!(
            found,
            [(MOUSE, CLAUDE, Action::Copy), (MOUSE, None, Action::Paste)]
        );

        set(&mut config, both());
        assert!(
            config
                .dictation_conflicts(MOUSE, &both())
                .unwrap()
                .is_empty()
        );
        let mut next = both();
        next.apps[0] = app("claude.exe", "Ctrl+E", true);
        assert!(config.dictation_conflicts(MOUSE, &next).unwrap().is_empty());
        assert!(
            Config::default()
                .dictation_conflicts(MOUSE, &both())
                .unwrap()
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
        set(&mut config, both());
        let saved = config.app_settings.dictation_toggle.expect("a toggle");
        let body = toml::to_string_pretty(&saved).expect("serialize");
        assert_eq!(toml::from_str::<DictationToggle>(&body), Ok(saved));
    }
}
