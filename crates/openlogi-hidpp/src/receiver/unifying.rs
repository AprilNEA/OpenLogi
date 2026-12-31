//! Implements the Unifying Receiver.
//!
//! Unifying is a versatile receiver that can pair up to 6 devices using the
//! 2.4 GHz eQuad radio protocol. It uses HID++ 1.0 registers for receiver
//! control; paired devices speak HID++ 2.0 once addressed via their slot index.
//!
//! Device-pairing and name registers differ from Bolt's. Connection notifications
//! share their framing, with the device-kind vocabulary in [`DeviceKind`].

use std::sync::Arc;

use num_enum::{FromPrimitive, IntoPrimitive, TryFromPrimitive};
use openlogi_device_registry::receiver::{ReceiverProtocol, find_receiver};

use crate::{
    channel::{HidppChannel, MessageListenerGuard},
    emitter::EventEmitter,
    protocol::{DeviceIndex, v10},
    receiver::{
        NotificationFlags, ReceiverError, read_notification_flags, write_notification_flags,
    },
};

/// All known registers of the Unifying receiver.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum Register {
    /// Wireless device-arrival (`0x41`) events are only re-broadcast while
    /// wireless notifications are enabled here.
    Notifications = 0x00,

    /// Used to read the pairing count and to trigger device-arrival events.
    Connections = 0x02,

    /// Information about the receiver and paired devices, see [`InfoSubRegister`].
    ReceiverInfo = 0xb5,
}

/// Represents the known sub-registers of [`Register::ReceiverInfo`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum InfoSubRegister {
    /// General receiver information (serial number, pairing slot count).
    ReceiverInfo = 0x03,
}

/// Implements the Unifying wireless receiver.
#[derive(Clone)]
pub struct Receiver {
    chan: Arc<HidppChannel>,
    emitter: Arc<EventEmitter<Event>>,
    _listener: Arc<MessageListenerGuard>,
}

impl Receiver {
    /// Tries to initialize a new [`Receiver`] from a raw HID++ channel.
    pub fn new(chan: Arc<HidppChannel>) -> Result<Self, ReceiverError> {
        if find_receiver(chan.vendor_id, chan.product_id)
            .is_none_or(|receiver| receiver.protocol != ReceiverProtocol::Unifying)
        {
            return Err(ReceiverError::UnknownReceiver);
        }

        let emitter = Arc::new(EventEmitter::new());

        let listener = chan.add_msg_listener_guarded({
            let emitter = Arc::clone(&emitter);
            move |raw, matched| {
                // A report already matched to an outgoing request is a
                // response, not a notification.
                if matched {
                    return;
                }

                if let Some(event) = decode_notification(&v10::Message::from(raw)) {
                    emitter.emit(event);
                }
            }
        });

        Ok(Receiver {
            _listener: Arc::new(listener),
            chan,
            emitter,
        })
    }

    /// Creates a new listener for receiving receiver events.
    #[must_use]
    pub fn listen(&self) -> async_channel::Receiver<Event> {
        self.emitter.create_receiver()
    }

    /// Offline (sleeping) devices are included since pairings are persistent.
    pub async fn count_pairings(&self) -> Result<u8, ReceiverError> {
        let response = self
            .chan
            .read_register(
                DeviceIndex::RECEIVER,
                Register::Connections.into(),
                [0u8; 3],
            )
            .await?;

        Ok(response[1])
    }

    /// The receiver only re-broadcasts `0x41` device-arrival events (the source
    /// for [`Self::trigger_device_arrival`]) while these notifications are on.
    /// With them off the trigger write is ACK'd but emits nothing — which is why
    /// a paired, online device can fail to enumerate. Solaar enables this before
    /// listing.
    ///
    /// Read-modify-write of just the `WIRELESS` bit so it can't clobber other
    /// [`NotificationFlags`] — notably `SOFTWARE_PRESENT`, which the pairing
    /// flow enables and a concurrent inventory poll would otherwise drop.
    pub async fn set_wireless_notifications(&self, enabled: bool) -> Result<(), ReceiverError> {
        let current = read_notification_flags(&self.chan).await?;
        let mut flags = current;
        flags.set(NotificationFlags::WIRELESS, enabled);
        // This flag persists in receiver RAM. Avoid issuing an identical
        // register write on every inventory tick: Lightspeed receiver c54d
        // has been observed to occasionally omit the ACK for that no-op,
        // parking the otherwise healthy shared channel until timeout.
        if flags == current {
            return Ok(());
        }
        write_notification_flags(&self.chan, flags).await?;
        Ok(())
    }

    /// Triggers notifications for every paired slot, online or not — the
    /// notification's link-status bit distinguishes (Solaar uses the same
    /// trigger as its "scan all devices" pass).
    pub async fn trigger_device_arrival(&self) -> Result<(), ReceiverError> {
        self.chan
            .write_register(
                DeviceIndex::RECEIVER,
                Register::Connections.into(),
                [0x02, 0x00, 0x00],
            )
            .await?;

        Ok(())
    }

