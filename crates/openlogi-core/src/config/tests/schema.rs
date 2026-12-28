//! Schema versions and the strictness of the current one.

use std::collections::BTreeSet;

use super::*;

#[test]
fn rejects_next_schema_version_but_accepts_v1() {
    // A future version is rejected loudly; the current and older versions
    // load (older ones migrate through the shim).
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let future = SCHEMA_VERSION + 1;
    fs::write(&path, format!("schema_version = {future}\n")).expect("write");
    let error = Config::load_from_path(&path).expect_err("next schema should fail");
    assert_matches!(
        error,
        ConfigError::UnsupportedSchemaVersion { found, .. } if found == future
    );

    fs::write(&path, "schema_version = 1\n").expect("write");
    assert!(
        Config::load_from_path(&path).is_ok(),
        "v1 should still load"
    );
}

#[test]
fn future_version_is_rejected_before_incompatible_fields_are_parsed() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        "schema_version = 99\n[app_settings]\nthumbwheel_sensitivity = \"future\"\n",
    )
    .expect("write");
    assert_matches!(
        Config::load_from_path(&path).expect_err("future schema must fail by version"),
        ConfigError::UnsupportedSchemaVersion { found: 99, .. }
    );
}

#[test]
fn v9_without_disabled_keys_loads_and_a_save_stamps_the_current_schema() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        "schema_version = 9\n[devices.keyboard]\nfn_lock = true\n",
    )
    .expect("write v9 config");

    let (mut config, mut file) = ConfigFile::load_from_path(&path).expect("load v9 config");
    assert_eq!(config.schema_version, SCHEMA_VERSION);
    assert_eq!(config.disabled_keys("keyboard"), None);

    let disabled_keys = BTreeSet::from([DisableKey::CapsLock, DisableKey::WindowsCommand]);
    config.set_disabled_keys("keyboard", disabled_keys.clone());
    file.save(&config).expect("save v10 config");

    let saved = fs::read_to_string(&path).expect("read saved config");
    assert!(
        saved.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")),
        "saved header: {saved}"
    );
    let reloaded = Config::load_from_path(&path).expect("reload v10 config");
    assert_eq!(reloaded.disabled_keys("keyboard"), Some(&disabled_keys));
}

#[test]
fn schema_version_zero_is_rejected() {
    let temp = tempfile::tempdir().expect("tempdir");
    let path = temp.path().join("config.toml");
    fs::write(&path, "schema_version = 0\n").expect("write config");

    assert!(matches!(
        Config::load_from_path(&path),
        Err(ConfigError::UnsupportedSchemaVersion { found: 0, .. })
    ));
}

#[test]
fn current_schema_rejects_unknown_and_obsolete_fields() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        "schema_version = 6\n[app_settings]\nthumbwheel_sensitivty = 14\n",
    )
    .expect("write typo");
    assert_matches!(
        Config::load_from_path(&path).expect_err("typo must fail"),
        ConfigError::Parse { .. }
    );

    fs::write(
        &path,
        r#"schema_version = 6
[devices.mouse.identity]
display_name = "Mouse"
kind = "mouse"
capabilities = { buttons = true, pointer = true, lighting = false, scroll_inversion = false, typo = true }
"#,
    )
    .expect("write nested typo");
    assert_matches!(
        Config::load_from_path(&path).expect_err("nested typo must fail"),
        ConfigError::Parse { .. }
    );

    fs::write(
        &path,
        "schema_version = 6\n[devices.mouse]\ngesture_owner = \"Off\"\n",
    )
    .expect("write obsolete field");
    assert_matches!(
        Config::load_from_path(&path).expect_err("current-schema legacy field must fail"),
        ConfigError::ObsoleteField { .. }
    );
}

