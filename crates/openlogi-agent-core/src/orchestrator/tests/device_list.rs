//! Building the device list and picking the capture target.

use super::*;
use openlogi_core::device::UnitId;

#[test]
fn adoption_reload_preserves_bindings_links_and_follower_cookies_without_a_scan() {
    use openlogi_core::device_order::PhysicalDeviceKey;

    let keyboard_key = ConfigKey::legacy_model("receiver:82839805:slot:1");
    let mouse_key = ConfigKey::legacy_model("receiver:82839805:slot:2");
    let mut config = Config::default();
    config.edit_device(&keyboard_key, |device| {
        device.link_host_switch_target(&mouse_key);
    });
    config.edit_device(&mouse_key, |device| {
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Copy));
    });
    config.selected_device = Some(mouse_key.clone());
    let mut inventory = bolt_inventory([0, 0, 0, 2].into());
    inventory.paired[0].slot = 2;
    let mut keyboard = inventory.paired[0].clone();
    keyboard.slot = 1;
    keyboard.kind = DeviceKind::Keyboard;
    keyboard.model_info.as_mut().unwrap().unit_id = [0, 0, 0, 1].into();
    keyboard.capabilities = Some(Capabilities::presumed_from_kind(DeviceKind::Keyboard));
    inventory.paired.push(keyboard);
    let mut orch = orchestrator(config.clone());
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![inventory],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let mut cookies = FollowerCookieState::default();
    cookies.remember_leads(&orch.devices);
    let previous = config.clone();
    for (unit, route) in [
        ("unit:00000001", &keyboard_key),
        ("unit:00000002", &mouse_key),
    ] {
        config.adopt_route(
            &PhysicalDeviceKey::parse(unit).unwrap(),
            route.as_str(),
            None,
        );
    }
    orch.reload_config(config);
    assert_eq!(
        orch.shared
            .hook_maps
            .read()
            .unwrap()
            .selected
            .bindings
            .get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );
    assert_eq!(orch.shared.host_switch_links.borrow().len(), 1);
    let writes = changed_follower_cookies(&previous, &orch.config, &orch.devices, &mut cookies);
    assert_eq!(writes.len(), 1);
    assert_eq!(
        writes[0].follower,
        DeviceRoute::Bolt {
            receiver_uid: "82839805".into(),
            slot: 2
        }
    );
    assert_eq!(
        writes[0].link,
        vec![openlogi_hid::LeadCookie::for_unit_id([0, 0, 0, 1].into()).unwrap()]
    );
    assert!(
        writes[0].release.is_empty(),
        "adoption must not unlink the follower"
    );
}

fn raw_light_dev(key: &str) -> AgentDevice {
    AgentDevice {
        config_key: ConfigKey::legacy_model(key),
        model_key: "Litra Glow".to_string(),
        route: Some(DeviceRoute::RawHid {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "serial:glow-1".to_string(),
        }),
        slot: DIRECT_DEVICE_INDEX,
        serial: Some("glow-1".to_string()),
        unit_id: UnitId::UNKNOWN,
        capabilities: None,
        kind: DeviceKind::Light,
        light_capabilities: Some(openlogi_core::device::LightCapabilities {
            power: true,
            ..openlogi_core::device::LightCapabilities::default()
        }),
        online: true,
        settings_revision: 0,
        codename: None,
        battery: None,
        transport: None,
    }
}

fn direct_inventory_state(
    product_id: u16,
    serial_number: Option<&str>,
    unit_id: UnitId,
    online: bool,
) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "MX Master 3S".to_string(),
            vendor_id: 0x046d,
            product_id,
            unique_id: None,
        },
        paired: vec![PairedDevice {
            slot: DIRECT_DEVICE_INDEX,
            codename: Some("MX Master 3S".to_string()),
            wpid: None,
            kind: DeviceKind::Mouse,
            online,
            battery: None,
            model_info: Some(DeviceModelInfo {
                entity_count: 1,
                serial_number: serial_number.map(str::to_string),
                unit_id,
                transports: DeviceTransports::default(),
                model_ids: [product_id, 0, 0],
                extended_model_id: 2,
            }),
            capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Mouse)),
            settings_revision: 0,
            hidpp10: false,
        }],
    }
}

