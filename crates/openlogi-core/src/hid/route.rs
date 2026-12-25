//! How to reach a controllable device — addressing data only, no I/O.
//!
//! Four addressing modes:
//!
//! - [`DeviceRoute::Bolt`] — a device paired to a Logi Bolt receiver, reached
//!   through the receiver channel at a pairing slot.
//! - [`DeviceRoute::Unifying`] — the same addressing through a Unifying
//!   receiver, which speaks HID++ 1.0.
//! - [`DeviceRoute::Direct`] — a device attached straight to the host over a
//!   USB cable or Bluetooth, reached on its own channel at the HID++
//!   self-index [`DIRECT_DEVICE_INDEX`].
//! - [`DeviceRoute::RawHid`] — a standalone raw-HID device such as a Litra
//!   light, which never reaches HID++ channel code.
//!
//! Opening the channel a HID++ route names is `open_route_channel` in
//! `openlogi-device`'s `channel::route` — the one place both the write path
//! and the capture session resolve a route to an open channel, so the
//! receiver-vs-direct branch lives in exactly one place.

use std::fmt;

pub use openlogi_device_registry::LOGITECH_VENDOR_ID;
pub use openlogi_device_registry::keypad::KeypadDescriptor;
use openlogi_device_registry::keypad::find_keypad;
pub use openlogi_device_registry::receiver::{
    RECEIVERS, ReceiverBrand, ReceiverDescriptor, ReceiverProtocol, find_receiver,
};
use serde::{Deserialize, Serialize};

use crate::device::{DeviceInventory, RawDeviceAddress};
use crate::device_order::DeviceIdentity;

/// HID++ device index that addresses a directly-attached device's own
/// features (USB-cable or Bluetooth, no receiver indirection).
pub const DIRECT_DEVICE_INDEX: u8 = 0xff;

/// How to reach a controllable HID++ device.
///
/// Crosses the agent↔GUI IPC (every per-device RPC takes one), so variant and
/// field order are wire format — changes require a `PROTOCOL_VERSION` bump
/// (guarded by `openlogi-ipc/tests/wire_format.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceRoute {
    /// Paired to a Logi Bolt receiver. `receiver_uid` disambiguates multiple
    /// plugged-in receivers; `slot` is the device's pairing slot (1..=6).
    Bolt {
        /// Receiver unique ID used to select the physical Bolt receiver.
        receiver_uid: String,
        /// Pairing slot of the target device on that receiver.
        slot: u8,
    },
    /// Paired to a Logi Unifying receiver. Same addressing structure as Bolt
    /// (receiver channel + pairing slot) but the receiver speaks HID++ 1.0.
    Unifying {
        /// Receiver unique ID used to select the physical Unifying receiver.
        receiver_uid: String,
        /// Pairing slot of the target device on that receiver.
        slot: u8,
    },
    /// Attached straight to the host over USB cable or Bluetooth, addressed at
    /// the HID++ self-index. Re-found by matching the HID node's vendor/product
    /// id, then the device's own identity: two mice of one model share the
    /// ids, and only `identity` tells one from the other.
    Direct {
        /// USB/HID vendor ID of the direct device.
        vendor_id: u16,
        /// USB/HID product ID of the direct device.
        product_id: u16,
        /// The device's own identity, as [`DeviceIdentity::for_route`] picks
        /// it. `None` for a device that reported none, or whose identity was
        /// not read yet. Opening such a route takes the first node with these
        /// ids, but it equals only another route without an identity, so it
        /// never stands for a device that was published with one.
        identity: Option<DeviceIdentity>,
    },
    /// Standalone raw-HID device, such as a Litra light. The identity is an
    /// opaque transport-generated value used to disambiguate duplicate HID
    /// nodes; this route must never be passed to HID++ channel code.
    RawHid {
        /// HID vendor ID.
        vendor_id: u16,
        /// HID product ID.
        product_id: u16,
        /// HID usage page.
        usage_page: u16,
        /// HID usage ID.
        usage_id: u16,
        /// Stable/opaque device identity selected during enumeration.
        identity: String,
    },
}

