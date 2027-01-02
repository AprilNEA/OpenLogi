use std::collections::BTreeSet;

use super::*;

#[test]
fn config_keys_preserve_released_spellings_and_exact_identity() {
    let source = r#"schema_version = 13
selected_device = "serial:MiXeD"
[devices."serial:MiXeD"]
host_switch_targets = ["Legacy Model", "serial:mixed"]
[devices."serial:mixed"]
enabled = false
[devices."Legacy Model"]
"#;
    let config: Config = toml::from_str(source).expect("released string keys");
    let physical =
        crate::device_order::PhysicalDeviceKey::parse("serial:MiXeD").expect("physical serial key");
    let key = ConfigKey::from(physical.clone());
    assert_eq!(key, physical.as_ref().clone());
    assert_eq!(config.selected_device(), Some(&key));
    assert!(config.device(&key).enabled);
    assert!(
        !config
            .device(&ConfigKey::legacy_model("serial:mixed"))
            .enabled
    );
    assert_eq!(
        config
            .devices
            .keys()
            .map(ConfigKey::as_str)
            .collect::<Vec<_>>(),
        ["Legacy Model", "serial:MiXeD", "serial:mixed"]
    );
    assert_eq!(
        config
            .device(&key)
            .host_switch_targets
            .iter()
            .map(ConfigKey::as_str)
            .collect::<Vec<_>>(),
        ["Legacy Model", "serial:mixed"]
    );
    let encoded = toml::to_string(&config).expect("serialize keys");
    let value: toml::Value = toml::from_str(&encoded).expect("saved TOML");
    let original: toml::Value = toml::from_str(source).expect("original TOML");
    assert_eq!(value["selected_device"], original["selected_device"]);
    assert_eq!(
        value["devices"]
            .as_table()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        original["devices"]
            .as_table()
            .unwrap()
            .keys()
            .collect::<Vec<_>>()
    );
    assert_eq!(
        value["devices"]["serial:MiXeD"]["host_switch_targets"],
        original["devices"]["serial:MiXeD"]["host_switch_targets"]
    );
    let keys = std::collections::HashSet::from([
        key.clone(),
        ConfigKey::legacy_model("serial:mixed"),
        key,
    ]);
    assert_eq!(keys.len(), 2);
}

#[test]
fn rejects_next_schema_version_but_accepts_v1() {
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
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("keyboard"))
            .disabled_keys
            .as_ref(),
        None
    );

    let disabled_keys = BTreeSet::from([DisableKey::CapsLock, DisableKey::WindowsCommand]);
    config.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
        device.disabled_keys = Some(disabled_keys.clone());
    });
    file.save(&config).expect("save v10 config");

    let saved = fs::read_to_string(&path).expect("read saved config");
    assert!(
        saved.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")),
        "saved header: {saved}"
    );
    let reloaded = Config::load_from_path(&path).expect("reload v10 config");
    assert_eq!(
        reloaded
            .device(&ConfigKey::legacy_model("keyboard"))
            .disabled_keys
            .as_ref(),
        Some(&disabled_keys)
    );
}

/// A v13 file has none of the keypad's LCD settings. It loads with them unset,
/// a save stamps the current schema without writing the unset ones, and a set
/// one survives the round trip.
#[test]
fn v13_without_console_settings_loads_and_a_save_stamps_the_current_schema() {
    const KEYPAD: &str = "unit:01020304";
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        "schema_version = 13\n[devices.\"unit:01020304\".bindings]\ngridTopLeft = \"Copy\"\n",
    )
    .expect("write v13 keypad config");

    let (config, mut file) = ConfigFile::load_from_path(&path).expect("load v13 keypad config");
    assert_eq!(config.schema_version, SCHEMA_VERSION);
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model(KEYPAD))
            .key_display_brightness,
        None
    );
    file.save(&config).expect("save keypad config");
    let mut saved = fs::read_to_string(&path).expect("read saved config");
    assert!(
        saved.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")),
        "saved header: {saved}"
    );
    for field in ["key_display_brightness", "key_faces", "live_keys"] {
        assert!(!saved.contains(field), "unset `{field}` was saved: {saved}");
    }

    saved.push_str(
        "\n[devices.\"unit:01020304\".key_faces.gridTopLeft]\n\
         label = \"Build\"\n",
    );
    fs::write(&path, saved).expect("add a key face");
    let (config, mut file) = ConfigFile::load_from_path(&path).expect("load console settings");
    file.save(&config).expect("save console settings");
    let reloaded = Config::load_from_path(&path).expect("reload console settings");
    let faces = &reloaded.devices[KEYPAD].key_faces;
    assert_eq!(
        faces.values().next().and_then(|face| face.label.as_deref()),
        Some("Build")
    );
}

#[test]
fn a_v12_file_keeps_its_settings_when_a_drag_hold_moves_it_to_the_current_schema() {
    use crate::binding::{DragHoldBinding, HeldDrag, WheelHoldBinding};
    use crate::config::MicrophoneIndicatorPosition;

    const KEY: &str = "unit:4f4c4401";

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        r#"schema_version = 12
[app_settings]
microphone_mute_indicator = true
microphone_indicator_position = "bottom_left"
[flow]
clipboard = false
[devices."unit:4f4c4401".bindings]
Back = "MouseButton6"
Forward = { click = "Copy", wheel = "HorizontalScroll" }
"#,
    )
    .expect("write v12 config");

    let (mut config, mut file) = ConfigFile::load_from_path(&path).expect("load v12 config");
    config.edit_device(&ConfigKey::legacy_model(KEY), |device| {
        device.set_drag_hold(ButtonId::Back, Some(HeldDrag::TwoFingerSwipe));
    });
    file.save(&config).expect("save the current schema");

    let saved = fs::read_to_string(&path).expect("read saved config");
    assert!(
        saved.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")),
        "saved header: {saved}"
    );
    let reloaded = Config::load_from_path(&path).expect("reload the current schema");
    assert!(reloaded.app_settings.microphone_mute_indicator);
    assert_eq!(
        reloaded.app_settings.microphone_indicator_position,
        MicrophoneIndicatorPosition::BottomLeft
    );
    assert!(!reloaded.flow.clipboard);
    assert_eq!(
        reloaded.device(&ConfigKey::legacy_model(KEY)).bindings,
        BTreeMap::from([
            (
                ButtonId::Back,
                Binding::DragHold(DragHoldBinding::new(
                    Action::MouseButton6,
                    HeldDrag::TwoFingerSwipe
                ))
            ),
            (
                ButtonId::Forward,
                Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::Copy))
            ),
        ])
    );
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
