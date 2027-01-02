//! Per-device settings: DPI and its presets, SmartShift, scroll inversion and resolution, the smooth wheel and its momentum scrolling, keeping the OS layout, the report rate, the camera preview's mode, and the stored bindings.

use super::*;
use std::collections::BTreeSet;

#[test]
fn dpi_roundtrips_per_device() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored.device(&ConfigKey::legacy_model("2b042")).dpi,
        Some(Dpi::new(1600))
    );
    assert_eq!(
        restored.device(&ConfigKey::legacy_model("absent")).dpi,
        None
    );
}

/// A keypad's LCD brightness is saved per device, stays out of
/// `config.toml` until set, and is saved through [`DeviceEdit`] like the
/// other agent settings `openlogi api --save` writes.
#[test]
fn key_display_brightness_roundtrips_and_saves_through_a_device_edit() {
    use crate::device_order::{DeviceIdentity, DeviceStableId};

    let keypad = &ConfigKey::legacy_model("keypad");
    let mut cfg = Config::default();
    assert_eq!(cfg.device(keypad).key_display_brightness, None);
    assert!(
        !toml::to_string(&cfg)
            .expect("serialize")
            .contains("key_display_brightness")
    );
    let level = KeyDisplayBrightness::try_new(60).expect("in range");
    cfg.edit_device(keypad, |device| device.key_display_brightness = Some(level));
    assert_eq!(
        write_and_read(&cfg).device(keypad).key_display_brightness,
        Some(level)
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    Config::default().save_to_path(&path).expect("save");
    let identity = DeviceIdentity::Unit([0x01, 0x02, 0x03, 0x04].into());
    let stable = DeviceStableId::Direct {
        vendor_id: 0x046d,
        product_id: 0xc354,
        identity: identity.clone(),
    };
    let mut edit = DeviceEdit::load(&path, &stable, Some(&identity)).expect("load");
    edit.set(DeviceSetting::KeyDisplayBrightness(level))
        .expect("set");
    edit.commit().expect("commit");
    let saved = Config::load_from_path(&path).expect("reload");
    assert_eq!(
        saved.devices["unit:01020304"].key_display_brightness,
        Some(level)
    );
}

#[test]
fn disabled_keys_roundtrip_and_clear_per_device() {
    let mut cfg = Config::default();
    let desired = BTreeSet::from([DisableKey::CapsLock, DisableKey::WindowsCommand]);

    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("keyboard"))
            .disabled_keys
            .as_ref(),
        None
    );
    cfg.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
        device.disabled_keys = Some(desired.clone());
    });
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("keyboard"))
            .disabled_keys
            .as_ref(),
        Some(&desired)
    );

    cfg.devices.get_mut("keyboard").unwrap().disabled_keys = None;
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("keyboard"))
            .disabled_keys
            .as_ref(),
        None
    );
}

#[test]
fn smartshift_roundtrips_per_device() {
    let mut cfg = Config::default();
    let smartshift = SmartShift {
        mode: WheelMode::Ratchet,
        auto_disengage: SmartShiftAutoDisengage::Threshold(
            SmartShiftThreshold::try_new(16).expect("valid threshold"),
        ),
        tunable_torque: Some(TunableTorque::try_new(30).expect("valid torque")),
    };
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.smartshift = Some(smartshift);
    });
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("2b042"))
            .smartshift,
        Some(smartshift)
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("absent"))
            .smartshift,
        None
    );
}

#[test]
fn invert_scroll_roundtrips_per_device() {
    let mut cfg = Config::default();
    assert!(!cfg.device(&ConfigKey::legacy_model("2b042")).invert_scroll);
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.invert_scroll = true;
    });
    let restored = write_and_read(&cfg);
    assert!(
        restored
            .device(&ConfigKey::legacy_model("2b042"))
            .invert_scroll
    );
    assert!(
        !restored
            .device(&ConfigKey::legacy_model("absent"))
            .invert_scroll
    );
}

#[test]
fn default_invert_scroll_is_omitted_from_toml() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.invert_scroll = false;
    });
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(
        !body.contains("invert_scroll"),
        "default invert_scroll should be omitted: {body}"
    );
}

