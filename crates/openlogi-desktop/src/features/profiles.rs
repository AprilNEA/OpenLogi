//! Per-application profiles shared by device feature editors.

mod catalog;
mod picker;
mod shell;

use gpui::{App, Entity, ParentElement, Styled, Window, div};
use gpui_kit::component::{
    WindowExt as _, button::ButtonVariant, dialog::DialogButtonProps, h_flex,
};
use openlogi_core::app::{AppAliases, AppContext, AppProfileKey, overlay_for};
use std::collections::{BTreeMap, HashSet};

pub(crate) use self::catalog::{AppCatalogPicker, ProfileIconCache};
use self::shell::ProfileScopeShell;
use crate::state::{AppState, DeviceKey};
use crate::ui::theme::{self, Typography as _};

#[derive(Clone)]
pub(super) struct ProfileChoice {
    /// An application identifier, or `app:<alias>`.
    pub(super) app: AppProfileKey,
    pub(super) name: String,
    /// The application identifier whose icon stands for the profile: the key
    /// itself, or the first identifier its alias lists on this platform.
    pub(super) icon: String,
    pub(super) persisted: bool,
}

impl ProfileChoice {
    pub(super) fn application(app: AppProfileKey, name: String) -> Self {
        Self {
            icon: app.to_string(),
            app,
            name,
            persisted: false,
        }
    }
}

/// Covers an editor's saved profiles only. Applications are matched the way the
/// agent matches them, so the picker never offers an application whose profile
/// tab is already the one that applies to it.
pub(super) struct ProfileCoverage {
    profiles: BTreeMap<AppProfileKey, ProfileChoice>,
    aliases: AppAliases,
}

impl ProfileCoverage {
    fn new(profiles: &[ProfileChoice], aliases: &AppAliases) -> Self {
        Self {
            profiles: profiles
                .iter()
                .map(|profile| (profile.app.clone(), profile.clone()))
                .collect(),
            aliases: aliases.clone(),
        }
    }

    fn covers(&self, app: AppContext<'_>) -> bool {
        overlay_for(&self.profiles, &self.aliases, app).is_some()
    }

    fn choices(
        &self,
        editing_app: Option<&AppProfileKey>,
        catalog: &AppCatalogPicker,
        cx: &App,
    ) -> AddAppChoices {
        let recent_apps =
            AppState::try_read(cx).map_or_default(|state| state.recent_apps().collect::<Vec<_>>());
        let observed_ids: HashSet<String> = recent_apps
            .iter()
            .map(|(app, _)| (*app).to_string())
            .collect();
        let recent = recent_apps
            .into_iter()
            .filter(|(app, _)| {
                !self.covers(AppContext::Foreground(app))
                    && editing_app.map(AppProfileKey::as_str) != Some(app.as_str())
            })
            .map(|(app, name)| ProfileChoice::application(app.into(), name.to_string()))
            .collect();
        let catalog = catalog.available_profiles(&observed_ids, |app| {
            observed_ids.contains(app.as_str())
                || editing_app.map(AppProfileKey::as_str) == Some(app.as_str())
                || self.covers(AppContext::Foreground(app))
        });
        AddAppChoices { recent, catalog }
    }
}

pub(super) enum CatalogPresentation {
    Loading,
    Ready(Vec<ProfileChoice>),
    Failed,
}

pub(super) struct AddAppChoices {
    pub(super) recent: Vec<ProfileChoice>,
    pub(super) catalog: CatalogPresentation,
}

pub(super) struct ProfileScopeModel {
    pub(super) editing_app: Option<AppProfileKey>,
    pub(super) profiles: Vec<ProfileChoice>,
    pub(super) coverage: ProfileCoverage,
}

#[derive(Clone, Copy)]
enum ProfileScope {
    Buttons,
    Ring,
}

#[derive(Clone)]
pub(super) struct ProfileScopeActions {
    scope: ProfileScope,
    key: DeviceKey,
}

impl ProfileScopeActions {
    pub(super) fn select(&self, app: Option<AppProfileKey>, cx: &mut App) {
        AppState::apply(cx, |state| match self.scope {
            ProfileScope::Buttons => state.set_editing_app(app),
            ProfileScope::Ring => state.set_editing_action_ring_app(app),
        });
    }

