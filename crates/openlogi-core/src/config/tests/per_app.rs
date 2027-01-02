//! Per-app overlays and the application selectors that pick them.

use super::*;
use crate::app::{AppContext, AppId};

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

#[test]
fn a_schema_11_single_action_profile_loads_and_saves_as_a_bare_action() {
    let config = load(
        "schema_version = 11\n[devices.mouse.per_app_bindings.\"com.example.editor\"]\nBack = \"Undo\"\n",
    )
    .expect("a schema 11 per-app action must load");
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("mouse"))
            .per_app_overrides(&"com.example.editor".into()),
        Some(&BTreeMap::from([(
            ButtonId::Back,
            Binding::Single(Action::Undo)
        )]))
    );
    let saved = toml::to_string(&config).expect("serialize");
    assert!(saved.contains("Back = \"Undo\""), "{saved}");
    assert!(!saved.contains("per_app_disabled_gestures"), "{saved}");
}

#[test]
fn an_app_gesture_map_survives_single_mode_and_inherit_drops_it() {
    let (device, app, button) = ("2b042", "com.example.Editor", ButtonId::GestureButton);
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(device), |d| {
        d.set_gesture_direction(button, GestureDirection::Up, Action::Copy);
    });
    let global = cfg.effective_bindings(&ConfigKey::legacy_model(device), None);

    cfg.set_per_app_gesture_direction(
        &ConfigKey::legacy_model(device),
        &app.into(),
        button,
        GestureDirection::Click,
        Action::Paste,
    );
    let custom = cfg.effective_bindings(
        &ConfigKey::legacy_model(device),
        Some(AppContext::Profile(&app.into())),
    );
    let Binding::Gesture(map) = &custom[&button] else {
        panic!("the first direction edit must snapshot the inherited map");
    };
    assert_eq!(map[&GestureDirection::Up], Action::Copy);
    assert_eq!(map[&GestureDirection::Click], Action::Paste);
    assert_eq!(
        cfg.effective_bindings(&ConfigKey::legacy_model(device), None),
        global
    );

    cfg.disable_per_app_gestures(&ConfigKey::legacy_model(device), &app.into(), button);
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&app.into()))
        )[&button],
        Binding::Single(Action::Paste)
    );
    assert_eq!(
        cfg.devices[device].per_app_disabled_gestures[app][&button],
        *map
    );
    // A stale direction edit does not promote the single action.
    cfg.set_per_app_gesture_direction(
        &ConfigKey::legacy_model(device),
        &app.into(),
        button,
        GestureDirection::Down,
        Action::Undo,
    );
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&app.into()))
        )[&button],
        Binding::Single(Action::Paste)
    );

    cfg.enable_per_app_gestures(&ConfigKey::legacy_model(device), &app.into(), button);
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&app.into()))
        ),
        custom
    );
    assert!(cfg.devices[device].per_app_disabled_gestures.is_empty());
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&"com.example.Other".into()))
        ),
        global
    );

    cfg.disable_per_app_gestures(&ConfigKey::legacy_model(device), &app.into(), button);
    cfg.edit_device(&ConfigKey::legacy_model(device), |d| {
        d.set_per_app_binding(&app.into(), button, None);
    });
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&app.into()))
        ),
        global
    );
    assert!(cfg.devices[device].per_app_bindings.is_empty());
    assert!(cfg.devices[device].per_app_disabled_gestures.is_empty());
    assert_eq!(
        cfg.effective_bindings(&ConfigKey::legacy_model(device), None),
        global
    );
}