fn bolt_inventory(unit_id: UnitId) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Bolt Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("82839805".into()),
        },
        paired: vec![PairedDevice {
            slot: 1,
            codename: Some("MX Master 3S".to_string()),
            wpid: None,
            kind: DeviceKind::Mouse,
            online: true,
            battery: None,
            model_info: Some(DeviceModelInfo {
                entity_count: 1,
                serial_number: None,
                unit_id,
                transports: DeviceTransports::default(),
                model_ids: [0xb034, 0, 0],
                extended_model_id: 2,
            }),
            capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Mouse)),
            settings_revision: 0,
            hidpp10: false,
        }],
    }
}

#[test]
fn build_devices_still_finds_settings_left_under_a_pre_upgrade_receiver_key() {
    // The agent autostarts at login and never adopts a route — only the GUI
    // does, and the GUI is launched by hand. The schema-4 -> 5 migration
    // deliberately does not rename `receiver:` keys, so if this resolved
    // straight to `unit:6be9d300` every receiver-paired device would apply
    // pure defaults from the moment of the upgrade until the user next
    // happened to open the settings window.
    let mut config = Config::default();
    config
        .devices
        .entry(ConfigKey::legacy_model("receiver:82839805:slot:1"))
        .or_default()
        .dpi = Some(Dpi::new(3200));

    let devices = build_devices(
        &config,
        &[bolt_inventory([0x6b, 0xe9, 0xd3, 0x00].into())],
        &[],
    );
    let device = devices.first().expect("one paired device");
    assert_eq!(
        device.config_key,
        ConfigKey::legacy_model("receiver:82839805:slot:1")
    );
    assert_eq!(
        config
            .devices
            .get(device.config_key.as_str())
            .map(|entry| entry.effective_dpi(&stable_id(device).route_key())),
        Some(Some(Dpi::new(3200))),
        "the DPI the agent re-applies on reconnect is still reachable"
    );
}

#[test]
fn build_devices_skips_transient_zero_unit_direct_identity() {
    assert!(
        build_devices(
            &Config::default(),
            &[direct_inventory(None, UnitId::UNKNOWN)],
            &[]
        )
        .is_empty()
    );

    let devices = build_devices(
        &Config::default(),
        &[direct_inventory(Some("ABC123"), UnitId::UNKNOWN)],
        &[],
    );
    assert_eq!(devices.len(), 1);
    // Bare identity, route-independent: the same key the GUI resolves for
    // this device regardless of which route it's reached by.
    assert_eq!(
        devices[0].config_key,
        ConfigKey::legacy_model("serial:abc123")
    );
}

#[test]
fn build_devices_keeps_serial_backed_standalone_lights_beside_hidpp_devices() {
    let light_capabilities = openlogi_core::device::LightCapabilities {
        power: true,
        ..openlogi_core::device::LightCapabilities::default()
    };
    let standalone = StandaloneDevice {
        address: RawDeviceAddress {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "serial:glow-1".to_string(),
        },
        display_name: "Litra Glow".to_string(),
        manufacturer: Some("Logitech".to_string()),
        serial_number: Some("Glow-1".to_string()),
        unit_id: UnitId::UNKNOWN,
        kind: DeviceKind::Light,
        online: true,
        capabilities: None,
        light_capabilities: Some(light_capabilities),
        driver_id: "litra".to_string(),
        registry_model_id: Some("8c900".to_string()),
    };

    let devices = build_devices(
        &Config::default(),
        &[direct_inventory(Some("ABC123"), UnitId::UNKNOWN)],
        &[standalone],
    );

    assert_eq!(devices.len(), 2);
    let Some(light) = devices
        .iter()
        .find(|device| device.model_key == "Litra Glow")
    else {
        panic!("standalone light should be retained");
    };
    assert_eq!(light.config_key, ConfigKey::legacy_model("serial:glow-1"));
    assert_eq!(light.light_capabilities, Some(light_capabilities));
    assert!(matches!(light.route, Some(DeviceRoute::RawHid { .. })));
}

/// The shape an offline probe reports, or a device seen for the first time.
fn direct_stable_id() -> DeviceStableId {
    DeviceStableId::Direct {
        vendor_id: 0x046d,
        product_id: 0xc08d,
        identity: DeviceIdentity::Unit(UnitId::UNKNOWN),
    }
}

#[test]
fn the_agent_reads_settings_under_the_device_key() {
    // The agent must look under the same key the GUI wrote, or a cabled
    // mouse silently gets no settings applied.
    let mut config = Config::default();
    let mut device = DeviceConfig::default();
    device
        .links
        .insert("direct:046d:c08d".to_string(), LinkConfig::default());
    config
        .devices
        .insert(ConfigKey::legacy_model("unit:6be9d300"), device);
    config.edit_device(&ConfigKey::legacy_model("unit:6be9d300"), |device| {
        device.dpi = Some(Dpi::new(1600));
    });

    let key = config
        .resolve_device_key(&direct_stable_id(), None)
        .expect("resolves through the indexed route");
    assert_eq!(config.devices[key.as_str()].dpi, Some(Dpi::new(1600)));
}

