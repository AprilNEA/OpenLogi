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
fn v11_preserves_settings_and_backs_up_before_saving_without_analog() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let source = r#"schema_version = 11
[devices.keyboard]
fn_lock = true
[devices.keyboard.identity]
display_name = "G512 X 75"
kind = "keyboard"
capabilities = { buttons = false, pointer = false, lighting = true, scroll_inversion = false }
[devices.keyboard.lighting]
color = '#112233'
keys = { W = 'ff8000', Bar33 = 'abcdef' }
[devices.keyboard.links."direct:046d:c35f".overrides.lighting]
color = '#abcdef'
keys = { LCtrl = 'ff0000' }
[devices.keyboard.links."receiver:82839805:slot:1"]
"#;
    fs::write(&path, source).unwrap();
    let (config, mut file) = ConfigFile::load_from_path(&path).unwrap();
    let keyboard = &config.devices["keyboard"];
    assert_eq!(keyboard.analog, None);
    assert_eq!(keyboard.fn_lock, Some(true));
    assert_eq!(
        config.lighting("keyboard").unwrap().color.packed(),
        0x0011_2233
    );
    file.save(&config).unwrap();
    let saved = fs::read_to_string(&path).unwrap();
    assert!(saved.starts_with(&format!("schema_version = {SCHEMA_VERSION}\n")));
    assert!(!saved.contains("analog"));
    assert_eq!(
        fs::read_to_string(dir.path().join("config.toml.v11.bak")).unwrap(),
        source
    );
    let saved = Config::load_from_path(&path).unwrap();
    assert_eq!(saved.devices, config.devices);
    let device = &saved.devices["keyboard"];
    assert_eq!(device.analog, None);
    assert_eq!(device.identity.as_ref().unwrap().display_name, "G512 X 75");
    assert_eq!(device.links.len(), 2);
    let direct = device.effective_lighting("direct:046d:c35f").unwrap();
    assert_eq!(direct.color.packed(), 0x00ab_cdef);
    assert_eq!(direct.keys[&"LCtrl".parse().unwrap()].packed(), 0x00ff_0000);
    let base = device
        .effective_lighting("receiver:82839805:slot:1")
        .unwrap();
    assert_eq!(base.keys[&"W".parse().unwrap()].packed(), 0x00ff_8000);
    assert_eq!(base.keys[&"Bar33".parse().unwrap()].packed(), 0x00ab_cdef);
}
