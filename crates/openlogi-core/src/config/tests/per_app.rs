//! Per-app overlays and the application selectors that pick them.

use super::*;
use crate::app::{AppContext, AppId, AppProfileKey};

#[test]
fn per_app_overlay_takes_precedence() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::BrowserBack));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Forward, Binding::Single(Action::BrowserForward));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_per_app_binding(
            &"com.microsoft.VSCode".into(),
            ButtonId::Back,
            Some(Action::Undo),
        );
    });

    let global = cfg.effective_bindings(&ConfigKey::legacy_model("2b042"), None);
    assert_eq!(
        global.get(&ButtonId::Back),
        Some(&Binding::Single(Action::BrowserBack))
    );
    assert_eq!(
        global.get(&ButtonId::Forward),
        Some(&Binding::Single(Action::BrowserForward))
    );

    let vscode = cfg.effective_bindings(
        &ConfigKey::legacy_model("2b042"),
        Some(crate::app::AppContext::Foreground(
            &"com.microsoft.VSCode".into(),
        )),
    );
    assert_eq!(
        vscode.get(&ButtonId::Back),
        Some(&Binding::Single(Action::Undo))
    );
    assert_eq!(
        vscode.get(&ButtonId::Forward),
        Some(&Binding::Single(Action::BrowserForward))
    );

    let other = cfg.effective_bindings(
        &ConfigKey::legacy_model("2b042"),
        Some(crate::app::AppContext::Foreground(
            &"com.apple.Safari".into(),
        )),
    );
    assert_eq!(
        other.get(&ButtonId::Back),
        Some(&Binding::Single(Action::BrowserBack))
    );
}

#[test]
fn per_app_binding_removal_prunes_empty_app() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_per_app_binding(
            &"com.example.App".into(),
            ButtonId::Back,
            Some(Action::Copy),
        );
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_per_app_binding(&"com.example.App".into(), ButtonId::Back, None);
    });
    assert!(
        cfg.devices["2b042"].per_app_bindings.is_empty(),
        "removing last override should prune the app entry"
    );
}

#[test]
fn windows_exe_selector_matches_versioned_path() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::BrowserBack));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_per_app_binding(&"exe:sharex.exe".into(), ButtonId::Back, Some(Action::Copy));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_per_app_binding(
            &"exe:sharex.exe".into(),
            ButtonId::Forward,
            Some(Action::Paste),
        );
    });

    let store_path = r"c:\program files\windowsapps\sharex_14.0.0.0_x64__abc\sharex.exe";
    let effective = cfg.effective_bindings(
        &ConfigKey::legacy_model("2b042"),
        Some(crate::app::AppContext::Foreground(&store_path.into())),
    );
    assert_eq!(
        effective.get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );
    assert_eq!(
        effective.get(&ButtonId::Forward),
        Some(&Binding::Single(Action::Paste))
    );
    assert!(cfg.has_app_override(&ConfigKey::legacy_model("2b042"), &store_path.into()));

    // Forward slash separators still resolve (hand-authored configs).
    let unixish = r"c:/tools/sharex/sharex.exe";
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model("2b042"),
            Some(AppContext::Foreground(&unixish.into()))
        )
        .get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );

    let mixed = r"C:\Tools\ShareX\ShareX.EXE";
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model("2b042"),
            Some(AppContext::Foreground(&mixed.into()))
        )
        .get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );
}

#[test]
fn windows_exe_selector_exact_path_takes_precedence() {
    let mut cfg = Config::default();
    let exact = r"c:\program files\windowsapps\sharex_14.0.0.0_x64__abc\sharex.exe";
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_per_app_binding(&"exe:sharex.exe".into(), ButtonId::Back, Some(Action::Copy));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_per_app_binding(&exact.into(), ButtonId::Back, Some(Action::Undo));
    });

    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model("2b042"),
            Some(AppContext::Foreground(&exact.into()))
        )
        .get(&ButtonId::Back),
        Some(&Binding::Single(Action::Undo))
    );

    let other = r"c:\program files\windowsapps\sharex_15.0.0.0_x64__abc\sharex.exe";
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model("2b042"),
            Some(AppContext::Foreground(&other.into()))
        )
        .get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );
}

#[test]
fn windows_exe_selector_ignores_non_exe_identifiers() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::BrowserBack));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.set_per_app_binding(&"exe:code.exe".into(), ButtonId::Back, Some(Action::Undo));
    });

    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model("2b042"),
            Some(AppContext::Foreground(&"com.microsoft.VSCode".into()))
        )
        .get(&ButtonId::Back),
        Some(&Binding::Single(Action::BrowserBack))
    );
    assert!(!cfg.has_app_override(
        &ConfigKey::legacy_model("2b042"),
        &"com.microsoft.VSCode".into()
    ));
}

