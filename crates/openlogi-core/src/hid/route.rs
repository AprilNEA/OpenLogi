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

use openlogi_device_registry::dialpad::find_dialpad;
pub use openlogi_device_registry::dialpad::{DialpadDescriptor, DialpadKey, DialpadKeyPosition};
pub use openlogi_device_registry::keypad::KeypadDescriptor;
use openlogi_device_registry::keypad::find_keypad;
pub use openlogi_device_registry::receiver::{
    RECEIVERS, ReceiverBrand, ReceiverDescriptor, ReceiverProtocol, find_receiver,
};
pub use openlogi_device_registry::{LOGITECH_VENDOR_ID, UsbId};
use serde::{Deserialize, Serialize};

use crate::device::{DeviceInventory, PairedDevice, RawDeviceAddress, ReceiverUid};

/// HID++ self-index that addresses a directly-attached device's own features.
pub const DIRECT_DEVICE_INDEX: u8 = 0xff;

/// Crosses the agent↔GUI IPC (every per-device RPC takes one), so variant and
/// field order are wire format — changes require a `PROTOCOL_VERSION` bump
/// (guarded by `openlogi-ipc/tests/wire_format.rs`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceRoute {
    /// Paired to a Logi Bolt receiver. `slot` is the pairing slot (1..=6).
    Bolt {
        /// Receiver unique ID used to select the physical Bolt receiver.
        receiver_uid: ReceiverUid,
        /// Pairing slot of the target device on that receiver.
        slot: u8,
    },
    /// Paired to a Logi Unifying receiver, which speaks HID++ 1.0.
    Unifying {
        /// Receiver unique ID used to select the physical Unifying receiver.
        receiver_uid: ReceiverUid,
        /// Pairing slot of the target device on that receiver.
        slot: u8,
    },
    /// Attached straight to the host over USB cable or Bluetooth, addressed at
    /// the HID++ self-index. Re-found by matching the HID node's vendor/product
    /// id — two identical mice on one host are indistinguishable here, so the
    /// first match wins (acceptable for v0).
    Direct {
        /// USB/HID vendor ID of the direct device.
        vendor_id: u16,
        /// USB/HID product ID of the direct device.
        product_id: u16,
    },
    /// Standalone raw-HID device, such as a Litra light. This route must never
    /// be passed to HID++ channel code.
    RawHid {
        /// HID vendor ID.
        vendor_id: u16,
        /// HID product ID.
        product_id: u16,
        /// HID usage page.
        usage_page: u16,
        /// HID usage ID.
        usage_id: u16,
        /// Opaque transport-generated value that disambiguates duplicate nodes.
        identity: String,
    },
}

/// Includes protocol-compatible Nano and Lightspeed receivers, which are
/// addressed with [`DeviceRoute::Unifying`] too.
#[must_use]
pub fn speaks_unifying_protocol(product_id: u16) -> bool {
    find_receiver(UsbId::logitech(product_id))
        .is_some_and(|receiver| receiver.protocol == ReceiverProtocol::Unifying)
}

/// Whether `product_id` is a known Logitech receiver dongle of any family.
#[must_use]
pub fn is_receiver_pid(product_id: u16) -> bool {
    find_receiver(UsbId::logitech(product_id)).is_some()
}

/// Lightspeed receivers share the Unifying protocol path but are surfaced under
/// their own name.
#[must_use]
pub fn receiver_display_name(product_id: u16) -> &'static str {
    match find_receiver(UsbId::logitech(product_id)).map(|receiver| receiver.brand) {
        Some(ReceiverBrand::Bolt) => "Logi Bolt Receiver",
        Some(ReceiverBrand::Nano) => "Nano Receiver",
        Some(ReceiverBrand::Lightspeed) => "Lightspeed Receiver",
        Some(ReceiverBrand::Unifying) | None => "Unifying Receiver",
    }
}

/// The one place an address becomes a route.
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
    /// Find the paired device addressed by this route in an inventory snapshot.
    #[must_use]
    pub fn find_in<'a>(&self, inventories: &'a [DeviceInventory]) -> Option<&'a PairedDevice> {
        inventories.iter().find_map(|inventory| {
            inventory
                .paired
                .iter()
                .find(|device| Self::for_slot(inventory, device.slot).as_ref() == Some(self))
        })
    }

    /// Direct routes cannot prove identity because they carry only VID/PID.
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
            ) => left.same_receiver(right),
            _ => false,
        }
    }

    /// The HID++ device index features are addressed at for this route.
    #[must_use]
    pub fn device_index(&self) -> u8 {
        match self {
            Self::Bolt { slot, .. } | Self::Unifying { slot, .. } => *slot,
            Self::Direct { .. } | Self::RawHid { .. } => DIRECT_DEVICE_INDEX,
        }
    }

    /// Only a direct route carries the USB identity the keypad registry is
    /// keyed by, and the keypads it lists are wired-only. Ask here rather than
    /// matching a route against the registry.
    #[must_use]
    pub fn keypad(&self) -> Option<&'static KeypadDescriptor> {
        let Self::Direct {
            vendor_id,
            product_id,
        } = self
        else {
            return None;
        };
        find_keypad(UsbId {
            vendor: *vendor_id,
            product: *product_id,
        })
    }

    /// The known dialpad this route reaches, or `None` for any other device.
    ///
    /// Only a direct route carries a product identity. A dialpad paired to a
    /// receiver is named by its paired product IDs instead
    /// ([`paired_dialpad`]). Everything that needs "is this that dialpad" —
    /// which roller is the dial, where its keys sit — asks one of the two
    /// rather than matching against the registry itself.
    #[must_use]
    pub fn dialpad(&self) -> Option<&'static DialpadDescriptor> {
        let Self::Direct {
            vendor_id,
            product_id,
        } = self
        else {
            return None;
        };
        find_dialpad(UsbId {
            vendor: *vendor_id,
            product: *product_id,
        })
    }

    /// Any receiver that does not speak the Unifying protocol — including future
    /// Bolt variants whose PID is not yet registered — defaults to
    /// [`DeviceRoute::Bolt`] so writes keep working rather than silently
    /// dropping. Returns `None` when the receiver UID is unknown (writes are
    /// skipped, not mis-routed).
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
                if find_receiver(UsbId::logitech(inv.receiver.product_id))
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
            }),
            None => None,
        }
    }
}

