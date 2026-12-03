//! HID++ `Thumbwheel` (feature `0x2150`) — divert the MX-line horizontal thumb
//! wheel so its rotation and single-tap gesture arrive as HID++ events instead
//! of native HID scroll.
//!
//! The wheel only has two reporting modes — Native (HID scroll) or Diverted
//! (HID++ events) — there is no "report taps but keep scrolling" mode. So the
//! capture session diverts the wheel whenever the user's thumbwheel config
//! leaves its defaults (click bound, rotation rebound, or sensitivity changed),
//! and re-synthesises horizontal scroll from the rotation deltas to keep
//! scrolling working.
//!
//! `hidpp 0.2` ships no typed wrapper, so we re-implement the functions
//! OpenLogi needs: `getThumbwheelInfo` (capabilities — notably whether the wheel
//! reports a single tap), `getThumbwheelStatus` (the reporting state to hand
//! back), `setThumbwheelReporting` (enter/leave diverted mode), and decode the
//! unsolicited `thumbwheelEvent`. Wire format from `x2150_thumbwheel_v0.pdf`.

use std::sync::Arc;
use std::time::Duration;

use hidpp::{
    channel::{HidppChannel, SEND_RESPONSE_TIMEOUT},
    nibble::U4,
    protocol::v20::{self, Hidpp20Error},
};
use serde::{Deserialize, Serialize};

/// `Thumbwheel` HID++ feature ID.
pub const FEATURE_ID: u16 = 0x2150;

/// `getThumbwheelInfo` function ID.
const FN_GET_INFO: u8 = 0;
/// `getThumbwheelStatus` function ID.
const FN_GET_STATUS: u8 = 1;
/// `setThumbwheelReporting` function ID.
const FN_SET_REPORTING: u8 = 2;

/// Reporting-mode value: native HID scroll.
const MODE_NATIVE: u8 = 0;
/// Reporting-mode value: diverted to HID++ events.
const MODE_DIVERTED: u8 = 1;

/// `c_single_tap` capability bit in `getThumbwheelInfo` byte 5.
const CAP_SINGLE_TAP: u8 = 0x08;
/// `invert` bit in `getThumbwheelStatus` byte 1.
const STATUS_INVERTED: u8 = 0x01;
/// `single_tap` bit in `thumbwheelEvent` byte 5.
const EV_SINGLE_TAP: u8 = 0x08;
/// `proxy` bit in `thumbwheelEvent` byte 5.
const EV_PROXY: u8 = 0x04;
/// `touch` bit in `thumbwheelEvent` byte 5.
const EV_TOUCH: u8 = 0x02;

/// Where a `thumbwheelEvent` sits in the life cycle of one roll
/// (`thumbwheelEvent` byte 4).
///
/// This is what separates a deliberate tap from the tap the wheel's touch
/// sensor flags for the finger that rolled it: every report from `Start`
/// through `Stop` belongs to a roll, so a tap bit inside that span is an
/// artifact of the same contact. Only [`RotationStatus::Inactive`] means the
/// wheel is at rest and a tap is the user's own.
///
/// [`RotationStatus::Stop`] is why this field is read rather than inferred
/// from the report's own rotation. Observed on an MX Master 4 (Bolt) with
/// `examples/thumbwheel_trace`, one nudge of the wheel:
///
/// ```text
/// rot=  -1  byte4=0x02  byte5=0x02  touch=true   → Active
/// rot=   0  byte4=0x03  byte5=0x00  touch=false  → Stop
/// ```
///
/// The release reports no rotation at all, so rotation alone cannot tell it
/// from a tap on a settled wheel — and on a wheel that does support
/// `single_tap` that release is exactly where the artifact lands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RotationStatus {
    /// No rotation — the wheel is at rest.
    Inactive,
    /// The first rotation report of a roll.
    Start,
    /// A subsequent rotation report.
    Active,
    /// The roll ended: released, no touch.
    Stop,
    /// A value the spec does not define, carrying the raw byte. It says
    /// nothing about a roll: it neither delivers a tap nor ends a roll.
    Other(u8),
}