#[test]
fn keep_os_layout_defaults_on_and_roundtrips_per_device() {
    let mut cfg = Config::default();
    assert!(
        cfg.device(&ConfigKey::legacy_model("2b042"))
            .keep_os_layout()
    );
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.keep_os_layout = Some(false);
    });
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(body.contains("keep_os_layout = false"), "{body}");
    let restored = write_and_read(&cfg);
    assert!(
        !restored
            .device(&ConfigKey::legacy_model("2b042"))
            .keep_os_layout()
    );
    assert!(
        restored
            .device(&ConfigKey::legacy_model("absent"))
            .keep_os_layout()
    );
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.keep_os_layout = Some(true);
    });
    assert!(
        write_and_read(&cfg)
            .device(&ConfigKey::legacy_model("2b042"))
            .keep_os_layout()
    );
}

#[test]
fn unset_keep_os_layout_is_omitted_from_toml() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.invert_scroll = true;
    });
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(!body.contains("keep_os_layout"), "{body}");
}

#[test]
fn smooth_wheel_defaults_off_and_roundtrips_per_device() {
    let mut cfg = Config::default();
    assert!(!cfg.device(&ConfigKey::legacy_model("mouse")).smooth_wheel);
    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.smooth_wheel = true;
    });
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(body.contains("smooth_wheel = true"), "{body}");
    let restored = write_and_read(&cfg);
    assert!(
        restored
            .device(&ConfigKey::legacy_model("mouse"))
            .smooth_wheel
    );
    assert!(
        !restored
            .device(&ConfigKey::legacy_model("absent"))
            .smooth_wheel
    );
    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.smooth_wheel = false;
    });
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(!body.contains("smooth_wheel"), "off is omitted: {body}");
    assert!(
        !write_and_read(&cfg)
            .device(&ConfigKey::legacy_model("mouse"))
            .smooth_wheel
    );
}

#[test]
fn a_smooth_wheel_opt_in_survives_route_adoption() {
    let route = "receiver:82839805:slot:2";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(route), |device| {
        device.smooth_wheel = true;
    });
    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:4f4c4403").expect("valid");
    assert!(config.adopt_route(&canonical, route, None));
    assert!(
        !config.devices.contains_key(route),
        "sanity: the route entry folded"
    );
    assert!(
        config
            .device(&ConfigKey::legacy_model("unit:4f4c4403"))
            .smooth_wheel
    );
}

#[test]
fn g_key_owner_mode_and_profile_bindings_roundtrip() {
    use crate::binding::{GKey, GKeyProfile, GKeySlot, ModeKey};
    use crate::config::{GKeyOwner, GamingKeyMode};
    let mut cfg = Config::default();
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(!body.contains("g_key_owner") && !body.contains("gaming_key_mode"));
    cfg.edit_device(&ConfigKey::legacy_model("g915"), |device| {
        device.g_key_owner = GKeyOwner::OpenLogi;
    });
    cfg.edit_device(&ConfigKey::legacy_model("g915"), |device| {
        device.gaming_key_mode = GamingKeyMode::NineButtons;
    });
    let m2_g1 = ButtonId::GKey(GKeySlot {
        profile: GKeyProfile::M2,
        key: GKey::G1,
    });
    cfg.edit_device(&ConfigKey::legacy_model("g915"), |device| {
        device.bindings.insert(m2_g1, Binding::Single(Action::Copy));
    });
    cfg.edit_device(&ConfigKey::legacy_model("g915"), |device| {
        device.bindings.insert(
            ButtonId::ModeKey(ModeKey::MacroRecord),
            Binding::Single(Action::Paste),
        );
    });
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(body.contains("g_key_owner = \"openlogi\""), "{body}");
    assert!(
        body.contains("gaming_key_mode = \"nine_buttons\""),
        "{body}"
    );
    assert!(body.contains("\"M2:KeyG1\" = \"Copy\""), "{body}");
    assert!(body.contains("KeyMR = \"Paste\""), "{body}");
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("g915"))
            .g_key_owner,
        GKeyOwner::OpenLogi
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("g915"))
            .gaming_key_mode,
        GamingKeyMode::NineButtons
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("g915"))
            .bindings
            .get(&m2_g1),
        Some(&Binding::Single(Action::Copy))
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("absent"))
            .g_key_owner,
        GKeyOwner::Keyboard
    );
}

