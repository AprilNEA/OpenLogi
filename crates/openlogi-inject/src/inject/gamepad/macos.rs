//! The virtual gamepad as an `IOHIDUserDevice` that hosts take for a wired
//! DualShock 4.
//!
//! macOS gamepad consumers send rumble only to controllers they know by
//! vendor and product ID: Chrome's Gamepad API and SDL (Steam and most
//! games) both drive a USB DualShock 4 by writing its output report `0x05`,
//! and pick that format from the IDs and the `USB` transport alone. So the
//! pad reports Sony's IDs and the DualShock 4's report layout: input report
//! `0x01` with its sticks, hat, buttons and analog triggers in the places
//! those hosts read them, and output report `0x05`, whose two motor bytes
//! become a [`Rumble`]. The `Product` name stays OpenLogi's own.
//!
//! The descriptor declares no feature reports. SDL reads the controller's
//! serial (`0x12`) and gyro calibration (`0x02`) and carries on with
//! defaults when they fail, which they do here.

use std::sync::Mutex;

use openlogi_core::binding::GamepadButton;

use super::{Buttons, Rumble, RumbleSink, SendError, Sink};
use crate::inject::macos::{HidUserDevice, Identity};

/// Who the device says it is: a DualShock 4 (second revision, CUH-ZCT2) on
/// USB, under OpenLogi's name.
const IDENTITY: Identity = Identity {
    product: "OpenLogi Virtual Gamepad",
    vendor_id: 0x054c,
    product_id: 0x09cc,
    transport: Some(objc2_io_kit::kIOHIDTransportUSBValue),
};

/// The DualShock 4's USB report descriptor, cut to the reports a host uses
/// to read buttons and send rumble: input report `0x01` and output report
/// `0x05`, with the fields at the DualShock 4's own offsets.
const REPORT_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x05, // Usage (Game Pad)
    0xa1, 0x01, // Collection (Application)
    0x85, 0x01, //   Report ID (1)
    0x09, 0x30, //   Usage (X): left stick
    0x09, 0x31, //   Usage (Y)
    0x09, 0x32, //   Usage (Z): right stick
    0x09, 0x35, //   Usage (Rz)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xff, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x04, //   Report Count (4)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x09, 0x39, //   Usage (Hat Switch): the D-pad
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x07, //   Logical Maximum (7)
    0x35, 0x00, //   Physical Minimum (0)
    0x46, 0x3b, 0x01, //   Physical Maximum (315)
    0x65, 0x14, //   Unit (Degrees)
    0x75, 0x04, //   Report Size (4)
    0x95, 0x01, //   Report Count (1)
    0x81, 0x42, //   Input (Data, Variable, Absolute, Null State)
    0x65, 0x00, //   Unit (None)
    0x05, 0x09, //   Usage Page (Button)
    0x19, 0x01, //   Usage Minimum (Button 1)
    0x29, 0x0e, //   Usage Maximum (Button 14)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x0e, //   Report Count (14)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x06, 0x00, 0xff, //   Usage Page (Vendor Defined 0xFF00)
    0x09, 0x20, //   Usage (0x20): the report counter
    0x75, 0x06, //   Report Size (6)
    0x95, 0x01, //   Report Count (1)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x7f, //   Logical Maximum (127)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x33, //   Usage (Rx): left trigger
    0x09, 0x34, //   Usage (Ry): right trigger
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xff, 0x00, //   Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x02, //   Report Count (2)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x06, 0x00, 0xff, //   Usage Page (Vendor Defined 0xFF00)
    0x09, 0x21, //   Usage (0x21): motion, touchpad and battery
    0x95, 0x36, //   Report Count (54)
    0x81, 0x02, //   Input (Data, Variable, Absolute)
    0x85, 0x05, //   Report ID (5)
    0x09, 0x22, //   Usage (0x22): rumble and light bar
    0x95, 0x1f, //   Report Count (31)
    0x91, 0x02, //   Output (Data, Variable, Absolute)
    0xc0, // End Collection
];

/// The input report's ID.
const INPUT_REPORT_ID: u8 = 0x01;

/// Bytes in one input report, its ID included.
const INPUT_REPORT_LEN: usize = 64;

/// The output report that carries rumble.
const OUTPUT_REPORT_ID: u8 = 0x05;

/// The output report's flag that says its motor bytes are meant: a host
/// that only changes the light bar leaves it clear.
const MOTORS_VALID: u8 = 0x01;

/// Where a stick rests on its `0..=255` range.
const STICK_CENTER: u8 = 0x80;

/// The hat value no direction is pressed at.
const HAT_CENTERED: u8 = 8;