/// Whether `product_id` is a receiver that speaks the Unifying HID++ 1.0
/// register protocol — a Unifying receiver proper, or a protocol-compatible
/// Nano or Lightspeed receiver. Such receivers are addressed with
/// [`DeviceRoute::Unifying`].
#[must_use]
pub fn speaks_unifying_protocol(product_id: u16) -> bool {
    find_receiver(LOGITECH_VENDOR_ID, product_id)
        .is_some_and(|receiver| receiver.protocol == ReceiverProtocol::Unifying)
}

/// Whether `product_id` is a known Logitech receiver dongle of any family
/// (Bolt, Unifying, or Lightspeed).
#[must_use]
pub fn is_receiver_pid(product_id: u16) -> bool {
    find_receiver(LOGITECH_VENDOR_ID, product_id).is_some()
}

/// Human-readable name for a receiver identified by `product_id`, used to label
/// it in the inventory. Lightspeed receivers share the Unifying protocol path
/// but are surfaced under their own name.
#[must_use]
pub fn receiver_display_name(product_id: u16) -> &'static str {
    match find_receiver(LOGITECH_VENDOR_ID, product_id).map(|receiver| receiver.brand) {
        Some(ReceiverBrand::Bolt) => "Logi Bolt Receiver",
        Some(ReceiverBrand::Nano) => "Nano Receiver",
        Some(ReceiverBrand::Lightspeed) => "Lightspeed Receiver",
        Some(ReceiverBrand::Unifying) | None => "Unifying Receiver",
    }
}

/// The route that reaches a standalone raw-HID interface: its address,
/// field for field. The one place an address becomes a route.
impl From<&RawDeviceAddress> for DeviceRoute {
    fn from(address: &RawDeviceAddress) -> Self {
        Self::RawHid {
            vendor_id: address.vendor_id,
            product_id: address.product_id,
            usage_page: address.usage_page,
            usage_id: address.usage_id,
            identity: address.identity.clone(),
        }
    }
}