#[test]
fn g_key_profile_names_are_trimmed_cleared_when_blank_and_folded() {
    use crate::binding::GKeyProfile;
    let route = "receiver:82839805:slot:4";
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model(route), |device| {
        device.set_g_key_profile_name(GKeyProfile::M2, "  Work  ");
    });
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(body.contains("M2 = \"Work\""), "{body}");
    let mut restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model(route))
            .g_key_profile_name(GKeyProfile::M2),
        Some("Work")
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model(route))
            .g_key_profile_name(GKeyProfile::M1),
        None
    );

    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:4f4c4405").expect("valid");
    assert!(restored.adopt_route(&canonical, route, None));
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("unit:4f4c4405"))
            .g_key_profile_name(GKeyProfile::M2),
        Some("Work"),
        "a name follows the device onto its identity key"
    );

    restored.edit_device(&ConfigKey::legacy_model("unit:4f4c4405"), |device| {
        device.set_g_key_profile_name(GKeyProfile::M2, "   ");
    });
    let body = toml::to_string_pretty(&restored).expect("serialize");
    assert!(!body.contains("g_key_profile_names"), "{body}");
}

#[test]
fn the_g_key_choices_survive_route_adoption() {
    use crate::config::{GKeyOwner, GamingKeyMode};
    let route = "receiver:82839805:slot:3";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(route), |device| {
        device.g_key_owner = GKeyOwner::OpenLogi;
    });
    config.edit_device(&ConfigKey::legacy_model(route), |device| {
        device.gaming_key_mode = GamingKeyMode::NineButtons;
    });
    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:4f4c4404").expect("valid");
    assert!(config.adopt_route(&canonical, route, None));
    assert!(!config.devices.contains_key(route));
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("unit:4f4c4404"))
            .g_key_owner,
        GKeyOwner::OpenLogi
    );
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("unit:4f4c4404"))
            .gaming_key_mode,
        GamingKeyMode::NineButtons
    );
}

#[test]
fn thumbwheel_sensitivity_clears_an_override_at_the_app_wide_value() {
    use crate::config::ThumbwheelSensitivity;

    let mut config = Config::default();
    let inherited = config.app_settings.thumbwheel_sensitivity;
    assert!(
        !config.set_device_thumbwheel_sensitivity(&ConfigKey::legacy_model("absent"), inherited)
    );
    assert!(!config.devices.contains_key("absent"));

    assert!(config.set_device_thumbwheel_sensitivity(
        &ConfigKey::legacy_model("mouse"),
        ThumbwheelSensitivity::MIN
    ));
    assert!(!config.set_device_thumbwheel_sensitivity(
        &ConfigKey::legacy_model("mouse"),
        ThumbwheelSensitivity::MIN
    ));
    assert_eq!(
        write_and_read(&config).thumbwheel_sensitivity(&ConfigKey::legacy_model("mouse")),
        ThumbwheelSensitivity::MIN
    );
    assert!(config.set_device_thumbwheel_sensitivity(&ConfigKey::legacy_model("mouse"), inherited));
    let body = toml::to_string_pretty(&config).expect("serialize");
    assert!(
        !body.contains("thumbwheel_sensitivity"),
        "a cleared override is omitted: {body}"
    );
    config.app_settings.thumbwheel_sensitivity = ThumbwheelSensitivity::MAX;
    assert_eq!(
        write_and_read(&config).thumbwheel_sensitivity(&ConfigKey::legacy_model("mouse")),
        ThumbwheelSensitivity::MAX
    );
}