/// Load `source` from a file, through every check a real load runs.
fn load(source: &str) -> Result<Config, ConfigError> {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(&path, source).expect("write config");
    Config::load_from_path(&path)
}

/// `PLATFORM` stands for the `[apps.<alias>]` field of the platform the tests
/// run on, so one fixture exercises the live matcher on every CI host.
fn on_this_platform(source: &str) -> String {
    // CI runs these tests on every platform, so the fixture's `[apps]` table
    // must be valid under each field, not only under this host's: a Windows
    // identifier must be lower-case.
    for platform in crate::app::AppPlatform::ALL {
        let field = platform.field();
        let fixture: toml::Table = source
            .replace("PLATFORM", field)
            .parse()
            .expect("fixture must be TOML");
        let apps = fixture
            .get("apps")
            .cloned()
            .expect("fixture defines [apps]");
        if let Err(error) = apps.try_into::<crate::app::AppAliases>() {
            panic!("fixture must be valid under `{field}`: {error}");
        }
    }
    source.replace("PLATFORM", crate::app::AppPlatform::CURRENT.field())
}

#[test]
fn the_documented_alias_profile_applies_on_this_platform() {
    let config = load(include_str!("../../../../../docs/config.example.toml"))
        .expect("documented config must load");
    let (_, chrome) = config
        .apps
        .for_profile_key(&"app:chrome".into())
        .expect("the example defines the chrome alias");
    assert_eq!(chrome.display_name(), Some("Google Chrome"));
    let here: AppId = chrome
        .identifiers_here()
        .first()
        .expect("the example names Chrome on every platform")
        .as_str()
        .into();
    let device = ConfigKey::legacy_model("receiver:aabbccdd:slot:1");
    assert_eq!(
        config.app_profile_for(&device, &here),
        Some(&"app:chrome".into())
    );
    assert_eq!(
        config
            .effective_bindings(&device, Some(AppContext::Foreground(&here)))
            .get(&ButtonId::Back),
        Some(&Binding::Single(Action::PrevTab))
    );
}

#[test]
fn an_alias_profile_drives_the_buttons_and_the_actions_ring() {
    use crate::binding::{ActionRingEntry, ActionRingSlot, RingAction};
    let config = load(&on_this_platform(
        r#"schema_version = 9
[devices.mouse.bindings]
Back = "BrowserBack"
[devices.mouse.per_app_bindings."app:editor"]
Back = "Undo"
[devices.mouse.action_ring.default.slots]
Top = { action = "Copy" }
[devices.mouse.action_ring.per_app."app:editor".slots]
Top = { action = "Paste" }
[apps.editor]
PLATFORM = ["com.example.editor", "com.example.editorbeta"]
"#,
    ))
    .expect("alias profiles must load");
    let ring = &config.device(&ConfigKey::legacy_model("mouse")).action_ring;
    let paste = ActionRingEntry::new(RingAction::new(Action::Paste).expect("ring action"));
    for app in ["com.example.editor", "com.example.editorbeta"] {
        let app: AppId = app.into();
        assert!(
            config.has_app_override(&ConfigKey::legacy_model("mouse"), &app),
            "{app}"
        );
        assert_eq!(
            config.app_profile_for(&ConfigKey::legacy_model("mouse"), &app),
            Some(&"app:editor".into())
        );
        assert_eq!(
            config
                .effective_bindings(
                    &ConfigKey::legacy_model("mouse"),
                    Some(AppContext::Foreground(&app))
                )
                .get(&ButtonId::Back),
            Some(&Binding::Single(Action::Undo)),
            "{app}"
        );
        assert_eq!(
            ring.profile_for(&config.apps, &app),
            Some(&"app:editor".into())
        );
        assert_eq!(
            ring.effective_layout(&config.apps, Some(&app))
                .slots
                .get(&ActionRingSlot::Top),
            Some(&paste),
            "{app}"
        );
    }
    let other: AppId = "com.example.other".into();
    assert!(!config.has_app_override(&ConfigKey::legacy_model("mouse"), &other));
    assert_eq!(
        config.app_profile_for(&ConfigKey::legacy_model("mouse"), &other),
        None
    );
    assert_eq!(ring.profile_for(&config.apps, &other), None);
    assert_eq!(
        config
            .effective_bindings(
                &ConfigKey::legacy_model("mouse"),
                Some(AppContext::Foreground(&other))
            )
            .get(&ButtonId::Back),
        Some(&Binding::Single(Action::BrowserBack))
    );
}

