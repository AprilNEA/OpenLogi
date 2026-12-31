//! Domain types and payload parsers for `ExtendedAdjustableDpi` (`0x2202`).

use num_enum::{IntoPrimitive, TryFromPrimitive};

use crate::protocol::v20::{ErrorType, Hidpp20Error};

/// The axis a DPI value or calibration applies to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum DpiDirection {
    /// Horizontal (X) axis.
    X = 0,
    /// Vertical (Y) axis.
    Y = 1,
}

/// The height above the surface at which the sensor stops tracking motion.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum Lod {
    /// Lift-off distance control is not supported.
    NotSupported = 0,
    /// Low lift-off distance.
    Low = 1,
    /// Medium lift-off distance.
    Medium = 2,
    /// High lift-off distance.
    High = 3,
}

/// How the device holds the DPI status LED.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum LedHoldType {
    /// Turn the LED off once a device-defined timeout elapses.
    TimerBased = 0,
    /// Turn the LED off once a device-defined event completes (e.g. releasing a
    /// DPI-shift button).
    EventBased = 1,
    /// Turn the LED on under software control.
    SwControlOn = 2,
    /// Turn the LED off under software control.
    SwControlOff = 3,
}

/// Where a DPI calibration is computed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, IntoPrimitive, TryFromPrimitive)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
#[repr(u8)]
pub enum CalibrationType {
    /// Calibration is computed by the sensor firmware / hardware.
    Hardware = 0,
    /// Calibration is computed by host software.
    Software = 1,
}

bitflags::bitflags! {
    /// Per-sensor capabilities, from `getSensorCapabilities`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    #[cfg_attr(feature = "serde", derive(serde::Serialize))]
    pub struct SensorCapabilities: u8 {
        /// The sensor supports an independent Y-axis DPI.
        const DPI_Y = 1 << 0;
        /// The sensor supports lift-off distance control.
        const LOD = 1 << 1;
        /// The sensor supports DPI calibration.
        const CALIBRATION = 1 << 2;
        /// The sensor supports DPI profiles.
        const PROFILE = 1 << 3;
    }
}

/// A sensor's capabilities and DPI-level count.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct SensorCapabilitiesInfo {
    /// Index of the sensor the capabilities belong to.
    pub sensor_index: u8,
    /// Number of selectable DPI levels, or `0` if the device does not manage them.
    pub dpi_level_count: u8,
    /// Supported capabilities.
    pub capabilities: SensorCapabilities,
}

/// A stepped range's endpoints are inclusive and adjacent ranges may share an
/// endpoint (the device reports the high value of one range as the low value of
/// the next).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum DpiRange {
    /// A single selectable DPI value.
    Fixed(u16),
    /// Selectable DPI values from `from` to `to` in increments of `step`.
    Stepped {
        /// Lowest selectable DPI in the range (inclusive).
        from: u16,
        /// Highest selectable DPI in the range (inclusive).
        to: u16,
        /// DPI increment between adjacent selectable values.
        step: u16,
    },
}

impl DpiRange {
    /// Expands fixed values and inclusive stepped ranges in their reported order.
    /// Adjacent ranges may repeat a shared endpoint.
    /// A zero step or descending range is an unsupported response.
    pub fn expand(ranges: &[Self]) -> Result<Vec<u16>, Hidpp20Error> {
        let mut values = Vec::new();
        for &range in ranges {
            match range {
                Self::Fixed(value) => values.push(value),
                Self::Stepped { from, to, step } => {
                    if step == 0 || to < from {
                        return Err(Hidpp20Error::UnsupportedResponse);
                    }
                    values.extend((from..to).step_by(usize::from(step)));
                    values.push(to);
                }
            }
        }
        Ok(values)
    }
}