#[test]
fn persisted_numeric_contracts_reject_unsafe_values() {
    for body in [
        "schema_version = 6\n[app_settings]\nthumbwheel_sensitivity = 0\n",
        "schema_version = 6\n[app_settings]\nthumbwheel_sensitivity = 101\n",
        "schema_version = 6\n[app_settings]\nthumbwheel_sensitivity = -2147483648\n",
        "schema_version = 6\n[app_settings]\nvertical_scroll_sensitivity = 0\n",
        "schema_version = 6\n[app_settings]\nvertical_scroll_sensitivity = 101\n",
        "schema_version = 6\n[app_settings]\nvertical_scroll_sensitivity = -2147483648\n",
        "schema_version = 6\n[devices.mouse]\nthumbwheel_sensitivity = -1\n",
        "schema_version = 6\n[devices.mouse]\ndpi = 65536\n",
        "schema_version = 6\n[devices.mouse]\ndpi_presets = [800, 70000]\n",
    ] {
        assert!(toml::from_str::<Config>(body).is_err(), "accepted: {body}");
    }
}

#[test]
fn v11_shortcuts_load_unnamed_and_save_as_bare_chords_beside_named_ones() {
    use crate::binding::{ActionRingSlot, CustomShortcut, ShortcutLabel};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let v11 = "schema_version = 11\n\
        [devices.mouse.bindings]\n\
        Back = { CustomShortcut = \"Ctrl+K\" }\n\
        [devices.mouse.bindings.GestureButton]\n\
        Up = { CustomShortcut = \"Ctrl+Up\" }\n\
        [devices.mouse.per_app_bindings.\"com.example.editor\"]\n\
        Forward = { CustomShortcut = \"Ctrl+J\" }\n\
        [devices.mouse.action_ring.default.slots]\n\
        Top = { action = { CustomShortcut = \"Ctrl+L\" } }\n";
    fs::write(&path, v11).expect("write v11 config");
    let unnamed = |chord: &str| Action::CustomShortcut(chord.parse().expect("valid chord"));

    let (mut config, mut file) = ConfigFile::load_from_path(&path).expect("load v11 config");
    assert_eq!(config.schema_version, SCHEMA_VERSION);
    let bindings = config.stored_bindings("mouse");
    assert_eq!(
        bindings.get(&ButtonId::Back),
        Some(&Binding::Single(unnamed("Ctrl+K")))
    );
    let Some(Binding::Gesture(gesture)) = bindings.get(&ButtonId::GestureButton) else {
        panic!("the gesture button keeps its gesture map");
    };
    assert_eq!(
        gesture.get(&GestureDirection::Up),
        Some(&unnamed("Ctrl+Up"))
    );
    assert_eq!(
        config
            .per_app_overrides("mouse", "com.example.editor")
            .and_then(|overrides| overrides.get(&ButtonId::Forward)),
        Some(&unnamed("Ctrl+J"))
    );
    assert_eq!(
        config.action_ring("mouse").default.slots[&ActionRingSlot::Top].action(),
        &unnamed("Ctrl+L")
    );

    // Naming one shortcut stores it as a table; the others stay bare strings.
    let named = Action::CustomShortcut(
        CustomShortcut::new("Ctrl+J".parse().expect("valid chord"))
            .with_label(Some(ShortcutLabel::try_new("Jump").expect("valid name"))),
    );
    config.set_per_app_binding(
        "mouse",
        "com.example.editor",
        ButtonId::Forward,
        Some(named.clone()),
    );
    file.save(&config).expect("save v12 config");

    let saved = fs::read_to_string(&path).expect("read saved config");
    assert!(
        saved.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")),
        "saved header: {saved}"
    );
    for bare in ["\"Ctrl+K\"", "\"Ctrl+Up\"", "\"Ctrl+L\""] {
        assert!(
            saved.contains(&format!("CustomShortcut = {bare}")),
            "{bare} stays bare: {saved}"
        );
    }
    assert!(
        saved.contains("label = \"Jump\""),
        "the name is saved: {saved}"
    );

    let reloaded = Config::load_from_path(&path).expect("reload v12 config");
    assert_eq!(
        reloaded
            .per_app_overrides("mouse", "com.example.editor")
            .and_then(|overrides| overrides.get(&ButtonId::Forward)),
        Some(&named)
    );
    assert_eq!(reloaded.stored_bindings("mouse"), bindings);
}
