//! Logitech gaming-headset identities.
//!
//! Covers two distinct headset families:
//!
//! 1. **Standalone raw-HID dongles** ([`GAMING_HEADSETS`],
//!    [`GamingHeadsetDescriptor`], [`find_gaming_headset`]) that don't speak
//!    the eQuad HID++ receiver protocol mice and keyboards use. Their dongle
//!    exposes a proprietary vendor collection instead, and no publicly
//!    documented reverse-engineering of that protocol is known yet (checked
//!    against the `HeadsetControl` project's Logitech drivers, none of which
//!    match this family's usage page). Like Litra, these are surfaced as
//!    standalone raw-HID devices for identity only: no battery, mute, or
//!    sidetone control until the wire protocol is worked out.
//! 2. **Wired / direct HID++ headsets** ([`HIDPP_HEADSETS`],
//!    [`HidppHeadsetDescriptor`], [`HidppReplyTransport`],
//!    [`find_hidpp_headset`], [`uses_control_input_report`]) that speak HID++
//!    2.0 at slot `0xff` and need a device-registry entry: a direct-path kind
//!    fallback when `0x0005` `DeviceTypeAndName` is absent or unread, or a
//!    non-default HID reply pipe.

use crate::LOGITECH_VENDOR_ID;

/// Stable driver-family identifier carried by standalone headset inventory.
pub const GAMING_HEADSET_DRIVER_ID: &str = "logitech-gaming-headset";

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
}

impl GamingHeadsetDescriptor {
    const fn logitech(
        product_id: u16,
        usage_page: u16,
        usage_id: u16,
        name: &'static str,
        registry_model_id: &'static str,
    ) -> Self {
        Self {
            vendor_id: LOGITECH_VENDOR_ID,
            product_id,
            usage_page,
            usage_id,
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
    // vendor page. Identity only — no control protocol implemented.
    GamingHeadsetDescriptor::logitech(0x0ad8, 0xff00, 0x0001, "G735 Gaming Headset", "0ad8"),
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

/// How a direct HID++ headset delivers its HID++ replies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HidppReplyTransport {
    /// Standard HID interrupt-IN reports (`ReadFile` / `AsyncHidRead`).
    InterruptIn,
    /// Control-pipe `GET_REPORT(Input, 0x11)` (`HidD_GetInputReport` on Windows)
    /// polled after each outgoing long report write because the interrupt-IN
    /// endpoint stays silent.
    ControlInputReport,
}

/// A known wired/direct HID++ headset identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HidppHeadsetDescriptor {
    /// USB vendor ID.
    pub vendor_id: u16,
    /// USB product ID.
    pub product_id: u16,
    /// HID usage page of the device's HID++ long-report collection.
    pub usage_page: u16,
    /// HID usage ID of that HID++ long-report collection.
    pub usage_id: u16,
    /// Marketed product name.
    pub name: &'static str,
    /// How the device returns HID++ replies for outgoing requests.
    pub reply_transport: HidppReplyTransport,
}

impl HidppHeadsetDescriptor {
    const fn logitech(
        product_id: u16,
        usage_page: u16,
        usage_id: u16,
        name: &'static str,
        reply_transport: HidppReplyTransport,
    ) -> Self {
        Self {
            vendor_id: LOGITECH_VENDOR_ID,
            product_id,
            usage_page,
            usage_id,
            name,
            reply_transport,
        }
    }
}

/// All wired/direct HID++ headsets OpenLogi recognizes.
pub const HIDPP_HEADSETS: &[HidppHeadsetDescriptor] = &[
    // Wired PRO X Gaming Headset USB DAC (046d:0aaa). Hardware-verified HID++
    // 4.2 at slot 0xff on 0xff43/0x0202 with features 0x0001, 0x0003 (v0,
    // model_ids [0, 0, 0x0aaa]), 0x0005 (v0, Headset / "PRO X"), 0x8310
    // (Equalizer), and 0x8300 (Sidetone). Its 0x11 replies are served via
    // GET_REPORT(Input, 0x11) rather than Interrupt IN, and some (0x0003) take
    // ~2-3 ms to be staged after the request write.
    HidppHeadsetDescriptor::logitech(
        0x0aaa,
        0xff43,
        0x0202,
        "PRO X Gaming Headset",
        HidppReplyTransport::ControlInputReport,
    ),
];

/// Finds a wired/direct HID++ headset descriptor by USB vendor and product ID.
#[must_use]
pub fn find_hidpp_headset(
    vendor_id: u16,
    product_id: u16,
) -> Option<&'static HidppHeadsetDescriptor> {
    HIDPP_HEADSETS
        .iter()
        .find(|device| device.vendor_id == vendor_id && device.product_id == product_id)
}

