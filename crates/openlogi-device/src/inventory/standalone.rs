//! Discovery of standalone raw-HID devices.

use std::collections::{HashMap, HashSet};

use openlogi_core::device::{
    Capabilities, DeviceKind, HeadsetBluetooth, RawDeviceAddress, StandaloneDevice,
};
use openlogi_device_registry::g600::{G600_DRIVER_ID, G600_NAME, matches_g600};
use openlogi_device_registry::headset::{GAMING_HEADSET_DRIVER_ID, find_gaming_headset};
use openlogi_device_registry::litra::find_litra;
use tokio::time::Instant;

use super::InventoryError;
pub use crate::astro_a50::HeadsetWatch;
use crate::astro_a50::{REFRESH_BUDGET, open_headset_watch, query_battery, query_chat_mix};
use crate::backend::HidBackend;
use crate::write::litra_capabilities;

/// Enumerate recognized standalone devices without probing them as HID++.
///
/// The returned descriptors are intentionally separate from receiver
/// inventories. A raw device has no HID++ pairing slot and must be routed by
/// its full HID identity tuple.
/// A failed A50 query leaves the device visible with an unknown reading.
pub async fn enumerate_standalone(
    backend: &dyn HidBackend,
) -> Result<Vec<StandaloneDevice>, InventoryError> {
    Ok(enumerate_standalone_with_watches(backend).await?.devices)
}

/// Standalone inventory and the open channels that can report headset changes.
pub struct StandaloneScan {
    /// The recognized devices and their initial readings.
    pub devices: Vec<StandaloneDevice>,
    /// Headset event readers indexed by the corresponding raw device address.
    pub headset_watches: Vec<(RawDeviceAddress, HeadsetWatch)>,
}

/// Enumerate standalone devices and keep A50 headset channels open.
pub async fn enumerate_standalone_with_watches(
    backend: &dyn HidBackend,
) -> Result<StandaloneScan, InventoryError> {
    let devices = backend.enumerate().await?;
    let mut standalone: Vec<_> = devices.iter().filter_map(standalone_device).collect();
    validate_no_ambiguous_nodes(&standalone)?;
    let mut headset_watches = Vec::new();
    let deadline = Instant::now() + REFRESH_BUDGET;
    for (device, node) in standalone.iter_mut().filter_map(|device| {
        devices
            .iter()
            .find(|node| {
                node.identity() == device.address.identity
                    && node.vendor_id == device.address.vendor_id
                    && node.product_id == device.address.product_id
                    && node.usage_page == device.address.usage_page
                    && node.usage_id == device.address.usage_id
            })
            .map(|node| (device, node))
    }) {
        if openlogi_device_registry::headset::matches_astro_a50_gen5(
            node.vendor_id,
            node.product_id,
            node.usage_page,
            node.usage_id,
        ) {
            match query_battery(backend, node, deadline).await {
                Ok(battery) => device.battery = Some(battery),
                Err(error) => tracing::debug!(%error, "A50 battery unavailable"),
            }
            match query_chat_mix(backend, node, deadline).await {
                Ok(step) => device.chat_mix = Some(step),
                Err(error) => tracing::debug!(%error, "A50 ChatMix unavailable"),
            }
            device.headset_bluetooth = Some(HeadsetBluetooth::Unknown);
            let watch = open_headset_watch(backend, node, deadline, |reading| {
                device.apply_headset_reading(reading);
            })
            .await;
            match watch {
                Ok(watch) => headset_watches.push((device.address.clone(), watch)),
                Err(error) => tracing::debug!(%error, "A50 headset listener unavailable"),
            }
        }
    }
    Ok(StandaloneScan {
        devices: standalone,
        headset_watches,
    })
}

/// Classifies one enumerated HID node against every standalone driver family
/// OpenLogi recognizes, in precedence order. `None` when no family claims it.
pub(super) fn standalone_device(device: &crate::backend::NodeInfo) -> Option<StandaloneDevice> {
    if let Some(descriptor) = find_litra(
        device.vendor_id,
        device.product_id,
        device.usage_page,
        device.usage_id,
    ) {
        return Some(StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: device.vendor_id,
                product_id: device.product_id,
                usage_page: device.usage_page,
                usage_id: device.usage_id,
                identity: device.identity(),
            },
            display_name: device.name.clone(),
            manufacturer: device.manufacturer.clone(),
            serial_number: device.serial_number.clone(),
            unit_id: [0; 4],
            kind: DeviceKind::Light,
            online: true,
            capabilities: None,
            light_capabilities: Some(litra_capabilities(descriptor.model)),
            driver_id: descriptor.driver_id.to_owned(),
            registry_model_id: Some(descriptor.registry_model_id.to_owned()),
            battery: None,
            chat_mix: None,
            headset_volume: None,
            headset_bluetooth: None,
        });
    }

    if let Some(descriptor) = find_gaming_headset(
        device.vendor_id,
        device.product_id,
        device.usage_page,
        device.usage_id,
    ) {
        return Some(StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: device.vendor_id,
                product_id: device.product_id,
                usage_page: device.usage_page,
                usage_id: device.usage_id,
                identity: device.identity(),
            },
            display_name: descriptor.name.to_owned(),
            manufacturer: device.manufacturer.clone(),
            serial_number: device.serial_number.clone(),
            unit_id: [0; 4],
            kind: DeviceKind::Headset,
            online: true,
            capabilities: None,
            light_capabilities: None,
            driver_id: GAMING_HEADSET_DRIVER_ID.to_owned(),
            registry_model_id: descriptor.registry_model_id.map(str::to_owned),
            battery: None,
            chat_mix: None,
            headset_volume: None,
            headset_bluetooth: None,
        });
    }

    if matches_g600(
        device.vendor_id,
        device.product_id,
        device.usage_page,
        device.usage_id,
    ) {
        return Some(StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: device.vendor_id,
                product_id: device.product_id,
                usage_page: device.usage_page,
                usage_id: device.usage_id,
                identity: device.identity(),
            },
            display_name: G600_NAME.to_owned(),
            manufacturer: device.manufacturer.clone(),
            serial_number: device.serial_number.clone(),
            unit_id: [0; 4],
            kind: DeviceKind::Mouse,
            online: true,
            // Measured, not unknown: `None` would make clients presume a
            // mouse's HID++ button and pointer controls this device lacks.
            capabilities: Some(Capabilities::default()),
            light_capabilities: None,
            driver_id: G600_DRIVER_ID.to_owned(),
            registry_model_id: None,
            battery: None,
            chat_mix: None,
            headset_volume: None,
            headset_bluetooth: None,
        });
    }

    None
}