#[test]
fn momentum_scrolling_overrides_per_device_and_falls_back_to_the_app_wide_value() {
    use crate::config::MomentumScrolling;
    let mut cfg = Config::default();
    cfg.app_settings.momentum_scrolling.enabled = true;
    assert!(!cfg.set_device_momentum_scrolling(
        &ConfigKey::legacy_model("absent"),
        cfg.app_settings.momentum_scrolling
    ));
    assert!(!cfg.devices.contains_key("absent"));
    assert_eq!(
        cfg.momentum_scrolling(&ConfigKey::legacy_model("mouse")),
        cfg.app_settings.momentum_scrolling
    );
    let own = MomentumScrolling {
        enabled: false,
        glide_ms: 800,
        ..MomentumScrolling::default()
    };
    assert!(cfg.set_device_momentum_scrolling(&ConfigKey::legacy_model("mouse"), own));
    assert!(!cfg.set_device_momentum_scrolling(&ConfigKey::legacy_model("mouse"), own));
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored.momentum_scrolling(&ConfigKey::legacy_model("mouse")),
        own
    );
    assert!(
        restored
            .momentum_scrolling(&ConfigKey::legacy_model("absent"))
            .enabled,
        "a device without an override follows the app-wide value"
    );
    assert!(cfg.set_device_momentum_scrolling(
        &ConfigKey::legacy_model("mouse"),
        cfg.app_settings.momentum_scrolling
    ));
    assert!(!cfg.set_device_momentum_scrolling(
        &ConfigKey::legacy_model("mouse"),
        cfg.app_settings.momentum_scrolling
    ));
    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(
        !body.contains("[devices.mouse.momentum_scrolling]"),
        "a cleared override is omitted: {body}"
    );
    assert!(
        write_and_read(&cfg)
            .momentum_scrolling(&ConfigKey::legacy_model("mouse"))
            .enabled
    );
}

#[test]
fn a_momentum_override_survives_route_adoption() {
    use crate::config::MomentumScrolling;
    let route = "receiver:82839805:slot:2";
    let mut config = Config::default();
    let own = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    };
    config.set_device_momentum_scrolling(&ConfigKey::legacy_model(route), own);
    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:4f4c4403").expect("valid");
    assert!(config.adopt_route(&canonical, route, None));
    assert_eq!(
        config.momentum_scrolling(&ConfigKey::legacy_model("unit:4f4c4403")),
        own
    );
}

#[test]
fn scroll_resolution_roundtrips_all_three_states() {
    let mut cfg = Config::default();
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("mouse"))
            .scroll_resolution,
        None
    );

    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.scroll_resolution = Some(ScrollResolution::Low);
    });
    let low = write_and_read(&cfg);
    assert_eq!(
        low.device(&ConfigKey::legacy_model("mouse"))
            .scroll_resolution,
        Some(ScrollResolution::Low)
    );

    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.scroll_resolution = Some(ScrollResolution::High);
    });
    let high = write_and_read(&cfg);
    assert_eq!(
        high.device(&ConfigKey::legacy_model("mouse"))
            .scroll_resolution,
        Some(ScrollResolution::High)
    );

    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.scroll_resolution = None;
    });
    let unmanaged = write_and_read(&cfg);
    assert_eq!(
        unmanaged
            .device(&ConfigKey::legacy_model("mouse"))
            .scroll_resolution,
        None
    );
}

#[test]
fn unset_scroll_resolution_is_omitted_from_toml() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.scroll_resolution = Some(ScrollResolution::Low);
    });
    cfg.edit_device(&ConfigKey::legacy_model("mouse"), |device| {
        device.scroll_resolution = None;
    });

    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(
        !body.contains("scroll_resolution"),
        "unset scroll resolution should be omitted: {body}"
    );
}

#[test]
fn config_without_scroll_resolution_loads_as_unmanaged() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        r"
            schema_version = 3
            [devices.mouse]
            invert_scroll = true
        ",
    )
    .expect("write config");

    let cfg = Config::load_from_path(&path).expect("load existing config");
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("mouse"))
            .scroll_resolution,
        None
    );
    assert!(cfg.device(&ConfigKey::legacy_model("mouse")).invert_scroll);
}

#[test]
fn bindings_roundtrip_per_device() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.bindings.insert(
            ButtonId::DpiToggle,
            Binding::Single(Action::CustomShortcut(
                "Cmd+P".parse().expect("valid shortcut failed"),
            )),
        );
    });
    cfg.edit_device(&ConfigKey::legacy_model("4082d"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Paste));
    });

    let parsed = write_and_read(&cfg);

    let a = &parsed.device(&ConfigKey::legacy_model("2b042")).bindings;
    assert_eq!(a.get(&ButtonId::Back), Some(&Binding::Single(Action::Copy)));
    assert_eq!(
        a.get(&ButtonId::DpiToggle),
        Some(&Binding::Single(Action::CustomShortcut(
            "Cmd+P".parse().expect("valid shortcut failed")
        )))
    );

    let b = &parsed.device(&ConfigKey::legacy_model("4082d")).bindings;
    assert_eq!(
        b.get(&ButtonId::Back),
        Some(&Binding::Single(Action::Paste))
    );
    assert_eq!(b.len(), 1, "device b should only see its own bindings");

    assert!(
        parsed
            .device(&ConfigKey::legacy_model("deadbeef"))
            .bindings
            .is_empty()
    );
}