/// The product IDs that may name a device paired to a receiver, whose route
/// carries only a pairing slot: its wireless PID, then the model IDs it
/// reports through HID++ `0x0003` (`DeviceModelInfo::model_ids`).
///
/// A Bolt device's wireless PID is its Bluetooth PID, so the registry entry
/// that names a product on a direct route names it here too. An asleep slot
/// has no wireless PID, and a slot whose probe failed has no model IDs, so
/// either names the device alone. The inventory's kind and
/// [`paired_dialpad`] both read this list, so a slot listed as a known
/// product is also recognized as one.
pub fn paired_product_ids(wpid: Option<u16>, model_ids: &[u16]) -> impl Iterator<Item = u16> + '_ {
    wpid.into_iter().chain(model_ids.iter().copied())
}

/// The known dialpad a device paired to a receiver is, named by
/// [`paired_product_ids`], or `None` for any other device.
/// [`DeviceRoute::dialpad`] answers for a direct one.
#[must_use]
pub fn paired_dialpad(wpid: Option<u16>, model_ids: &[u16]) -> Option<&'static DialpadDescriptor> {
    paired_product_ids(wpid, model_ids).find_map(|id| find_dialpad(UsbId::logitech(id)))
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
            } => write!(f, "direct {vendor_id:04x}:{product_id:04x}"),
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

    use crate::device::{DeviceInventory, ReceiverInfo};

    use super::{
        DIRECT_DEVICE_INDEX, DeviceRoute, RECEIVERS, ReceiverProtocol, paired_dialpad,
        receiver_display_name,
    };

    fn inv(product_id: u16, unique_id: Option<&str>) -> DeviceInventory {
        DeviceInventory {
            receiver: ReceiverInfo {
                name: "test".into(),
                vendor_id: 0x046d,
                product_id,
                unique_id: unique_id.map(Into::into),
            },
            paired: vec![],
        }
    }

    #[test]
    fn for_slot_follows_a_known_receivers_protocol() {
        for receiver in RECEIVERS {
            let route = DeviceRoute::for_slot(&inv(receiver.usb.product, Some("A1B2")), 2);
            match receiver.protocol {
                ReceiverProtocol::Bolt => assert_matches!(
                    route,
                    Some(DeviceRoute::Bolt { ref receiver_uid, slot: 2 }) if receiver_uid.as_str() == "A1B2"
                ),
                ReceiverProtocol::Unifying => assert_matches!(
                    route,
                    Some(DeviceRoute::Unifying { ref receiver_uid, slot: 2 }) if receiver_uid.as_str() == "A1B2"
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
            Some(DeviceRoute::Bolt { ref receiver_uid, slot: 1 }) if receiver_uid.as_str() == "UID"
        );
    }

    #[test]
    fn for_slot_is_direct_without_a_uid_on_the_direct_slot() {
        let route = DeviceRoute::for_slot(&inv(0xb025, None), DIRECT_DEVICE_INDEX);
        assert_matches!(
            route,
            Some(DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb025
            })
        );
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

    /// Awake, a paired dialpad's wireless PID names it even when its probe
    /// read no model IDs; asleep, the model IDs it reported do.
    #[test]
    fn a_paired_dialpad_is_known_by_its_wireless_pid_or_its_model_ids() {
        let name = |wpid, model_ids: &[u16]| paired_dialpad(wpid, model_ids).map(|d| d.name);
        assert_eq!(name(Some(0xbc00), &[]), Some("MX Creative Dialpad"));
        assert_eq!(name(None, &[0xbc00, 0, 0]), Some("MX Creative Dialpad"));
        // An MX Master 3S, and a device that reports nothing.
        assert_eq!(name(Some(0xb034), &[0xb034, 0, 0]), None);
        assert_eq!(name(None, &[0, 0, 0]), None);
    }

    #[test]
    fn only_a_direct_route_to_a_known_keypad_reaches_one() {
        let keypad = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc354,
        };
        assert_eq!(
            keypad.keypad().map(|keypad| keypad.name),
            Some("MX Creative Keypad")
        );
        let other = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc548,
        };
        assert_eq!(other.keypad(), None);
        let paired = DeviceRoute::Bolt {
            receiver_uid: "ABCD".into(),
            slot: 1,
        };
        assert_eq!(paired.keypad(), None);
    }
}