impl RotationStatus {
    /// Decode `thumbwheelEvent` byte 4. A value outside the four the spec
    /// defines stays [`RotationStatus::Other`], as in the typed `hidpp`
    /// wrapper: reading it as `Inactive` would claim a settled wheel and let
    /// the report's tap bit fire a bound action.
    #[must_use]
    fn from_byte(byte: u8) -> Self {
        match byte {
            0 => Self::Inactive,
            1 => Self::Start,
            2 => Self::Active,
            3 => Self::Stop,
            other => Self::Other(other),
        }
    }

    /// Whether this report says the wheel is at rest, the only status on
    /// which a tap bit is the user's own. A roll's reports, its `Stop`
    /// included, carry the tap bit of the contact that rolled the wheel, and
    /// an unrecognised status does not say the wheel is settled.
    #[must_use]
    pub fn is_at_rest(self) -> bool {
        matches!(self, Self::Inactive)
    }

    /// Whether the roll this report belongs to is still under way after it:
    /// the roll began or continued here, and its `Stop` is still to come.
    /// An unrecognised status leaves no roll open, so one such report cannot
    /// hold back the next tap on a settled wheel.
    #[must_use]
    pub fn leaves_roll_open(self) -> bool {
        matches!(self, Self::Start | Self::Active)
    }
}

/// What one revolution of the wheel measures in each reporting mode.
///
/// The two are not the same unit: an MX Master 4 reports 20 ratchets per
/// revolution natively and 120 increments per revolution diverted. Anything
/// re-synthesising scroll from diverted increments has to scale by the ratio,
/// or the same physical motion scrolls six times as far as it did before the
/// wheel was diverted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WheelResolution {
    /// Ratchets per revolution in native (HID) mode.
    pub native_res: u16,
    /// Rotation increments per revolution in diverted (HID++) mode.
    pub diverted_res: u16,
}

impl WheelResolution {
    /// Resolutions a wheel did not report, scaling increments through
    /// unchanged.
    pub const UNKNOWN: Self = Self {
        native_res: 0,
        diverted_res: 0,
    };

    /// Native scroll units one diverted increment is worth.
    ///
    /// `1.0` when either resolution is zero — a wheel that reports no
    /// resolution keeps the raw increment-per-unit behavior rather than
    /// having its scroll silently scaled by a guess.
    #[must_use]
    pub fn native_per_increment(self) -> f64 {
        if self.native_res == 0 || self.diverted_res == 0 {
            return 1.0;
        }
        f64::from(self.native_res) / f64::from(self.diverted_res)
    }
}

/// Characteristics + capabilities returned by `getThumbwheelInfo`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbwheelInfo {
    /// What one revolution measures in each reporting mode.
    pub resolution: WheelResolution,
    /// Original (un-inverted) positive rotation direction: `0` = positive toward
    /// the left/back of the device, `1` = positive toward the right/front.
    pub default_dir: u8,
    /// Whether the wheel reports a single-tap gesture — required to bind a click.
    pub supports_single_tap: bool,
}

impl ThumbwheelInfo {
    /// Whether an un-inverted positive rotation is toward the front of the
    /// device — the physical direction represented by
    /// [`ButtonId::ThumbwheelScrollUp`](openlogi_core::binding::ButtonId::ThumbwheelScrollUp).
    ///
    /// HID++ `0x2150` defines `default_dir = 0` as positive toward left/back
    /// and `1` as positive toward right/front. The value varies by model, so
    /// captured input must consult it instead of assigning meaning to the raw
    /// sign globally.
    #[must_use]
    pub fn positive_is_forward(self) -> bool {
        self.default_dir == 1
    }
}

/// Where the wheel's rotation reports go (`getThumbwheelStatus` byte 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportingMode {
    /// Native HID horizontal scroll.
    Native,
    /// HID++ `thumbwheelEvent` reports.
    Diverted,
}