#[test]
fn choosing_a_single_action_stashes_the_app_gesture_map() {
    let (device, app, button) = ("2b042", "com.example.Editor", ButtonId::Back);
    let mut cfg = Config::default();
    cfg.enable_per_app_gestures(&ConfigKey::legacy_model(device), &app.into(), button);
    let Binding::Gesture(map) = cfg.effective_bindings(
        &ConfigKey::legacy_model(device),
        Some(AppContext::Profile(&app.into())),
    )[&button]
        .clone()
    else {
        panic!("enabling must promote the inherited single action");
    };
    assert_eq!(map[&GestureDirection::Click], default_binding(button));
    assert!(
        !cfg.device(&ConfigKey::legacy_model(device))
            .is_gesture_mode(button),
        "global stays single"
    );

    cfg.edit_device(&ConfigKey::legacy_model(device), |d| {
        d.set_per_app_binding(&app.into(), button, Some(Action::Copy));
    });
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&app.into()))
        )[&button],
        Binding::Single(Action::Copy)
    );
    cfg.enable_per_app_gestures(&ConfigKey::legacy_model(device), &app.into(), button);
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&app.into()))
        )[&button],
        Binding::Gesture(map)
    );
}

#[test]
fn app_gesture_maps_and_their_stash_survive_a_save() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("unit:12345678"), |d| {
        d.bindings.insert(
            ButtonId::HapticPanel,
            Binding::Single(Action::ShowActionsRing),
        )
    });
    cfg.enable_per_app_gestures(
        &ConfigKey::legacy_model("unit:12345678"),
        &"com.example.App".into(),
        ButtonId::HapticPanel,
    );
    cfg.set_per_app_gesture_direction(
        &ConfigKey::legacy_model("unit:12345678"),
        &"com.example.App".into(),
        ButtonId::HapticPanel,
        GestureDirection::Up,
        Action::Copy,
    );
    cfg.enable_per_app_gestures(
        &ConfigKey::legacy_model("unit:12345678"),
        &"com.example.App".into(),
        ButtonId::Back,
    );
    cfg.disable_per_app_gestures(
        &ConfigKey::legacy_model("unit:12345678"),
        &"com.example.App".into(),
        ButtonId::Back,
    );

    let reread = write_and_read(&cfg);
    let (before, after) = (
        &cfg.devices["unit:12345678"],
        &reread.devices["unit:12345678"],
    );
    assert_eq!(after.per_app_bindings, before.per_app_bindings);
    assert_eq!(
        after.per_app_disabled_gestures,
        before.per_app_disabled_gestures
    );
    assert_eq!(after.bindings, before.bindings);
    assert!(after.per_app_disabled_gestures["com.example.App"].contains_key(&ButtonId::Back));
}

#[test]
fn an_alias_gesture_profile_resolves_and_a_platform_profile_still_wins() {
    let config = load(&on_this_platform(
        r#"schema_version = 14
[devices.mouse.per_app_bindings."app:chrome".GestureButton]
Left = "PrevTab"
Right = "NextTab"
Click = "MissionControl"
[devices.mouse.per_app_bindings."com.example.chromebeta"]
GestureButton = "Copy"
[apps.chrome]
PLATFORM = ["com.example.chrome", "com.example.chromebeta"]
"#,
    ))
    .expect("an alias gesture profile must load");
    let Binding::Gesture(map) = &config.effective_bindings(
        &ConfigKey::legacy_model("mouse"),
        Some(AppContext::Profile(&"com.example.chrome".into())),
    )[&ButtonId::GestureButton] else {
        panic!("the alias profile's gesture map must dispatch");
    };
    assert_eq!(map[&GestureDirection::Left], Action::PrevTab);
    assert_eq!(
        config.effective_bindings(
            &ConfigKey::legacy_model("mouse"),
            Some(AppContext::Profile(&"com.example.chromebeta".into()))
        )[&ButtonId::GestureButton],
        Binding::Single(Action::Copy)
    );
}