    /// Reads the serial number and pairing slot count of the receiver.
    pub async fn get_receiver_info(&self) -> Result<ReceiverInfo, ReceiverError> {
        let response = self
            .chan
            .read_long_sub_register(
                DeviceIndex::RECEIVER,
                Register::ReceiverInfo.into(),
                InfoSubRegister::ReceiverInfo.into(),
                [0, 0],
            )
            .await?;

        Ok(ReceiverInfo {
            serial_number: hex::encode_upper(&response[1..=4]),
            pairing_slots: response[6],
        })
    }

    /// Provides the unique ID of the receiver (serial number).
    pub async fn get_unique_id(&self) -> Result<String, ReceiverError> {
        self.get_receiver_info().await.map(|i| i.serial_number)
    }
}

/// Returns `None` for a report this crate does not model.
///
/// Public so consumers can decode captured reports and fabricate events from
/// wire bytes in their own tests without a HID channel behind them.
#[must_use]
pub fn decode_notification(msg: &v10::Message) -> Option<Event> {
    super::decode_notification(msg)
}

/// Represents some general information about a Unifying receiver.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct ReceiverInfo {
    /// Receiver serial number.
    pub serial_number: String,
    /// Number of available pairing slots.
    pub pairing_slots: u8,
}

/// The low nibble of the device-info byte, in the HID++ 1.0 device-type
/// encoding Bolt uses too: `0x05` and `0x06` are reserved, and remote,
/// trackball and touchpad sit at `0x07`–`0x09`. The values follow the Linux
/// `hid-logitech-dj` driver and Solaar's `DEVICE_KIND`, not a spec read here.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, IntoPrimitive, FromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum DeviceKind {
    /// Also the fold target for values this crate does not model (kind is
    /// identity-only and must never drop an event).
    #[num_enum(default)]
    Unknown = 0x00,
    /// Keyboard device.
    Keyboard = 0x01,
    /// Mouse device.
    Mouse = 0x02,
    /// Numeric keypad device.
    Numpad = 0x03,
    /// Presenter device.
    Presenter = 0x04,
    /// Remote-control device.
    Remote = 0x07,
    /// Trackball device.
    Trackball = 0x08,
    /// Touchpad device.
    Touchpad = 0x09,
}

/// A paired Unifying slot's connection status.
pub type DeviceConnection = super::DeviceConnection<DeviceKind>;