#[test]
fn standalone_selection_never_replaces_the_hidpp_capture_target() {
    let devices = [raw_light_dev("light"), dev("mouse", 1, true)];

    assert_eq!(
        pick_current(&devices, Some(&ConfigKey::legacy_model("light"))),
        1
    );
    assert_eq!(pick_current(&devices, None), 1);
}

#[test]
fn runtime_selection_falls_back_from_saved_offline_device_to_online_device() {
    let devices = [dev("saved", 1, false), dev("online", 2, true)];

    assert_eq!(
        pick_current(&devices, Some(&ConfigKey::legacy_model("saved"))),
        1
    );
}

#[test]
fn runtime_selection_keeps_saved_device_when_it_is_online() {
    let devices = [dev("other", 1, true), dev("saved", 2, true)];

    assert_eq!(
        pick_current(&devices, Some(&ConfigKey::legacy_model("saved"))),
        1
    );
}

#[test]
fn runtime_selection_keeps_saved_device_when_all_devices_are_offline() {
    let devices = [dev("other", 1, false), dev("saved", 2, false)];

    assert_eq!(
        pick_current(&devices, Some(&ConfigKey::legacy_model("saved"))),
        1
    );
}

#[test]
fn runtime_selection_tracks_online_transition_without_device_set_change() {
    // Both keys are the bare-identity form `resolve_device_key` returns while
    // the device is online (route-independent, per cross-transport identity).
    let saved_key = "unit:01000000";
    let other_key = "unit:02000000";
    let mut config = Config::default();
    config.set_selected_device(Some(ConfigKey::legacy_model(saved_key)));
    let mut orchestrator = orchestrator(config);

    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: vec![
                direct_inventory_state(0xb023, None, [1, 0, 0, 0].into(), true),
                direct_inventory_state(0xb034, None, [2, 0, 0, 0].into(), false),
            ],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(
        orchestrator.current_key().map(ConfigKey::as_str),
        Some(saved_key)
    );

    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: vec![
                direct_inventory_state(0xb023, None, [1, 0, 0, 0].into(), false),
                direct_inventory_state(0xb034, None, [2, 0, 0, 0].into(), true),
            ],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(
        orchestrator.current_key().map(ConfigKey::as_str),
        Some(other_key)
    );
}

#[test]
fn a_setting_changed_on_the_device_is_not_replayed_over() {
    use std::collections::BTreeMap;
    // Fn+Esc on the keyboard, or a DPI button, moves the settings revision.
    // The user changed the setting on the device on purpose, so the agent
    // must not write the persisted value back over it.
    let mut inventory = bolt_inventory([0x6b, 0xe9, 0xd3, 0x00].into());
    let before = build_devices(&Config::default(), std::slice::from_ref(&inventory), &[]);
    inventory.paired[0].settings_revision += 1;
    let after = build_devices(&Config::default(), &[inventory], &[]);

    let (targets, followup) = plan_reapply(
        &before,
        &after,
        &BTreeMap::new(),
        None,
        InventoryRefreshKind::Observed,
    );
    assert!(targets.is_empty());
    assert!(followup.is_empty());
}

fn host_switch_link(keyboard: &str, mouse: &str) -> Config {
    let mut config = Config::default();
    config
        .devices
        .entry(ConfigKey::legacy_model(keyboard))
        .or_default()
        .host_switch_targets = vec![ConfigKey::legacy_model(mouse)];
    config
}

/// Here the plan drops a clear held for a pair that is linked again. A plan
/// that read the previous inventory would still see the mouse offline and keep
/// the clear.
#[test]
fn a_waking_mouse_gets_its_cookie_plan_on_the_refresh_that_sees_it() {
    let (keyboard, mouse) = ("unit:01000000", "unit:02000000");
    let byte = openlogi_hid::LeadCookie::for_unit_id([1, 0, 0, 0].into()).expect("a non-zero byte");
    let mut orchestrator = orchestrator(host_switch_link(keyboard, mouse));
    orchestrator
        .follower_cookies()
        .requeue(&ConfigKey::legacy_model(mouse), [byte]);
    let inventory = |mouse_online| {
        [
            direct_inventory_state(0xb023, None, [1, 0, 0, 0].into(), true),
            direct_inventory_state(0xb034, None, [2, 0, 0, 0].into(), mouse_online),
        ]
    };
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: inventory(false).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(
        orchestrator
            .follower_cookies()
            .held_for(&ConfigKey::legacy_model(mouse)),
        [byte]
    );
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: inventory(true).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert!(
        orchestrator
            .follower_cookies()
            .held_for(&ConfigKey::legacy_model(mouse))
            .is_empty()
    );
}

