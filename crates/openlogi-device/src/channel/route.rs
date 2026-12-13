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
use crate::inventory::direct_identity;
use crate::write::WriteError;

/// Enumerate HID++ candidates and open the channel that reaches `route`.
///
/// For a Bolt route this is the receiver channel (the caller addresses the
/// device through its slot via [`DeviceRoute::device_index`]); for a direct
/// route it is the device's own channel. Returns `None` when nothing matching
/// is currently connected.
///
/// A direct route that carries an identity reaches only the device that
/// reports it: each node with the route's vendor/product id is opened and
/// asked, so a second unit of the same model is passed over, connected alone
/// or not. So is a node whose device does not answer: its silence does not
/// say which unit it is, and the caller sees the same `None` as for a device
/// that is not connected. A route without an identity reaches the first such
/// node.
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
            ..
        } = route
            && (node.vendor_id != *vendor_id || node.product_id != *product_id)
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
            DeviceRoute::Direct { identity: None, .. } => return Ok(Some(channel)),
            DeviceRoute::Direct {
                identity: Some(identity),
                ..
            } => match direct_identity(&channel, node.serial_number.as_deref()).await {
                Ok(reported) if reported.as_ref() == Some(identity) => {
                    return Ok(Some(channel));
                }
                Ok(_) => {
                    debug!(node = %node.id, "direct node is another unit of the model — passing it over");
                }
                Err(error) => {
                    debug!(node = %node.id, %error, "direct node did not report its identity — passing it over");
                }
            },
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
mod tests {
    use openlogi_core::device_order::DeviceIdentity;

    use super::*;
    use crate::SharedChannel;
    use crate::channel::scripted::{
        Responder, ScriptedBackend, ScriptedOpen, feature_error, ping_reply, scripted_node_info,
    };
    use crate::write::{HidppOperation, get_unit_id_on};

    /// Feature index the scripted mice report for `0x0003` `DeviceInformation`.
    const DEVICE_INFO_INDEX: u8 = 0x03;
    const FIRST_UNIT: [u8; 4] = [0x11, 0x22, 0x33, 0x44];
    const SECOND_UNIT: [u8; 4] = [0x55, 0x66, 0x77, 0x88];
    /// The `getDeviceInfo` capability bit for a readable serial number.
    const SERIAL_NUMBER_CAPABILITY: u8 = 0x01;
    /// HID++ 2.0 `HW_ERROR`.
    const HARDWARE_ERROR: u8 = 0x04;

    /// A direct mouse that reports `unit_id` and has no serial of its own.
    fn mouse(request: &[u8], unit_id: [u8; 4]) -> Option<Vec<u8>> {
        if let Some(reply) = ping_reply(request) {
            return Some(reply);
        }
        match (request[2], request[3] >> 4) {
            // Root feature lookup.
            (0x00, 0x00) => {
                let feature_id = u16::from_be_bytes([request[4], request[5]]);
                let index = u8::from(feature_id == 0x0003) * DEVICE_INFO_INDEX;
                Some(vec![0x10, request[1], 0x00, request[3], index, 0x00, 0x00])
            }
            // getDeviceInfo: one entity, then the unit id.
            (DEVICE_INFO_INDEX, 0x00) => {
                let mut response = vec![0u8; 20];
                response[0] = 0x11;
                response[1..4].copy_from_slice(&request[1..4]);
                response[4] = 1;
                response[5..9].copy_from_slice(&unit_id);
                Some(response)
            }
            _ => None,
        }
    }

    fn first_mouse(request: &[u8]) -> Option<Vec<u8>> {
        mouse(request, FIRST_UNIT)
    }

    fn second_mouse(request: &[u8]) -> Option<Vec<u8>> {
        mouse(request, SECOND_UNIT)
    }

    /// A mouse whose unit id is all zero, so only its node's serial names it.
    fn anonymous_mouse(request: &[u8]) -> Option<Vec<u8>> {
        mouse(request, [0; 4])
    }

    /// A mouse with no unit id that has a serial of its own and fails to
    /// send it.
    fn unreadable_serial_mouse(request: &[u8]) -> Option<Vec<u8>> {
        match (request[2], request[3] >> 4) {
            (DEVICE_INFO_INDEX, 0x00) => {
                let mut response = anonymous_mouse(request)?;
                response[18] = SERIAL_NUMBER_CAPABILITY;
                Some(response)
            }
            (DEVICE_INFO_INDEX, 0x02) => Some(feature_error(request, HARDWARE_ERROR)),
            _ => anonymous_mouse(request),
        }
    }

    /// The route to the unit of the scripted model that reports `identity`.
    fn route_to(identity: Option<DeviceIdentity>) -> DeviceRoute {
        let node = scripted_node_info("model");
        DeviceRoute::Direct {
            vendor_id: node.vendor_id,
            product_id: node.product_id,
            identity,
        }
    }

