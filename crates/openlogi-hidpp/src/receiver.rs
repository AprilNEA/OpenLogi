//! Implements the different HID++ wireless receivers.
//!
//! Because of the lack of public documentation about the different receivers
//! and their capabilities, and because I currently only own a single Bolt
//! receiver, this module is largely incomplete.
//!
//! Receivers can generally only be differentiated by their USB vendor and
//! product IDs, so [`detect`] dispatches through the shared
//! `openlogi-device-registry`.

use std::sync::Arc;

use openlogi_device_registry::receiver::{ReceiverProtocol, find_receiver};
use thiserror::Error;

use crate::{
    channel::HidppChannel,
    protocol::{
        v10::{self, Hidpp10Error},
        v20::Hidpp20Error,
    },
};

pub mod bolt;
pub mod hidpp20;
pub mod unifying;

/// The index to use when communicating with the receiver on any HID++ channel.
pub const RECEIVER_DEVICE_INDEX: u8 = 0xff;

const NOTIFICATIONS_REGISTER: u8 = 0x00;

/// The protocol byte (byte 3 of a `0x41` device-connection notification) of
/// a Logi Bolt link.
const BOLT_PROTOCOL: u8 = 0x10;

/// A paired slot's connection status. Each receiver supplies its own device-kind
/// vocabulary; unmodelled kind nibbles remain unknown for that receiver.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct DeviceConnection<Kind> {
    /// Slot index (1-based) of the device.
    pub index: u8,
    /// Device kind reported by the receiver.
    pub kind: Kind,
    /// Whether the link is encrypted.
    pub encrypted: bool,
    /// Whether the link is established. Trigger-driven re-broadcasts include
    /// offline paired slots, so a slot report alone does not prove liveness.
    pub online: bool,
    /// Wireless product ID of the device.
    pub wpid: u16,
}

/// A receiver notification, decoded with that receiver's device-kind vocabulary.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub enum Event<Kind> {
    /// A paired slot's link status, see [`DeviceConnection::online`].
    DeviceConnection(DeviceConnection<Kind>),
}

fn decode_notification<Kind: From<u8>>(msg: &v10::Message) -> Option<Event<Kind>> {
    let header = msg.header();
    if header.sub_id != 0x41 {
        return None;
    }
    let payload = msg.extend_payload();
    Some(Event::DeviceConnection(DeviceConnection {
        index: header.device_index,
        kind: Kind::from(payload[1] & 0x0f),
        // Solaar decodes every Unifying-style receiver with this rule:
        // device-info bit 5 or the Bolt protocol byte means encrypted.
        encrypted: payload[1] & (1 << 5) != 0 || payload[0] == BOLT_PROTOCOL,
        online: payload[1] & (1 << 6) == 0,
        wpid: u16::from_le_bytes([payload[2], payload[3]]),
    }))
}

bitflags::bitflags! {
    /// Register `0x00`, a 24-bit big-endian word.
    ///
    /// Other host software (Options+, Solaar) sets bits this crate does not
    /// name, so values are built from a register read (unknown bits retained)
    /// and only the bits a caller owns are edited before writing it back.
    #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
    pub struct NotificationFlags: u32 {
        /// Device arrival/removal (`0x41`) notifications.
        const WIRELESS = 0x00_0100;
        /// Host software present. Receivers stream pairing events only while
        /// this and [`Self::WIRELESS`] are set.
        const SOFTWARE_PRESENT = 0x00_0800;
    }
}

impl NotificationFlags {
    fn from_register(value: [u8; 3]) -> Self {
        Self::from_bits_retain(u32::from_be_bytes([0, value[0], value[1], value[2]]))
    }

    fn to_register(self) -> [u8; 3] {
        let [_, high, mid, low] = self.bits().to_be_bytes();
        [high, mid, low]
    }
}

/// Read a receiver's notification flags.
pub async fn read_notification_flags(
    chan: &HidppChannel,
) -> Result<NotificationFlags, Hidpp10Error> {
    chan.read_register(RECEIVER_DEVICE_INDEX, NOTIFICATIONS_REGISTER, [0; 3])
        .await
        .map(NotificationFlags::from_register)
}

/// `flags` must derive from [`read_notification_flags`]: the write replaces
/// every bit.
pub async fn write_notification_flags(
    chan: &HidppChannel,
    flags: NotificationFlags,
) -> Result<(), Hidpp10Error> {
    chan.write_register(
        RECEIVER_DEVICE_INDEX,
        NOTIFICATIONS_REGISTER,
        flags.to_register(),
    )
    .await
}