impl ReportingMode {
    /// The `setThumbwheelReporting` byte 0 value for this mode.
    fn to_byte(self) -> u8 {
        match self {
            Self::Native => MODE_NATIVE,
            Self::Diverted => MODE_DIVERTED,
        }
    }
}

/// The reporting state returned by `getThumbwheelStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbwheelStatus {
    /// Current reporting mode.
    pub mode: ReportingMode,
    /// Rotation sign applied in that mode.
    pub direction: WheelDirection,
}

impl ThumbwheelStatus {
    fn from_payload(p: &[u8; 16]) -> Result<Self, Hidpp20Error> {
        let mode = match p[0] {
            MODE_NATIVE => ReportingMode::Native,
            MODE_DIVERTED => ReportingMode::Diverted,
            _ => return Err(Hidpp20Error::UnsupportedResponse),
        };
        Ok(Self {
            mode,
            direction: WheelDirection::from_inverted(p[1] & STATUS_INVERTED != 0),
        })
    }
}

/// The reporting state to hand back when undiverting a wheel whose status
/// before diversion was `original`.
///
/// A diverter borrows the reporting state, so it returns the mode and the
/// rotation sign it found. That includes a wheel found diverted: another
/// HID++ client that diverted it keeps receiving its reports. Nothing on the
/// wire tells such a client apart from a session that never tore down, so a
/// diversion left over that way is handed back too, until the device
/// reconnects and its firmware drops it. With no readable status there is
/// nothing to return, and the wheel gets native reporting with the default
/// sign.
#[must_use]
pub fn status_to_restore(original: Option<ThumbwheelStatus>) -> ThumbwheelStatus {
    original.unwrap_or(ThumbwheelStatus {
        mode: ReportingMode::Native,
        direction: WheelDirection::Default,
    })
}

/// A decoded `thumbwheelEvent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThumbwheelEvent {
    /// Relative wheel rotation since the last report (signed, in `diverted_res`
    /// increments). `+` follows `default_dir` unless inverted at divert time.
    pub rotation: i16,
    /// Where this report sits in the life cycle of a roll.
    pub rotation_status: RotationStatus,
    /// A single-tap gesture fired with this report.
    pub single_tap: bool,
    /// The user is touching the wheel.
    pub touch: bool,
    /// The user is in proximity of the wheel.
    pub proxy: bool,
}

/// Decode a channel message into a [`ThumbwheelEvent`] when it is the
/// unsolicited `0x2150` `thumbwheelEvent` (function `0`) for
/// `(device_index, feature_index)`.
///
/// Returns `None` for request responses (`software_id != 0`) and messages from
/// a different device or feature.
#[must_use]
pub fn decode_event(
    msg: &v20::Message,
    device_index: u8,
    feature_index: u8,
) -> Option<ThumbwheelEvent> {
    let header = msg.header();
    if header.device_index != device_index
        || header.feature_index != feature_index
        || header.software_id.to_lo() != 0
        || header.function_id.to_lo() != 0
    {
        return None;
    }
    let p = msg.extend_payload();
    Some(ThumbwheelEvent {
        rotation: i16::from_be_bytes([p[0], p[1]]),
        rotation_status: RotationStatus::from_byte(p[4]),
        single_tap: p[5] & EV_SINGLE_TAP != 0,
        touch: p[5] & EV_TOUCH != 0,
        proxy: p[5] & EV_PROXY != 0,
    })
}

/// Byte 0 of a diverted Gestures2 thumb-wheel (gesture 46) step report.
const GESTURE46_STEP_MARK: u8 = 0x23;

