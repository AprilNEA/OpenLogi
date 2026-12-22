//! Building the device list and picking the capture target.

use super::*;
use openlogi_core::config::RouteSharing;

fn raw_light_dev(key: &str) -> AgentDevice {
    AgentDevice {
        config_key: key.to_string(),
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
        unit_id: [0; 4],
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
        sharing: RouteSharing::Shared,
    }
}

fn direct_inventory_state(
    product_id: u16,
    serial_number: Option<&str>,
    unit_id: [u8; 4],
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

fn bolt_inventory(unit_id: [u8; 4]) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Bolt Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("82839805".to_string()),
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
        .entry("receiver:82839805:slot:1".to_string())
        .or_default()
        .dpi = Some(Dpi::new(3200));

    let devices = build_devices(&config, &[bolt_inventory([0x6b, 0xe9, 0xd3, 0x00])], &[]);
    let device = devices.first().expect("one paired device");
    assert_eq!(device.config_key, "receiver:82839805:slot:1");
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
    assert!(build_devices(&Config::default(), &[direct_inventory(None, [0; 4])], &[]).is_empty());

    let devices = build_devices(
        &Config::default(),
        &[direct_inventory(Some("ABC123"), [0; 4])],
        &[],
    );
    assert_eq!(devices.len(), 1);
    // Bare identity, route-independent: the same key the GUI resolves for
    // this device regardless of which route it's reached by.
    assert_eq!(devices[0].config_key, "serial:abc123");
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
        unit_id: [0; 4],
        kind: DeviceKind::Light,
        online: true,
        capabilities: None,
        light_capabilities: Some(light_capabilities),
        driver_id: "litra".to_string(),
        registry_model_id: Some("8c900".to_string()),
    };

    let devices = build_devices(
        &Config::default(),
        &[direct_inventory(Some("ABC123"), [0; 4])],
        &[standalone],
    );

    assert_eq!(devices.len(), 2);
    let Some(light) = devices
        .iter()
        .find(|device| device.model_key == "Litra Glow")
    else {
        panic!("standalone light should be retained");
    };
    // Bare identity, route-independent, same as above.
    assert_eq!(light.config_key, "serial:glow-1");
    assert_eq!(light.light_capabilities, Some(light_capabilities));
    assert!(matches!(light.route, Some(DeviceRoute::RawHid { .. })));
}