/// Whether `(vendor_id, product_id, usage_page, usage_id)` belongs to a
/// registered HID++ headset whose replies arrive via `GET_REPORT(Input)` on
/// the control pipe rather than Interrupt IN.
#[must_use]
pub fn uses_control_input_report(
    vendor_id: u16,
    product_id: u16,
    usage_page: u16,
    usage_id: u16,
) -> bool {
    HIDPP_HEADSETS.iter().any(|device| {
        device.vendor_id == vendor_id
            && device.product_id == product_id
            && device.usage_page == usage_page
            && device.usage_id == usage_id
            && device.reply_transport == HidppReplyTransport::ControlInputReport
    })
}

#[cfg(test)]
mod tests {
    use super::{
        GAMING_HEADSET_DRIVER_ID, GAMING_HEADSETS, HIDPP_HEADSETS, HidppReplyTransport,
        find_gaming_headset, find_hidpp_headset, uses_control_input_report,
    };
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
        assert!(find_gaming_headset(LOGITECH_VENDOR_ID, 0x0ad8, 0xff03, 0x0001).is_none());
    }

    #[test]
    fn lookup_requires_the_matching_vendor() {
        assert!(find_gaming_headset(0xffff, 0x0ad8, 0xff00, 0x0001).is_none());
    }

    #[test]
    fn driver_id_is_stable() {
        assert_eq!(GAMING_HEADSET_DRIVER_ID, "logitech-gaming-headset");
    }

    #[test]
    fn hidpp_headset_identities_are_unique_and_disjoint_from_raw_headsets() {
        for (index, device) in HIDPP_HEADSETS.iter().enumerate() {
            assert!(
                HIDPP_HEADSETS[..index].iter().all(|other| {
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
                "duplicate HID++ headset identity {:04x}:{:04x}/{:04x}:{:04x}",
                device.vendor_id,
                device.product_id,
                device.usage_page,
                device.usage_id
            );
            assert!(
                GAMING_HEADSETS.iter().all(|raw| {
                    (raw.vendor_id, raw.product_id) != (device.vendor_id, device.product_id)
                }),
                "HID++ headset {:04x}:{:04x} overlaps raw gaming headset table",
                device.vendor_id,
                device.product_id
            );
        }
    }

    #[test]
    fn find_hidpp_headset_matches_pro_x_and_requires_logitech_vid() {
        let pro_x = find_hidpp_headset(LOGITECH_VENDOR_ID, 0x0aaa).expect("PRO X identity");
        assert_eq!(pro_x.name, "PRO X Gaming Headset");
        assert_eq!(
            pro_x.reply_transport,
            HidppReplyTransport::ControlInputReport
        );
        assert!(find_hidpp_headset(0xffff, 0x0aaa).is_none());
        assert!(find_hidpp_headset(LOGITECH_VENDOR_ID, 0xb023).is_none());
    }

    #[test]
    fn uses_control_input_report_requires_exact_collection_tuple() {
        assert!(uses_control_input_report(
            LOGITECH_VENDOR_ID,
            0x0aaa,
            0xff43,
            0x0202
        ));
        assert!(!uses_control_input_report(
            LOGITECH_VENDOR_ID,
            0x0aaa,
            0x000c,
            0x0001
        ));
        assert!(!uses_control_input_report(
            LOGITECH_VENDOR_ID,
            0x0aaa,
            0xff99,
            0x0001
        ));
        assert!(!uses_control_input_report(
            LOGITECH_VENDOR_ID,
            0xb023,
            0xff43,
            0x0202
        ));
    }
}