/// The test mouse has no channel, so the planned clear is held again for its
/// next reconnect.
#[test]
fn a_link_removed_after_the_keyboard_left_is_still_cleared() {
    let (keyboard, mouse) = ("unit:01000000", "unit:02000000");
    let byte = openlogi_hid::LeadCookie::for_unit_id([1, 0, 0, 0].into()).expect("a non-zero byte");
    let mut orchestrator = orchestrator(host_switch_link(keyboard, mouse));
    let mouse_inventory = direct_inventory_state(0xb034, None, [2, 0, 0, 0].into(), true);
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: vec![
                direct_inventory_state(0xb023, None, [1, 0, 0, 0].into(), true),
                mouse_inventory.clone(),
            ],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: (std::slice::from_ref(&mouse_inventory)).to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    orchestrator.reload_config(Config::default());
    assert_eq!(
        orchestrator
            .follower_cookies()
            .held_for(&ConfigKey::legacy_model(mouse)),
        [byte]
    );
}

/// A paired mouse's input comes from the receiver's node, or from a node of
/// its own named by the receiver's vendor id and the mouse's wireless product
/// id; with that id unknown, no source can be named. A direct device's input
/// comes from its own node either way.
#[test]
fn paired_input_names_the_node_the_os_reports_input_from() {
    use crate::orchestrator::devices::PairedInput;

    let bolt = bolt_inventory([1, 2, 3, 4].into());
    let route = DeviceRoute::for_slot(&bolt, 1);
    assert_eq!(
        PairedInput::Receiver.source(&bolt, route.as_ref(), Some(0xb034)),
        Some(UsbId::logitech(0xc548))
    );
    assert_eq!(
        PairedInput::OwnNode.source(&bolt, route.as_ref(), Some(0xb034)),
        Some(UsbId::logitech(0xb034))
    );
    assert_eq!(
        PairedInput::OwnNode.source(&bolt, route.as_ref(), None),
        None
    );

    let direct = direct_inventory_state(0xb023, Some("ABC123"), [1, 2, 3, 4].into(), true);
    let route = DeviceRoute::for_slot(&direct, DIRECT_DEVICE_INDEX);
    for input in [PairedInput::Receiver, PairedInput::OwnNode] {
        assert_eq!(
            input.source(&direct, route.as_ref(), None),
            Some(UsbId::logitech(0xb023)),
            "{input:?}"
        );
    }
}

/// On Linux, `hid-logitech-dj` reports a receiver-paired mouse's wheel from a
/// node of the mouse's own, so the published software reversal names that
/// node: one naming the receiver would reverse nothing, while the mouse's
/// firmware bit was cleared for it.
#[cfg(target_os = "linux")]
#[test]
fn linux_receiver_wheel_matches_published_source() {
    use crate::orchestrator::devices::{configured_wheel_mode, software_scroll_inversion};

    let mut inventory = bolt_inventory([1, 2, 3, 4].into());
    inventory.paired[0].wpid = Some(0xb034);
    inventory.paired[0].capabilities = Some(Capabilities {
        scroll_inversion: true,
        ..Capabilities::presumed_from_kind(DeviceKind::Mouse)
    });
    let mut config = Config::default();
    let key = build_devices(&config, std::slice::from_ref(&inventory), &[])
        .first()
        .expect("one paired mouse")
        .config_key
        .clone();
    config.edit_device(&key, |device| device.invert_scroll = true);
    let devices = build_devices(&config, &[inventory], &[]);

    let inversion = software_scroll_inversion(&config, &devices);
    assert!(
        inversion.contains(UsbId::logitech(0xb034)),
        "the mouse's own node is reversed"
    );
    assert!(
        !inversion.contains(UsbId::logitech(0xc548)),
        "the receiver's node carries none of its wheel"
    );
    assert_eq!(
        configured_wheel_mode(&config, &devices[0], false, &inversion),
        Some(crate::hardware::WheelModeChange::Inversion(false)),
        "the firmware bit is cleared only because that reversal applies"
    );
}
