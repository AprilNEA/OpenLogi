//! Logitech gaming-headset raw-HID identities.
//!
//! These headsets don't speak the eQuad HID++ receiver protocol mice and
//! keyboards use. Their dongle exposes a proprietary vendor collection
//! instead, and no publicly documented reverse-engineering of that protocol
//! is known yet (checked against the `HeadsetControl` project's Logitech
//! drivers, none of which match this family's usage page). So, like Litra,
//! these are surfaced as standalone raw-HID devices for identity only: no
//! battery, mute, or sidetone control until the wire protocol is worked out.

use crate::{HidUsage, UsbId};

/// Stable driver-family identifier carried by standalone headset inventory.
pub const GAMING_HEADSET_DRIVER_ID: &str = "logitech-gaming-headset";

/// A known Logitech gaming-headset raw-HID identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GamingHeadsetDescriptor {
    /// USB vendor and product identity of the headset's dongle.
    pub usb: UsbId,
    /// HID usage of the vendor collection used as the stable identity node.
    pub usage: HidUsage,
    /// Marketed product name.
    pub name: &'static str,
    /// Model ID the openlogi-org/assets index lists for this headset.
    pub registry_model_id: &'static str,
}

impl GamingHeadsetDescriptor {
    const fn logitech(
        product_id: u16,
        usage: HidUsage,
        name: &'static str,
        registry_model_id: &'static str,
    ) -> Self {
        Self {
            usb: UsbId::logitech(product_id),
            usage,
            name,
            registry_model_id,
        }
    }
}

/// All standalone gaming-headset raw-HID identities OpenLogi recognizes.
pub const GAMING_HEADSETS: &[GamingHeadsetDescriptor] = &[
    // G735 LIGHTSPEED. Its dongle (046D:0AD8) exposes vendor collections on
    // 0xff00/0x0001 and 0xff03/0x0001..0x0003; 0xff00/0x0001 is used here as
    // the stable identity node, matching the precedent of the older G533/G930
    // vendor page.
    GamingHeadsetDescriptor::logitech(
        0x0ad8,
        HidUsage {
            page: 0xff00,
            id: 0x0001,
        },
        "G735 Gaming Headset",
        "0ad8",
    ),
];

/// Finds a gaming-headset descriptor by its complete raw-HID identity.
#[must_use]
pub fn find_gaming_headset(
    usb: UsbId,
    usage: HidUsage,
) -> Option<&'static GamingHeadsetDescriptor> {
    GAMING_HEADSETS
        .iter()
        .find(|device| device.usb == usb && device.usage == usage)
}

#[cfg(test)]
mod tests {
    use super::{GAMING_HEADSET_DRIVER_ID, GAMING_HEADSETS, find_gaming_headset};
    use crate::{HidUsage, UsbId};

    #[test]
    fn gaming_headset_identities_are_unique() {
        for (index, device) in GAMING_HEADSETS.iter().enumerate() {
            assert!(
                GAMING_HEADSETS[..index]
                    .iter()
                    .all(|other| { (other.usb, other.usage) != (device.usb, device.usage) }),
                "duplicate gaming headset identity {:04x}:{:04x}/{:04x}:{:04x}",
                device.usb.vendor,
                device.usb.product,
                device.usage.page,
                device.usage.id
            );
        }
    }

    #[test]
    fn complete_identity_selects_g735_metadata() {
        let g735 = find_gaming_headset(
            UsbId::logitech(0x0ad8),
            HidUsage {
                page: 0xff00,
                id: 0x0001,
            },
        )
        .expect("G735 identity");

        assert_eq!(g735.name, "G735 Gaming Headset");
        assert!(
            find_gaming_headset(
                UsbId::logitech(0x0ad8),
                HidUsage {
                    page: 0xff03,
                    id: 0x0001
                }
            )
            .is_none()
        );
    }

    #[test]
    fn lookup_requires_the_matching_vendor() {
        assert!(
            find_gaming_headset(
                UsbId {
                    vendor: 0xffff,
                    product: 0x0ad8
                },
                HidUsage {
                    page: 0xff00,
                    id: 0x0001
                }
            )
            .is_none()
        );
    }

    #[test]
    fn driver_id_is_stable() {
        assert_eq!(GAMING_HEADSET_DRIVER_ID, "logitech-gaming-headset");
    }
}
