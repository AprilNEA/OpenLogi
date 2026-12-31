//! Discovery of standalone raw-HID devices.

use std::collections::HashSet;

use openlogi_core::device::{Capabilities, DeviceKind, RawDeviceAddress, StandaloneDevice, UnitId};
use openlogi_device_registry::g600::{G600_DRIVER_ID, G600_NAME, matches_g600};
use openlogi_device_registry::headset::{GAMING_HEADSET_DRIVER_ID, find_gaming_headset};
use openlogi_device_registry::litra::find_litra;

use super::InventoryError;
use crate::backend::HidBackend;
use crate::write::litra_capabilities;

/// Enumerate recognized standalone devices without probing them as HID++.
///
/// The returned descriptors are intentionally separate from receiver
/// inventories. A raw device has no HID++ pairing slot and must be routed by
/// its full HID identity tuple.
pub async fn enumerate_standalone(
    backend: &dyn HidBackend,
) -> Result<Vec<StandaloneDevice>, InventoryError> {
    let devices = backend.enumerate().await?;
    let devices: Vec<_> = devices
        .into_iter()
        .filter_map(|device| standalone_device(&device))
        .collect();
    validate_no_ambiguous_nodes(&devices)?;
    Ok(devices)
}

pub(super) fn standalone_device(device: &crate::backend::NodeInfo) -> Option<StandaloneDevice> {
    if let Some(descriptor) = find_litra(device.usb, device.usage) {
        return Some(StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: device.usb.vendor,
                product_id: device.usb.product,
                usage_page: device.usage.page,
                usage_id: device.usage.id,
                identity: device.identity(),
            },
            display_name: device.name.clone(),
            manufacturer: device.manufacturer.clone(),
            serial_number: device.serial_number.clone(),
            unit_id: UnitId::UNKNOWN,
            kind: DeviceKind::Light,
            online: true,
            capabilities: None,
            light_capabilities: Some(litra_capabilities(descriptor.model)),
            driver_id: descriptor.driver_id.to_owned(),
            registry_model_id: Some(descriptor.registry_model_id.to_owned()),
        });
    }

    if let Some(descriptor) = find_gaming_headset(device.usb, device.usage) {
        return Some(StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: device.usb.vendor,
                product_id: device.usb.product,
                usage_page: device.usage.page,
                usage_id: device.usage.id,
                identity: device.identity(),
            },
            display_name: descriptor.name.to_owned(),
            manufacturer: device.manufacturer.clone(),
            serial_number: device.serial_number.clone(),
            unit_id: UnitId::UNKNOWN,
            kind: DeviceKind::Headset,
            online: true,
            capabilities: None,
            light_capabilities: None,
            driver_id: GAMING_HEADSET_DRIVER_ID.to_owned(),
            registry_model_id: Some(descriptor.registry_model_id.to_owned()),
        });
    }

    if matches_g600(device.usb, device.usage) {
        return Some(StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: device.usb.vendor,
                product_id: device.usb.product,
                usage_page: device.usage.page,
                usage_id: device.usage.id,
                identity: device.identity(),
            },
            display_name: G600_NAME.to_owned(),
            manufacturer: device.manufacturer.clone(),
            serial_number: device.serial_number.clone(),
            unit_id: UnitId::UNKNOWN,
            kind: DeviceKind::Mouse,
            online: true,
            // Measured, not unknown: `None` would make clients presume a
            // mouse's HID++ button and pointer controls this device lacks.
            capabilities: Some(Capabilities::default()),
            light_capabilities: None,
            driver_id: G600_DRIVER_ID.to_owned(),
            registry_model_id: None,
        });
    }

    None
}