    /// The unit id of the device `route` opened on `backend`, or `None` when
    /// the route reached nothing.
    async fn unit_reached(backend: &ScriptedBackend, route: &DeviceRoute) -> Option<[u8; 4]> {
        let channel = open_route_channel(backend, route)
            .await
            .expect("the scripted backend enumerates")?;
        get_unit_id_on(
            &SharedChannel::new(channel, route.clone()),
            HidppOperation::ResolveFeature,
        )
        .await
        .expect("the scripted mouse answers")
    }

    fn two_mice() -> std::sync::Arc<ScriptedBackend> {
        let nodes: [(&str, Responder); 2] = [("first", first_mouse), ("second", second_mouse)];
        ScriptedBackend::new(
            nodes
                .into_iter()
                .map(|(id, mouse)| (scripted_node_info(id), ScriptedOpen::Answers(mouse)))
                .collect(),
        )
    }

    /// Two mice of one model share the vendor/product id, so only the identity
    /// on the route says which node a write is for (#1308).
    #[tokio::test]
    async fn an_identified_direct_route_opens_the_unit_that_reports_it() {
        let backend = two_mice();
        for unit in [FIRST_UNIT, SECOND_UNIT] {
            let route = route_to(Some(DeviceIdentity::Unit(unit)));
            assert_eq!(unit_reached(&backend, &route).await, Some(unit));
        }
    }

    /// With its own unit switched off, a route must reach nothing: the other
    /// unit of the model is not a stand-in.
    #[tokio::test]
    async fn an_identified_direct_route_never_reaches_another_unit() {
        let backend = ScriptedBackend::new(vec![(
            scripted_node_info("first"),
            ScriptedOpen::Answers(first_mouse),
        )]);
        let route = route_to(Some(DeviceIdentity::Unit(SECOND_UNIT)));

        assert_eq!(unit_reached(&backend, &route).await, None);
    }

    /// A device that does not answer has no identity to compare, so it is
    /// passed over instead of taken for the device the route names.
    #[tokio::test]
    async fn an_identified_direct_route_passes_over_a_silent_node() {
        let backend = ScriptedBackend::new(vec![
            (
                scripted_node_info("silent"),
                ScriptedOpen::UnresponsiveHidpp,
            ),
            (
                scripted_node_info("second"),
                ScriptedOpen::Answers(second_mouse),
            ),
        ]);
        let route = route_to(Some(DeviceIdentity::Unit(SECOND_UNIT)));

        assert_eq!(unit_reached(&backend, &route).await, Some(SECOND_UNIT));
    }

    #[tokio::test]
    async fn a_direct_route_without_an_identity_opens_the_first_node() {
        assert_eq!(
            unit_reached(&two_mice(), &route_to(None)).await,
            Some(FIRST_UNIT)
        );
    }

    /// A device with no serial and an all-zero unit id is published under its
    /// node's host serial, so that serial is what its route is matched by.
    #[tokio::test]
    async fn a_host_serial_identifies_a_device_that_reports_no_identity() {
        let node = |id: &str, serial: &str| {
            let mut info = scripted_node_info(id);
            info.serial_number = Some(serial.to_owned());
            (info, ScriptedOpen::Answers(anonymous_mouse))
        };
        let backend = ScriptedBackend::new(vec![
            node("first", "AA:BB:CC:00:00:01"),
            node("second", "AA:BB:CC:00:00:02"),
        ]);
        let route = |serial: &str| route_to(Some(DeviceIdentity::Serial(serial.to_owned())));

        let reached = open_route_channel(&*backend, &route("aa:bb:cc:00:00:02"))
            .await
            .expect("the scripted backend enumerates");
        assert!(reached.is_some(), "the second node carries that serial");
        let missing = open_route_channel(&*backend, &route("aa:bb:cc:00:00:03"))
            .await
            .expect("the scripted backend enumerates");
        assert!(missing.is_none(), "no node carries that serial");
    }

    /// A device with a serial of its own is named by it. When that read fails
    /// the node's host serial is not taken in its place: the route reaches
    /// nothing, not a device it could not identify.
    #[tokio::test]
    async fn a_failed_serial_read_leaves_the_device_unidentified() {
        let mut info = scripted_node_info("first");
        info.serial_number = Some("AA:BB:CC:00:00:01".to_owned());
        let backend =
            ScriptedBackend::new(vec![(info, ScriptedOpen::Answers(unreadable_serial_mouse))]);
        let route = route_to(Some(DeviceIdentity::Serial("aa:bb:cc:00:00:01".to_owned())));

        let reached = open_route_channel(&*backend, &route)
            .await
            .expect("the scripted backend enumerates");
        assert!(reached.is_none(), "the device did not say which unit it is");
    }
}