/// Tries to detect the receiver present on a HID++ channel.
pub fn detect(chan: Arc<HidppChannel>) -> Option<Receiver> {
    match find_receiver(chan.vendor_id, chan.product_id)?.protocol {
        ReceiverProtocol::Bolt => bolt::Receiver::new(chan).ok().map(Receiver::Bolt),
        ReceiverProtocol::Unifying => unifying::Receiver::new(chan).ok().map(Receiver::Unifying),
        ReceiverProtocol::Hidpp20 => hidpp20::Receiver::new(chan).ok().map(Receiver::Hidpp20),
    }
}

/// Represents a HID++ wireless receiver.
#[derive(Clone)]
#[non_exhaustive]
pub enum Receiver {
    /// Logi Bolt receiver.
    Bolt(bolt::Receiver),
    /// Logitech Unifying receiver.
    Unifying(unifying::Receiver),
    /// Receiver that speaks HID++ 2.0 itself (newer Lightspeed).
    Hidpp20(hidpp20::Receiver),
}

impl Receiver {
    /// This MAY be the serial number or any other value that is defined as unique.
    pub async fn get_unique_id(&self) -> Result<String, ReceiverError> {
        match self {
            Self::Bolt(bolt) => bolt.get_unique_id().await,
            Self::Unifying(unifying) => unifying.get_unique_id().await,
            Self::Hidpp20(hidpp20) => hidpp20.get_unique_id().await,
        }
    }
}

/// Represents an error returned by a receiver.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum ReceiverError {
    /// Indicates that no supported receiver could be identified.
    #[error("no (supported) receiver could be found")]
    UnknownReceiver,

    /// Indicates that a HID++1.0 register access resulted in an error.
    #[error("a HID++1.0 error occurred")]
    Protocol(#[from] Hidpp10Error),

    /// Indicates that a HID++2.0 call to the receiver resulted in an error.
    #[error("a HID++2.0 error occurred")]
    Hidpp20(#[from] Hidpp20Error),
}

#[cfg(test)]
mod tests {
    use super::{NotificationFlags, bolt, unifying};
    use crate::protocol::v10::{Message, MessageHeader};

    #[test]
    fn connection_notifications_keep_the_receivers_kind_vocabulary() {
        for (nibble, kind) in [
            (0x0a, bolt::DeviceKind::Tablet),
            (0x0b, bolt::DeviceKind::Gamepad),
            (0x0c, bolt::DeviceKind::Joystick),
            (0x0d, bolt::DeviceKind::Headset),
            (0x0e, bolt::DeviceKind::Unknown),
        ] {
            let message = Message::Short(
                MessageHeader {
                    device_index: 3,
                    sub_id: 0x41,
                },
                [0x10, 0x40 | nibble, 0xab, 0xcd],
            );
            assert_eq!(
                bolt::decode_notification(&message),
                Some(bolt::Event::DeviceConnection(bolt::DeviceConnection {
                    index: 3,
                    kind,
                    encrypted: true,
                    online: false,
                    wpid: 0xcdab,
                })),
            );
            assert_eq!(
                unifying::decode_notification(&message),
                Some(unifying::Event::DeviceConnection(
                    unifying::DeviceConnection {
                        index: 3,
                        kind: unifying::DeviceKind::Unknown,
                        encrypted: true,
                        online: false,
                        wpid: 0xcdab,
                    }
                )),
            );
        }
    }

    #[test]
    fn notification_flags_round_trip_unknown_bits() {
        // Battery-status (0x10_0000) and an unnamed low bit set by another host.
        let flags = NotificationFlags::from_register([0x10, 0x01, 0x55]);
        assert!(flags.contains(NotificationFlags::WIRELESS));
        assert!(!flags.contains(NotificationFlags::SOFTWARE_PRESENT));
        assert_eq!(flags.to_register(), [0x10, 0x01, 0x55]);
        assert_eq!(
            (flags | NotificationFlags::SOFTWARE_PRESENT).to_register(),
            [0x10, 0x09, 0x55]
        );
        assert_eq!(
            (flags - NotificationFlags::WIRELESS).to_register(),
            [0x10, 0x00, 0x55]
        );
    }
}
