//! Opening the HID++ channel that reaches a [`DeviceRoute`].
//!
//! [`DeviceRoute`] itself is pure addressing data with no I/O — it lives in
//! `openlogi_core::hid::route` so the GUI can depend on it without linking
//! this crate's transport. This module re-exports it and adds
//! [`open_route_channel`]: both the write path ([`crate::write`]) and the
//! capture session ([`crate::session::gesture`]) resolve a route to an open channel
//! through it, so the Bolt-vs-direct branch lives in exactly one place. A
//! raw-HID route is found with [`find_raw_route_node`] instead.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::device_information::DeviceInformationFeature,
    receiver::{self, Receiver},
};

pub use openlogi_core::hid::route::{
    DIRECT_DEVICE_INDEX, DeviceRoute, LOGITECH_VENDOR_ID, RECEIVERS, ReceiverBrand,
    ReceiverDescriptor, ReceiverProtocol, find_receiver, is_receiver_pid, receiver_display_name,
    speaks_unifying_protocol,
};

use tracing::{debug, warn};

use crate::backend::{BackendError, HidBackend, NodeInfo};
use crate::host_lock::{RECEIVER_REGISTER_TIMEOUT, lock_receiver_registers};
use crate::write::WriteError;

/// Whether an enumerated node answers a [`DeviceRoute::Direct`] lookup.
fn direct_node_matches_route(node: &NodeInfo, vendor_id: u16, product_id: u16) -> bool {
    if node.vendor_id == vendor_id && node.product_id == product_id {
        return true;
    }
    // BlueZ HoG: the HID node stays at 0:0 while inventory routes use probed
    // model PIDs (see `direct_receiver_hid_ids`). Only match when the route
    // names Logitech with a concrete product id.
    node.vendor_id == 0
        && node.product_id == 0
        && vendor_id == LOGITECH_VENDOR_ID
        && product_id != 0
}

fn direct_model_ids_match_product(model_ids: [u16; 3], product_id: u16) -> bool {
    model_ids.contains(&product_id)
}

/// After a channel is open on a BlueZ zero-enumeration node, confirm the device
/// behind it reports the model PID the route names.
async fn direct_channel_reports_product(channel: Arc<HidppChannel>, product_id: u16) -> bool {
    let Ok(device) = Device::new(channel, DIRECT_DEVICE_INDEX).await else {
        return false;
    };
    let Some(feature) = device.get_feature::<DeviceInformationFeature>() else {
        return false;
    };
    match feature.get_device_info().await {
        Ok(info) => direct_model_ids_match_product(info.model_id, product_id),
        Err(error) => {
            debug!(
                ?error,
                "DeviceInformation read failed during direct route match"
            );
            false
        }
    }
}

