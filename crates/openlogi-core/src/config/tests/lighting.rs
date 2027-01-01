use super::*;
use crate::device::UnitId;

#[test]
fn lighting_roundtrips_per_device() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("g513"), |device| {
        device.lighting = Some(Lighting {
            enabled: true,
            color: "00aabb".parse().expect("valid hex"),
            brightness: crate::hid::Percent::clamped(75),
        });
    });
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("g513"))
            .lighting
            .as_ref(),
        Some(&Lighting {
            enabled: true,
            color: "00aabb".parse().expect("valid hex"),
            brightness: crate::hid::Percent::clamped(75),
        })
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("absent"))
            .lighting
            .as_ref(),
        None
    );
}

#[test]
fn standalone_light_settings_roundtrip_per_device() {
    let mut cfg = Config::default();
    cfg.edit_device(
        &ConfigKey::legacy_model("raw:046d:c900:ff43:0202:serial:glow"),
        |device| {
            device.light = Some(LightSettings {
                enabled: false,
                auto_camera: false,
                brightness_percent: crate::hid::Percent::clamped(65),
                temperature_kelvin: Some(4600),
                color: None,
            });
        },
    );
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model(
                "raw:046d:c900:ff43:0202:serial:glow"
            ))
            .light,
        Some(LightSettings {
            enabled: false,
            auto_camera: false,
            brightness_percent: crate::hid::Percent::clamped(65),
            temperature_kelvin: Some(4600),
            color: None,
        })
    );
    assert_eq!(
        restored.device(&ConfigKey::legacy_model("absent")).light,
        None
    );
}

#[test]
fn standalone_light_brightness_outside_percentage_range_is_rejected() {
    let error = toml::from_str::<Config>(
        r"
            schema_version = 3
            [devices.glow.light]
            enabled = true
            brightness_percent = 255
        ",
    )
    .expect_err("out-of-range brightness must fail");
    assert!(error.to_string().contains("between 0 and 100"));
}

#[test]
fn loading_a_config_rejects_brightness_above_one_hundred() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    for (section, field) in [("light", "brightness_percent"), ("lighting", "brightness")] {
        fs::write(
            &path,
            format!("schema_version = 3\n[devices.keyboard.{section}]\n{field} = 101\n"),
        )
        .expect("write config");
        let error = Config::load_from_path(&path).expect_err("101 was never a valid brightness");
        assert!(
            error
                .to_string()
                .contains("brightness must be between 0 and 100, got 101")
        );
    }
}

#[test]
fn standalone_light_camera_automation_roundtrips() {
    let mut cfg = Config::default();
    cfg.edit_device(
        &ConfigKey::legacy_model("raw:046d:c900:ff43:0202:serial:glow"),
        |device| {
            device.light = Some(LightSettings {
                enabled: true,
                auto_camera: true,
                brightness_percent: crate::hid::Percent::clamped(80),
                temperature_kelvin: Some(5000),
                color: None,
            });
        },
    );

    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model(
                "raw:046d:c900:ff43:0202:serial:glow"
            ))
            .light
            .map(|light| light.auto_camera),
        Some(true)
    );
}

#[test]
fn unparseable_lighting_color_is_rejected() {
    let error = toml::from_str::<Config>(
        r#"
            schema_version = 3
            [devices.g513.lighting]
            enabled = true
            color = "red"
            brightness = 50
        "#,
    )
    .expect_err("invalid RGB must fail");
    assert!(error.to_string().contains("invalid RGB color"));
}

#[test]
fn hash_prefixed_lighting_color_migrates_to_canonical_hex() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        r##"
            schema_version = 3
            [devices.g513.lighting]
            enabled = true
            color = "#ff0000"
            brightness = 50
        "##,
    )
    .expect("write config");

    let cfg = Config::load_from_path(&path).expect("load hash-prefixed color");
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g513"))
            .lighting
            .as_ref()
            .map(|lighting| lighting.color),
        Some(crate::color::Rgb::new(0xff, 0x00, 0x00))
    );

    cfg.save_to_path(&path).expect("save canonical color");
    let saved = fs::read_to_string(path).expect("read saved config");
    assert!(saved.contains("color = \"ff0000\""));
    assert!(!saved.contains("color = \"#"));
}

/// A light with no saved settings stays without: the agent writes nothing to it
/// when it reconnects, so saving defaults alongside the one command would
/// change the controls the user left alone.
#[test]
fn a_light_command_is_saved_only_in_settings_the_light_already_has() {
    use crate::device_order::{DeviceIdentity as Identity, DeviceStableId};
    use crate::hid::{DIRECT_DEVICE_INDEX, DeviceRoute, LightCommand};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    let route = DeviceRoute::RawHid {
        vendor_id: 0x046d,
        product_id: 0xc900,
        usage_page: 0xff43,
        usage_id: 0x0202,
        identity: "serial:glow".to_owned(),
    };
    let stable = DeviceStableId::from_parts(
        Some(&route),
        DIRECT_DEVICE_INDEX,
        Some("glow"),
        UnitId::UNKNOWN,
    );
    let identity = Identity::from_parts(Some("glow"), UnitId::UNKNOWN);
    let key = Config::default()
        .resolve_device_key(&stable, Some(&identity))
        .expect("a serial names the light");
    let dim = |path: &std::path::Path| {
        let mut edit = DeviceEdit::load(path, &stable, Some(&identity)).expect("load");
        edit.set(DeviceSetting::Light(LightCommand::BrightnessPercent(
            crate::hid::Percent::clamped(40),
        )))
        .expect("a light command is never refused");
        edit.commit().expect("save");
        Config::load_from_path(path)
            .expect("reload")
            .device(key.as_ref())
            .light
    };

    Config::default().save_to_path(&path).expect("save");
    assert_eq!(dim(&path), None);

    let mut config = Config::default();
    config.edit_device(key.as_ref(), |device| {
        device.light = Some(LightSettings::new(false, 80, Some(4000)));
    });
    config.save_to_path(&path).expect("save");
    assert_eq!(dim(&path), Some(LightSettings::new(false, 40, Some(4000))));
}
