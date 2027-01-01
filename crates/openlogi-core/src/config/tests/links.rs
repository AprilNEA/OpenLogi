use super::*;

#[test]
fn a_config_without_links_round_trips_unchanged() {
    // Every existing file has no `links`; serializing must not start writing
    // an empty table into files that never had one.
    let source =
        "schema_version = 4\n\n[devices.\"receiver:82839805:slot:1\"]\ninvert_scroll = true\n";
    let config: Config = toml::from_str(source).expect("parses");
    let device = config
        .devices
        .get("receiver:82839805:slot:1")
        .expect("entry");
    assert!(device.links.is_empty());
    let written = toml::to_string(&config).expect("serializes");
    assert!(!written.contains("links"), "got: {written}");
}

#[test]
fn a_link_carries_measured_capabilities_and_overrides() {
    let source = r#"
schema_version = 5

[devices."unit:6be9d300".links."direct:046d:c08d".capabilities]
buttons = false
pointer = true
lighting = true
scroll_inversion = false
hires_wheel = false
thumbwheel = false
haptic_feedback = false
haptic_panel = false

[devices."unit:6be9d300".links."direct:046d:c08d".overrides]
dpi = 1600
invert_scroll = true
"#;
    let config: Config = toml::from_str(source).expect("parses");
    let link = config.devices["unit:6be9d300"].links["direct:046d:c08d"].clone();
    assert!(!link.capabilities.expect("measured").hires_wheel);
    assert_eq!(link.overrides.dpi, Some(Dpi::new(1600)));
    assert_eq!(link.overrides.invert_scroll, Some(true));
}

#[test]
fn an_empty_link_table_survives_a_save_and_reload() {
    // The set of `links` keys *is* the route index — the only thing that can
    // identify a sleeping device from its route alone. A link with nothing
    // special about it is an empty sub-table, so if serialization or the
    // comment-preserving `reconcile_table` merge ever drops one, the index
    // quietly empties on every save and every sleeping device falls back to
    // its route key.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    fs::write(
        &path,
        "schema_version = 5\n\n# a hand-written comment\n[devices.\"unit:6be9d300\"]\ndpi = 1600\n",
    )
    .expect("write v5 config");

    let mut config = Config::load_from_path(&path).expect("load");
    let canonical = crate::device_order::PhysicalDeviceKey::parse("unit:6be9d300").expect("valid");
    assert!(config.adopt_route(&canonical, "receiver:82839805:slot:1", None));
    assert!(
        config.devices["unit:6be9d300"].links["receiver:82839805:slot:1"]
            .overrides
            .is_empty(),
        "sanity: the link carries nothing but its own existence"
    );
    config.save_to_path(&path).expect("save");

    let reloaded = Config::load_from_path(&path).expect("reload");
    assert!(
        reloaded.devices["unit:6be9d300"]
            .links
            .contains_key("receiver:82839805:slot:1"),
        "the route index survives the round trip: {}",
        fs::read_to_string(&path).expect("read back")
    );

    fs::write(&path, "schema_version = 6\n[devices.\"unit:6be9d300\".links.\"receiver:82839805:slot:1\".overrides]\ndpi = 800\n").unwrap();
    let mut config = Config::load_from_path(&path).unwrap();
    config.edit_device(canonical.as_ref(), |device| {
        device.set_link_setting(
            "receiver:82839805:slot:1",
            LinkSetting::Dpi(Some(1600.into())),
        );
    });
    config.save_to_path(&path).unwrap();
    let config = Config::load_from_path(&path).unwrap();
    assert!(
        config.devices["unit:6be9d300"]
            .links
            .contains_key("receiver:82839805:slot:1"),
        "removing the last override must preserve an implicit parent table"
    );
}

/// The identity entry wins once the device reconnects, so a save made while
/// asleep that went to the route's own key would be ignored.
#[test]
fn a_save_while_the_device_sleeps_reaches_its_online_settings() {
    use crate::device_order::{DeviceIdentity, DeviceStableId};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("config.toml");
    Config::default().save_to_path(&path).expect("save");
    let stable = DeviceStableId::Bolt {
        receiver_uid: "82839805".into(),
        slot: 1,
    };
    let identity = DeviceIdentity::Unit([0x6b, 0xe9, 0xd3, 0x00].into());
    let save = |identity: Option<&DeviceIdentity>, setting| {
        let mut edit = DeviceEdit::load(&path, &stable, identity).expect("load");
        edit.set(setting).expect("set");
        edit.commit().expect("save");
    };

    save(Some(&identity), DeviceSetting::FnLock(true));
    save(None, DeviceSetting::Enabled(false));

    let config = Config::load_from_path(&path).expect("reload");
    let device = &config.devices["unit:6be9d300"];
    assert_eq!(device.fn_lock, Some(true));
    assert!(!device.enabled);
}