#[test]
fn a_platform_profile_wins_over_an_alias_profile_for_the_same_app() {
    let config = load(&on_this_platform(
        r#"schema_version = 9
[devices.mouse.per_app_bindings."com.example.editor"]
Back = "Redo"
[devices.mouse.per_app_bindings."app:editor"]
Back = "Undo"
[apps.editor]
PLATFORM = "com.example.editor"
"#,
    ))
    .expect("both profiles must load");
    assert_eq!(
        config.app_profile_for(
            &ConfigKey::legacy_model("mouse"),
            &"com.example.editor".into()
        ),
        Some(&"com.example.editor".into())
    );
    assert_eq!(
        config
            .effective_bindings(
                &ConfigKey::legacy_model("mouse"),
                Some(AppContext::Foreground(&"com.example.editor".into()))
            )
            .get(&ButtonId::Back),
        Some(&Binding::Single(Action::Redo))
    );
}

#[test]
fn a_profile_for_an_undefined_alias_fails_to_load() {
    for profile in [
        "[devices.mouse.per_app_bindings.\"app:editr\"]\nBack = \"Undo\"\n",
        "[devices.mouse.action_ring.per_app.\"app:editr\".slots]\nTop = { action = \"Copy\" }\n",
        "[devices.mouse.per_app_key_faces.\"app:editr\".gridTopLeft]\nlabel = \"Undo\"\n",
    ] {
        let source = format!("schema_version = 9\n{profile}[apps.editor]\nlinux = \"editor\"\n");
        assert_matches!(
            load(&source).expect_err("a misspelled alias must not load"),
            ConfigError::UndefinedAppAlias { device, key, .. }
                if device == "mouse" && key == "app:editr",
            "{profile}"
        );
    }
}

#[test]
fn an_invalid_alias_table_fails_to_parse() {
    assert_matches!(
        load("schema_version = 9\n[apps.chrome]\nwindows = \"exe:Chrome.exe\"\n")
            .expect_err("an upper-case Windows identifier must not load"),
        ConfigError::Parse { .. }
    );
}

#[test]
fn aliases_and_their_profiles_survive_a_save() {
    let config = load(&on_this_platform(
        r#"schema_version = 9
[devices.mouse.per_app_bindings."app:editor"]
Back = "Undo"
[apps.editor]
name = "Editor"
PLATFORM = ["com.example.editor", "com.example.editorbeta"]
"#,
    ))
    .expect("alias profile must load");
    let reloaded = write_and_read(&config);
    assert_eq!(reloaded.apps, config.apps);
    assert_eq!(
        reloaded.app_profile_for(
            &ConfigKey::legacy_model("mouse"),
            &"com.example.editorbeta".into()
        ),
        Some(&"app:editor".into())
    );
    assert!(
        !toml::to_string(&Config::default())
            .expect("serialize")
            .contains("[apps"),
        "an empty alias table is not written"
    );
}

/// The desktop app never edits `[apps]`, so a save it makes for another
/// setting leaves the hand-written table, and its comments, in place.
#[test]
fn a_tracked_save_keeps_the_hand_written_alias_table() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let source = on_this_platform(
        r#"schema_version = 9
[devices.mouse.per_app_bindings."app:editor"]
Back = "Undo"
# Editor ships two bundles.
[apps.editor]
name = "Editor" # shown in the profile selector
PLATFORM = ["com.example.editor", "com.example.editorbeta"]
"#,
    );
    fs::write(&path, &source).expect("write config");
    let (mut config, mut file) = ConfigFile::load_from_path(&path).expect("load tracked");
    config.set_selected_device(Some(ConfigKey::legacy_model("mouse")));
    file.save(&config).expect("save tracked");
    let saved = fs::read_to_string(&path).expect("read saved");
    for kept in [
        "# Editor ships two bundles.",
        "name = \"Editor\" # shown in the profile selector",
        "\"com.example.editorbeta\"",
        "[devices.mouse.per_app_bindings.\"app:editor\"]",
    ] {
        assert!(saved.contains(kept), "{kept:?} missing from:\n{saved}");
    }
    let reloaded = Config::load_from_path(&path).expect("saved config loads");
    assert_eq!(reloaded.apps, config.apps);
}