/// Two nodes are ambiguous only when they share the full raw address (HID
/// tuple plus identity), which is exactly what a `RawHid` route names. A serial
/// separates physically identical lights; a serial-less light falls back to its
/// OS-node identity (`id:…`), which still differs between two lights, so each
/// stays addressable through its own route. Only a true duplicate is rejected.
fn validate_no_ambiguous_nodes(devices: &[StandaloneDevice]) -> Result<(), InventoryError> {
    let mut seen = HashSet::with_capacity(devices.len());
    if devices.iter().all(|device| seen.insert(&device.address)) {
        Ok(())
    } else {
        Err(InventoryError::AmbiguousRawDevice)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use openlogi_core::device::{Capabilities, DeviceKind, RawDeviceAddress};
    use openlogi_device_registry::{HidUsage, UsbId};
    use tokio::time::timeout;

    use crate::backend::{NodeId, NodeInfo};
    use crate::channel::route::find_raw_route_node;
    use crate::channel::scripted::{ScriptedBackend, ScriptedOpen};
    use crate::write::matches_litra;

    use super::{InventoryError, enumerate_standalone, standalone_device};

    #[test]
    fn glow_fixture_matches_standalone_driver() {
        assert!(matches_litra(
            UsbId::logitech(0xc900),
            HidUsage {
                page: 0xff43,
                id: 0x0202
            }
        ));
    }

    fn g600_node(usage: HidUsage) -> NodeInfo {
        NodeInfo {
            id: NodeId::from("g600-node".to_string()),
            usb: UsbId::logitech(0xc24a),
            usage,
            name: "Logitech Gaming Mouse G600".into(),
            manufacturer: Some("Logitech".into()),
            serial_number: None,
        }
    }

    #[test]
    fn g600_vendor_collection_is_an_identity_only_mouse() {
        let device = standalone_device(&g600_node(HidUsage {
            page: 0xff80,
            id: 0x0080,
        }))
        .expect("G600 is recognized");

        assert_eq!(device.kind, DeviceKind::Mouse);
        assert_eq!(device.display_name, "G600 Gaming Mouse");
        assert_eq!(device.driver_id, "logitech-g600");
        assert_eq!(device.address.identity, "id:g600-node");
        assert_eq!(device.capabilities, Some(Capabilities::default()));
        assert!(device.light_capabilities.is_none());
    }

    #[test]
    fn g600_mouse_and_keyboard_collections_are_ignored() {
        assert!(
            standalone_device(&g600_node(HidUsage {
                page: 0x0001,
                id: 0x0002
            }))
            .is_none()
        );
        assert!(
            standalone_device(&g600_node(HidUsage {
                page: 0x0001,
                id: 0x0006
            }))
            .is_none()
        );
    }

    const WAIT: Duration = Duration::from_secs(5);

    fn glow_node(id: &str, serial: Option<&str>) -> NodeInfo {
        NodeInfo {
            id: NodeId::from(id.to_owned()),
            usb: UsbId::logitech(0xc900),
            usage: HidUsage {
                page: 0xff43,
                id: 0x0202,
            },
            name: "Litra Glow".into(),
            manufacturer: Some("Logitech".into()),
            serial_number: serial.map(str::to_owned),
        }
    }

    fn glow_address(identity: &str) -> RawDeviceAddress {
        RawDeviceAddress {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: identity.into(),
        }
    }

    fn scripted(nodes: Vec<NodeInfo>) -> Arc<ScriptedBackend> {
        ScriptedBackend::new(
            nodes
                .into_iter()
                .map(|node| (node, ScriptedOpen::Fails))
                .collect(),
        )
    }

    #[tokio::test]
    async fn two_serialless_glows_are_both_listed_with_their_own_identity() {
        let backend = scripted(vec![glow_node("glow-a", None), glow_node("glow-b", None)]);

        let devices = timeout(WAIT, enumerate_standalone(&*backend))
            .await
            .expect("enumeration finishes")
            .expect("two lights with distinct OS nodes are not ambiguous");

        assert_eq!(
            devices
                .iter()
                .map(|device| &device.address)
                .collect::<Vec<_>>(),
            vec![&glow_address("id:glow-a"), &glow_address("id:glow-b")],
        );

        let node = timeout(WAIT, find_raw_route_node(&*backend, &devices[1].route()))
            .await
            .expect("route lookup finishes")
            .expect("the route lookup succeeds")
            .expect("the second light's route reaches a node");
        assert_eq!(node.id, NodeId::from("glow-b".to_owned()));
    }

    #[tokio::test]
    async fn serial_bearing_glows_with_the_same_tuple_stay_distinct() {
        let backend = scripted(vec![
            glow_node("glow-a", Some("ONE")),
            glow_node("glow-b", Some("two")),
        ]);

        let devices = timeout(WAIT, enumerate_standalone(&*backend))
            .await
            .expect("enumeration finishes")
            .expect("serial-backed nodes stay distinguishable");

        assert_eq!(
            devices
                .iter()
                .map(|device| &device.address)
                .collect::<Vec<_>>(),
            vec![&glow_address("serial:one"), &glow_address("serial:two")],
        );
    }

    #[tokio::test]
    async fn nodes_with_the_same_full_address_are_ambiguous() {
        let same_node = scripted(vec![glow_node("glow-a", None), glow_node("glow-a", None)]);
        let result = timeout(WAIT, enumerate_standalone(&*same_node))
            .await
            .expect("enumeration finishes");
        assert!(matches!(result, Err(InventoryError::AmbiguousRawDevice)));

        let same_serial = scripted(vec![
            glow_node("glow-a", Some("ABC")),
            glow_node("glow-b", Some("abc")),
        ]);
        let result = timeout(WAIT, enumerate_standalone(&*same_serial))
            .await
            .expect("enumeration finishes");
        assert!(matches!(result, Err(InventoryError::AmbiguousRawDevice)));
    }
}
