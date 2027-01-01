//! The paint that a wake of the keyboard lighting writes follows the latest config.

use super::device_list::bolt_inventory;
use super::*;
use crate::hardware::desired_rgb_paint as paint_of;
use openlogi_core::color::Rgb;
use openlogi_core::config::Lighting;
use openlogi_core::device::UnitId;
use openlogi_core::hid::Percent;

fn lighting(red: u8) -> Lighting {
    Lighting {
        enabled: true,
        color: Rgb::new(red, 0x20, 0x30),
        brightness: Percent::MAX,
    }
}

/// A keyboard on the receiver `uid` with the serial `serial`, and the keys of its settings.
struct Keyboard {
    orchestrator: Orchestrator,
    route: DeviceRoute,
    identity_key: ConfigKey,
}

/// An orchestrator that knows a keyboard, with its settings under the legacy
/// key. Each test uses a receiver of its own: the paint of a route is global.
fn keyboard_with_legacy_settings(uid: &str, serial: &str) -> Keyboard {
    let mut inventory = bolt_inventory(UnitId::new([0x6b, 0xe9, 0xd3, 0x00]));
    inventory.receiver.unique_id = Some(uid.into());
    inventory.paired[0]
        .model_info
        .as_mut()
        .expect("the device reports its identity")
        .serial_number = Some(serial.to_string());
    let legacy_key = ConfigKey::legacy_model(format!("receiver:{uid}:slot:1"));
    let mut config = Config::default();
    config
        .devices
        .entry(legacy_key.clone())
        .or_default()
        .lighting = Some(lighting(0x10));
    let mut orchestrator = orchestrator(config);
    orchestrator.refresh_inventory(
        InventorySnapshot {
            inventories: vec![inventory],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(
        orchestrator.devices[0].config_key, legacy_key,
        "the inventory stored the legacy key"
    );
    let route = orchestrator.devices[0].route.clone().expect("a route");
    Keyboard {
        orchestrator,
        route,
        identity_key: ConfigKey::legacy_model(format!("serial:{}", serial.to_ascii_lowercase())),
    }
}

#[test]
fn a_reload_that_moves_the_settings_to_the_identity_key_paints_its_lighting() {
    let mut keyboard = keyboard_with_legacy_settings("5a5a5a5a", "RgbPaint1");

    // The GUI adopts the route: the settings move to the identity key.
    let mut moved = Config::default();
    moved
        .devices
        .entry(keyboard.identity_key.clone())
        .or_default()
        .lighting = Some(lighting(0x40));
    keyboard.orchestrator.reload_config(moved);

    let paint = paint_of(&keyboard.route).expect("the reload set a paint");
    assert_eq!(paint.lighting, Some(lighting(0x40)));
    assert!(paint.enabled);
}

#[test]
fn a_reload_that_disables_the_keyboard_parks_its_wake() {
    let mut keyboard = keyboard_with_legacy_settings("5b5b5b5b", "RgbPaint2");

    let mut disabled = Config::default();
    let entry = disabled
        .devices
        .entry(keyboard.identity_key.clone())
        .or_default();
    entry.lighting = Some(lighting(0x40));
    entry.enabled = false;
    keyboard.orchestrator.reload_config(disabled);
    let paint = paint_of(&keyboard.route).expect("the reload set a paint");
    assert!(!paint.enabled, "the config disables the keyboard");

    let mut enabled = Config::default();
    enabled
        .devices
        .entry(keyboard.identity_key.clone())
        .or_default()
        .lighting = Some(lighting(0x40));
    keyboard.orchestrator.reload_config(enabled);
    assert!(paint_of(&keyboard.route).is_some_and(|paint| paint.enabled));
}
