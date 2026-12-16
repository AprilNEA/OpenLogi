//! Logitech headsets whose receiver carries HID++ in Centurion frames.
//!
//! These receivers expose one long-only vendor collection, `0xFFA0/0x0001`.
//! Every frame there is `prefix, length, flags, payload`; a request for the
//! headset travels through the receiver's bridge feature, at index 3 on every
//! receiver measured so far. A frame whose flags are non-zero continues a
//! reply too long for one report.

use crate::LOGITECH_VENDOR_ID;

/// The HID usage page of the Centurion collection.
pub const CENTURION_USAGE_PAGE: u16 = 0xffa0;
/// The HID usage ID of the Centurion collection.
pub const CENTURION_USAGE_ID: u16 = 0x0001;
/// The receiver's bridge feature index, which forwards to the headset.
pub const CENTURION_BRIDGE_INDEX: u8 = 0x03;

/// The HID++ device index of the headset. Every request to it is bridged,
/// its root included, so the headset's own root resolves its features: the
/// receiver's root knows none of them.
pub const CENTURION_HEADSET_INDEX: u8 = 0xff;

/// The HID++ device index that addresses the receiver itself, whose bridge
/// feature sits at [`CENTURION_BRIDGE_INDEX`].
pub const CENTURION_RECEIVER_INDEX: u8 = 0x00;

/// A headset reached through a Centurion receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CenturionHeadsetDescriptor {
    /// USB product ID of the receiver.
    pub product_id: u16,
    /// Marketed product name.
    pub name: &'static str,
    /// Short name shown for the headset.
    pub codename: &'static str,
    /// Bytes that start every frame, before the length byte.
    pub frame_prefix: &'static [u8],
    /// The highest raw `0x0604` sidetone level; the headset's range starts at 0.
    pub sidetone_max: u8,
}

/// All Centurion headsets OpenLogi recognizes.
pub const CENTURION_HEADSETS: &[CenturionHeadsetDescriptor] = &[
    CenturionHeadsetDescriptor {
        product_id: 0x0af7,
        name: "PRO X 2 LIGHTSPEED Wireless Gaming Headset",
        codename: "PRO X 2 LIGHTSPEED",
        frame_prefix: &[0x51],
        sidetone_max: 100,
    },
    CenturionHeadsetDescriptor {
        product_id: 0x0b18,
        name: "G522 LIGHTSPEED Wireless Gaming Headset",
        codename: "G522 LIGHTSPEED",
        frame_prefix: &[0x50, 0x23],
        // The headset stores ten steps.
        sidetone_max: 9,
    },
];

/// Finds the Centurion headset behind a receiver's USB identity.
#[must_use]
pub fn find_centurion_headset(
    vendor_id: u16,
    product_id: u16,
) -> Option<&'static CenturionHeadsetDescriptor> {
    if vendor_id != LOGITECH_VENDOR_ID {
        return None;
    }
    CENTURION_HEADSETS
        .iter()
        .find(|headset| headset.product_id == product_id)
}

#[cfg(test)]
mod tests {
    use super::{CENTURION_HEADSETS, find_centurion_headset};
    use crate::LOGITECH_VENDOR_ID;

    #[test]
    fn product_ids_are_unique() {
        for (index, headset) in CENTURION_HEADSETS.iter().enumerate() {
            assert!(
                CENTURION_HEADSETS[..index]
                    .iter()
                    .all(|other| other.product_id != headset.product_id),
                "duplicate Centurion product {:04x}",
                headset.product_id
            );
        }
    }

    #[test]
    fn lookup_requires_the_logitech_vendor() {
        assert!(find_centurion_headset(LOGITECH_VENDOR_ID, 0x0b18).is_some());
        assert!(find_centurion_headset(0xffff, 0x0b18).is_none());
    }
}