/// The face a key shows follows the application in front, matched as its
/// bindings are: a profile's own face wins; a key the profile rebinds without
/// a face of its own shows its new action's icon, not the device-wide label
/// that names the old action; every other key, and a live key in every
/// profile, keeps the device-wide face.
#[test]
fn key_faces_follow_the_app_in_front() {
    let pad = &ConfigKey::legacy_model("pad");
    let config = load(&on_this_platform(
        r#"schema_version = 11
[devices.pad.bindings]
gridBottomRight = "NextTab"
gridMiddle = "Copy"
[devices.pad.key_faces.gridBottomRight]
label = "Next tab"
[devices.pad.key_faces.gridMiddle]
label = "Copy"
[devices.pad.key_faces.gridTopLeft]
label = "Build"
[devices.pad.key_faces.gridTopRight]
label = "Clock"
[devices.pad.live_keys.gridTopRight]
source = "Clock"
[devices.pad.per_app_bindings."app:editor"]
gridBottomRight = "Undo"
gridMiddle = "Paste"
[devices.pad.per_app_key_faces."app:editor".gridBottomRight]
label = "Best\nPractices"
symbol = { lucide = "star" }
[devices.pad.per_app_key_faces."app:editor".gridTopRight]
label = "not drawn: a live key"
[apps.editor]
PLATFORM = ["com.example.editor", "com.example.editorbeta"]
"#,
    ))
    .expect("per-app key faces must load");
    let grid = |name: &str| name.parse::<ButtonId>().expect("grid slot");
    let label =
        |face: Option<&crate::config::KeyFaceStyle>| face.and_then(|face| face.label.clone());
    let editors: [AppId; 2] = ["com.example.editor".into(), "com.example.editorbeta".into()];
    let other: AppId = "com.example.other".into();
    let in_front = |slot, app| label(config.key_face_in_front(pad, grid(slot), app));
    for app in &editors {
        assert_eq!(
            in_front("gridBottomRight", Some(app)).as_deref(),
            Some("Best\nPractices")
        );
        assert_eq!(in_front("gridMiddle", Some(app)), None, "{app}");
        assert_eq!(in_front("gridTopLeft", Some(app)).as_deref(), Some("Build"));
        assert_eq!(
            in_front("gridTopRight", Some(app)).as_deref(),
            Some("Clock")
        );
    }
    for app in [Some(&other), None] {
        assert_eq!(
            in_front("gridBottomRight", app).as_deref(),
            Some("Next tab")
        );
        assert_eq!(in_front("gridMiddle", app).as_deref(), Some("Copy"));
    }

    // The editor reads the profile it has open by its exact key, and decides
    // the same way.
    let editor: AppProfileKey = "app:editor".into();
    let in_profile =
        |slot, profile| label(config.device(pad).key_face_in_profile(grid(slot), profile));
    assert_eq!(
        in_profile("gridBottomRight", Some(&editor)).as_deref(),
        Some("Best\nPractices")
    );
    assert_eq!(in_profile("gridMiddle", Some(&editor)), None);
    assert_eq!(
        in_profile("gridTopRight", Some(&editor)).as_deref(),
        Some("Clock")
    );
    assert_eq!(in_profile("gridMiddle", None).as_deref(), Some("Copy"));
    assert_eq!(
        config.device(pad).app_profiles().collect::<Vec<_>>(),
        [&editor]
    );
}