#[test]
fn a_link_override_shadows_the_device_value() {
    let mut device = DeviceConfig {
        dpi: Some(Dpi::new(1600)),
        ..DeviceConfig::default()
    };
    device.links.insert(
        "receiver:82839805:slot:1".to_string(),
        LinkConfig {
            capabilities: None,
            overrides: LinkOverrides {
                dpi: Some(Dpi::new(800)),
                ..LinkOverrides::default()
            },
        },
    );

    assert_eq!(
        device.effective_dpi("receiver:82839805:slot:1"),
        Some(Dpi::new(800)),
        "the link the user set it on wins"
    );
    assert_eq!(
        device.effective_dpi("direct:046d:c08d"),
        Some(Dpi::new(1600)),
        "every other link keeps the device default"
    );
}

#[test]
fn an_unknown_route_gets_the_device_value() {
    // A device seen on a route with no entry yet must not lose its settings.
    let device = DeviceConfig {
        dpi: Some(Dpi::new(1600)),
        ..DeviceConfig::default()
    };
    assert_eq!(
        device.effective_dpi("direct:046d:ffff"),
        Some(Dpi::new(1600))
    );
}

#[test]
fn a_saved_setting_replaces_only_its_current_link_override() {
    use crate::device_order::{DeviceIdentity, DeviceStableId};

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    let route = "receiver:82839805:slot:1";
    let other = "direct:046d:c08d";
    let mut config = Config::default();
    config.edit_device(&ConfigKey::legacy_model("unit:6be9d300"), |device| {
        device.dpi = Some(Dpi::new(1600));
        for link in [route, other] {
            device.links.insert(
                link.into(),
                LinkConfig {
                    overrides: LinkOverrides {
                        dpi: Some(Dpi::new(800)),
                        invert_scroll: Some(true),
                        ..LinkOverrides::default()
                    },
                    ..LinkConfig::default()
                },
            );
        }
    });
    config.save_to_path(&path).unwrap();
    let stable = DeviceStableId::Bolt {
        receiver_uid: "82839805".into(),
        slot: 1,
    };
    let identity = DeviceIdentity::Unit([0x6b, 0xe9, 0xd3, 0].into());
    let mut edit = DeviceEdit::load(&path, &stable, Some(&identity)).unwrap();
    edit.set(DeviceSetting::Dpi(Dpi::new(2400))).unwrap();
    edit.commit().unwrap();
    let config = Config::load_from_path(&path).unwrap();
    let device = &config.devices["unit:6be9d300"];
    assert_eq!(device.effective_dpi(route), Some(Dpi::new(2400)));
    assert_eq!(
        device.effective_dpi("direct:046d:ffff"),
        Some(Dpi::new(2400))
    );
    assert_eq!(device.effective_dpi(other), Some(Dpi::new(800)));
    assert_eq!(device.links[route].overrides.dpi, None);
    assert!(device.effective_invert_scroll(route));
}

#[test]
fn receiver_inversion_becomes_a_device_default() {
    let mut config: Config = toml::from_str(
        "schema_version = 4\n[devices.\"receiver:aa:slot:1\"]\ninvert_scroll = true\n",
    )
    .unwrap();
    let key = crate::device_order::PhysicalDeviceKey::parse("unit:6be9d300").unwrap();
    config.adopt_route(&key, "receiver:aa:slot:1", None);
    let device = config.device(key.as_ref());
    assert!(device.effective_invert_scroll("receiver:aa:slot:1"));
    assert!(device.effective_invert_scroll("direct:046d:c08d"));
    assert_eq!(
        device.links["receiver:aa:slot:1"].overrides.invert_scroll,
        None
    );
}

#[test]
fn adoption_repoints_missing_entries_and_deduplicates_targets_in_order() {
    let mut config = Config::default();
    let route = "receiver:aa:slot:1";
    let key = crate::device_order::PhysicalDeviceKey::parse("unit:6be9d300").unwrap();
    let keyboard = ConfigKey::legacy_model("unit:00000001");
    config.selected_device = Some(ConfigKey::legacy_model(route));
    config.edit_device(&keyboard, |device| {
        device.host_switch_targets = ["unit:00000002", route, "unit:00000003", key.as_str()]
            .map(ConfigKey::legacy_model)
            .to_vec();
    });
    config.adopt_route(&key, route, None);
    assert_eq!(config.selected_device.as_deref(), Some(key.as_str()));
    assert_eq!(
        config.device(&keyboard).host_switch_targets,
        ["unit:00000002", key.as_str(), "unit:00000003"].map(ConfigKey::legacy_model)
    );
    assert!(!config.adopt_route(&key, route, None));
}