    pub(super) fn reset(&self, profile: &ProfileChoice, window: &mut Window, cx: &mut App) {
        let command = match self.scope {
            ProfileScope::Buttons => ProfileCommand::ResetButtons,
            ProfileScope::Ring => ProfileCommand::ResetRing,
        };
        command.confirm(&self.key, profile, window, cx);
    }

    pub(super) fn remove(&self, profile: &ProfileChoice, window: &mut Window, cx: &mut App) {
        let command = match self.scope {
            ProfileScope::Buttons => ProfileCommand::RemoveButtons,
            ProfileScope::Ring => ProfileCommand::RemoveRing,
        };
        command.confirm(&self.key, profile, window, cx);
    }

    pub(super) fn remove_all(&self, profile: &ProfileChoice, window: &mut Window, cx: &mut App) {
        ProfileCommand::RemoveAll.confirm(&self.key, profile, window, cx);
    }
}

pub(crate) fn button_profile_scope_bar(
    icons: &ProfileIconCache,
    catalog: &Entity<AppCatalogPicker>,
    cx: &mut App,
) -> Option<ProfileScopeShell> {
    ProfileScope::Buttons.bar(icons, catalog, cx)
}

pub(crate) fn action_ring_profile_scope_bar(
    icons: &ProfileIconCache,
    catalog: &Entity<AppCatalogPicker>,
    cx: &mut App,
) -> Option<ProfileScopeShell> {
    ProfileScope::Ring.bar(icons, catalog, cx)
}

impl ProfileScope {
    fn bar(
        self,
        icons: &ProfileIconCache,
        catalog: &Entity<AppCatalogPicker>,
        cx: &mut App,
    ) -> Option<ProfileScopeShell> {
        let state = AppState::try_read(cx)?;
        if !state.current_device_is_persistent() {
            return None;
        }
        let key = state.current_record()?.device_key();
        let editing_app = match self {
            Self::Buttons => state.editing_app(),
            Self::Ring => state.editing_action_ring_app(),
        }
        .cloned();
        let (mut profiles, coverage) = match self {
            Self::Buttons => {
                let saved: Vec<&AppProfileKey> = state.app_profiles().map(|(app, _)| app).collect();
                scope_profiles(state, &saved, editing_app.as_ref())
            }
            Self::Ring => {
                let ring = state.current_action_ring();
                let saved: Vec<&AppProfileKey> = ring.per_app.keys().collect();
                scope_profiles(state, &saved, editing_app.as_ref())
            }
        };
        profiles.sort_by_key(|profile| profile.name.to_lowercase());
        catalog.update(cx, |picker, cx| {
            for profile in &profiles {
                picker.ensure_icon(&profile.icon, cx);
            }
        });
        Some(ProfileScopeShell::new(
            match self {
                Self::Buttons => "button-profile",
                Self::Ring => "action-ring-profile",
            },
            ProfileScopeModel {
                editing_app,
                profiles,
                coverage,
            },
            catalog.clone(),
            icons.clone(),
            ProfileScopeActions { scope: self, key },
        ))
    }
}

fn scope_profiles(
    state: &AppState,
    saved: &[&AppProfileKey],
    editing_app: Option<&AppProfileKey>,
) -> (Vec<ProfileChoice>, ProfileCoverage) {
    let mut profiles: Vec<ProfileChoice> = saved
        .iter()
        .map(|app| profile_choice(state, app, true))
        .collect();
    let coverage = ProfileCoverage::new(&profiles, state.app_aliases());
    if let Some(app) = editing_app
        && !saved.contains(&app)
    {
        profiles.push(profile_choice(state, app, false));
    }
    (profiles, coverage)
}

fn profile_choice(state: &AppState, key: &AppProfileKey, persisted: bool) -> ProfileChoice {
    let icon = state
        .app_aliases()
        .for_profile_key(key)
        .and_then(|(_, alias)| alias.identifiers_here().first())
        .map_or(key.as_str(), String::as_str);
    ProfileChoice {
        app: key.clone(),
        name: profile_name(state, key),
        icon: icon.to_string(),
        persisted,
    }
}

pub(crate) fn profile_name(state: &AppState, key: &AppProfileKey) -> String {
    let alias = state.app_aliases().for_profile_key(key);
    alias
        .and_then(|(_, alias)| alias.display_name())
        .or_else(|| state.recent_app_name(key))
        .map_or_else(
            || alias.map_or_else(|| friendly_app_name(key), |(name, _)| name.to_string()),
            str::to_string,
        )
}