impl DeviceRoute {
    /// Whether two receiver routes use the same physical HID transport.
    /// Direct routes never share one: each direct device has its own node.
    #[must_use]
    pub fn shares_transport(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::Bolt {
                    receiver_uid: left, ..
                },
                Self::Bolt {
                    receiver_uid: right,
                    ..
                },
            )
            | (
                Self::Unifying {
                    receiver_uid: left, ..
                },
                Self::Unifying {
                    receiver_uid: right,
                    ..
                },
            ) => left.eq_ignore_ascii_case(right),
            _ => false,
        }
    }

    /// This route as a path alone: a direct route without the identity of the
    /// device on it, any other route unchanged.
    ///
    /// A receiver route already names a path — the receiver and a slot — while
    /// a direct route names one device. The path is what a recorded fixture
    /// keeps: it holds one device per path, and its traffic was recorded
    /// without the identity read an identified route opens with.
    #[must_use]
    pub fn without_identity(self) -> Self {
        match self {
            Self::Direct {
                vendor_id,
                product_id,
                ..
            } => Self::Direct {
                vendor_id,
                product_id,
                identity: None,
            },
            route => route,
        }
    }

    /// The HID++ device index features are addressed at for this route: the
    /// pairing slot for a Bolt device, the self-index for a direct one.
    #[must_use]
    pub fn device_index(&self) -> u8 {
        match self {
            Self::Bolt { slot, .. } | Self::Unifying { slot, .. } => *slot,
            Self::Direct { .. } | Self::RawHid { .. } => DIRECT_DEVICE_INDEX,
        }
    }

    /// The known keypad this route reaches, or `None` for any other device.
    ///
    /// Only a direct route carries the USB identity the keypad registry is
    /// keyed by, and the keypads it lists are wired-only. Everything that
    /// needs "is this that keypad" — its LCD keys, its key grid — asks here
    /// rather than matching a route against the registry itself.
    #[must_use]
    pub fn keypad(&self) -> Option<&'static KeypadDescriptor> {
        let Self::Direct {
            vendor_id,
            product_id,
            ..
        } = self
        else {
            return None;
        };
        find_keypad(*vendor_id, *product_id)
    }

    /// Build the route that reaches a paired device from a receiver inventory.
    ///
    /// Picks [`DeviceRoute::Unifying`] or [`DeviceRoute::Bolt`] based on the
    /// receiver's identity in [`RECEIVERS`] (Unifying proper plus
    /// protocol-compatible Nano and Lightspeed receivers). Any receiver that
    /// does not speak the Unifying protocol — including future Bolt variants
    /// whose PID is not yet registered — defaults to [`DeviceRoute::Bolt`] so
    /// writes keep working rather than silently dropping.
    /// [`DeviceRoute::Direct`] is used for directly-attached devices
    /// (slot == [`DIRECT_DEVICE_INDEX`] with no receiver UID), and carries the
    /// identity the device at `slot` reported, so a second device of the same
    /// model gets a route of its own. Returns `None` when the receiver UID is
    /// unknown (writes are skipped, not mis-routed).
    #[must_use]
    pub fn for_slot(inv: &DeviceInventory, slot: u8) -> Option<Self> {
        match &inv.receiver.unique_id {
            Some(uid) if speaks_unifying_protocol(inv.receiver.product_id) => {
                Some(Self::Unifying {
                    receiver_uid: uid.clone(),
                    slot,
                })
            }
            Some(uid) => {
                // Default to Bolt for any receiver that does not speak the
                // Unifying protocol. This covers both known Bolt receivers and
                // any future Bolt-compatible receiver with a new PID — returning
                // None would silently drop writes for such receivers.
                if find_receiver(LOGITECH_VENDOR_ID, inv.receiver.product_id)
                    .is_none_or(|receiver| receiver.protocol != ReceiverProtocol::Bolt)
                {
                    tracing::debug!(
                        pid = format_args!("{:04x}", inv.receiver.product_id),
                        "unknown receiver PID — routing as Bolt"
                    );
                }
                Some(Self::Bolt {
                    receiver_uid: uid.clone(),
                    slot,
                })
            }
            None if slot == DIRECT_DEVICE_INDEX => Some(Self::Direct {
                vendor_id: inv.receiver.vendor_id,
                product_id: inv.receiver.product_id,
                identity: inv
                    .paired
                    .iter()
                    .find(|device| device.slot == slot)
                    .and_then(|device| device.model_info.as_ref())
                    .and_then(|model| {
                        DeviceIdentity::for_route(model.serial_number.as_deref(), model.unit_id)
                    }),
            }),
            None => None,
        }
    }
}