/// Reject multiple nodes that the route cannot distinguish safely.
///
/// A serial-bearing pair is distinguishable even when two identical lights
/// share the same VID/PID/usage tuple. An OS-node identity (`id:…`) is only a
/// transient re-find hint, so two such nodes with the same tuple are
/// indistinguishable and must not be exposed as independently selectable
/// devices.
fn validate_no_ambiguous_nodes(devices: &[StandaloneDevice]) -> Result<(), InventoryError> {
    let mut groups: HashMap<(u16, u16, u16, u16), Vec<&StandaloneDevice>> = HashMap::new();
    for device in devices {
        let address = &device.address;
        groups
            .entry((
                address.vendor_id,
                address.product_id,
                address.usage_page,
                address.usage_id,
            ))
            .or_default()
            .push(device);
    }
    if groups.values().any(|group| {
        if group.len() < 2 {
            return false;
        }
        let identities: HashSet<&str> = group
            .iter()
            .map(|device| device.address.identity.as_str())
            .collect();
        identities.len() != group.len()
            || group
                .iter()
                .any(|device| !device.address.identity.starts_with("serial:"))
    }) {
        return Err(InventoryError::AmbiguousRawDevice);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use openlogi_core::device::{Capabilities, DeviceKind, RawDeviceAddress, StandaloneDevice};

    use crate::backend::{NodeId, NodeInfo};
    use crate::write::matches_litra;

    use super::{InventoryError, standalone_device, validate_no_ambiguous_nodes};

    #[test]
    fn glow_fixture_matches_standalone_driver() {
        assert!(matches_litra(0x046d, 0xc900, 0xff43, 0x0202));
    }

    fn g600_node(usage_page: u16, usage_id: u16) -> NodeInfo {
        NodeInfo {
            id: NodeId::from("g600-node".to_string()),
            vendor_id: 0x046d,
            product_id: 0xc24a,
            usage_page,
            usage_id,
            name: "Logitech Gaming Mouse G600".into(),
            manufacturer: Some("Logitech".into()),
            serial_number: None,
        }
    }

    #[test]
    fn g600_vendor_collection_is_an_identity_only_mouse() {
        let device = standalone_device(&g600_node(0xff80, 0x0080)).expect("G600 is recognized");

        assert_eq!(device.kind, DeviceKind::Mouse);
        assert_eq!(device.display_name, "G600 Gaming Mouse");
        assert_eq!(device.driver_id, "logitech-g600");
        assert_eq!(device.address.identity, "id:g600-node");
        assert_eq!(device.capabilities, Some(Capabilities::default()));
        assert!(device.light_capabilities.is_none());
    }

    #[test]
    fn g600_mouse_and_keyboard_collections_are_ignored() {
        assert!(standalone_device(&g600_node(0x0001, 0x0002)).is_none());
        assert!(standalone_device(&g600_node(0x0001, 0x0006)).is_none());
    }

    fn raw(identity: &str) -> StandaloneDevice {
        StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: 0x046d,
                product_id: 0xc900,
                usage_page: 0xff43,
                usage_id: 0x0202,
                identity: identity.into(),
            },
            display_name: "Litra Glow".into(),
            manufacturer: Some("Logi".into()),
            serial_number: identity.strip_prefix("serial:").map(str::to_string),
            unit_id: [0; 4],
            kind: DeviceKind::Light,
            online: true,
            capabilities: None,
            light_capabilities: None,
            driver_id: "litra".into(),
            registry_model_id: None,
            battery: None,
            chat_mix: None,
            headset_volume: None,
            headset_bluetooth: None,
        }
    }

    #[test]
    fn duplicate_transient_nodes_are_rejected() {
        let devices = vec![raw("id:old"), raw("id:new")];
        assert!(matches!(
            validate_no_ambiguous_nodes(&devices),
            Err(InventoryError::AmbiguousRawDevice)
        ));
    }

    #[test]
    fn distinct_serials_can_share_the_same_hid_tuple() {
        let devices = vec![raw("serial:one"), raw("serial:two")];
        let validation = validate_no_ambiguous_nodes(&devices);
        assert!(
            validation.is_ok(),
            "serial-backed nodes stay distinguishable: {validation:?}"
        );
    }
}