#[test]
fn direct_key_migration_deduplicates_host_switch_targets() {
    let mut config: Config = toml::from_str(
        "schema_version = 4\n[devices.\"receiver:aa:slot:2\"]\nhost_switch_targets = [\"direct:046d:c08d:unit:6be9d300\", \"direct:046d:b034:unit:6be9d300\"]\n",
    ).unwrap();
    config.migrate_transport_scoped_keys();
    assert_eq!(
        config.devices["receiver:aa:slot:2"].host_switch_targets,
        [ConfigKey::legacy_model("unit:6be9d300")]
    );
}

#[test]
fn editing_each_link_setting_preserves_unrelated_overrides() {
    let route = "receiver:aa:slot:1";
    let other = "direct:046d:c08d";
    let original: DeviceConfig = toml::from_str(
        r#"
dpi = 1600
invert_scroll = true
scroll_resolution = "high"
lighting = { enabled = true, color = "123456", brightness = 70 }
smartshift = { mode = "ratchet", auto_disengage = 24, tunable_torque = 50 }
[links."receiver:aa:slot:1".overrides]
dpi = 800
invert_scroll = true
scroll_resolution = "low"
lighting = { enabled = false, color = "abcdef", brightness = 20 }
smartshift = { mode = "free", auto_disengage = 32, tunable_torque = 60 }
"#,
    )
    .unwrap();
    for setting in [
        LinkSetting::Dpi(Some(2400.into())),
        LinkSetting::InvertScroll(false),
        LinkSetting::ScrollResolution(None),
        LinkSetting::Lighting(None),
        LinkSetting::SmartShift(None),
    ] {
        let mut device = original.clone();
        device
            .links
            .insert(other.into(), original.links[route].clone());
        device.set_link_setting(route, setting.clone());
        let mut expected = original.links[route].overrides.clone();
        match setting {
            LinkSetting::Dpi(value) => {
                assert_eq!(device.effective_dpi(route), value);
                expected.dpi = None;
            }
            LinkSetting::InvertScroll(value) => {
                assert_eq!(device.effective_invert_scroll(route), value);
                expected.invert_scroll = None;
            }
            LinkSetting::ScrollResolution(value) => {
                assert_eq!(device.effective_scroll_resolution(route), value);
                expected.scroll_resolution = None;
            }
            LinkSetting::Lighting(value) => {
                assert_eq!(device.effective_lighting(route), value.as_ref());
                expected.lighting = None;
            }
            LinkSetting::SmartShift(value) => {
                assert_eq!(device.effective_smartshift(route), value);
                expected.smartshift = None;
            }
        }
        assert_eq!(device.links[route].overrides, expected);
        assert_eq!(device.links[other], original.links[route]);
    }
}

#[test]
fn adoption_preserves_route_values_in_every_order_and_is_idempotent() {
    use crate::device_order::PhysicalDeviceKey;

    let routes = [
        "receiver:aa:slot:1",
        "receiver:bb:slot:1",
        "receiver:cc:slot:1",
    ];
    let key = PhysicalDeviceKey::parse("unit:6be9d300").unwrap();
    let orders = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for encoded in 0..27 {
        let values = std::array::from_fn::<_, 3, _>(|index| {
            [None, Some(Dpi::new(800)), Some(Dpi::new(1600))]
                [(encoded / 3_usize.pow(index.try_into().unwrap())) % 3]
        });
        for order in orders {
            let mut config = Config::default();
            for (route, value) in routes.iter().zip(values) {
                config.edit_device(&ConfigKey::legacy_model(*route), |device| {
                    device.dpi = value;
                });
            }
            for index in order {
                config.adopt_route(&key, routes[index], None);
            }
            for (route, value) in routes.iter().zip(values) {
                if value.is_some() {
                    assert_eq!(
                        config.device(key.as_ref()).effective_dpi(route),
                        value,
                        "{order:?} {values:?}"
                    );
                }
            }
            let once = config.clone();
            for route in routes {
                assert!(!config.adopt_route(&key, route, None));
            }
            assert_eq!(config.devices, once.devices);
        }
    }
}