pub(crate) fn profile_canvas_status(cx: &App) -> Option<gpui::Div> {
    let pal = theme::palette(cx);
    let state = AppState::try_read(cx)?;
    if !state.current_device_is_persistent() {
        return None;
    }
    let editing_app = state.editing_app().map(|app| profile_name(state, app));
    let override_count = state.editing_app_overrides().map_or(0, BTreeMap::len);
    let summary = editing_app.as_deref().map_or_else(
        || tr!("profiles.default_bindings_description"),
        |app| app_profile_summary(app, override_count),
    );
    let active = state
        .active_profile_name()
        .map_or_else(|| tr!("common.default"), gpui::SharedString::from);

    Some(
        h_flex()
            .flex_none()
            .w_full()
            .items_start()
            .gap_3()
            .px_4()
            .pt_4()
            .text_caption()
            .text_color(pal.text_muted)
            .child(div().flex_1().min_w_0().child(summary))
            .child(
                div()
                    .flex_none()
                    .child(tr!("profiles.active_profile_value", profile => active)),
            ),
    )
}

pub(crate) fn app_profile_summary(app: &str, override_count: usize) -> gpui::SharedString {
    match override_count {
        0 => tr!(
            "profiles.app_profile_no_overrides",
            app => app
        ),
        1 => tr!(
            "profiles.app_profile_single_override",
            app => app
        ),
        count => tr!(
            "profiles.app_profile_override_count",
            app => app,
            count => count
        ),
    }
}

#[derive(Clone, Copy)]
enum ProfileCommand {
    ResetButtons,
    RemoveButtons,
    ResetRing,
    RemoveRing,
    RemoveAll,
}

impl ProfileCommand {
    fn apply(self, key: &DeviceKey, app: &AppProfileKey, cx: &mut App) {
        AppState::apply(cx, |state| match self {
            Self::ResetButtons => state.reset_app_profile(key, app),
            Self::RemoveButtons => state.remove_app_profile(key, app),
            Self::ResetRing => state.reset_action_ring_profile(key, app),
            Self::RemoveRing => state.remove_action_ring_profile(key, app),
            Self::RemoveAll => state.remove_all_app_profiles(key, app),
        });
    }

    fn confirm(self, key: &DeviceKey, profile: &ProfileChoice, window: &mut Window, cx: &mut App) {
        // A draft in this editor may still have saved settings in the other.
        if !profile.persisted && !matches!(self, Self::RemoveAll) {
            self.apply(key, &profile.app, cx);
            return;
        }
        let key = key.clone();
        let app = profile.app.clone();
        let name = profile.name.clone();
        let reset = matches!(self, Self::ResetButtons | Self::ResetRing);
        window.open_alert_dialog(cx, move |alert, _, _| {
            let key = key.clone();
            let app = app.clone();
            let question = if matches!(self, Self::RemoveAll) {
                tr!("profiles.remove_all_profiles_question", app => name.clone())
            } else if reset {
                tr!("profiles.reset_profile_question", app => name.clone())
            } else {
                tr!("profiles.remove_profile_question", app => name.clone())
            };
            let description = match self {
                Self::ResetButtons => tr!("profiles.reset_buttons_description"),
                Self::RemoveButtons => tr!("profiles.remove_buttons_description"),
                Self::ResetRing => tr!("profiles.reset_ring_description"),
                Self::RemoveRing => tr!("profiles.remove_ring_description"),
                Self::RemoveAll => tr!("profiles.remove_all_profiles_description"),
            };
            alert
                .title(question)
                .description(description)
                .button_props(
                    DialogButtonProps::default()
                        .ok_text(if matches!(self, Self::RemoveAll) {
                            tr!("profiles.remove_all_profiles")
                        } else if reset {
                            tr!("profiles.reset_profile")
                        } else {
                            tr!("profiles.remove_profile")
                        })
                        .ok_variant(ButtonVariant::Danger)
                        .cancel_text(tr!("common.cancel"))
                        .show_cancel(true),
                )
                .on_ok(move |_event, _window, cx| {
                    self.apply(&key, &app, cx);
                    true
                })
        });
    }
}