impl fmt::Display for DeviceRoute {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Bolt { receiver_uid, slot } | Self::Unifying { receiver_uid, slot } => {
                write!(f, "slot {slot} on receiver {receiver_uid}")
            }
            Self::Direct {
                vendor_id,
                product_id,
                identity,
            } => {
                write!(f, "direct {vendor_id:04x}:{product_id:04x}")?;
                match identity {
                    Some(identity) => write!(f, " ({})", identity.key()),
                    None => Ok(()),
                }
            }
            Self::RawHid {
                vendor_id,
                product_id,
                usage_page,
                usage_id,
                identity,
            } => write!(
                f,
                "raw {vendor_id:04x}:{product_id:04x} usage {usage_page:04x}:{usage_id:04x} ({identity})"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use crate::device::{
        DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports, PairedDevice, ReceiverInfo,
    };
    use crate::device_order::DeviceIdentity;

    use super::{
        DIRECT_DEVICE_INDEX, DeviceRoute, RECEIVERS, ReceiverProtocol, receiver_display_name,
    };

    fn inv(product_id: u16, unique_id: Option<&str>) -> DeviceInventory {
        DeviceInventory {
            receiver: ReceiverInfo {
                name: "test".into(),
                vendor_id: 0x046d,
                product_id,
                unique_id: unique_id.map(str::to_string),
            },
            paired: vec![],
        }
    }

    #[test]
    fn for_slot_follows_a_known_receivers_protocol() {
        for receiver in RECEIVERS {
            let route = DeviceRoute::for_slot(&inv(receiver.product_id, Some("A1B2")), 2);
            match receiver.protocol {
                ReceiverProtocol::Bolt => assert_matches!(
                    route,
                    Some(DeviceRoute::Bolt { ref receiver_uid, slot: 2 }) if receiver_uid == "A1B2"
                ),
                ReceiverProtocol::Unifying => assert_matches!(
                    route,
                    Some(DeviceRoute::Unifying { ref receiver_uid, slot: 2 }) if receiver_uid == "A1B2"
                ),
            }
        }
    }

    #[test]
    fn receiver_families_have_their_own_display_names() {
        // 0xc539 is the receiver bundled with the G502 LIGHTSPEED and the
        // G Pro Wireless. It routes through the Unifying code path, but it is
        // Lightspeed hardware and says so in its own USB product string, so it
        // must not be surfaced as a Unifying receiver.
        assert_eq!(receiver_display_name(0xc539), "Lightspeed Receiver");
        assert_eq!(receiver_display_name(0xc53a), "Lightspeed Receiver");
        assert_eq!(receiver_display_name(0xc53f), "Lightspeed Receiver");
        assert_eq!(receiver_display_name(0xc547), "Lightspeed Receiver");
        assert_eq!(receiver_display_name(0xc54d), "Lightspeed Receiver");
        assert_eq!(receiver_display_name(0xc537), "Nano Receiver");
        assert_eq!(receiver_display_name(0xc548), "Logi Bolt Receiver");
        assert_eq!(receiver_display_name(0xc52b), "Unifying Receiver");
        assert_eq!(receiver_display_name(0xc532), "Unifying Receiver");
    }

    #[test]
    fn for_slot_defaults_an_unknown_receiver_to_bolt() {
        let route = DeviceRoute::for_slot(&inv(0xc5ff, Some("UID")), 1);
        assert_matches!(
            route,
            Some(DeviceRoute::Bolt { ref receiver_uid, slot: 1 }) if receiver_uid == "UID"
        );
    }

    /// A direct inventory whose one device reported `serial` and `unit_id`.
    fn direct_inv(product_id: u16, serial: Option<&str>, unit_id: [u8; 4]) -> DeviceInventory {
        let mut inventory = inv(product_id, None);
        inventory.paired.push(PairedDevice {
            slot: DIRECT_DEVICE_INDEX,
            codename: None,
            wpid: None,
            kind: DeviceKind::Mouse,
            online: true,
            battery: None,
            model_info: Some(DeviceModelInfo {
                entity_count: 1,
                serial_number: serial.map(str::to_string),
                unit_id,
                transports: DeviceTransports::default(),
                model_ids: [product_id, 0, 0],
                extended_model_id: 0,
            }),
            capabilities: None,
            settings_revision: 0,
            hidpp10: false,
        });
        inventory
    }

    #[test]
    fn for_slot_is_direct_without_a_uid_on_the_direct_slot() {
        let route = DeviceRoute::for_slot(&inv(0xb025, None), DIRECT_DEVICE_INDEX);
        assert_eq!(
            route,
            Some(DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb025,
                identity: None,
            }),
            "a device whose identity was not read yet still has a route"
        );
    }