#[test]
fn an_exact_gesture_profile_wins_over_an_executable_fallback() {
    let mut cfg = Config::default();
    let exact = r"c:\apps\code_1\code.exe";
    let button = ButtonId::GestureButton;
    cfg.edit_device(&ConfigKey::legacy_model("device"), |d| {
        d.set_per_app_binding(&"exe:code.exe".into(), button, Some(Action::Copy));
    });
    cfg.enable_per_app_gestures(&ConfigKey::legacy_model("device"), &exact.into(), button);
    cfg.set_per_app_gesture_direction(
        &ConfigKey::legacy_model("device"),
        &exact.into(),
        button,
        GestureDirection::Up,
        Action::Undo,
    );

    let Binding::Gesture(directions) = &cfg.effective_bindings(
        &ConfigKey::legacy_model("device"),
        Some(AppContext::Profile(&exact.into())),
    )[&button] else {
        panic!("the exact profile's gesture map must win");
    };
    assert_eq!(directions[&GestureDirection::Up], Action::Undo);
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model("device"),
            Some(AppContext::Profile(&r"c:\apps\code_2\code.exe".into()))
        )[&button],
        Binding::Single(Action::Copy)
    );
}

#[test]
fn a_stash_for_an_undefined_alias_fails_to_load() {
    let source = "schema_version = 14\n[devices.mouse.per_app_disabled_gestures.\"app:editr\".Back]\nUp = \"Copy\"\n[apps.editor]\nlinux = \"editor\"\n";
    assert_matches!(
        load(source).expect_err("a misspelled alias in the stash must not load"),
        ConfigError::UndefinedAppAlias { device, key, .. }
            if device == "mouse" && key == "app:editr"
    );
}

#[test]
fn removing_an_app_profile_drops_its_stash() {
    let mut cfg = Config::default();
    cfg.enable_per_app_gestures(
        &ConfigKey::legacy_model("mouse"),
        &"com.example.App".into(),
        ButtonId::Back,
    );
    cfg.disable_per_app_gestures(
        &ConfigKey::legacy_model("mouse"),
        &"com.example.App".into(),
        ButtonId::Back,
    );
    assert!(cfg.edit_device(&ConfigKey::legacy_model("mouse"), |d| {
        d.remove_app_profile(&"com.example.App".into())
    }));
    assert!(cfg.devices["mouse"].per_app_bindings.is_empty());
    assert!(cfg.devices["mouse"].per_app_disabled_gestures.is_empty());
}

#[test]
fn an_app_direction_edit_changes_only_that_direction_of_a_sparse_map() {
    let mut cfg = Config::default();
    let sparse = BTreeMap::from([
        (GestureDirection::Click, Action::Copy),
        (GestureDirection::Up, Action::Undo),
    ]);
    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |d| {
        d.bindings
            .insert(ButtonId::Back, Binding::Gesture(sparse.clone()))
    });
    cfg.set_per_app_gesture_direction(
        &ConfigKey::legacy_model("mouse"),
        &"com.example.App".into(),
        ButtonId::Back,
        GestureDirection::Up,
        Action::Redo,
    );
    let mut expected = sparse;
    expected.insert(GestureDirection::Up, Action::Redo);
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("mouse"))
            .per_app_overrides(&"com.example.App".into())
            .unwrap()[&ButtonId::Back],
        Binding::Gesture(expected)
    );
}

