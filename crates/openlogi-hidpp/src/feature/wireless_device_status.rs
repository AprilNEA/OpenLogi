//! Implements the `WirelessDeviceStatus` feature (ID `0x1d4b`).

use std::sync::Arc;

use num_enum::{FromPrimitive, IntoPrimitive};

use crate::{
    channel::HidppChannel,
    feature::{CreatableFeature, DecodeEvent, EmittingFeature, EventSource, Feature},
    protocol::{DeviceIndex, v20::FeatureIndex},
};

/// Implements the `WirelessDeviceStatus` / `0x1d4b` feature.
pub struct WirelessDeviceStatusFeature {
    events: EventSource<WirelessDeviceStatusEvent>,
}

impl CreatableFeature for WirelessDeviceStatusFeature {
    const ID: u16 = 0x1d4b;
    const STARTING_VERSION: u8 = 0;

    fn new(
        chan: Arc<HidppChannel>,
        device_index: DeviceIndex,
        feature_index: FeatureIndex,
    ) -> Self {
        Self {
            events: EventSource::attach(&chan, device_index, feature_index),
        }
    }
}

impl Feature for WirelessDeviceStatusFeature {}

impl EmittingFeature<WirelessDeviceStatusEvent> for WirelessDeviceStatusFeature {
    fn listen(&self) -> async_channel::Receiver<WirelessDeviceStatusEvent> {
        self.events.listen()
    }
}

impl DecodeEvent for WirelessDeviceStatusEvent {
    fn decode(sub_id: u8, payload: &[u8; 16]) -> Option<Self> {
        // The reconnection broadcast is the only event and carries sub-id 0.
        if sub_id != 0 {
            return None;
        }

        // This broadcast is the device's (re)connection signal; an
        // unrecognised field value must not swallow it, so every field
        // decodes infallibly and carries unknown raw bytes.
        Some(WirelessDeviceStatusEvent::StatusBroadcast(
            WirelessDeviceStatusBroadcast {
                status: WirelessDeviceStatus::from(payload[0]),
                request: WirelessDeviceStatusRequest::from(payload[1]),
                reason: WirelessDeviceStatusReason::from(payload[2]),
            },
        ))
    }
}

impl WirelessDeviceStatusEvent {
    /// Consumers that already own a channel-level listener can use this
    /// without constructing a second [`WirelessDeviceStatusFeature`].
    #[must_use]
    pub fn decode(function_id: u8, payload: &[u8; 16]) -> Option<Self> {
        <Self as DecodeEvent>::decode(function_id, payload)
    }
}

/// An event emitted by [`WirelessDeviceStatusFeature`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub enum WirelessDeviceStatusEvent {
    /// Always enabled; emitted whenever a device (re)connects to the host.
    StatusBroadcast(WirelessDeviceStatusBroadcast),
}

/// The data of [`WirelessDeviceStatusEvent::StatusBroadcast`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct WirelessDeviceStatusBroadcast {
    /// The status the device reports to be in.
    pub status: WirelessDeviceStatus,

    /// The request the devices expresses towards the host.
    pub request: WirelessDeviceStatusRequest,

    /// The reason for the status broadcast.
    pub reason: WirelessDeviceStatusReason,
}

/// A status reported by the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, FromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum WirelessDeviceStatus {
    /// Unknown wireless device status.
    Unknown = 0x00,
    /// Device is reconnecting.
    Reconnection = 0x01,
    /// A status value this crate does not model; carries the raw byte.
    #[num_enum(catch_all)]
    Other(u8),
}

/// A request the device expresses towards the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, FromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum WirelessDeviceStatusRequest {
    /// No host action requested.
    NoRequest = 0x00,
    /// Host software must reconfigure the device.
    SoftwareReconfigurationNeeded = 0x01,
    /// A request value this crate does not model; carries the raw byte.
    #[num_enum(catch_all)]
    Other(u8),
}

/// The reason for a status broadcast.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, FromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum WirelessDeviceStatusReason {
    /// Unknown broadcast reason.
    Unknown = 0x00,
    /// Broadcast was caused by the device power switch.
    PowerSwitchActivated = 0x01,
    /// A reason value this crate does not model; carries the raw byte.
    #[num_enum(catch_all)]
    Other(u8),
}