#[test]
fn dpi_presets_roundtrip_per_device() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.dpi_presets = vec![Dpi::new(800), Dpi::new(1600), Dpi::new(3200)];
    });
    cfg.edit_device(&ConfigKey::legacy_model("4082d"), |device| {
        device.dpi_presets = vec![Dpi::new(400), Dpi::new(1600)];
    });

    let parsed = write_and_read(&cfg);

    assert_eq!(
        parsed
            .device(&ConfigKey::legacy_model("2b042"))
            .dpi_presets
            .as_slice(),
        vec![Dpi::new(800), Dpi::new(1600), Dpi::new(3200)]
    );
    assert_eq!(
        parsed
            .device(&ConfigKey::legacy_model("4082d"))
            .dpi_presets
            .as_slice(),
        vec![Dpi::new(400), Dpi::new(1600)]
    );
    assert!(
        parsed
            .device(&ConfigKey::legacy_model("unknown"))
            .dpi_presets
            .is_empty()
    );
}

#[test]
fn empty_dpi_presets_skip_serialization() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.dpi_presets = vec![Dpi::new(800)];
    });
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.dpi_presets = vec![];
    }); // clear

    let body = toml::to_string_pretty(&cfg).expect("serialize");
    assert!(
        !body.contains("dpi_presets"),
        "empty dpi_presets should be omitted: {body}"
    );
}

#[test]
fn a_control_named_under_two_spellings_is_rejected() {
    let device_table = format!(
        "schema_version = {SCHEMA_VERSION}\n\
         [devices.\"unit:1\".bindings]\n\
         KeyScreenCapture = \"Sleep\"\n\
         \"control:0x010a\" = \"Copy\"\n"
    );
    let err = toml::from_str::<Config>(&device_table)
        .expect_err("one control bound under two names must not load");
    assert!(
        err.to_string()
            .contains("`KeyScreenCapture` and `control:0x010a`"),
        "{err}"
    );

    let per_app_table = format!(
        "schema_version = {SCHEMA_VERSION}\n\
         [devices.\"unit:1\".per_app_bindings.\"com.example.App\"]\n\
         \"control:0x010a\" = \"Copy\"\n\
         KeyScreenCapture = \"Sleep\"\n"
    );
    toml::from_str::<Config>(&per_app_table).expect_err("the guard covers per-app overlays too");

    let mixed = format!(
        "schema_version = {SCHEMA_VERSION}\n\
         [devices.\"unit:1\".bindings]\n\
         KeyScreenCapture = \"Sleep\"\n\
         \"control:0x01f3\" = \"Copy\"\n"
    );
    let config: Config = toml::from_str(&mixed).expect("distinct controls load");
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("unit:1"))
            .bindings
            .len(),
        2
    );
}

/// `page02:gridMiddle` and `page2:gridMiddle` are one keypad slot, so the
/// key faces, an app profile's key faces and the live keys refuse both
/// spellings as the bindings do, instead of loading one of the two and saving
/// the loss.
#[test]
fn duplicate_key_face_and_live_slots_are_rejected() {
    for (table, entry) in [
        ("key_faces", "label = \"Build\""),
        ("per_app_key_faces.\"com.example.App\"", "label = \"Build\""),
        ("live_keys", "source = \"Clock\""),
    ] {
        let config = format!(
            "schema_version = {SCHEMA_VERSION}\n\
             [devices.\"unit:1\".{table}.\"page02:gridMiddle\"]\n\
             {entry}\n\
             [devices.\"unit:1\".{table}.\"page2:gridMiddle\"]\n\
             {entry}\n"
        );
        let err = toml::from_str::<Config>(&config)
            .expect_err("one slot configured under two names must not load");
        assert!(
            err.to_string()
                .contains("`page02:gridMiddle` and `page2:gridMiddle`"),
            "{table}: {err}"
        );
    }
}