/// A HID++ gesture source fills a sparse map's click with the gesture default,
/// not the button's single-action default. An app's first edit of another
/// direction, and turning its gestures off, must keep that click.
#[test]
fn sparse_hidpp_click_survives_app_direction_edit() {
    let (device, app) = ("mouse", "com.example.App");
    for button in ButtonId::ALL
        .into_iter()
        .filter(|button| button.is_hidpp_gesture_source())
    {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model(device), |d| {
            d.bindings.insert(
                button,
                Binding::Gesture(BTreeMap::from([(GestureDirection::Up, Action::Copy)])),
            )
        });
        let shown = |cfg: &Config| {
            crate::bindings::hidpp_gesture_maps_for(
                cfg,
                Some(&ConfigKey::legacy_model(device)),
                Some(AppContext::Profile(&app.into())),
            )[&button]
                .clone()
        };
        let mut expected = shown(&cfg);
        let click = expected[&GestureDirection::Click].clone();

        let mut turned_off = cfg.clone();
        turned_off.disable_per_app_gestures(&ConfigKey::legacy_model(device), &app.into(), button);
        assert_eq!(
            turned_off.effective_bindings(
                &ConfigKey::legacy_model(device),
                Some(AppContext::Profile(&app.into()))
            )[&button],
            Binding::Single(click.clone()),
            "{button:?}: turning inherited gestures off keeps their click"
        );

        cfg.set_per_app_gesture_direction(
            &ConfigKey::legacy_model(device),
            &app.into(),
            button,
            GestureDirection::Up,
            Action::Paste,
        );
        expected.insert(GestureDirection::Up, Action::Paste);
        assert_eq!(shown(&cfg), expected, "{button:?}: only Up changes");

        cfg.disable_per_app_gestures(&ConfigKey::legacy_model(device), &app.into(), button);
        assert_eq!(
            cfg.effective_bindings(
                &ConfigKey::legacy_model(device),
                Some(AppContext::Profile(&app.into()))
            )[&button],
            Binding::Single(click),
            "{button:?}: turning the app's own gestures off keeps the click"
        );
    }
}

/// After an exact profile is reset, its editor shows the `exe:` profile it
/// now falls back to; the next edit must start from that map, not Default.
#[test]
fn an_edit_after_resetting_an_exact_profile_starts_from_its_fallback() {
    let (device, exact, button) = ("mouse", r"c:\apps\code_1\code.exe", ButtonId::Back);
    let fallback_map = BTreeMap::from([
        (GestureDirection::Click, Action::Copy),
        (GestureDirection::Left, Action::Undo),
    ]);
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(device), |d| {
        d.bindings
            .insert(button, Binding::Single(Action::BrowserBack))
    });
    cfg.devices
        .get_mut(device)
        .unwrap()
        .per_app_bindings
        .insert(
            "exe:code.exe".into(),
            BTreeMap::from([(button, Binding::Gesture(fallback_map.clone()))]),
        );
    cfg.edit_device(&ConfigKey::legacy_model(device), |d| {
        d.set_per_app_binding(&exact.into(), button, Some(Action::Paste));
    });
    cfg.edit_device(&ConfigKey::legacy_model(device), |d| {
        d.set_per_app_binding(&exact.into(), button, None);
    });
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&exact.into()))
        )[&button],
        Binding::Gesture(fallback_map.clone()),
        "the reset exact profile shows its fallback"
    );

    cfg.set_per_app_gesture_direction(
        &ConfigKey::legacy_model(device),
        &exact.into(),
        button,
        GestureDirection::Up,
        Action::Redo,
    );
    let mut expected = fallback_map.clone();
    expected.insert(GestureDirection::Up, Action::Redo);
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model(device))
            .per_app_overrides(&exact.into())
            .unwrap()[&button],
        Binding::Gesture(expected)
    );

    cfg.edit_device(&ConfigKey::legacy_model(device), |d| {
        d.set_per_app_binding(&exact.into(), button, None);
    });
    cfg.disable_per_app_gestures(&ConfigKey::legacy_model(device), &exact.into(), button);
    assert_eq!(
        cfg.effective_bindings(
            &ConfigKey::legacy_model(device),
            Some(AppContext::Profile(&exact.into()))
        )[&button],
        Binding::Single(Action::Copy),
        "turning the shown gestures off keeps their click"
    );
    assert_eq!(
        cfg.devices[device].per_app_disabled_gestures[exact][&button],
        fallback_map
    );
    assert_eq!(
        cfg.effective_bindings(&ConfigKey::legacy_model(device), None)[&button],
        Binding::Single(Action::BrowserBack)
    );
}
