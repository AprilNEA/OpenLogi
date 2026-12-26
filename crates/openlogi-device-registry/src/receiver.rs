//! Logitech receiver identities.

use crate::LOGITECH_VENDOR_ID;

/// Logitech receiver product family, independent of its wire protocol.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiverBrand {
    /// Logi Bolt receiver.
    Bolt,
    /// Logitech Unifying receiver.
    Unifying,
    /// Logitech Nano receiver.
    Nano,
    /// Logitech Lightspeed receiver.
    Lightspeed,
}

/// Receiver protocol implementation used to enumerate and address devices.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReceiverProtocol {
    /// Logi Bolt receiver registers and pairing flow.
    Bolt,
    /// HID++ 1.0 Unifying-compatible receiver registers and pairing flow.
    Unifying,
    /// Receiver that answers HID++ 2.0 at its own index and rejects the HID++
    /// 1.0 receiver registers. Paired devices are found by pinging their
    /// slots; no pairing flow is known.
    Hidpp20,
}

/// A known receiver's USB identity and the behavior OpenLogi assigns to it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReceiverDescriptor {
    /// USB vendor ID.
    pub vendor_id: u16,
    /// USB product ID.
    pub product_id: u16,
    /// Receiver's marketed product family.
    pub brand: ReceiverBrand,
    /// Protocol implementation used for receiver operations.
    pub protocol: ReceiverProtocol,
}

/// Pairing slots on a Logi Bolt receiver. Every Bolt slot is addressed by the
/// probe, so this bounds its slot walk as well as what the GUI lists.
pub const BOLT_PAIRING_SLOTS: u8 = 6;

/// Pairing slots on a Logitech Unifying receiver, which pairs up to six
/// devices.
const UNIFYING_PAIRING_SLOTS: u8 = 6;

impl ReceiverDescriptor {
    /// How many devices this receiver can pair, or `None` where the count is
    /// not recorded: Nano and Lightspeed receivers differ by model.
    #[must_use]
    pub const fn pairing_slots(&self) -> Option<u8> {
        match self.brand {
            ReceiverBrand::Bolt => Some(BOLT_PAIRING_SLOTS),
            ReceiverBrand::Unifying => Some(UNIFYING_PAIRING_SLOTS),
            ReceiverBrand::Nano | ReceiverBrand::Lightspeed => None,
        }
    }

    const fn logitech(product_id: u16, brand: ReceiverBrand, protocol: ReceiverProtocol) -> Self {
        Self {
            vendor_id: LOGITECH_VENDOR_ID,
            product_id,
            brand,
            protocol,
        }
    }
}

/// All receiver identities supported by OpenLogi.
///
/// Each entry is a protocol claim and must be backed by hardware verification
/// or an established reference implementation. Marketing families and protocol
/// families are recorded separately: Nano and most Lightspeed receivers use
/// [`ReceiverProtocol::Unifying`].
pub const RECEIVERS: &[ReceiverDescriptor] = &[
    ReceiverDescriptor::logitech(0xc52b, ReceiverBrand::Unifying, ReceiverProtocol::Unifying),
    ReceiverDescriptor::logitech(0xc532, ReceiverBrand::Unifying, ReceiverProtocol::Unifying),
    // Pre-Unifying Nano receiver bundled with the MX Revolution, a HID++ 1.0
    // mouse — cross-checked against Solaar's NANO_RECEIVER_C51A.
    ReceiverDescriptor::logitech(0xc51a, ReceiverBrand::Nano, ReceiverProtocol::Unifying),
    // Nano receiver bundled with budget wireless combos (e.g. MK270, MK295),
    // limited to 2 paired devices — cross-checked against Solaar's
    // NANO_RECEIVER_C534.
    ReceiverDescriptor::logitech(0xc534, ReceiverBrand::Nano, ReceiverProtocol::Unifying),
    // Nano receiver bundled with the G602.
    ReceiverDescriptor::logitech(0xc537, ReceiverBrand::Nano, ReceiverProtocol::Unifying),
    // Receiver bundled with the Spotlight presentation remote (WPID 0x405c),
    // verified with a Spotlight; Projecteur drives it the same way.
    ReceiverDescriptor::logitech(0xc53e, ReceiverBrand::Nano, ReceiverProtocol::Unifying),
    // Lightspeed gaming receiver used by the G502, G Pro Wireless, G604, and
    // other G-series devices.
    ReceiverDescriptor::logitech(
        0xc539,
        ReceiverBrand::Lightspeed,
        ReceiverProtocol::Unifying,
    ),
    // POWERPLAY wireless charging system's embedded Lightspeed receiver.
    ReceiverDescriptor::logitech(
        0xc53a,
        ReceiverBrand::Lightspeed,
        ReceiverProtocol::Unifying,
    ),
    // Lightspeed receiver bundled with the G613 keyboard (WPID 0x4065) —
    // cross-checked against Solaar's LIGHTSPEED_RECEIVER_C53D, which drives
    // it with that keyboard.
    ReceiverDescriptor::logitech(
        0xc53d,
        ReceiverBrand::Lightspeed,
        ReceiverProtocol::Unifying,
    ),
    // Lightspeed nano receiver, verified with a G305 (WPID 0x4074).
    ReceiverDescriptor::logitech(
        0xc53f,
        ReceiverBrand::Lightspeed,
        ReceiverProtocol::Unifying,
    ),
    // Lightspeed receiver, verified with a G915 (WPID 0x407c).
    ReceiverDescriptor::logitech(
        0xc541,
        ReceiverBrand::Lightspeed,
        ReceiverProtocol::Unifying,
    ),
    // Lightspeed receiver, verified with a G915 (WPID 0x407c) and G502 X.
    ReceiverDescriptor::logitech(
        0xc547,
        ReceiverBrand::Lightspeed,
        ReceiverProtocol::Unifying,
    ),
    ReceiverDescriptor::logitech(0xc548, ReceiverBrand::Bolt, ReceiverProtocol::Bolt),
    // Lightspeed receiver, verified with a PRO X SUPERLIGHT 2 DEX (WPID 0x40b8).
    ReceiverDescriptor::logitech(
        0xc54d,
        ReceiverBrand::Lightspeed,
        ReceiverProtocol::Unifying,
    ),
    // Lightspeed receiver of the PRO X3 SUPERSTRIKE. Verified with the mouse
    // on slot 1: the receiver answers HID++ 2.0 at 0xFF and rejects the HID++
    // 1.0 receiver registers with error 0x06.
    ReceiverDescriptor::logitech(0xc54f, ReceiverBrand::Lightspeed, ReceiverProtocol::Hidpp20),
];