#[test]
fn a_keep_os_layout_opt_out_survives_route_adoption() {
    // The CLI can save to a route-keyed entry; the app later adopts that
    // route into the keyboard's identity-keyed entry. The opt-out must come
    // along, or the default turns the layout write back on.
    let route = "receiver:82839805:slot:1";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(route), |device| {
        device.keep_os_layout = Some(false);
    });
    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:6be9d300").expect("valid");
    assert!(config.adopt_route(&canonical, route, None));
    assert!(
        !config.devices.contains_key(route),
        "sanity: the route entry folded"
    );
    assert!(
        !config
            .device(&ConfigKey::legacy_model("unit:6be9d300"))
            .keep_os_layout()
    );
}

#[test]
fn report_rate_roundtrips_per_device_in_hertz() {
    use crate::hid::ReportRate;

    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.report_rate = Some(ReportRate::new(1000));
    });
    let toml = toml::to_string(&cfg).expect("serialize");
    assert!(
        toml.contains("report_rate = 1000"),
        "the rate is stored as plain hertz: {toml}"
    );
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("2b042"))
            .report_rate,
        Some(ReportRate::new(1000))
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("absent"))
            .report_rate,
        None
    );
}

#[test]
fn unset_report_rate_is_omitted_from_toml() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    let toml = toml::to_string(&cfg).expect("serialize");
    assert!(!toml.contains("report_rate"), "{toml}");
}

#[test]
fn pointer_speed_roundtrips_as_the_raw_factor() {
    use crate::hid::PointerSpeed;
    let mut cfg = Config::default();
    let speed = PointerSpeed::try_new(0x0180).expect("in range");
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.pointer_speed = Some(speed);
    });
    let toml = toml::to_string(&cfg).expect("serialize");
    assert!(
        toml.contains("pointer_speed = 384"),
        "the speed is stored as its 1/256 factor: {toml}"
    );
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("2b042"))
            .pointer_speed,
        Some(speed)
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("absent"))
            .pointer_speed,
        None
    );
}

#[test]
fn a_pointer_speed_outside_the_safe_range_does_not_load() {
    // The firmware takes any 16-bit factor and a tiny one stops the pointer
    // (#1372), so a hand-edited value outside 32..=768 is refused rather
    // than written to the mouse.
    toml::from_str::<Config>("[devices.2b042]\npointer_speed = 1\n")
        .expect_err("a pointer speed below 32 is refused");
}

#[test]
fn force_sensing_roundtrips_as_the_raw_device_value() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.force_sensing = Some(4500);
    });
    let toml = toml::to_string(&cfg).expect("serialize");
    assert!(
        toml.contains("force_sensing = 4500"),
        "the force is stored as the raw device value: {toml}"
    );
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("2b042"))
            .force_sensing,
        Some(4500)
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("absent"))
            .force_sensing,
        None
    );
}

#[test]
fn unset_force_sensing_is_omitted_from_toml() {
    // Absent means the agent never writes the force, so it must not appear
    // just because another setting was saved.
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });
    let toml = toml::to_string(&cfg).expect("serialize");
    assert!(!toml.contains("force_sensing"), "{toml}");
    assert_eq!(
        write_and_read(&cfg)
            .device(&ConfigKey::legacy_model("2b042"))
            .force_sensing,
        None
    );
}

#[test]
fn a_saved_force_sensing_survives_route_adoption() {
    let route = "receiver:82839805:slot:2";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(route), |device| {
        device.force_sensing = Some(6000);
    });
    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:a393cae0").expect("valid");
    assert!(config.adopt_route(&canonical, route, None));
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("unit:a393cae0"))
            .force_sensing,
        Some(6000)
    );
}

fn stream_mode(width: u32, height: u32, fps: u32) -> CameraStreamMode {
    let non_zero = |value| std::num::NonZeroU32::new(value).expect("non-zero");
    CameraStreamMode {
        width: non_zero(width),
        height: non_zero(height),
        fps: non_zero(fps),
    }
}

