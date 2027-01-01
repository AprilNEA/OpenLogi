//! Thumbwheel scroll scaling and the legacy Gestures2 wheel event.
//!
//! `0x2150` protocol calls and events belong to `hidpp::feature::thumbwheel`.
//! Capture diverts the wheel whenever the user's configuration leaves its
//! defaults, then re-synthesises horizontal scroll from the rotation deltas.

use hidpp::feature::thumbwheel::{ThumbwheelReportingMode, ThumbwheelStatus};
use hidpp::protocol::{
    DeviceIndex,
    v20::{self, FeatureIndex},
};
use serde::{Deserialize, Serialize};

/// The reporting mode and sign that hand the wheel back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThumbwheelReporting {
    /// Native, whatever mode was found.
    pub mode: ThumbwheelReportingMode,
    /// The sign found before capture, unless a leftover diversion chose it.
    pub invert_direction: bool,
}

/// Always native reporting, with the sign found. A wheel found diverted was left
/// so by a session that never handed it back, which also chose its sign, so
/// neither is the user's: like an unreadable baseline, it restores the default
/// sign.
#[must_use]
pub fn status_to_restore(original: Option<ThumbwheelStatus>) -> ThumbwheelReporting {
    ThumbwheelReporting {
        mode: ThumbwheelReportingMode::Native,
        invert_direction: original.is_some_and(|status| {
            status.reporting_mode == ThumbwheelReportingMode::Native && status.direction_inverted
        }),
    }
}

/// What one revolution of the wheel measures in each reporting mode.
///
/// An MX Master 4 reports 20 native ratchets and 120 diverted increments per
/// revolution. Re-synthesised scroll must scale by that ratio.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WheelResolution {
    /// Ratchets per revolution in native (HID) mode.
    pub native_res: u16,
    /// Rotation increments per revolution in diverted (HID++) mode.
    pub diverted_res: u16,
}

impl WheelResolution {
    /// Resolutions a wheel did not report.
    pub const UNKNOWN: Self = Self {
        native_res: 0,
        diverted_res: 0,
    };

    /// Native scroll units one diverted increment is worth.
    ///
    /// A missing resolution preserves raw increment-per-unit behavior.
    #[must_use]
    pub fn native_per_increment(self) -> f64 {
        if self.native_res == 0 || self.diverted_res == 0 {
            return 1.0;
        }
        f64::from(self.native_res) / f64::from(self.diverted_res)
    }
}

const GESTURE46_STEP_MARK: u8 = 0x23;

/// The signed step of a diverted Gestures2 thumb-wheel (gesture 46) report.
///
/// Reverse-engineered from an MX Master (`wpid` `0x4041`), since there is no
/// public spec for `0x6501` event layouts: a step report is
/// `0x23 0x00 0x03 <step>`, the step is a signed byte, and positive is a roll
/// to the right. Reports `0x11` and `0x31` mark the start and end of a roll and
/// carry no step.
#[must_use]
pub fn decode_gesture46_step(
    msg: &v20::Message,
    device_index: DeviceIndex,
    feature_index: FeatureIndex,
) -> Option<i16> {
    let header = msg.header();
    if header.device_index != device_index
        || header.feature_index != feature_index
        || header.software_id.to_lo() != 0
        || header.function_id.to_lo() != 0
    {
        return None;
    }
    let p = msg.extend_payload();
    if p[0] != GESTURE46_STEP_MARK || p[2] != 0x03 {
        return None;
    }
    let step = i16::from(i8::from_be_bytes([p[3]]));
    (step != 0).then_some(step)
}

#[cfg(test)]
mod tests {
    use super::*;
    use hidpp::nibble::U4;

    fn gesture46_report(function_id: u8, software_id: u8, payload: [u8; 16]) -> v20::Message {
        v20::Message::Long(
            v20::MessageHeader {
                device_index: DeviceIndex::new(2),
                feature_index: FeatureIndex::new(13),
                function_id: U4::from_lo(function_id),
                software_id: U4::from_lo(software_id),
            },
            payload,
        )
    }

    fn step_payload(step: u8) -> [u8; 16] {
        let mut payload = [0; 16];
        payload[..4].copy_from_slice(&[GESTURE46_STEP_MARK, 0x00, 0x03, step]);
        payload
    }

    #[test]
    fn a_gesture46_step_keeps_its_sign() {
        let right = gesture46_report(0, 0, step_payload(0x02));
        let left = gesture46_report(0, 0, step_payload(0xfe));
        assert_eq!(
            decode_gesture46_step(&right, DeviceIndex::new(2), FeatureIndex::new(13)),
            Some(2)
        );
        assert_eq!(
            decode_gesture46_step(&left, DeviceIndex::new(2), FeatureIndex::new(13)),
            Some(-2)
        );
    }

    #[test]
    fn roll_markers_and_empty_steps_carry_no_step() {
        let mut start = [0; 16];
        start[0] = 0x11;
        let mut end = [0; 16];
        end[0] = 0x31;
        assert_eq!(
            decode_gesture46_step(
                &gesture46_report(0, 0, start),
                DeviceIndex::new(2),
                FeatureIndex::new(13)
            ),
            None
        );
        assert_eq!(
            decode_gesture46_step(
                &gesture46_report(0, 0, end),
                DeviceIndex::new(2),
                FeatureIndex::new(13)
            ),
            None
        );
        assert_eq!(
            decode_gesture46_step(
                &gesture46_report(0, 0, step_payload(0)),
                DeviceIndex::new(2),
                FeatureIndex::new(13)
            ),
            None
        );
    }

    #[test]
    fn a_gesture46_step_must_come_from_the_wheel_feature_as_an_event() {
        let payload = step_payload(0x02);
        assert_eq!(
            decode_gesture46_step(
                &gesture46_report(0, 1, payload),
                DeviceIndex::new(2),
                FeatureIndex::new(13)
            ),
            None
        );
        assert_eq!(
            decode_gesture46_step(
                &gesture46_report(1, 0, payload),
                DeviceIndex::new(2),
                FeatureIndex::new(13)
            ),
            None
        );
        assert_eq!(
            decode_gesture46_step(
                &gesture46_report(0, 0, payload),
                DeviceIndex::new(3),
                FeatureIndex::new(13)
            ),
            None
        );
        assert_eq!(
            decode_gesture46_step(
                &gesture46_report(0, 0, payload),
                DeviceIndex::new(2),
                FeatureIndex::new(14)
            ),
            None
        );
    }
}