/// The signed step a diverted Gestures2 thumb-wheel (gesture 46) report
/// carries, or `None` for any other report on that feature.
///
/// Reverse-engineered from an MX Master (`wpid` `0x4041`), since there is no
/// public spec for `0x6501` event layouts: a step report is
/// `0x23 0x00 0x03 <step>`, the step is a signed byte, and positive is a roll
/// to the right. Reports `0x11` and `0x31` mark the start and end of a roll and
/// carry no step.
#[must_use]
pub fn decode_gesture46_step(
    msg: &v20::Message,
    device_index: u8,
    feature_index: u8,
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

/// `Thumbwheel` accessor bound to one device + resolved feature index.
///
/// Construct with the feature index from the device's root feature
/// (`get_feature(`[`FEATURE_ID`]`)`). Cheap to clone (an `Arc` plus two indices).
#[derive(Clone)]
pub struct Thumbwheel {
    chan: Arc<HidppChannel>,
    device_index: u8,
    feature_index: u8,
}

impl Thumbwheel {
    /// Bind the feature to `(device_index, feature_index)` on `chan`.
    #[must_use]
    pub fn new(chan: Arc<HidppChannel>, device_index: u8, feature_index: u8) -> Self {
        Self {
            chan,
            device_index,
            feature_index,
        }
    }

    /// The feature index this accessor talks to — used to match unsolicited
    /// events in [`decode_event`].
    #[must_use]
    pub fn feature_index(&self) -> u8 {
        self.feature_index
    }

    fn long_message(&self, function_id: u8, params: [u8; 16]) -> v20::Message {
        v20::Message::Long(
            v20::MessageHeader {
                device_index: self.device_index,
                feature_index: self.feature_index,
                function_id: U4::from_lo(function_id),
                software_id: self.chan.get_sw_id(),
            },
            params,
        )
    }

    /// Send a feature function call carrying a full long-message payload.
    async fn call(&self, function_id: u8, params: [u8; 16]) -> Result<[u8; 16], Hidpp20Error> {
        let response = self
            .chan
            .send_v20(self.long_message(function_id, params))
            .await?;
        Ok(response.extend_payload())
    }

    /// Send a feature function call without timing out its native write,
    /// waiting up to `timeout` for the response.
    async fn call_write_through_with_timeout(
        &self,
        function_id: u8,
        params: [u8; 16],
        timeout: Duration,
    ) -> Result<[u8; 16], Hidpp20Error> {
        let response = self
            .chan
            .send_v20_write_through_with_timeout(
                self.long_message(function_id, params),
                |_| true,
                timeout,
            )
            .await?;
        Ok(response.extend_payload())
    }

    /// Read the wheel's resolution and capabilities.
    pub async fn get_info(&self) -> Result<ThumbwheelInfo, Hidpp20Error> {
        let p = self.call(FN_GET_INFO, [0; 16]).await?;
        Ok(ThumbwheelInfo {
            resolution: WheelResolution {
                native_res: u16::from_be_bytes([p[0], p[1]]),
                diverted_res: u16::from_be_bytes([p[2], p[3]]),
            },
            default_dir: p[4] & 0x01,
            supports_single_tap: p[5] & CAP_SINGLE_TAP != 0,
        })
    }

    /// Read the wheel's current reporting mode and rotation sign.
    pub async fn get_status(&self) -> Result<ThumbwheelStatus, Hidpp20Error> {
        ThumbwheelStatus::from_payload(&self.call(FN_GET_STATUS, [0; 16]).await?)
    }

    /// Read the wheel's current reporting mode and rotation sign with a
    /// write-through request bounded by `timeout`.
    pub async fn get_status_within(
        &self,
        timeout: Duration,
    ) -> Result<ThumbwheelStatus, Hidpp20Error> {
        ThumbwheelStatus::from_payload(
            &self
                .call_write_through_with_timeout(FN_GET_STATUS, [0; 16], timeout)
                .await?,
        )
    }

    /// Enter diverted reporting; wheel events then arrive on this feature
    /// index instead of moving the native scroll.
    pub async fn divert(&self, direction: WheelDirection) -> Result<(), Hidpp20Error> {
        self.set_reporting(ReportingMode::Diverted, direction).await
    }

    /// Hand the wheel's reporting state back: write `status`, normally
    /// [`status_to_restore`] of the status read before diverting.
    /// `setThumbwheelReporting` always writes the mode and the rotation sign
    /// together, so both come from `status`.
    pub async fn restore(&self, status: ThumbwheelStatus) -> Result<(), Hidpp20Error> {
        self.set_reporting(status.mode, status.direction).await
    }

    /// Write reporting `mode` and rotation `direction` to the `0x2150`
    /// feature, draining the native write before its response deadline.
    pub async fn set_reporting(
        &self,
        mode: ReportingMode,
        direction: WheelDirection,
    ) -> Result<(), Hidpp20Error> {
        self.set_reporting_within(mode, direction, SEND_RESPONSE_TIMEOUT)
            .await
    }

    /// [`Self::set_reporting`] with an explicit response `timeout`.
    pub async fn set_reporting_within(
        &self,
        mode: ReportingMode,
        direction: WheelDirection,
        timeout: Duration,
    ) -> Result<(), Hidpp20Error> {
        let mut params = [0u8; 16];
        params[0] = mode.to_byte();
        params[1] = u8::from(direction == WheelDirection::Inverted);
        self.call_write_through_with_timeout(FN_SET_REPORTING, params, timeout)
            .await?;
        Ok(())
    }
}

/// Rotation sign for diverted wheel reports, relative to the wheel's
/// `default_dir`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelDirection {
    /// Report rotation with the wheel's default sign.
    Default,
    /// Invert the rotation sign.
    Inverted,
}

