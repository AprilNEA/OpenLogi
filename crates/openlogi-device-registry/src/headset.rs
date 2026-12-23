//! Logitech gaming-headset raw-HID identities.
//!
//! These headsets don't speak the eQuad HID++ receiver protocol mice and
//! keyboards use. Their dongle exposes a proprietary vendor collection
//! instead. The G PRO X3's `0xffa0` control channel speaks Logitech
//! Centurion, which `openlogi_device::write::centurion` implements (sidetone,
//! battery, auto-sleep, mic-mute status, hardware version, EQ); the G735's
//! protocol is not implemented, so it stays identity-only like Litra was
//! before its driver.

use crate::LOGITECH_VENDOR_ID;

/// Stable driver-family identifier carried by standalone headset inventory.
pub const GAMING_HEADSET_DRIVER_ID: &str = "logitech-gaming-headset";

/// The control-protocol family a headset's dongle speaks, when OpenLogi has
/// implemented it. An identity whose protocol is `None` is surfaced for
/// identity only: no controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadsetProtocol {
    /// Logitech Centurion: the vendor protocol the G PRO X3's `0xffa0`
    /// collection speaks, implemented by
    /// `openlogi_device::write::centurion`.
    Centurion,
}

/// A known Logitech gaming-headset raw-HID identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GamingHeadsetDescriptor {
    /// USB vendor ID.
    pub vendor_id: u16,
    /// USB product ID of the headset's dongle.
    pub product_id: u16,
    /// HID usage page of the vendor collection used as this device's stable
    /// identity node.
    pub usage_page: u16,
    /// HID usage ID of that vendor collection.
    pub usage_id: u16,
    /// Marketed product name.
    pub name: &'static str,
    /// Model ID the openlogi-org/assets index lists for this headset, used to
    /// resolve its device image.
    pub registry_model_id: &'static str,
    /// The control protocol this identity's dongle speaks, when OpenLogi has
    /// implemented one. `None` keeps the device identity-only.
    pub protocol: Option<HeadsetProtocol>,
}

impl GamingHeadsetDescriptor {
    const fn logitech(
        product_id: u16,
        usage_page: u16,
        usage_id: u16,
        name: &'static str,
        registry_model_id: &'static str,
        protocol: Option<HeadsetProtocol>,
    ) -> Self {
        Self {
            vendor_id: LOGITECH_VENDOR_ID,
            product_id,
            usage_page,
            usage_id,
            name,
            registry_model_id,
            protocol,
        }
    }
}

/// All standalone gaming-headset raw-HID identities OpenLogi recognizes.
pub const GAMING_HEADSETS: &[GamingHeadsetDescriptor] = &[
    // G735 LIGHTSPEED. Its dongle (046D:0AD8) exposes vendor collections on
    // 0xff00/0x0001 and 0xff03/0x0001..0x0003; 0xff00/0x0001 is used here as
    // the stable identity node, matching the precedent of the older G533/G930
    // vendor page. Identity only — its control protocol is not implemented.
    GamingHeadsetDescriptor::logitech(0x0ad8, 0xff00, 0x0001, "G735 Gaming Headset", "0ad8", None),
    // G PRO X3 LIGHTSPEED. Its dongle (046D:0B45) exposes a consumer-control
    // collection (0x000c/0x0001, hardware media keys) plus two vendor
    // channels, 0xff13/0x0001 and 0xffa0/0x0001. The 0xffa0 collection is
    // the control channel — Logitech Centurion — so it is used here as the
    // stable identity node. Centurion is implemented by the `centurion` write
    // driver, so this identity carries controls.
    GamingHeadsetDescriptor::logitech(
        0x0b45,
        0xffa0,
        0x0001,
        "G PRO X3 LIGHTSPEED Gaming Headset",
        "0b45",
        Some(HeadsetProtocol::Centurion),
    ),
];

/// Finds a gaming-headset descriptor by its complete raw-HID identity.
#[must_use]
pub fn find_gaming_headset(
    vendor_id: u16,
    product_id: u16,
    usage_page: u16,
    usage_id: u16,
) -> Option<&'static GamingHeadsetDescriptor> {
    GAMING_HEADSETS.iter().find(|device| {
        device.vendor_id == vendor_id
            && device.product_id == product_id
            && device.usage_page == usage_page
            && device.usage_id == usage_id
    })
}

#[cfg(test)]
mod tests {
    use super::{GAMING_HEADSET_DRIVER_ID, GAMING_HEADSETS, HeadsetProtocol, find_gaming_headset};
    use crate::LOGITECH_VENDOR_ID;

    #[test]
    fn gaming_headset_identities_are_unique() {
        for (index, device) in GAMING_HEADSETS.iter().enumerate() {
            assert!(
                GAMING_HEADSETS[..index].iter().all(|other| {
                    (
                        other.vendor_id,
                        other.product_id,
                        other.usage_page,
                        other.usage_id,
                    ) != (
                        device.vendor_id,
                        device.product_id,
                        device.usage_page,
                        device.usage_id,
                    )
                }),
                "duplicate gaming headset identity {:04x}:{:04x}/{:04x}:{:04x}",
                device.vendor_id,
                device.product_id,
                device.usage_page,
                device.usage_id
            );
        }
    }

    #[test]
    fn complete_identity_selects_g735_metadata() {
        let g735 =
            find_gaming_headset(LOGITECH_VENDOR_ID, 0x0ad8, 0xff00, 0x0001).expect("G735 identity");

        assert_eq!(g735.name, "G735 Gaming Headset");
        // Its control protocol is not implemented: identity only.
        assert_eq!(g735.protocol, None);
        assert!(find_gaming_headset(LOGITECH_VENDOR_ID, 0x0ad8, 0xff03, 0x0001).is_none());
    }

    #[test]
    fn complete_identity_selects_pro_x3_metadata() {
        let pro_x3 = find_gaming_headset(LOGITECH_VENDOR_ID, 0x0b45, 0xffa0, 0x0001)
            .expect("G PRO X3 LIGHTSPEED identity");

        assert_eq!(pro_x3.name, "G PRO X3 LIGHTSPEED Gaming Headset");
        assert_eq!(pro_x3.protocol, Some(HeadsetProtocol::Centurion));
        // Sibling collections of the same dongle are not the identity node.
        assert!(find_gaming_headset(LOGITECH_VENDOR_ID, 0x0b45, 0xff13, 0x0001).is_none());
        assert!(find_gaming_headset(LOGITECH_VENDOR_ID, 0x0b45, 0x000c, 0x0001).is_none());
    }

    #[test]
    fn lookup_requires_the_matching_vendor() {
        assert!(find_gaming_headset(0xffff, 0x0ad8, 0xff00, 0x0001).is_none());
    }

    #[test]
    fn driver_id_is_stable() {
        assert_eq!(GAMING_HEADSET_DRIVER_ID, "logitech-gaming-headset");
    }
}