/// The input report's byte and bit for a button the DualShock 4 reports as
/// a bit. Offsets count the report ID.
const fn bit(button: GamepadButton) -> Option<(usize, u8)> {
    Some(match button {
        GamepadButton::X => (5, 0x10),
        GamepadButton::A => (5, 0x20),
        GamepadButton::B => (5, 0x40),
        GamepadButton::Y => (5, 0x80),
        GamepadButton::LeftBumper => (6, 0x01),
        GamepadButton::RightBumper => (6, 0x02),
        GamepadButton::LeftTrigger => (6, 0x04),
        GamepadButton::RightTrigger => (6, 0x08),
        GamepadButton::Select => (6, 0x10),
        GamepadButton::Start => (6, 0x20),
        GamepadButton::LeftStick => (6, 0x40),
        GamepadButton::RightStick => (6, 0x80),
        GamepadButton::DpadUp
        | GamepadButton::DpadDown
        | GamepadButton::DpadLeft
        | GamepadButton::DpadRight => return None,
    })
}

/// The hat value for the pressed D-pad directions: `0` is up, counting
/// clockwise in eighths. Opposite directions cancel out.
fn hat(buttons: Buttons) -> u8 {
    let axis = |less, more| i8::from(buttons.contains(more)) - i8::from(buttons.contains(less));
    let x = axis(GamepadButton::DpadLeft, GamepadButton::DpadRight);
    let y = axis(GamepadButton::DpadUp, GamepadButton::DpadDown);
    match (x, y) {
        (0, -1) => 0,
        (1, -1) => 1,
        (1, 0) => 2,
        (1, 1) => 3,
        (0, 1) => 4,
        (-1, 1) => 5,
        (-1, 0) => 6,
        (-1, -1) => 7,
        _ => HAT_CENTERED,
    }
}

/// The input report for `buttons`, sticks centered. A trigger pressed is
/// also its analog axis at full travel, which is what hosts read for it.
fn report(buttons: Buttons) -> [u8; INPUT_REPORT_LEN] {
    let mut report = [0; INPUT_REPORT_LEN];
    report[0] = INPUT_REPORT_ID;
    report[1..5].fill(STICK_CENTER);
    report[5] = hat(buttons);
    for &button in GamepadButton::ALL {
        if let Some((byte, mask)) = bit(button)
            && buttons.contains(button)
        {
            report[byte] |= mask;
        }
    }
    report[8] = if buttons.contains(GamepadButton::LeftTrigger) {
        u8::MAX
    } else {
        0
    };
    report[9] = if buttons.contains(GamepadButton::RightTrigger) {
        u8::MAX
    } else {
        0
    };
    report
}

/// The rumble an output report asks for, or `None` when it is not a
/// rumble report or leaves the motors as they are.
///
/// Hosts write the report with its ID in front (32 bytes) or without it
/// (31): the flag byte comes first after the ID, and the light, then the
/// heavy motor sit three and four bytes after it.
fn rumble(report_id: u32, report: &[u8]) -> Option<Rumble> {
    if report_id != u32::from(OUTPUT_REPORT_ID) {
        return None;
    }
    let body = match report {
        [OUTPUT_REPORT_ID, rest @ ..] if report.len() == 32 => rest,
        _ => report,
    };
    let [flags, _, _, weak, strong, ..] = *body else {
        return None;
    };
    (flags & MOTORS_VALID != 0).then(|| Rumble {
        strong: u16::from(strong) * 0x101,
        weak: u16::from(weak) * 0x101,
        duration: None,
    })
}

/// The created device.
pub(super) struct Pad(HidUserDevice);