/// Enumerate HID++ candidates and open the channel that reaches `route`.
///
/// For a Bolt route this is the receiver channel (the caller addresses the
/// device through its slot via [`DeviceRoute::device_index`]); for a direct
/// route it is the device's own channel. Returns `None` when nothing matching
/// is currently connected.
///
/// Matching a receiver route reads the receiver's unique id, a HID++ 1.0
/// register read, so it takes the receiver's register phase
/// ([`lock_receiver_registers`]) like every other register caller. A
/// receiver whose phase another OpenLogi process still holds after
/// [`RECEIVER_REGISTER_TIMEOUT`] is passed over this time — the caller sees the
/// same `None` as for a receiver that is not there — rather than read
/// unlocked into the holder's replies.
pub(crate) async fn open_route_channel(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<Option<Arc<HidppChannel>>, BackendError> {
    if matches!(route, DeviceRoute::RawHid { .. }) {
        return Ok(None);
    }
    for node in backend.enumerate_hidpp().await? {
        // A direct route's vendor/product id is on the unopened node, so skip
        // non-matching ones before paying the ~100ms channel-open cost —
        // otherwise every direct write on a host that also has a Bolt receiver
        // opens the receiver's channel first. The Bolt branch still needs an
        // open channel for `detect`.
        if let DeviceRoute::Direct {
            vendor_id,
            product_id,
        } = route
            && !direct_node_matches_route(&node, *vendor_id, *product_id)
        {
            continue;
        }
        let Some(channel) = backend.open_hidpp(&node).await? else {
            continue;
        };
        match route {
            DeviceRoute::Bolt { receiver_uid, .. } => {
                let Some(Receiver::Bolt(bolt)) = receiver::detect(Arc::clone(&channel)) else {
                    continue;
                };
                let Some(_registers) =
                    lock_receiver_registers(&node.id, RECEIVER_REGISTER_TIMEOUT).await
                else {
                    debug!(node = %node.id, "receiver register phase held elsewhere — passing the node over");
                    continue;
                };
                if let Ok(uid) = bolt.get_unique_id().await
                    && uid.eq_ignore_ascii_case(receiver_uid)
                {
                    return Ok(Some(channel));
                }
            }
            DeviceRoute::Unifying { receiver_uid, .. } => {
                let Some(Receiver::Unifying(unifying)) = receiver::detect(Arc::clone(&channel))
                else {
                    continue;
                };
                let Some(_registers) =
                    lock_receiver_registers(&node.id, RECEIVER_REGISTER_TIMEOUT).await
                else {
                    debug!(node = %node.id, "receiver register phase held elsewhere — passing the node over");
                    continue;
                };
                if let Ok(uid) = unifying.get_unique_id().await
                    && uid.eq_ignore_ascii_case(receiver_uid)
                {
                    return Ok(Some(channel));
                }
            }
            DeviceRoute::Direct {
                vendor_id,
                product_id,
            } => {
                if node.vendor_id == 0
                    && node.product_id == 0
                    && *vendor_id == LOGITECH_VENDOR_ID
                    && *product_id != 0
                    && !direct_channel_reports_product(Arc::clone(&channel), *product_id).await
                {
                    continue;
                }
                return Ok(Some(channel));
            }
            DeviceRoute::RawHid { .. } => unreachable!("raw HID route entered HID++ channel path"),
        }
    }
    Ok(None)
}

/// The one enumerated node a raw-HID `route` addresses, or `None` when it is
/// not connected (or `route` is not a raw-HID route).
///
/// A raw route is addressed by its full HID identity tuple, and two nodes
/// answering to the same tuple cannot be told apart — that is an error, not
/// a coin toss.
pub(crate) async fn find_raw_route_node(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<Option<NodeInfo>, WriteError> {
    let DeviceRoute::RawHid {
        vendor_id,
        product_id,
        usage_page,
        usage_id,
        identity,
    } = route
    else {
        return Ok(None);
    };
    let mut matched = None;
    for node in backend.enumerate().await? {
        let addressed = node.vendor_id == *vendor_id
            && node.product_id == *product_id
            && node.usage_page == *usage_page
            && node.usage_id == *usage_id
            && node.identity() == *identity;
        if !addressed {
            continue;
        }
        if matched.is_some() {
            warn!("multiple raw HID nodes matched one route");
            return Err(WriteError::AmbiguousRawDevice);
        }
        matched = Some(node);
    }
    Ok(matched)
}

#[cfg(test)]
mod direct_route_tests {
    use openlogi_device_registry::LOGITECH_VENDOR_ID;

    use crate::backend::NodeInfo;

    use super::direct_node_matches_route;

    fn zero_hog_node(name: &str) -> NodeInfo {
        NodeInfo {
            id: crate::backend::NodeId::from(format!("node-{name}")),
            vendor_id: 0,
            product_id: 0,
            usage_page: 0xff43,
            usage_id: 0x0202,
            name: name.into(),
            manufacturer: None,
            serial_number: None,
        }
    }

    // Zero-enumeration nodes are channel-open candidates for every probed
    // direct route; `direct_channel_reports_product` picks the right device.
    #[test]
    fn zero_enumeration_nodes_are_direct_route_candidates_until_device_info() {
        let mouse_node = zero_hog_node("MX Master 3S");
        assert!(direct_node_matches_route(
            &mouse_node,
            LOGITECH_VENDOR_ID,
            0xb034
        ));
        assert!(direct_node_matches_route(
            &mouse_node,
            LOGITECH_VENDOR_ID,
            0x407c
        ));
    }

    #[test]
    fn direct_model_ids_match_product_disambiguates_zero_enumeration_routes() {
        assert!(super::direct_model_ids_match_product(
            [0xb034, 0, 0],
            0xb034
        ));
        assert!(!super::direct_model_ids_match_product(
            [0xb034, 0, 0],
            0x407c
        ));
    }
}