/// A profile that only styles keys is a profile like any other: listed,
/// saved, and removed with its button overrides. A live key's face is stored
/// device-wide whichever profile is open, and a face set back to the default
/// leaves the profile, which goes once it holds nothing.
#[test]
fn a_profile_may_hold_only_key_faces() {
    use crate::config::KeyFaceStyle;
    let app: &AppId = &"com.example.App".into();
    let profile = &AppProfileKey::from(app);
    let slot = "gridTopLeft".parse::<ButtonId>().expect("grid slot");
    let live = "gridTopRight".parse::<ButtonId>().expect("grid slot");
    let labelled = |label: &str| KeyFaceStyle {
        label: Some(label.into()),
        ..KeyFaceStyle::default()
    };
    let pad = &ConfigKey::legacy_model("pad");
    let mut config = Config::default();
    config.edit_device(pad, |device| {
        device.live_keys.insert(
            live,
            crate::config::LiveKey::new(crate::config::LiveSource::Clock),
        )
    });

    config.edit_device(pad, |device| {
        device.set_key_face_in_profile(slot, Some(profile), Some(labelled("Build")));
    });
    config.edit_device(pad, |device| {
        device.set_key_face_in_profile(live, Some(profile), Some(labelled("Clock")));
    });
    assert_eq!(
        config.device(pad).app_profiles().collect::<Vec<_>>(),
        [profile]
    );
    assert_eq!(config.device(pad).key_face_in_profile(slot, None), None);
    assert_eq!(
        config.device(pad).key_face_in_profile(live, None),
        Some(&labelled("Clock"))
    );
    assert_eq!(
        config.key_face_in_front(pad, slot, Some(app)),
        Some(&labelled("Build"))
    );

    let saved = toml::to_string(&config).expect("serialize");
    assert!(
        saved.contains("[devices.pad.per_app_key_faces.\"com.example.App\".gridTopLeft]"),
        "{saved}"
    );
    let reloaded: Config = toml::from_str(&saved).expect("a saved face profile reloads");
    assert_eq!(
        reloaded
            .device(pad)
            .key_face_in_profile(slot, Some(profile)),
        Some(&labelled("Build"))
    );

    let mut removed = reloaded.clone();
    removed.edit_device(pad, |device| device.remove_app_profile(profile));
    assert_eq!(removed.device(pad).app_profiles().count(), 0);
    assert_eq!(removed.key_face_in_front(pad, slot, Some(app)), None);

    let mut reset = reloaded;
    reset.edit_device(pad, |device| {
        device.set_key_face_in_profile(slot, Some(profile), Some(KeyFaceStyle::default()));
    });
    assert_eq!(reset.device(pad).app_profiles().count(), 0);
    assert!(reset.devices["pad"].per_app_key_faces.is_empty());
}

/// One profile runs an application: the most specific key that holds button
/// overrides or key faces. An exact profile that rebinds a key without a face
/// therefore shows the new action's icon, not a face an alias profile gave the
/// key for an action that no longer runs, and the editor's preview of the
/// exact profile agrees.
#[test]
fn exact_binding_profile_does_not_inherit_an_alias_face() {
    let pad = &ConfigKey::legacy_model("pad");
    let config = load(&on_this_platform(
        r#"schema_version = 11
[devices.pad.bindings]
gridMiddle = "Cut"
[devices.pad.per_app_bindings."app:editor"]
gridMiddle = "Copy"
[devices.pad.per_app_key_faces."app:editor".gridMiddle]
label = "Copy"
[devices.pad.per_app_bindings."com.example.editor"]
gridMiddle = "Paste"
[apps.editor]
PLATFORM = "com.example.editor"
"#,
    ))
    .expect("both profiles must load");
    let middle = "gridMiddle".parse::<ButtonId>().expect("grid slot");
    let app: &AppId = &"com.example.editor".into();
    let profile = &AppProfileKey::from(app);
    assert_eq!(
        config
            .effective_bindings(pad, Some(AppContext::Foreground(app)))
            .get(&middle),
        Some(&Binding::Single(Action::Paste))
    );
    assert_eq!(config.key_face_in_front(pad, middle, Some(app)), None);
    assert_eq!(
        config
            .device(pad)
            .key_face_in_profile(middle, Some(profile)),
        None
    );
}

/// The other half of one running profile: an exact profile that only styles
/// keys is the one the application runs under, so it runs the device-wide
/// bindings the editor shows for that profile — not an alias profile's
/// overrides its faces were never made for.
#[test]
fn an_exact_face_profile_runs_the_app_under_it() {
    let pad = &ConfigKey::legacy_model("pad");
    let config = load(&on_this_platform(
        r#"schema_version = 11
[devices.pad.bindings]
gridMiddle = "Cut"
[devices.pad.per_app_bindings."app:editor"]
gridMiddle = "Copy"
[devices.pad.per_app_key_faces."com.example.editor".gridMiddle]
label = "Cut"
[apps.editor]
PLATFORM = "com.example.editor"
"#,
    ))
    .expect("both profiles must load");
    let middle = "gridMiddle".parse::<ButtonId>().expect("grid slot");
    let app: &AppId = &"com.example.editor".into();
    let profile = &AppProfileKey::from(app);
    assert_eq!(config.app_profile_for(pad, app), Some(profile));
    assert!(!config.has_app_override(pad, app));
    assert_eq!(
        config
            .effective_bindings(pad, Some(AppContext::Foreground(app)))
            .get(&middle),
        Some(&Binding::Single(Action::Cut))
    );
    assert_eq!(
        config
            .key_face_in_front(pad, middle, Some(app))
            .and_then(|face| face.label.as_deref()),
        Some("Cut")
    );
}