impl Pad {
    /// Create the device, reporting each rumble change a host writes to it
    /// to `on_rumble`, or `None` when the process may not create it.
    pub(super) fn create(on_rumble: RumbleSink) -> Option<Self> {
        let last = Mutex::new(Rumble::OFF);
        let on_output = Box::new(move |report_id: u32, report: &[u8]| {
            let Some(rumble) = rumble(report_id, report) else {
                return;
            };
            let mut last = last
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *last != rumble {
                *last = rumble;
                on_rumble(rumble);
            }
        });
        HidUserDevice::create_with_output(&IDENTITY, REPORT_DESCRIPTOR, on_output).map(Self)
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

    use super::{
        Buttons, HAT_CENTERED, INPUT_REPORT_LEN, REPORT_DESCRIPTOR, Rumble, STICK_CENTER, hat,
        report, rumble,
    };

    fn pressed(buttons: &[GamepadButton]) -> Buttons {
        let mut pressed = Buttons::default();
        for &button in buttons {
            pressed.set(button, true);
        }
        pressed
    }

    /// The bytes after the report ID that a DualShock 4 host reads: sticks,
    /// hat with face buttons, shoulder and menu buttons, the PS byte, and
    /// the two analog triggers.
    fn head(buttons: &[GamepadButton]) -> [u8; 9] {
        let report = report(pressed(buttons));
        assert_eq!(report[0], 0x01, "every input report is report 0x01");
        report[1..10].try_into().expect("nine bytes")
    }

    #[test]
    fn nothing_pressed_rests_the_sticks_and_centers_the_hat() {
        assert_eq!(
            head(&[]),
            [
                STICK_CENTER,
                STICK_CENTER,
                STICK_CENTER,
                STICK_CENTER,
                HAT_CENTERED,
                0,
                0,
                0,
                0
            ]
        );
        assert!(
            report(Buttons::default())[10..]
                .iter()
                .all(|&byte| byte == 0)
        );
    }

    /// Cross, circle, square and triangle sit where the standard mapping's
    /// A, B, X and Y are read from.
    #[test]
    fn face_buttons_share_the_hat_byte() {
        assert_eq!(head(&[GamepadButton::X])[4], 0x10 | HAT_CENTERED);
        assert_eq!(head(&[GamepadButton::A])[4], 0x20 | HAT_CENTERED);
        assert_eq!(head(&[GamepadButton::B])[4], 0x40 | HAT_CENTERED);
        assert_eq!(head(&[GamepadButton::Y])[4], 0x80 | HAT_CENTERED);
    }

    #[test]
    fn shoulder_menu_and_stick_buttons_fill_the_next_byte() {
        let all = [
            GamepadButton::LeftBumper,
            GamepadButton::RightBumper,
            GamepadButton::Select,
            GamepadButton::Start,
            GamepadButton::LeftStick,
            GamepadButton::RightStick,
        ];
        assert_eq!(head(&all)[5], 0x01 | 0x02 | 0x10 | 0x20 | 0x40 | 0x80);
    }

    #[test]
    fn a_trigger_is_its_bit_and_its_axis_at_full_travel() {
        let left = head(&[GamepadButton::LeftTrigger]);
        assert_eq!((left[5], left[7], left[8]), (0x04, u8::MAX, 0));
        let right = head(&[GamepadButton::RightTrigger]);
        assert_eq!((right[5], right[7], right[8]), (0x08, 0, u8::MAX));
    }

    #[test]
    fn the_hat_counts_clockwise_from_up_and_opposites_cancel() {
        use GamepadButton::{DpadDown, DpadLeft, DpadRight, DpadUp};
        let cases: [(&[GamepadButton], u8); 11] = [
            (&[DpadUp], 0),
            (&[DpadUp, DpadRight], 1),
            (&[DpadRight], 2),
            (&[DpadDown, DpadRight], 3),
            (&[DpadDown], 4),
            (&[DpadDown, DpadLeft], 5),
            (&[DpadLeft], 6),
            (&[DpadUp, DpadLeft], 7),
            (&[DpadUp, DpadDown], HAT_CENTERED),
            (&[DpadLeft, DpadRight], HAT_CENTERED),
            (&[DpadUp, DpadDown, DpadRight], 2),
        ];
        for (buttons, expected) in cases {
            assert_eq!(hat(pressed(buttons)), expected, "{buttons:?}");
        }
    }

    /// Chrome and SDL write a 32-byte report: ID `0x05`, flags, two unused
    /// bytes, then the light and the heavy motor.
    fn host_report(flags: u8, weak: u8, strong: u8) -> [u8; 32] {
        let mut report = [0; 32];
        report[0] = 0x05;
        report[1] = flags;
        report[4] = weak;
        report[5] = strong;
        report
    }

    #[test]
    fn a_rumble_report_scales_each_motor_to_the_full_range() {
        assert_eq!(
            rumble(0x05, &host_report(0x01, 0xff, 0x80)),
            Some(Rumble {
                strong: 0x8080,
                weak: 0xffff,
                duration: None,
            })
        );
        assert_eq!(rumble(0x05, &host_report(0x07, 0, 0)), Some(Rumble::OFF));
    }

    #[test]
    fn a_report_without_its_id_reads_the_same() {
        let with_id = host_report(0x01, 0x40, 0xc0);
        assert_eq!(rumble(0x05, &with_id[1..]), rumble(0x05, &with_id));
    }

    #[test]
    fn light_bar_only_and_foreign_reports_leave_the_motors_alone() {
        assert_eq!(rumble(0x05, &host_report(0x02, 0xff, 0xff)), None);
        assert_eq!(rumble(0x11, &host_report(0x01, 0xff, 0xff)), None);
        assert_eq!(rumble(0x05, &[0x05, 0x01]), None);
    }

    /// The descriptor's input report is the 64 bytes sent: four sticks, a
    /// 4-bit hat, 14 buttons and a 6-bit counter, two triggers and 54 bytes
    /// more, after the ID.
    #[test]
    fn the_descriptor_declares_the_report_length() {
        assert_eq!(REPORT_DESCRIPTOR.first(), Some(&0x05));
        assert_eq!(REPORT_DESCRIPTOR.last(), Some(&0xc0));
        assert_eq!(INPUT_REPORT_LEN, 1 + 4 + (4 + 14 + 6) / 8 + 2 + 54);
    }
}