/// Represents an event emitted by the Unifying receiver.
pub type Event = super::Event<DeviceKind>;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{DeviceConnection, DeviceKind, Event, Receiver, Register, decode_notification};
    use crate::channel::mock::{MockRawHidChannel, channel_with_reader};
    use crate::protocol::DeviceIndex;
    use crate::protocol::v10::{Message, MessageHeader, MessageType};

    fn notification(device_index: u8, sub_id: u8, payload: [u8; 17]) -> Message {
        Message::Long(
            MessageHeader {
                device_index: DeviceIndex::new(device_index),
                sub_id,
            },
            payload,
        )
    }

    #[test]
    fn wireless_notifications_edit_only_their_bit_and_skip_no_op_writes() {
        futures::executor::block_on(async {
            let (raw, handle) = MockRawHidChannel::new();
            let chan = Arc::new(channel_with_reader(raw).await);
            let receiver =
                Receiver::new(chan).expect("the mock's VID/PID routes as a Unifying receiver");
            let register = |sub_id: MessageType, value: [u8; 3]| {
                Message::Short(
                    MessageHeader {
                        device_index: DeviceIndex::RECEIVER,
                        sub_id: sub_id.into(),
                    },
                    [Register::Notifications.into(), value[0], value[1], value[2]],
                )
                .into()
            };
            // SOFTWARE_PRESENT and an unnamed low bit, set by another host.
            handle.queue_response(register(MessageType::GetRegister, [0x00, 0x08, 0x55]));
            handle.queue_response(register(MessageType::SetRegister, [0; 3]));
            receiver.set_wireless_notifications(true).await.unwrap();
            // Already enabled: read only, no write.
            handle.queue_response(register(MessageType::GetRegister, [0x00, 0x09, 0x55]));
            receiver.set_wireless_notifications(true).await.unwrap();

            let writes: Vec<_> = handle
                .written_reports()
                .into_iter()
                .filter(|report| report[2] == u8::from(MessageType::SetRegister))
                .map(|report| report[3..7].to_vec())
                .collect();
            assert_eq!(writes, vec![vec![0x00, 0x00, 0x09, 0x55]]);
        });
    }

    #[test]
    fn device_connection_reads_the_slot_from_the_header() {
        // The header byte is the only place the slot is reported.
        let mut payload = [0u8; 17];
        payload[1] = 0x02; // mouse, not encrypted, online
        payload[2] = 0x74;
        payload[3] = 0x40;

        assert_eq!(
            decode_notification(&notification(5, 0x41, payload)).unwrap(),
            Event::DeviceConnection(DeviceConnection {
                index: DeviceIndex::new(5),
                kind: DeviceKind::Mouse,
                encrypted: false,
                online: true,
                wpid: 0x4074,
            })
        );
    }

    #[test]
    fn encryption_sits_on_bit_5_and_bit_4_is_software_present() {
        // Both receivers report link encryption on bit 5 of the device-info
        // byte; bit 4 is the software-present flag. This decoder used to read
        // bit 4, reporting "Options+ seen" as link encryption.
        let connection = |status: u8| {
            let mut payload = [0u8; 17];
            payload[1] = status;
            match decode_notification(&notification(1, 0x41, payload)) {
                Some(Event::DeviceConnection(connection)) => connection,
                other => panic!("expected a device connection, got {other:?}"),
            }
        };

        assert!(connection(1 << 5).encrypted);
        assert!(!connection(1 << 4).encrypted);
    }

    #[test]
    fn a_bolt_protocol_byte_means_an_encrypted_link() {
        // Byte 3 is the link protocol: 0x04 is a Unifying (eQuad step 4 DJ)
        // link and keeps bit 5 as the only source, while 0x10 is Bolt and is
        // encrypted even with bit 5 clear.
        let connection = |protocol: u8, status: u8| {
            let mut payload = [0u8; 17];
            payload[0] = protocol;
            payload[1] = status;
            match decode_notification(&notification(1, 0x41, payload)) {
                Some(Event::DeviceConnection(connection)) => connection,
                other => panic!("expected a device connection, got {other:?}"),
            }
        };
        assert!(!connection(0x04, 0x02).encrypted);
        assert!(connection(0x04, (1 << 5) | 0x02).encrypted);
        assert!(connection(0x10, 0x02).encrypted);
    }

    #[test]
    fn bit_6_is_set_when_the_device_is_offline() {
        let mut payload = [0u8; 17];
        payload[1] = 1 << 6;

        let Some(Event::DeviceConnection(connection)) =
            decode_notification(&notification(1, 0x41, payload))
        else {
            panic!("expected a device connection");
        };
        assert!(!connection.online);
    }

    #[test]
    fn device_kind_uses_the_hidpp10_device_type_nibble() {
        // The same table as Bolt's: `5` and `6` are reserved, and remote,
        // trackball and touchpad are `7` to `9`. This decoder used to read
        // `5` to `7` for them, so a trackball came out as Unknown.
        let kind = |nibble: u8| {
            let mut payload = [0u8; 17];
            payload[1] = nibble;
            match decode_notification(&notification(1, 0x41, payload)) {
                Some(Event::DeviceConnection(connection)) => connection.kind,
                other => panic!("expected a device connection, got {other:?}"),
            }
        };

        assert_eq!(kind(0x05), DeviceKind::Unknown);
        assert_eq!(kind(0x06), DeviceKind::Unknown);
        assert_eq!(kind(0x07), DeviceKind::Remote);
        assert_eq!(kind(0x08), DeviceKind::Trackball);
        assert_eq!(kind(0x09), DeviceKind::Touchpad);
    }

    #[test]
    fn an_m570_arrival_decodes_as_a_trackball() {
        // #2202: an M570 (wpid 1028) surfaced as Unknown. The bytes are the
        // trackball nibble plus the encryption bit, not a wire capture.
        let mut payload = [0u8; 17];
        payload[0] = 0x04; // eQuad step 4 DJ: a Unifying link
        payload[1] = (1 << 5) | 0x08;
        payload[2] = 0x28;
        payload[3] = 0x10;

        assert_eq!(
            decode_notification(&notification(1, 0x41, payload)).unwrap(),
            Event::DeviceConnection(DeviceConnection {
                index: DeviceIndex::new(1),
                kind: DeviceKind::Trackball,
                encrypted: true,
                online: true,
                wpid: 0x1028,
            })
        );
    }

    #[test]
    fn unmodelled_device_kind_folds_to_unknown_instead_of_dropping_the_event() {
        // Losing the event would hide the device from enumeration entirely,
        // and arrival notifications are the only device source on this path.
        let mut payload = [0u8; 17];
        payload[1] = 0x0d;

        let Some(Event::DeviceConnection(connection)) =
            decode_notification(&notification(1, 0x41, payload))
        else {
            panic!("an unknown kind must still produce an event");
        };
        assert_eq!(connection.kind, DeviceKind::Unknown);
    }

    #[test]
    fn other_sub_ids_are_dropped() {
        assert_eq!(decode_notification(&notification(1, 0x40, [0u8; 17])), None);
        assert_eq!(decode_notification(&notification(1, 0x4f, [0u8; 17])), None);
    }

    #[test]
    fn short_notifications_decode_from_the_zero_padded_payload() {
        let short = Message::Short(
            MessageHeader {
                device_index: DeviceIndex::new(2),
                sub_id: 0x41,
            },
            [0x00, 0x01, 0x74, 0x40],
        );

        assert_eq!(
            decode_notification(&short).unwrap(),
            Event::DeviceConnection(DeviceConnection {
                index: DeviceIndex::new(2),
                kind: DeviceKind::Keyboard,
                encrypted: false,
                online: true,
                wpid: 0x4074,
            })
        );
    }
}