/// For when the agent has not reported that application in this session. The
/// identifier remains the matching key.
fn friendly_app_name(identifier: &str) -> String {
    let path = identifier.strip_prefix("exe:").unwrap_or(identifier);
    // The Windows identifier is the full executable path with no `exe:`
    // prefix (see `openlogi-hook`'s `ForegroundApp::id`), so a path
    // separator or a `.exe` suffix marks a path even without that prefix —
    // otherwise the dot rule below returns "exe" for every Windows app.
    if path.contains(['/', '\\']) || path.to_ascii_lowercase().ends_with(".exe") {
        let name = path
            .rsplit(['/', '\\'])
            .find(|part| !part.is_empty())
            .unwrap_or(path);
        let windows_path = path.contains('\\')
            || matches!(path.as_bytes(), [b'a'..=b'z' | b'A'..=b'Z', b':', b'/', ..]);
        if windows_path {
            // Match the Windows foreground producer when its cached display name is absent.
            return std::path::Path::new(name).file_stem().map_or_else(
                || name.to_string(),
                |stem| stem.to_string_lossy().into_owned(),
            );
        }
        let stem = name
            .rsplit_once('.')
            .filter(|(_, extension)| extension.eq_ignore_ascii_case("exe"))
            .map_or(name, |(stem, _)| stem);
        return stem.to_string();
    }
    identifier
        .rsplit('.')
        .find(|part| !part.is_empty())
        .unwrap_or(identifier)
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::friendly_app_name;

    #[test]
    fn profile_identifiers_have_a_readable_fallback() {
        assert_eq!(friendly_app_name("com.google.Chrome"), "Chrome");
        assert_eq!(friendly_app_name("exe:C:\\Tools\\Zed.exe"), "Zed");
    }

    #[test]
    fn a_raw_windows_path_with_no_exe_prefix_still_resolves_to_the_stem() {
        // `ForegroundApp::id` on Windows is the lower-cased full path with no `exe:`
        // prefix.
        assert_eq!(
            friendly_app_name(r"c:\program files\sharex\sharex.exe"),
            "sharex"
        );
        assert_eq!(friendly_app_name(r"c:\windows\notepad.exe"), "notepad");
    }

    #[test]
    fn windows_paths_use_the_stem_for_other_executable_extensions() {
        for (identifier, expected) in [
            (r"c:\tools\app.com", "app"),
            (r"c:\tools\鼠标.com", "鼠标"),
            (r"c:\tools\editor.工具", "editor"),
            ("C:/tools/应用.COM", "应用"),
        ] {
            assert_eq!(friendly_app_name(identifier), expected);
        }
    }

    #[test]
    fn unicode_path_components_without_exe_suffix_are_preserved() {
        for (identifier, expected) in [
            ("/opt/apps/鼠标", "鼠标"),
            (r"c:\tools\鼠标", "鼠标"),
            ("/opt/apps/editor.工具", "editor.工具"),
        ] {
            assert_eq!(friendly_app_name(identifier), expected);
        }
    }

    #[test]
    fn unicode_executable_names_keep_the_stem_with_case_insensitive_suffixes() {
        for identifier in [r"c:\tools\鼠标.exe", r"exe:C:\Tools\鼠标.ExE", "鼠标.EXE"] {
            assert_eq!(friendly_app_name(identifier), "鼠标");
        }
    }

    mod alias_profiles {
        use openlogi_core::app::{AppContext, ForegroundApp};
        use openlogi_core::config::Config;
        use openlogi_ipc::ForegroundApps;

        use super::super::{profile_name, scope_profiles};
        use crate::services::assets::AssetResolver;
        use crate::state::tests::{KNOWN_MOUSE_KEY, direct_inventory};
        use crate::state::{AppState, Sources};

        /// `recent` is the applications the agent saw in front. Loaded from a file, so
        /// a profile naming an alias `apps` lacks fails here exactly as it does at
        /// startup.
        ///
        /// Every alias below lists its identifier under all three platform
        /// fields, in lower case, so the fixture means the same on each host.
        fn state_with(apps: &str, profiles: &[&str], recent: &[(&str, &str)]) -> AppState {
            let mut source = String::from("schema_version = 9\n");
            source.extend(profiles.iter().map(|key| {
                format!(
                    "[devices.\"{KNOWN_MOUSE_KEY}\".per_app_bindings.\"{key}\"]\nBack = \"Undo\"\n"
                )
            }));
            source.push_str(apps);
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
            std::fs::write(&path, source).expect("write config");
            let config = Config::load_from_path(&path).expect("fixture config loads");
            let resolver = AssetResolver::new();
            let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut state = AppState::new(Sources {
                inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0])],
                ..Sources::in_memory(config, &resolver, commands)
            });
            let recent: Vec<ForegroundApp> = recent
                .iter()
                .map(|(id, name)| ForegroundApp {
                    id: (*id).into(),
                    display_name: (*name).to_string(),
                })
                .collect();
            let _ = state.set_foreground(ForegroundApps {
                current: recent.first().cloned(),
                recent,
            });
            state
        }

        const EDITOR: &str = "[apps.editor]\nmacos = \"editor-id\"\nlinux = \"editor-id\"\nwindows = \"editor-id\"\n";
        const NAMED_EDITOR: &str = "[apps.editor]\nname = \"Editor\"\nmacos = \"editor-id\"\nlinux = \"editor-id\"\nwindows = \"editor-id\"\n";

        #[test]
        fn an_alias_profile_is_named_and_illustrated_as_its_application() {
            let named = state_with(
                NAMED_EDITOR,
                &["app:editor"],
                &[("editor-id", "Editor Pro")],
            );
            assert_eq!(
                profile_name(&named, &"app:editor".into()),
                "Editor",
                "the alias's own name wins"
            );
            let (profiles, _) = scope_profiles(&named, &[&"app:editor".into()], None);
            assert_eq!(profiles.len(), 1);
            assert_eq!(profiles[0].app, "app:editor".into());
            assert_eq!(
                profiles[0].icon, "editor-id",
                "the icon is the application's, not the alias key's"
            );

            let seen = state_with(EDITOR, &["app:editor"], &[("editor-id", "Editor Pro")]);
            assert_eq!(
                profile_name(&seen, &"app:editor".into()),
                "Editor Pro",
                "an unnamed alias takes the name the agent reported for it here"
            );

            let unseen = state_with(EDITOR, &["app:editor"], &[]);
            assert_eq!(profile_name(&unseen, &"app:editor".into()), "editor");
        }

        #[test]
        fn a_profile_takes_the_name_of_an_application_it_matches_by_executable() {
            // Windows reports the full path; the profile names only the
            // executable, directly or through an alias.
            const TOOL: &str = "[apps.tool]\nmacos = \"exe:tool.exe\"\nlinux = \"exe:tool.exe\"\nwindows = \"exe:tool.exe\"\n";
            let state = state_with(
                TOOL,
                &["app:tool", "exe:tool.exe"],
                &[(r"c:\tools\tool.exe", "Tool")],
            );
            assert_eq!(profile_name(&state, &"app:tool".into()), "Tool");
            assert_eq!(profile_name(&state, &"exe:tool.exe".into()), "Tool");
        }

        #[test]
        fn a_platform_profile_keeps_its_reported_or_derived_name() {
            let state = state_with(
                "",
                &["com.example.Native"],
                &[("com.example.Native", "Native")],
            );
            assert_eq!(profile_name(&state, &"com.example.Native".into()), "Native");
            assert_eq!(profile_name(&state, &"com.example.Unseen".into()), "Unseen");
            let (profiles, _) = scope_profiles(&state, &[&"com.example.Native".into()], None);
            assert_eq!(profiles[0].icon, "com.example.Native");
        }

        #[test]
        fn an_application_already_under_a_profile_is_not_offered_again() {
            let state = state_with(
                EDITOR,
                &["app:editor", "exe:tool.exe"],
                &[("editor-id", "Editor"), ("other-id", "Other")],
            );
            let (profiles, coverage) = scope_profiles(
                &state,
                &[&"app:editor".into(), &"exe:tool.exe".into()],
                Some(&"other-id".into()),
            );
            assert!(
                coverage.covers(AppContext::Foreground(&"editor-id".into())),
                "the alias profile is the one Editor runs under"
            );
            assert!(
                coverage.covers(AppContext::Foreground(&r"c:\tools\tool.exe".into())),
                "so is the executable profile for a path"
            );
            assert!(
                !coverage.covers(AppContext::Foreground(&"other-id".into())),
                "an unsaved draft covers nothing yet"
            );
            let draft = profiles
                .iter()
                .find(|profile| profile.app.as_str() == "other-id")
                .expect("the edited application gets a draft tab");
            assert!(!draft.persisted);
            assert_eq!(draft.name, "Other");
        }
    }
}