impl WheelDirection {
    /// Build a [`WheelDirection`] from whether inversion is active.
    #[must_use]
    pub const fn from_inverted(inverted: bool) -> Self {
        if inverted {
            Self::Inverted
        } else {
            Self::Default
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(function_id: u8, software_id: u8, payload: [u8; 16]) -> v20::Message {
        v20::Message::Long(
            v20::MessageHeader {
                device_index: 2,
                feature_index: 6,
                function_id: U4::from_lo(function_id),
                software_id: U4::from_lo(software_id),
            },
            payload,
        )
    }

    #[test]
    fn decodes_rotation_and_tap() {
        let mut p = [0u8; 16];
        p[0..2].copy_from_slice(&(-7i16).to_be_bytes());
        p[4] = 2;
        p[5] = EV_SINGLE_TAP | EV_TOUCH;
        assert_eq!(
            decode_event(&event(0, 0, p), 2, 6),
            Some(ThumbwheelEvent {
                rotation: -7,
                rotation_status: RotationStatus::Active,
                single_tap: true,
                touch: true,
                proxy: false,
            })
        );
    }

    #[test]
    fn decodes_every_rotation_status() {
        let status = |byte| {
            let mut p = [0u8; 16];
            p[4] = byte;
            decode_event(&event(0, 0, p), 2, 6)
                .expect("event")
                .rotation_status
        };
        assert_eq!(status(0), RotationStatus::Inactive);
        assert_eq!(status(1), RotationStatus::Start);
        assert_eq!(status(2), RotationStatus::Active);
        assert_eq!(status(3), RotationStatus::Stop);
        assert_eq!(status(4), RotationStatus::Other(4));
        assert_eq!(
            status(0xff),
            RotationStatus::Other(0xff),
            "an unrecognised value must not read as a settled wheel"
        );
    }

    #[test]
    fn positive_direction_follows_the_device_report() {
        let info = |default_dir| ThumbwheelInfo {
            resolution: WheelResolution::UNKNOWN,
            default_dir,
            supports_single_tap: false,
        };
        assert!(!info(0).positive_is_forward());
        assert!(info(1).positive_is_forward());
    }

    /// The roll's own `Stop` reports no rotation — it is the release — so
    /// rotation alone cannot tell a settled wheel from one that just stopped.
    /// An unrecognised status says neither.
    #[test]
    fn only_an_inactive_report_is_at_rest() {
        assert!(RotationStatus::Inactive.is_at_rest());
        assert!(!RotationStatus::Start.is_at_rest());
        assert!(!RotationStatus::Active.is_at_rest());
        assert!(!RotationStatus::Stop.is_at_rest());
        assert!(!RotationStatus::Other(4).is_at_rest());
        assert!(!RotationStatus::Other(4).leaves_roll_open());
    }

    #[test]
    fn ignores_responses_and_foreign_messages() {
        let p = [0u8; 16];
        // software_id != 0 marks a request response, not an event.
        assert_eq!(decode_event(&event(0, 5, p), 2, 6), None);
        // Wrong feature index.
        assert_eq!(decode_event(&event(0, 0, p), 2, 9), None);
    }

    #[test]
    fn decodes_reporting_status_and_rejects_unknown_modes() {
        let status = |mode, flags| {
            let mut p = [0u8; 16];
            p[0] = mode;
            p[1] = flags;
            ThumbwheelStatus::from_payload(&p)
        };
        assert_eq!(
            status(0, 0b001).unwrap(),
            ThumbwheelStatus {
                mode: ReportingMode::Native,
                direction: WheelDirection::Inverted,
            }
        );
        // touch (bit 1) and proxy (bit 2) do not read as inversion.
        assert_eq!(
            status(1, 0b110).unwrap(),
            ThumbwheelStatus {
                mode: ReportingMode::Diverted,
                direction: WheelDirection::Default,
            }
        );
        assert!(matches!(
            status(2, 0),
            Err(Hidpp20Error::UnsupportedResponse)
        ));
    }

    #[test]
    fn restore_returns_the_status_found_before_diverting() {
        for mode in [ReportingMode::Native, ReportingMode::Diverted] {
            for direction in [WheelDirection::Default, WheelDirection::Inverted] {
                let original = ThumbwheelStatus { mode, direction };
                assert_eq!(status_to_restore(Some(original)), original);
            }
        }
        // Nothing was read, so nothing claims the wheel: native, default sign.
        assert_eq!(
            status_to_restore(None),
            ThumbwheelStatus {
                mode: ReportingMode::Native,
                direction: WheelDirection::Default,
            }
        );
    }

    fn gesture46_report(function_id: u8, software_id: u8, payload: [u8; 16]) -> v20::Message {
        v20::Message::Long(
            v20::MessageHeader {
                device_index: 2,
                feature_index: 13,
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
        assert_eq!(decode_gesture46_step(&right, 2, 13), Some(2));
        assert_eq!(decode_gesture46_step(&left, 2, 13), Some(-2));
    }

    #[test]
    fn roll_markers_and_empty_steps_carry_no_step() {
        let mut start = [0; 16];
        start[0] = 0x11;
        let mut end = [0; 16];
        end[0] = 0x31;
        assert_eq!(
            decode_gesture46_step(&gesture46_report(0, 0, start), 2, 13),
            None
        );
        assert_eq!(
            decode_gesture46_step(&gesture46_report(0, 0, end), 2, 13),
            None
        );
        assert_eq!(
            decode_gesture46_step(&gesture46_report(0, 0, step_payload(0)), 2, 13),
            None
        );
    }

    #[test]
    fn a_gesture46_step_must_come_from_the_wheel_feature_as_an_event() {
        let payload = step_payload(0x02);
        assert_eq!(
            decode_gesture46_step(&gesture46_report(0, 1, payload), 2, 13),
            None
        );
        assert_eq!(
            decode_gesture46_step(&gesture46_report(1, 0, payload), 2, 13),
            None
        );
        assert_eq!(
            decode_gesture46_step(&gesture46_report(0, 0, payload), 3, 13),
            None
        );
        assert_eq!(
            decode_gesture46_step(&gesture46_report(0, 0, payload), 2, 14),
            None
        );
    }
}