/// Current and default DPI parameters of a sensor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct DpiParameters {
    /// Index of the sensor.
    pub sensor_index: u8,
    /// Current X-axis DPI.
    pub dpi_x: u16,
    /// Default X-axis DPI.
    pub default_dpi_x: u16,
    /// Current Y-axis DPI, or `0` when unsupported.
    pub dpi_y: u16,
    /// Default Y-axis DPI, or `0` when unsupported.
    pub default_dpi_y: u16,
    /// Current lift-off distance.
    pub lod: Lod,
}

/// DPI parameters to apply with `setSensorDpiParameters`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct SetDpiParameters {
    /// New X-axis DPI (`1..=57343`).
    pub dpi_x: u16,
    /// New Y-axis DPI (`1..=57343`), or `0` without an independent Y axis.
    pub dpi_y: u16,
    /// New lift-off distance.
    pub lod: Lod,
}

impl SetDpiParameters {
    /// A value whose capability the sensor does not advertise goes out as the
    /// wire zero the spec requires. The capability bits decide this, not the
    /// values a `getSensorDpiParameters` read happened to return.
    #[must_use]
    pub fn for_sensor(capabilities: SensorCapabilities, dpi_x: u16, dpi_y: u16, lod: Lod) -> Self {
        Self {
            dpi_x,
            dpi_y: if capabilities.contains(SensorCapabilities::DPI_Y) {
                dpi_y
            } else {
                0
            },
            lod: if capabilities.contains(SensorCapabilities::LOD) {
                lod
            } else {
                Lod::NotSupported
            },
        }
    }
}

/// Parameters for `showSensorDpiStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct ShowDpiStatus {
    /// DPI level to display (`1..=dpi_level_count`).
    pub dpi_level: u8,
    /// How the device holds the DPI status LED.
    pub led_hold_type: LedHoldType,
    /// HID button number that initiated the DPI change (starts at `1`).
    pub button_num: u8,
}

/// Calibration reference information, from `getDpiCalibrationInfo`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct DpiCalibrationInfo {
    /// Index of the sensor.
    pub sensor_index: u8,
    /// Device width in millimetres.
    pub mouse_width: u8,
    /// Device length in millimetres.
    pub mouse_length: u16,
    /// X-axis DPI configured for calibration.
    pub calib_dpi_x: u16,
    /// Y-axis DPI configured for calibration, or `0` when unsupported.
    pub calib_dpi_y: u16,
}

/// Parameters for `startDpiCalibration`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct StartDpiCalibration {
    /// Axis to calibrate.
    pub direction: DpiDirection,
    /// Expected pixel count, ignored for [`CalibrationType::Software`].
    pub expected_count: u16,
    /// Where the calibration is computed.
    pub calib_type: CalibrationType,
    /// Timeout in seconds for the calibration to start (`<= 60`).
    pub start_timeout: u8,
    /// Timeout in seconds for the hardware calibration process (`<= 60`).
    pub hw_process_timeout: u8,
    /// Timeout in seconds for the software calibration process (`<= 60`).
    pub sw_process_timeout: u8,
}

/// A DPI calibration correction to apply with `setDpiCalibration`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub enum DpiCalibrationCorrection {
    /// Scale the sensor resolution by `(1024 + value) / 1024`. Valid values are
    /// `-1023..=1023`; `0` reverts to the out-of-box setting, like
    /// [`DpiCalibrationCorrection::RevertToOob`].
    Adjust(i16),
    /// Revert to the out-of-box (OOB) profile setting (wire value `0x0000`).
    RevertToOob,
    /// Revert to the current profile's setting (wire value `0x8000`).
    RevertToProfile,
}

impl DpiCalibrationCorrection {
    pub(super) fn to_wire(self) -> Result<i16, Hidpp20Error> {
        match self {
            DpiCalibrationCorrection::RevertToProfile => Ok(i16::MIN),
            DpiCalibrationCorrection::RevertToOob => Ok(0),
            DpiCalibrationCorrection::Adjust(value) => {
                // `i16::MIN` is the `0x8000` "revert to profile" sentinel, not a
                // correction; an out-of-range adjustment would silently collide
                // with it instead of eliciting the device's `INVALID_ARGUMENT`.
                if !(-1023..=1023).contains(&value) {
                    return Err(Hidpp20Error::Feature(ErrorType::InvalidArgument));
                }
                Ok(value)
            }
        }
    }
}

