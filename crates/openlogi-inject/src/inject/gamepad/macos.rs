//! The virtual gamepad as an `IOHIDUserDevice`.
//!
//! A generic HID game pad: sixteen buttons numbered in the W3C standard
//! mapping's order, so the Gamepad API's button `n` is HID button `n + 1`,
//! and two sticks that rest centered. The device is never scheduled on a
//! dispatch queue, so it declares no output report: no macOS gamepad
//! consumer sends rumble to a controller it does not know by its IDs.

use super::{Buttons, SendError, Sink};
use crate::inject::macos::{HidUserDevice, PRODUCT_ID, VENDOR_ID};

/// The device's `Product` property.
const PRODUCT: &str = "OpenLogi Virtual Gamepad";

/// Where a stick rests on its `0..=255` range.
const STICK_CENTER: u8 = 0x80;

/// A game pad input report without a report ID: the sixteen buttons as a
/// bitmap, then the X, Y, Rx and Ry stick axes.
const REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x05, // Usage (Game Pad)
    0xa1, 0x01, // Collection (Application)
    0x05, 0x09, //   Usage Page (Button)
    0x19, 0x01, //   Usage Minimum (Button 1)
    0x29, 0x10, //   Usage Maximum (Button 16)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x10, //   Report Count (16)
    0x81, 0x02, //   Input (Data, Variable, Absolute): the buttons
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x30, //   Usage (X)
    0x09, 0x31, //   Usage (Y)
    0x09, 0x33, //   Usage (Rx)
    0x09, 0x34, //   Usage (Ry)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xff, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x04, //   Report Count (4)
    0x81, 0x02, //   Input (Data, Variable, Absolute): the sticks
    0xc0, // End Collection
];

/// Bytes in one input report.
const REPORT_LEN: usize = 6;

/// The input report for `buttons`, sticks centered.
fn report(buttons: Buttons) -> [u8; REPORT_LEN] {
    let [low, high] = buttons.bits().to_le_bytes();
    [
        low,
        high,
        STICK_CENTER,
        STICK_CENTER,
        STICK_CENTER,
        STICK_CENTER,
    ]
}

/// The created device.
pub(super) struct Pad(HidUserDevice);

impl Pad {
    /// Create the device, or `None` when the process may not.
    pub(super) fn create() -> Option<Self> {
        HidUserDevice::create(PRODUCT, VENDOR_ID, PRODUCT_ID, REPORT_DESCRIPTOR).map(Self)
    }
}

impl Sink for Pad {
    fn send(&mut self, buttons: Buttons) -> Result<(), SendError> {
        self.0
            .handle_report(&report(buttons))
            .map_err(|status| SendError(format!("IOReturn {status:#x}")))
    }
}

#[cfg(test)]
mod tests {
    use openlogi_core::binding::GamepadButton;

    use super::{Buttons, REPORT_DESCRIPTOR, REPORT_LEN, STICK_CENTER, report};

    /// HID button `n + 1` is the W3C standard mapping's button `n`, so the
    /// bitmap's bit `n` must be [`GamepadButton::index`] `n`.
    #[test]
    fn buttons_fill_the_bitmap_in_standard_mapping_order() {
        let mut buttons = Buttons::default();
        buttons.set(GamepadButton::A, true);
        buttons.set(GamepadButton::DpadRight, true);
        assert_eq!(
            report(buttons),
            [
                0b0000_0001,
                0b1000_0000,
                STICK_CENTER,
                STICK_CENTER,
                STICK_CENTER,
                STICK_CENTER
            ]
        );
    }

    /// The report the descriptor declares is as long as the one sent: 16
    /// one-bit buttons and four one-byte axes.
    #[test]
    fn the_descriptor_declares_the_report_length() {
        assert_eq!(REPORT_DESCRIPTOR.first(), Some(&0x05));
        assert_eq!(REPORT_DESCRIPTOR.last(), Some(&0xc0));
        assert_eq!(REPORT_LEN, 16 / 8 + 4);
    }
}
