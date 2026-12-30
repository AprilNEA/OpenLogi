//! AppState unit tests: the shared fixtures, and one module per area.

use std::collections::BTreeMap;
use std::sync::Arc;

use openlogi_camera::Camera;
use openlogi_core::binding::{
    Action, ActionRingIcon, ActionRingSlot, Binding, ButtonId, GestureDirection, RingAction,
};
use openlogi_core::config::{
    Config, DeviceIdentity, LightSettings, Lighting, ScrollResolution, ThumbwheelSensitivity,
    VerticalScrollSensitivity,
};
use openlogi_core::device::{
    BatteryInfo, BatteryLevel, BatteryStatus, Capabilities, DeviceInventory, DeviceKind,
    DeviceModelInfo, DeviceTransports, LightCapabilities, LightValueRange, LightValueUnit,
    PairedDevice, RawDeviceAddress, ReceiverInfo, StandaloneDevice,
};
use openlogi_core::hid::{
    DeviceRoute, Dpi, DpiCapabilities, DpiInfo, SmartShiftAutoDisengage, SmartShiftMode,
    SmartShiftStatus, SmartShiftThreshold, WriteError,
};

use gpui::AppContext as _;
use openlogi_core::app::ForegroundApp;
use openlogi_fixture::{CANONICAL_DEVICE_PROFILE_JSON, DeviceProfile, ProfileSupport};
use openlogi_ipc::{AgentSnapshot, AgentStatus, ForegroundApps, InventoryHealth, PROTOCOL_VERSION};

use crate::features::mouse::thumbwheel::ThumbwheelPreset;
use crate::services::assets::AssetResolver;
use crate::services::ipc::SetLight;
#[cfg(target_os = "macos")]
use crate::services::ipc::SetLightManualPower;

use super::bindings::apply_thumbwheel_pair;
use super::devices::build_device_list;
use super::devices::presence::INVENTORY_MISS_GRACE;
use super::dpi::resolve_dpi;
use super::scroll::set_scroll_resolution_if_supported;
use super::smartshift::{
    ConfirmationOutcome, SmartShiftDeviceState, smartshift_read_is_current,
    smartshift_write_outcome,
};
use super::{
    AppState, ConfigPersistence, DeviceKey, DeviceRecord, LightCommandStatus, Link, Load, Presence,
    RemovalOrigin, Sources, StateEvent,
};

mod asset_targets;
mod backlight;
mod bindings;
mod camera;
pub(crate) mod device_list;
mod device_names;
mod dpi;
mod easy_switch;
mod flow;
mod fn_lock;
pub(crate) mod force_sensing;
pub(crate) mod keypad_pages;
mod light_adoption;
mod lighting;
mod os_layout;
mod pointer_speed;
mod profile_scope;
mod reload;
mod report_rate;
mod sidetone;
mod smartshift;
mod smooth_wheel;
mod transient_identity;
mod wheel_hold;
mod wheel_resolution;

/// Config key of the mouse [`direct_inventory`] builds with a real unit id.
///
/// The transport-free identity, not the `direct:046d:b023:…` route it is
/// reached on: a device whose unit id is known resolves to its identity key,
/// which is what settings are now written under.
pub(crate) const KNOWN_MOUSE_KEY: &str = "unit:a393cae0";

pub(crate) fn direct_inventory(unit_id: [u8; 4]) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "MX Master 3S".to_string(),
            vendor_id: 0x046d,
            product_id: 0xb023,
            unique_id: None,
        },
        paired: vec![PairedDevice {
            slot: openlogi_core::hid::DIRECT_DEVICE_INDEX,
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

fn superseded_litra_light() -> StandaloneDevice {
    StandaloneDevice {
        address: RawDeviceAddress {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "serial:glow-superseded".into(),
        },
        display_name: "Litra Glow".into(),
        manufacturer: Some("Logi".into()),
        serial_number: Some("glow-superseded".into()),
        unit_id: [0; 4],
        kind: DeviceKind::Light,
        online: true,
        capabilities: None,
        light_capabilities: Some(LightCapabilities {
            power: true,
            brightness: Some(
                LightValueRange::new(20, 250, 1, LightValueUnit::Lumens).expect("valid range"),
            ),
            ..LightCapabilities::default()
        }),
        driver_id: "litra".into(),
        registry_model_id: Some("8c900".into()),
    }
}

/// What a light-write result that belonged to a live request announces.
fn lighting_changed(key: &DeviceKey) -> StateEvent {
    StateEvent::LightingChanged(key.clone())
}

/// A state holding the one persistent mouse, so per-device config has a key.
pub(super) fn state_with_a_known_mouse() -> AppState {
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
    inventory.paired[0]
        .capabilities
        .as_mut()
        .unwrap()
        .dpi_gestures = true;
    AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    })
}

fn app(id: &str, display_name: &str) -> ForegroundApp {
    ForegroundApp {
        id: id.to_string(),
        display_name: display_name.to_string(),
    }
}

#[test]
fn saved_g512_lighting_uses_only_reload_while_transient_edits_still_apply() {
    use crate::services::ipc::Command;
    for (product_id, unit, expected) in [
        (0xc35f, [1; 4], (1, 0)),
        (0xc35f, [0; 4], (0, 1)),
        (0xc33c, [1; 4], (1, 1)),
    ] {
        let resolver = AssetResolver::new();
        let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut inventory = direct_inventory(unit);
        inventory.receiver.product_id = product_id;
        inventory.paired[0].kind = DeviceKind::Keyboard;
        let mut state = AppState::new(Sources {
            inventories: &[inventory],
            ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
        });
        while receiver.try_recv().is_ok() {}
        let _ = state.commit_lighting(openlogi_core::config::Lighting::default());
        let mut counts = (0, 0);
        while let Ok(command) = receiver.try_recv() {
            match command {
                Command::ReloadConfig(_) => counts.0 += 1,
                Command::SetLighting(_) => counts.1 += 1,
                _ => {}
            }
        }
        assert_eq!(counts, expected);
    }
}