/// Marks a "hyphen" (range step) word; values at or above `0xe000` are not
/// literal DPI values.
const HYPHEN_TAG: u16 = 0b111 << 13;

/// `None` means that another `getSensorDpiRanges` page is required.
pub(super) fn terminated_word_len(stream: &[u8]) -> Option<usize> {
    let mut offset = 0;
    while offset + 1 < stream.len() {
        if u16::from_be_bytes([stream[offset], stream[offset + 1]]) == 0 {
            return Some(offset);
        }
        offset += 2;
    }
    None
}

/// Each range is encoded as big-endian 16-bit words where the top three bits
/// select the meaning: `0b000..=0b110` tags a literal DPI value and `0b111`
/// tags a "hyphen" carrying the step of the range whose endpoints are the
/// surrounding literal values.
pub(super) fn parse_dpi_ranges(stream: &[u8]) -> Result<Vec<DpiRange>, Hidpp20Error> {
    let len = terminated_word_len(stream).ok_or(Hidpp20Error::UnsupportedResponse)?;
    parse_range_words(&stream[..len])
}

/// Shared x2201/x2202 hyphen grammar. Only x2202 pagination requires a
/// terminator; x2201 also permits a full response without one.
pub(crate) fn parse_range_words(stream: &[u8]) -> Result<Vec<DpiRange>, Hidpp20Error> {
    let len = terminated_word_len(stream).unwrap_or(stream.len() & !1);
    let word = |offset: usize| u16::from_be_bytes([stream[offset], stream[offset + 1]]);

    let mut ranges = Vec::new();
    // A literal already emitted as a range endpoint must not also be emitted as
    // a standalone fixed value.
    let mut pending: Option<u16> = None;
    let mut pending_is_range_end = false;
    let mut offset = 0;

    while offset < len {
        let value = word(offset);
        if value >= HYPHEN_TAG {
            let step = value & !HYPHEN_TAG;
            let from = pending.ok_or(Hidpp20Error::UnsupportedResponse)?;
            if step == 0 || offset + 3 >= len {
                return Err(Hidpp20Error::UnsupportedResponse);
            }
            let to = word(offset + 2);
            if to >= HYPHEN_TAG || to < from {
                return Err(Hidpp20Error::UnsupportedResponse);
            }
            ranges.push(DpiRange::Stepped { from, to, step });
            pending = Some(to);
            pending_is_range_end = true;
            offset += 4;
        } else {
            if let Some(previous) = pending
                && !pending_is_range_end
            {
                ranges.push(DpiRange::Fixed(previous));
            }
            pending = Some(value);
            pending_is_range_end = false;
            offset += 2;
        }
    }

    if let Some(previous) = pending
        && !pending_is_range_end
    {
        ranges.push(DpiRange::Fixed(previous));
    }

    if ranges.is_empty() {
        return Err(Hidpp20Error::UnsupportedResponse);
    }
    Ok(ranges)
}

pub(super) fn parse_dpi_list(bytes: &[u8]) -> Vec<u16> {
    let mut values = Vec::new();
    let mut offset = 0;
    while offset + 1 < bytes.len() {
        let value = u16::from_be_bytes([bytes[offset], bytes[offset + 1]]);
        if value == 0 {
            break;
        }
        values.push(value);
        offset += 2;
    }
    values
}

pub(super) fn parse_lod_list(bytes: &[u8], count: usize) -> Result<Vec<Lod>, Hidpp20Error> {
    if count > bytes.len() {
        return Err(Hidpp20Error::UnsupportedResponse);
    }
    bytes[..count]
        .iter()
        .map(|&raw| Lod::try_from(raw).map_err(|_| Hidpp20Error::UnsupportedResponse))
        .collect()
}