/// A cabled direct device whose own identity wasn't readable — the shape an
/// offline probe reports, or a device seen for the first time.
fn direct_stable_id() -> DeviceStableId {
    DeviceStableId::Direct {
        vendor_id: 0x046d,
        product_id: 0xc08d,
        identity: DeviceIdentity::Unit([0; 4]),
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
    config.devices.insert("unit:6be9d300".to_string(), device);
    config.set_dpi("unit:6be9d300", Dpi::new(1600));

    let key = config
        .resolve_device_key(&direct_stable_id(), None)
        .expect("resolves through the indexed route");
    assert_eq!(config.devices[key.as_str()].dpi, Some(Dpi::new(1600)));
}

#[test]
fn standalone_selection_never_replaces_the_hidpp_capture_target() {
    let devices = [raw_light_dev("light"), dev("mouse", 1, true)];

    assert_eq!(pick_current(&devices, Some("light")), 1);
    assert_eq!(pick_current(&devices, None), 1);
}

#[test]
fn runtime_selection_falls_back_from_saved_offline_device_to_online_device() {
    let devices = [dev("saved", 1, false), dev("online", 2, true)];

    assert_eq!(pick_current(&devices, Some("saved")), 1);
}

#[test]
fn runtime_selection_keeps_saved_device_when_it_is_online() {
    let devices = [dev("other", 1, true), dev("saved", 2, true)];

    assert_eq!(pick_current(&devices, Some("saved")), 1);
}

#[test]
fn runtime_selection_keeps_saved_device_when_all_devices_are_offline() {
    let devices = [dev("other", 1, false), dev("saved", 2, false)];

    assert_eq!(pick_current(&devices, Some("saved")), 1);
}

#[test]
fn runtime_selection_tracks_online_transition_without_device_set_change() {
    // Both keys are the bare-identity form `resolve_device_key` returns while
    // the device is online (route-independent, per cross-transport identity).
    let saved_key = "unit:01000000";
    let other_key = "unit:02000000";
    let mut config = Config::default();
    config.set_selected_device(Some(saved_key.to_string()));
    let mut orchestrator = orchestrator(config);

    orchestrator.refresh_inventory(
        &[
            direct_inventory_state(0xb023, None, [1, 0, 0, 0], true),
            direct_inventory_state(0xb034, None, [2, 0, 0, 0], false),
        ],
        &[],
        false,
    );
    assert_eq!(orchestrator.current_key(), Some(saved_key));

    orchestrator.refresh_inventory(
        &[
            direct_inventory_state(0xb023, None, [1, 0, 0, 0], false),
            direct_inventory_state(0xb034, None, [2, 0, 0, 0], true),
        ],
        &[],
        false,
    );
    assert_eq!(orchestrator.current_key(), Some(other_key));
}

#[test]
fn a_setting_changed_on_the_device_is_not_replayed_over() {
    use std::collections::BTreeMap;
    // Fn+Esc on the keyboard, or a DPI button, moves the settings revision.
    // The user changed the setting on the device on purpose, so the agent
    // must not write the persisted value back over it.
    let mut inventory = bolt_inventory([0x6b, 0xe9, 0xd3, 0x00]);
    let before = build_devices(&Config::default(), std::slice::from_ref(&inventory), &[]);
    inventory.paired[0].settings_revision += 1;
    let after = build_devices(&Config::default(), &[inventory], &[]);

    let (targets, followup) = plan_reapply(&before, &after, &BTreeMap::new(), None, false);
    assert!(targets.is_empty());
    assert!(followup.is_empty());
}

/// The config that links `keyboard` to `mouse` for host switches.
fn host_switch_link(keyboard: &str, mouse: &str) -> Config {
    let mut config = Config::default();
    config
        .devices
        .entry(keyboard.into())
        .or_default()
        .host_switch_targets = std::iter::once(mouse.into()).collect();
    config
}

/// A mouse that wakes gets its cookie plan on the refresh that sees it
/// online. Here the plan drops a clear held for a pair that is linked again.
/// A plan that read the previous inventory would still see the mouse offline
/// and keep the clear.
#[test]
fn a_waking_mouse_gets_its_cookie_plan_on_the_refresh_that_sees_it() {
    let (keyboard, mouse) = ("unit:01000000", "unit:02000000");
    let byte = openlogi_hid::LeadCookie::for_unit_id([1, 0, 0, 0]).expect("a non-zero byte");
    let mut orchestrator = orchestrator(host_switch_link(keyboard, mouse));
    orchestrator.follower_cookies().requeue(mouse, [byte]);
    let inventory = |mouse_online| {
        [
            direct_inventory_state(0xb023, None, [1, 0, 0, 0], true),
            direct_inventory_state(0xb034, None, [2, 0, 0, 0], mouse_online),
        ]
    };
    orchestrator.refresh_inventory(&inventory(false), &[], false);
    assert_eq!(orchestrator.follower_cookies().held_for(mouse), [byte]);
    orchestrator.refresh_inventory(&inventory(true), &[], false);
    assert!(orchestrator.follower_cookies().held_for(mouse).is_empty());
}

/// A link removed while its keyboard's receiver is unplugged is cleared with
/// the byte that the agent saw while the keyboard was there. The test mouse
/// has no channel, so the planned clear is held again for its next reconnect.
#[test]
fn a_link_removed_after_the_keyboard_left_is_still_cleared() {
    let (keyboard, mouse) = ("unit:01000000", "unit:02000000");
    let byte = openlogi_hid::LeadCookie::for_unit_id([1, 0, 0, 0]).expect("a non-zero byte");
    let mut orchestrator = orchestrator(host_switch_link(keyboard, mouse));
    let mouse_inventory = direct_inventory_state(0xb034, None, [2, 0, 0, 0], true);
    orchestrator.refresh_inventory(
        &[
            direct_inventory_state(0xb023, None, [1, 0, 0, 0], true),
            mouse_inventory.clone(),
        ],
        &[],
        false,
    );
    orchestrator.refresh_inventory(std::slice::from_ref(&mouse_inventory), &[], false);
    orchestrator.reload_config(Config::default());
    assert_eq!(orchestrator.follower_cookies().held_for(mouse), [byte]);
}

const K380_PID: u16 = 0xb342;
const K380_ROUTE: &str = "direct:046d:b342";
const K380_LEFTOVER: &str = "unit:6b000000";

fn bluetooth_keyboard(serial: &str, unit_id: [u8; 4]) -> DeviceInventory {
    let mut inventory = direct_inventory_state(K380_PID, Some(serial), unit_id, true);
    inventory.paired[0].kind = DeviceKind::Keyboard;
    inventory.paired[0]
        .model_info
        .as_mut()
        .expect("the keyboard carries model info")
        .transports = DeviceTransports {
        bluetooth: true,
        ..DeviceTransports::default()
    };
    inventory
}

/// A pre-serial K380 entry: classic-Bluetooth identity, one setting, and the
/// direct route linked.
fn config_with_k380_leftover() -> Config {
    let mut config = Config::default();
    let entry = config.devices.entry(K380_LEFTOVER.to_string()).or_default();
    entry.identity = Some(openlogi_core::config::DeviceIdentity {
        display_name: "K380".to_string(),
        model_info: Some(DeviceModelInfo {
            entity_count: 2,
            serial_number: None,
            unit_id: [0x6b, 0, 0, 0],
            transports: DeviceTransports {
                bluetooth: true,
                ..DeviceTransports::default()
            },
            model_ids: [K380_PID, 0, 0],
            extended_model_id: 0,
        }),
        codename: None,
        kind: DeviceKind::Keyboard,
        capabilities: Capabilities::presumed_from_kind(DeviceKind::Keyboard),
        light_capabilities: None,
        driver_id: None,
        registry_model_id: None,
    });
    entry.dpi = Some(Dpi::new(3200));
    entry
        .links
        .insert(K380_ROUTE.to_string(), LinkConfig::default());
    config
}

#[test]
fn two_online_k380_twins_get_distinct_agent_keys() {
    let config = config_with_k380_leftover();
    let devices = build_devices(
        &config,
        &[
            bluetooth_keyboard("00:00:5e:00:53:01", [0x6b, 0, 0, 0]),
            bluetooth_keyboard("00:00:5e:00:53:02", [0x7b, 0, 0, 0]),
        ],
        &[],
    );
    let keys: BTreeSet<&str> = devices.iter().map(|d| d.config_key.as_str()).collect();
    assert_eq!(keys.len(), 2, "got {keys:?}");
    assert!(
        keys.iter().all(|key| key.starts_with("serial:")),
        "{keys:?}"
    );
}

#[test]
fn a_lone_k380_resolves_to_its_leftover_until_the_fold() {
    let mut config = config_with_k380_leftover();
    let inventories = [bluetooth_keyboard("00:00:5e:00:53:01", [0x6b, 0, 0, 0])];

    let devices = build_devices(&config, &inventories, &[]);
    assert_eq!(devices[0].config_key, K380_LEFTOVER);

    let stable = stable_id(&devices[0]);
    let canonical =
        openlogi_core::device_order::PhysicalDeviceKey::parse("serial:00:00:5e:00:53:01")
            .expect("a serial key");
    let _ = config.fold_leftovers(&stable, &canonical);
    let devices = build_devices(&config, &inventories, &[]);
    assert_eq!(devices[0].config_key, "serial:00:00:5e:00:53:01");
    assert_eq!(
        config
            .devices
            .get(devices[0].config_key.as_str())
            .and_then(|entry| entry.dpi),
        Some(Dpi::new(3200)),
        "the setting moved with the fold"
    );
}
