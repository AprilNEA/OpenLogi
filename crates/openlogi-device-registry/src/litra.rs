//! Logitech Litra raw-HID identities.

use crate::{HidUsage, UsbId};

/// Stable driver-family identifier carried by standalone Litra inventory.
pub const LITRA_DRIVER_ID: &str = "litra";
/// Litra Glow product ID.
pub const LITRA_GLOW_PRODUCT_ID: u16 = 0xc900;
/// Litra Beam product ID.
pub const LITRA_BEAM_PRODUCT_ID: u16 = 0xc901;
/// Litra vendor usage page.
pub const LITRA_USAGE_PAGE: u16 = 0xff43;
/// Litra vendor usage ID.
pub const LITRA_USAGE_ID: u16 = 0x0202;

/// A supported Litra product model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LitraModel {
    /// Logitech Litra Glow.
    Glow,
    /// Logitech Litra Beam.
    Beam,
}

/// A known Litra raw-HID identity and its static product metadata.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LitraDescriptor {
    /// USB vendor and product identity.
    pub usb: UsbId,
    /// HID usage of the writable vendor collection.
    pub usage: HidUsage,
    /// Product model selected by this identity.
    pub model: LitraModel,
    /// Stable standalone-driver family identifier.
    pub driver_id: &'static str,
    /// Exact model identifier used by the OpenLogi asset registry.
    pub registry_model_id: &'static str,
}

impl LitraDescriptor {
    const fn logitech(product_id: u16, model: LitraModel, registry_model_id: &'static str) -> Self {
        Self {
            usb: UsbId::logitech(product_id),
            usage: HidUsage {
                page: LITRA_USAGE_PAGE,
                id: LITRA_USAGE_ID,
            },
            model,
            driver_id: LITRA_DRIVER_ID,
            registry_model_id,
        }
    }
}

/// All standalone Litra raw-HID identities supported by OpenLogi.
pub const LITRA_DEVICES: &[LitraDescriptor] = &[
    LitraDescriptor::logitech(LITRA_GLOW_PRODUCT_ID, LitraModel::Glow, "8c900"),
    LitraDescriptor::logitech(LITRA_BEAM_PRODUCT_ID, LitraModel::Beam, "8c901"),
];

/// Finds a Litra descriptor by its complete writable raw-HID identity.
#[must_use]
pub fn find_litra(usb: UsbId, usage: HidUsage) -> Option<&'static LitraDescriptor> {
    LITRA_DEVICES
        .iter()
        .find(|device| device.usb == usb && device.usage == usage)
}

/// Whether an HID descriptor identifies a supported Litra interface.
#[must_use]
pub fn matches_litra(usb: UsbId, usage: HidUsage) -> bool {
    find_litra(usb, usage).is_some()
}

#[cfg(test)]
mod tests {
    use super::{LITRA_DEVICES, LITRA_DRIVER_ID, LitraModel, find_litra};
    use crate::{HidUsage, UsbId};

    #[test]
    fn litra_identities_are_unique() {
        for (index, device) in LITRA_DEVICES.iter().enumerate() {
            assert!(
                LITRA_DEVICES[..index]
                    .iter()
                    .all(|other| { (other.usb, other.usage) != (device.usb, device.usage) }),
                "duplicate Litra identity {:04x}:{:04x}/{:04x}:{:04x}",
                device.usb.vendor,
                device.usb.product,
                device.usage.page,
                device.usage.id
            );
        }
    }

    #[test]
    fn complete_identity_selects_glow_metadata() {
        let glow = find_litra(
            UsbId::logitech(0xc900),
            HidUsage {
                page: 0xff43,
                id: 0x0202,
            },
        )
        .expect("Litra Glow identity");

        assert_eq!(glow.model, LitraModel::Glow);
        assert_eq!(glow.driver_id, LITRA_DRIVER_ID);
        assert_eq!(glow.registry_model_id, "8c900");
        assert!(
            find_litra(
                UsbId::logitech(0xc900),
                HidUsage {
                    page: 0xff43,
                    id: 0x0203
                }
            )
            .is_none()
        );
    }

    #[test]
    fn complete_identity_selects_beam_metadata() {
        let beam = find_litra(
            UsbId::logitech(0xc901),
            HidUsage {
                page: 0xff43,
                id: 0x0202,
            },
        )
        .expect("Litra Beam identity");

        assert_eq!(beam.model, LitraModel::Beam);
        assert_eq!(beam.registry_model_id, "8c901");
    }
}