    #[test]
    fn a_direct_route_carries_the_identity_the_device_reported() {
        let identity_of = |serial, unit_id| match DeviceRoute::for_slot(
            &direct_inv(0xb031, serial, unit_id),
            DIRECT_DEVICE_INDEX,
        ) {
            Some(DeviceRoute::Direct { identity, .. }) => identity,
            other => panic!("expected a direct route, got {other:?}"),
        };

        assert_eq!(
            identity_of(None, [1, 2, 3, 4]),
            Some(DeviceIdentity::Unit([1, 2, 3, 4]))
        );
        assert_eq!(
            identity_of(Some("2417LV0A"), [1, 2, 3, 4]),
            identity_of(None, [1, 2, 3, 4]),
            "a serial that arrives after the unit id must not move the route"
        );
        assert_eq!(
            identity_of(Some("2417LV0A"), [0; 4]),
            Some(DeviceIdentity::Serial("2417lv0a".into())),
            "with no unit id the serial names the device, case-folded"
        );
        assert_eq!(
            identity_of(None, [0; 4]),
            None,
            "an all-zero unit id tells no device from another"
        );
        assert_eq!(identity_of(Some(""), [0; 4]), None);
    }

    #[test]
    fn two_direct_devices_of_one_model_have_their_own_route_and_name() {
        let route = |serial| {
            DeviceRoute::for_slot(
                &direct_inv(0xb031, Some(serial), [0; 4]),
                DIRECT_DEVICE_INDEX,
            )
            .expect("a direct device has a route")
        };
        let (first, second) = (route("serial-a"), route("serial-b"));

        assert_ne!(first, second);
        assert_eq!(first.to_string(), "direct 046d:b031 (serial:serial-a)");
        assert_eq!(second.to_string(), "direct 046d:b031 (serial:serial-b)");
        assert_eq!(first, route("SERIAL-A"), "one device keeps one route");
    }

    #[test]
    fn a_route_without_its_identity_is_the_path_two_units_share() {
        let route = |serial| {
            DeviceRoute::for_slot(
                &direct_inv(0xb031, Some(serial), [0; 4]),
                DIRECT_DEVICE_INDEX,
            )
            .expect("a direct device has a route")
        };
        assert_eq!(
            route("serial-a").without_identity(),
            route("serial-b").without_identity()
        );
        let paired = DeviceRoute::Bolt {
            receiver_uid: "ABCD".into(),
            slot: 2,
        };
        assert_eq!(paired.clone().without_identity(), paired);
    }

    #[test]
    fn a_direct_route_without_an_identity_keeps_its_short_name() {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb025,
            identity: None,
        };
        assert_eq!(route.to_string(), "direct 046d:b025");
    }

    #[test]
    fn for_slot_is_none_without_a_uid_on_a_paired_slot() {
        let route = DeviceRoute::for_slot(&inv(0xc52b, None), 1);
        assert!(route.is_none());
    }

    #[test]
    fn unifying_device_index_is_the_slot() {
        let route = DeviceRoute::Unifying {
            receiver_uid: "X".into(),
            slot: 4,
        };
        assert_eq!(route.device_index(), 4);
    }

    #[test]
    fn unifying_display_matches_bolt_format() {
        let r = DeviceRoute::Unifying {
            receiver_uid: "AABBCC".into(),
            slot: 3,
        };
        assert_eq!(r.to_string(), "slot 3 on receiver AABBCC");
    }

    #[test]
    fn only_a_direct_route_to_a_known_keypad_reaches_one() {
        let keypad = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc354,
            identity: None,
        };
        assert_eq!(
            keypad.keypad().map(|keypad| keypad.name),
            Some("MX Creative Keypad")
        );
        // Another wired Logitech device, and the same product ID through a
        // receiver slot, are not that keypad.
        let other = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc548,
            identity: None,
        };
        assert_eq!(other.keypad(), None);
        let paired = DeviceRoute::Bolt {
            receiver_uid: "ABCD".into(),
            slot: 1,
        };
        assert_eq!(paired.keypad(), None);
    }
}