#[test]
fn camera_stream_mode_roundtrips_apart_from_the_camera_controls() {
    let key = ConfigKey::legacy_model("camera:046d:0893");
    let mut cfg = Config::default();
    cfg.edit_device(&key, |device| {
        device.camera_controls = Some(CameraControls::default());
    });
    cfg.edit_device(&key, |device| {
        device.camera_stream_mode = Some(stream_mode(1920, 1080, 60));
    });
    let toml = toml::to_string(&cfg).expect("serialize");
    assert!(toml.contains("camera_stream_mode"), "{toml}");

    let restored = write_and_read(&cfg);
    assert_eq!(
        restored.device(&key).camera_stream_mode,
        Some(stream_mode(1920, 1080, 60))
    );
    assert_eq!(
        restored.device(&key).camera_controls.as_ref(),
        Some(&CameraControls::default()),
        "the mode adds nothing to the controls"
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("camera:046d:085e"))
            .camera_stream_mode,
        None
    );
}

#[test]
fn unset_camera_stream_mode_is_omitted_from_toml() {
    // Absent means the preview opens at the camera's default, so saving a
    // control must not write a mode.
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("camera:046d:0893"), |device| {
        device.camera_controls = Some(CameraControls::default());
    });
    let toml = toml::to_string(&cfg).expect("serialize");
    assert!(!toml.contains("camera_stream_mode"), "{toml}");
    assert_eq!(
        write_and_read(&cfg)
            .device(&ConfigKey::legacy_model("camera:046d:0893"))
            .camera_stream_mode,
        None
    );
}

#[test]
fn a_camera_stream_mode_with_a_zero_or_a_missing_value_does_not_load() {
    let config = |mode: &str| {
        toml::from_str::<Config>(&format!(
            "schema_version = {SCHEMA_VERSION}\n[devices.cam.camera_stream_mode]\n{mode}\n"
        ))
    };
    let loaded = config("width = 1280\nheight = 720\nfps = 30").expect("a whole mode loads");
    assert_eq!(
        loaded
            .device(&ConfigKey::legacy_model("cam"))
            .camera_stream_mode,
        Some(stream_mode(1280, 720, 30))
    );

    for mode in [
        "width = 0\nheight = 720\nfps = 30",
        "width = 1280\nheight = 720\nfps = 0",
        "width = 1280\nheight = 720",
    ] {
        config(mode).expect_err(mode);
    }
}

#[test]
fn a_saved_pointer_speed_survives_route_adoption() {
    use crate::hid::PointerSpeed;
    let route = "receiver:82839805:slot:2";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(route), |device| {
        device.pointer_speed = Some(PointerSpeed::MAX);
    });
    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:a393cae0").expect("valid");
    assert!(config.adopt_route(&canonical, route, None));
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("unit:a393cae0"))
            .pointer_speed,
        Some(PointerSpeed::MAX)
    );
}

#[test]
fn a_saved_report_rate_survives_route_adoption() {
    // The CLI can save to a route-keyed entry; the app later adopts that
    // route into the mouse's identity-keyed entry. The rate must come along,
    // or the next reconnect stops re-applying it.
    use crate::hid::ReportRate;

    let route = "receiver:82839805:slot:2";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model(route), |device| {
        device.report_rate = Some(ReportRate::new(500));
    });
    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:a393cae0").expect("valid");
    assert!(config.adopt_route(&canonical, route, None));
    assert!(
        !config.devices.contains_key(route),
        "sanity: the route entry folded"
    );
    assert_eq!(
        config
            .device(&ConfigKey::legacy_model("unit:a393cae0"))
            .report_rate,
        Some(ReportRate::new(500))
    );
}

/// A profile is a plain number in the file, and the mouse has no profile 0.
#[test]
fn onboard_profile_is_a_nonzero_number_in_the_file() {
    let body = |profile: u8| {
        format!("schema_version = 7\n[devices.\"unit:1\".onboard_memory]\nprofile = {profile}\n")
    };
    let parsed: Config = toml::from_str(&body(3)).expect("profile 3 loads");
    assert_eq!(
        parsed
            .device(&ConfigKey::legacy_model("unit:1"))
            .onboard_memory,
        Some(OnboardMemory::Profile(
            crate::hid::ProfileIndex::new(3).unwrap()
        ))
    );
    assert!(
        toml::from_str::<Config>(&body(0)).is_err(),
        "profile 0 is refused when the file loads"
    );
}

