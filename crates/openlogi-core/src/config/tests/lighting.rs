//! Keyboard RGB and standalone light settings, including colour parsing and its legacy form.

use super::*;

#[test]
fn lighting_roundtrips_per_device() {
    let mut cfg = Config::default();
    cfg.set_lighting(
        "g513",
        Lighting {
            enabled: true,
            color: "00aabb".parse().expect("valid hex"),
            brightness: 75,
            ..Lighting::default()
        },
    );
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored.lighting("g513"),
        Some(Lighting {
            enabled: true,
            color: "00aabb".parse().expect("valid hex"),
            brightness: 75,
            ..Lighting::default()
        })
    );
    assert_eq!(restored.lighting("absent"), None);
}

#[test]
fn standalone_light_settings_roundtrip_per_device() {
    let mut cfg = Config::default();
    cfg.set_light(
        "raw:046d:c900:ff43:0202:serial:glow",
        LightSettings {
            enabled: false,
            auto_camera: false,
            brightness_percent: 65,
            temperature_kelvin: Some(4600),
            color: None,
        },
    );
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored.light("raw:046d:c900:ff43:0202:serial:glow"),
        Some(LightSettings {
            enabled: false,
            auto_camera: false,
            brightness_percent: 65,
            temperature_kelvin: Some(4600),
            color: None,
        })
    );
    assert_eq!(restored.light("absent"), None);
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
fn standalone_light_camera_automation_roundtrips() {
    let mut cfg = Config::default();
    cfg.set_light(
        "raw:046d:c900:ff43:0202:serial:glow",
        LightSettings {
            enabled: true,
            auto_camera: true,
            brightness_percent: 80,
            temperature_kelvin: Some(5000),
            color: None,
        },
    );

    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .light("raw:046d:c900:ff43:0202:serial:glow")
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
        cfg.lighting("g513").map(|lighting| lighting.color),
        Some(crate::color::Rgb::new(0xff, 0x00, 0x00))
    );

    cfg.save_to_path(&path).expect("save canonical color");
    let saved = fs::read_to_string(path).expect("read saved config");
    assert!(saved.contains("color = \"ff0000\""));
    assert!(!saved.contains("color = \"#"));
}

/// A light that takes a command outside the settings app keeps it in the
/// settings saved for it. A light with none stays without: the agent writes
/// nothing to it when it reconnects, so saving defaults alongside the one
/// command would change the controls the user left alone.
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
    let stable =
        DeviceStableId::from_parts(Some(&route), DIRECT_DEVICE_INDEX, Some("glow"), [0; 4]);
    let identity = Identity::from_parts(Some("glow"), [0; 4]);
    let key = Config::default()
        .resolve_device_key(&stable, Some(&identity))
        .expect("a serial names the light");
    let dim = |path: &std::path::Path| {
        let mut edit = DeviceEdit::load(path, &stable, Some(&identity)).expect("load");
        edit.set(DeviceSetting::Light(LightCommand::BrightnessPercent(40)))
            .expect("a light command is never refused");
        edit.commit().expect("save");
        Config::load_from_path(path)
            .expect("reload")
            .light(key.as_str())
    };

    Config::default().save_to_path(&path).expect("save");
    assert_eq!(dim(&path), None);

    let mut config = Config::default();
    config.set_light(key.as_str(), LightSettings::new(false, 80, Some(4000)));
    config.save_to_path(&path).expect("save");
    assert_eq!(dim(&path), Some(LightSettings::new(false, 40, Some(4000))));
}

#[test]
fn old_lighting_is_fixed_and_extended_settings_survive_a_file_save() {
    use crate::config::lighting::LightingEffect;
    let old: Lighting = toml::from_str("color = '001122'\nbrightness = 42").unwrap();
    assert_eq!(old.effect, LightingEffect::Fixed);
    assert!(old.keys.is_empty());
    assert_eq!(old.power_saving, None);
    assert_eq!(old.game_mode_keys, None);

    let lighting: Lighting = toml::from_str(
        r"
        effect = { wave = { direction = 'center_in', saturated = false } }
        bar = { effect = { signature = { preset = 'neon' } } }
        startup = { enabled = true }
        power_saving = { idle_seconds = 60, off_seconds = 120 }
        game_mode_keys = [3, 71]
    ",
    )
    .unwrap();
    let mut cfg = Config::default();
    cfg.set_lighting("g512", lighting.clone());
    assert_eq!(write_and_read(&cfg).lighting("g512"), Some(lighting));
}

#[test]
fn physical_keys_and_bar_leds_have_distinct_names() {
    use crate::config::lighting::Position::{Bar, Key};
    let light: Lighting =
        toml::from_str("keys = { w = '123456', LShift = '#ff00ff', Bar33 = 'ff1234' }").unwrap();
    assert_eq!(
        light.keys.keys().map(|k| k.position()).collect::<Vec<_>>(),
        [Key(0x1a), Key(0xe1), Bar(33)]
    );
    assert_eq!(
        toml::from_str::<Lighting>(&toml::to_string(&light).unwrap()).unwrap(),
        light
    );
}

#[test]
fn invalid_lighting_fields_fail_while_loading() {
    for input in [
        "keys = { W = 'ffffff', w = '000000' }",
        "keys = { A = 'fffffg' }",
        "keys = { Bar34 = 'ffffff' }",
        "effect = { on_device = 8 }",
        "effect = { ripple = { rate_ms = 201 } }",
        "effect = { breathing = { period_ms = 0 } }",
        "game_mode_keys = [128]",
    ] {
        toml::from_str::<Lighting>(input).expect_err(input);
    }
}

#[test]
fn standalone_lighting_parses_all_effect_shapes_and_round_trips() {
    for effect in [
        "'fixed'",
        "'off'",
        "{ breathing = {} }",
        "{ cycle = {} }",
        "{ wave = { direction = 'vertical' } }",
        "{ ripple = {} }",
        "{ signature = { preset = 'reminds_me_of' } }",
        "{ on_device = 0 }",
    ] {
        let light = format!("effect = {effect}").parse::<Lighting>().unwrap();
        assert_eq!(
            toml::to_string(&light)
                .unwrap()
                .parse::<Lighting>()
                .unwrap(),
            light
        );
    }
}

#[test]
fn nested_lighting_colors_accept_one_optional_hash() {
    let source = "
bar = { color = '#001020' }
effect = { signature = { preset = 'neon', color1 = '#ff00ab', color2 = '#123456' } }
startup = { enabled = true, color1 = '#001122', color2 = '#ffabba' }";
    let plain = toml::from_str::<Lighting>(&source.replace('#', "")).unwrap();
    assert_eq!(toml::from_str::<Lighting>(source).unwrap(), plain);
    toml::from_str::<Lighting>(&source.replace('#', "##")).unwrap_err();
}
