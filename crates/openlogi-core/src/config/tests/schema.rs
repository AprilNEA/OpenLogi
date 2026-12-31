use std::collections::BTreeSet;

use super::*;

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
    assert_eq!(config.device("keyboard").disabled_keys.as_ref(), None);

    let disabled_keys = BTreeSet::from([DisableKey::CapsLock, DisableKey::WindowsCommand]);
    config.edit_device("keyboard", |device| {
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
        reloaded.device("keyboard").disabled_keys.as_ref(),
        Some(&disabled_keys)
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
    config.edit_device(KEY, |device| {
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
        reloaded.device(KEY).bindings,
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