/// Finds the descriptor for an exact USB vendor/product identity.
#[must_use]
pub fn find_receiver(vendor_id: u16, product_id: u16) -> Option<&'static ReceiverDescriptor> {
    RECEIVERS
        .iter()
        .find(|receiver| receiver.vendor_id == vendor_id && receiver.product_id == product_id)
}

#[cfg(test)]
mod tests {
    use super::{RECEIVERS, ReceiverBrand, ReceiverProtocol, find_receiver};
    use crate::LOGITECH_VENDOR_ID;

    #[test]
    fn receiver_identities_are_unique() {
        for (index, receiver) in RECEIVERS.iter().enumerate() {
            assert!(
                RECEIVERS[..index].iter().all(|other| {
                    (other.vendor_id, other.product_id) != (receiver.vendor_id, receiver.product_id)
                }),
                "duplicate receiver identity {:04x}:{:04x}",
                receiver.vendor_id,
                receiver.product_id
            );
        }
    }

    #[test]
    fn pairing_slots_are_recorded_only_where_the_family_fixes_them() {
        let slots = |product_id| {
            find_receiver(LOGITECH_VENDOR_ID, product_id)
                .expect("known receiver")
                .pairing_slots()
        };

        assert_eq!(slots(0xc548), Some(6), "Bolt");
        assert_eq!(slots(0xc52b), Some(6), "Unifying");
        assert_eq!(slots(0xc534), None, "Nano");
        assert_eq!(slots(0xc53a), None, "Lightspeed");
    }

    #[test]
    fn powerplay_receiver_is_lightspeed_over_unifying_protocol() {
        let receiver = find_receiver(LOGITECH_VENDOR_ID, 0xc53a).expect("c53a receiver");

        assert_eq!(receiver.brand, ReceiverBrand::Lightspeed);
        assert_eq!(receiver.protocol, ReceiverProtocol::Unifying);
    }

    #[test]
    fn g613_receiver_is_lightspeed_over_unifying_protocol() {
        let receiver = find_receiver(LOGITECH_VENDOR_ID, 0xc53d).expect("c53d receiver");

        assert_eq!(receiver.brand, ReceiverBrand::Lightspeed);
        assert_eq!(receiver.protocol, ReceiverProtocol::Unifying);
    }

    #[test]
    fn g915_receiver_is_lightspeed_over_unifying_protocol() {
        let receiver = find_receiver(LOGITECH_VENDOR_ID, 0xc541).expect("c541 receiver");

        assert_eq!(receiver.brand, ReceiverBrand::Lightspeed);
        assert_eq!(receiver.protocol, ReceiverProtocol::Unifying);
    }

    #[test]
    fn superlight_dex_receiver_is_lightspeed_over_unifying_protocol() {
        let receiver = find_receiver(LOGITECH_VENDOR_ID, 0xc54d).expect("c54d receiver");

        assert_eq!(receiver.brand, ReceiverBrand::Lightspeed);
        assert_eq!(receiver.protocol, ReceiverProtocol::Unifying);
    }

    #[test]
    fn mx_revolution_nano_receiver_is_nano_over_unifying_protocol() {
        let receiver = find_receiver(LOGITECH_VENDOR_ID, 0xc51a).expect("c51a receiver");

        assert_eq!(receiver.brand, ReceiverBrand::Nano);
        assert_eq!(receiver.protocol, ReceiverProtocol::Unifying);
    }

    #[test]
    fn mk270_mk295_nano_receiver_is_nano_over_unifying_protocol() {
        let receiver = find_receiver(LOGITECH_VENDOR_ID, 0xc534).expect("c534 receiver");

        assert_eq!(receiver.brand, ReceiverBrand::Nano);
        assert_eq!(receiver.protocol, ReceiverProtocol::Unifying);
    }

    #[test]
    fn spotlight_receiver_is_nano_over_unifying_protocol() {
        let receiver = find_receiver(LOGITECH_VENDOR_ID, 0xc53e).expect("c53e receiver");

        assert_eq!(receiver.brand, ReceiverBrand::Nano);
        assert_eq!(receiver.protocol, ReceiverProtocol::Unifying);
    }

    #[test]
    fn pro_x3_receiver_is_lightspeed_over_hidpp20_protocol() {
        let receiver = find_receiver(LOGITECH_VENDOR_ID, 0xc54f).expect("c54f receiver");

        assert_eq!(receiver.brand, ReceiverBrand::Lightspeed);
        assert_eq!(receiver.protocol, ReceiverProtocol::Hidpp20);
    }

    #[test]
    fn lookup_requires_the_matching_vendor() {
        assert!(find_receiver(0xffff, 0xc54d).is_none());
    }
}