#[test]
fn onboard_memory_and_report_rate_roundtrip() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("unit:1"), |device| {
        device.onboard_memory = Some(OnboardMemory::Profile(
            crate::hid::ProfileIndex::new(5).unwrap(),
        ));
    });
    cfg.edit_device(&ConfigKey::legacy_model("unit:1"), |device| {
        device.report_rate = Some(ReportRate::new(1000));
    });
    cfg.edit_device(&ConfigKey::legacy_model("unit:2"), |device| {
        device.onboard_memory = Some(OnboardMemory::Off);
    });
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("unit:1"))
            .onboard_memory,
        Some(OnboardMemory::Profile(
            crate::hid::ProfileIndex::new(5).unwrap()
        ))
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("unit:2"))
            .onboard_memory,
        Some(OnboardMemory::Off)
    );
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("unit:1"))
            .report_rate,
        Some(ReportRate::new(1000))
    );
}

#[test]
fn host_mode_is_implied_only_by_host_only_buttons_or_report_rate() {
    let layout = Some(&G502_LIGHTSPEED);
    let mut cfg = Config::default();
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g502"))
            .effective_onboard_memory(layout),
        None
    );

    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g502"))
            .effective_onboard_memory(layout),
        None
    );

    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device
            .bindings
            .insert(ButtonId::G7, Binding::Single(Action::PreviousDpiPreset));
    });
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g502"))
            .effective_onboard_memory(layout),
        None
    );

    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device
            .bindings
            .insert(ButtonId::G7, Binding::Single(Action::Copy));
    });
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g502"))
            .effective_onboard_memory(layout),
        Some(OnboardMemory::Off)
    );
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g502"))
            .effective_onboard_memory(None),
        None
    );

    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device.onboard_memory = Some(OnboardMemory::Profile(
            crate::hid::ProfileIndex::new(1).unwrap(),
        ));
    });
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g502"))
            .effective_onboard_memory(layout),
        Some(OnboardMemory::Profile(
            crate::hid::ProfileIndex::new(1).unwrap()
        ))
    );

    let mut rate_only = Config::default();
    rate_only.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device.report_rate = Some(ReportRate::new(500));
    });
    assert_eq!(
        rate_only
            .device(&ConfigKey::legacy_model("g502"))
            .effective_onboard_memory(layout),
        Some(OnboardMemory::Off)
    );
}

#[test]
fn gshift_layer_roundtrips_and_needs_host_mode() {
    let layout = Some(&G502_LIGHTSPEED);
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device
            .bindings
            .insert(ButtonId::Forward, Binding::Single(Action::GShift));
    });
    assert!(cfg.device(&ConfigKey::legacy_model("g502")).uses_gshift());
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g502"))
            .effective_onboard_memory(layout),
        Some(OnboardMemory::Off)
    );

    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device.set_gshift_binding(ButtonId::G8, Some(Action::VolumeUp));
    });
    let restored = write_and_read(&cfg);
    assert_eq!(
        restored
            .device(&ConfigKey::legacy_model("g502"))
            .gshift_overrides()
            .and_then(|layer| layer.get(&ButtonId::G8)),
        Some(&Action::VolumeUp)
    );

    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device.set_gshift_binding(ButtonId::G8, None);
    });
    assert_eq!(
        cfg.device(&ConfigKey::legacy_model("g502"))
            .gshift_overrides(),
        None
    );
}

#[test]
fn gshift_is_held_only_by_a_plain_binding() {
    let mut cfg = Config::default();
    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device.bindings.insert(
            ButtonId::Forward,
            Binding::LongPress(crate::binding::LongPressBinding::new(
                Action::GShift,
                Action::Copy,
            )),
        );
    });
    assert!(
        !cfg.device(&ConfigKey::legacy_model("g502")).uses_gshift(),
        "a long press keeps its long action"
    );
    cfg.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device
            .bindings
            .insert(ButtonId::Forward, Binding::Single(Action::GShift));
    });
    assert!(cfg.device(&ConfigKey::legacy_model("g502")).uses_gshift());
}
