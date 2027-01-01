use std::str::FromStr;

use thiserror::Error;

/// One adjustable camera control, mapped to a UVC selector by each backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraControl {
    Zoom,
    Pan,
    Tilt,
    Focus,
    Exposure,
    PowerLineFrequency,
    LowLightCompensation,
    Brightness,
    Contrast,
    Saturation,
    Sharpness,
    Gain,
    BacklightCompensation,
    WhiteBalance,
    Tint,
}

impl CameraControl {
    /// In the order the UI lists them (lens first, then image).
    pub const ALL: [Self; 15] = [
        Self::Zoom,
        Self::Pan,
        Self::Tilt,
        Self::Focus,
        Self::Exposure,
        Self::PowerLineFrequency,
        Self::LowLightCompensation,
        Self::Brightness,
        Self::Contrast,
        Self::Saturation,
        Self::Sharpness,
        Self::Gain,
        Self::BacklightCompensation,
        Self::WhiteBalance,
        Self::Tint,
    ];

    /// Stable identifier used for config persistence and the CLI.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Zoom => "zoom",
            Self::Pan => "pan",
            Self::Tilt => "tilt",
            Self::Focus => "focus",
            Self::Exposure => "exposure",
            Self::PowerLineFrequency => "power_line_frequency",
            Self::LowLightCompensation => "low_light_compensation",
            Self::Brightness => "brightness",
            Self::Contrast => "contrast",
            Self::Saturation => "saturation",
            Self::Sharpness => "sharpness",
            Self::Gain => "gain",
            Self::BacklightCompensation => "backlight_compensation",
            Self::WhiteBalance => "white_balance",
            Self::Tint => "tint",
        }
    }

    /// The auto-mode toggle that gates this control, if the device has one.
    #[must_use]
    pub fn auto_toggle(self) -> Option<AutoToggle> {
        match self {
            Self::Focus => Some(AutoToggle::Focus),
            Self::Exposure => Some(AutoToggle::Exposure),
            Self::WhiteBalance => Some(AutoToggle::WhiteBalance),
            _ => None,
        }
    }

    /// When `true`, the batch that applies `autos` must not write this control's
    /// manual value: the camera rejects a manual write to a control its auto mode
    /// owns. A batch that switches the auto on *and* carries the gated value — a
    /// reset to defaults, or a profile that engages every auto mode — would fail on
    /// that value, and the caller would discard the whole batch. The toggle
    /// expresses the intent; the manual value is redundant. Switching the auto
    /// *off* is exactly when the value must be written, so that stays writable.
    #[must_use]
    pub fn handed_to_auto(self, autos: &[(AutoToggle, bool)]) -> bool {
        self.auto_toggle()
            .is_some_and(|gate| autos.contains(&(gate, true)))
    }
}

impl FromStr for CameraControl {
    type Err = ControlError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|control| control.name().eq_ignore_ascii_case(name))
            .ok_or(ControlError::Unsupported)
    }
}

/// An auto-mode toggle paired with a manual control (focus / exposure / white
/// balance).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoToggle {
    Focus,
    Exposure,
    WhiteBalance,
}

impl AutoToggle {
    /// Every toggle, matching [`CameraControl::auto_toggle`] pairs.
    pub const ALL: [Self; 3] = [Self::Focus, Self::Exposure, Self::WhiteBalance];

    /// Stable identifier used for config persistence and the CLI.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Self::Focus => "focus_auto",
            Self::Exposure => "exposure_auto",
            Self::WhiteBalance => "white_balance_auto",
        }
    }
}

impl FromStr for AutoToggle {
    type Err = ControlError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|toggle| toggle.name().eq_ignore_ascii_case(name))
            .ok_or(ControlError::Unsupported)
    }
}

/// One auto toggle's live and default state, read from the device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AutoState {
    pub current: bool,
    pub default: bool,
}

/// Read in a single device-open.
#[derive(Debug, Clone, Default)]
pub struct CameraState {
    pub controls: Vec<(CameraControl, ControlRange)>,
    pub autos: Vec<(AutoToggle, AutoState)>,
}

/// The device's reported range and current value for a control.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlRange {
    min: i32,
    max: i32,
    pub default: i32,
    pub current: i32,
    /// Bit `n` is set when discrete value `n` is supported. `None` means every
    /// value in the range is available.
    pub value_mask: Option<u32>,
}

impl ControlRange {
    /// Sort the driver's bounds without changing its default, current value,
    /// or supported discrete values.
    #[must_use]
    pub fn new(
        bounds: std::ops::RangeInclusive<i32>,
        default: i32,
        current: i32,
        value_mask: Option<u32>,
    ) -> Self {
        let (first, last) = bounds.into_inner();
        Self {
            min: first.min(last),
            max: first.max(last),
            default,
            current,
            value_mask,
        }
    }

    /// The lower bound, including when the driver reported reversed bounds.
    #[must_use]
    pub const fn min(self) -> i32 {
        self.min
    }

    /// The upper bound, including when the driver reported reversed bounds.
    #[must_use]
    pub const fn max(self) -> i32 {
        self.max
    }

    /// Whether the device reports `value` as supported.
    #[must_use]
    pub fn supports(self, value: i32) -> bool {
        if !(self.min..=self.max).contains(&value) {
            return false;
        }
        self.value_mask.is_none_or(|mask| {
            u32::try_from(value)
                .ok()
                .filter(|value| *value < u32::BITS)
                .is_some_and(|value| mask & (1 << value) != 0)
        })
    }
}

/// Why a UVC control operation failed.
#[derive(Debug, Clone, Error)]
pub enum ControlError {
    /// Also when the camera exposes no controllable unit.
    #[error("no matching UVC device")]
    NotFound,
    /// The camera's unique id didn't resolve to a USB location and more than one
    /// Logitech camera is attached, so a write could hit the wrong device. Fails
    /// closed instead of guessing.
    #[error("camera could not be uniquely identified")]
    Ambiguous,
    /// Also when the platform has no UVC control backend at all.
    #[error("camera does not support that control")]
    Unsupported,
    /// A platform API call failed (open, bind, or the control transfer).
    #[error("platform error: {0}")]
    Io(String),
}

/// Attempt every planned write, retaining the first failure.
#[cfg(any(test, target_os = "macos", target_os = "windows"))]
pub(crate) fn run_batch(
    writes: impl IntoIterator<Item = Result<(), ControlError>>,
) -> Option<ControlError> {
    let mut first_error = None;
    for result in writes {
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    first_error
}

#[cfg(test)]
mod tests {
    use super::{AutoToggle, CameraControl, ControlRange};

    #[test]
    fn a_batch_attempts_every_write_and_reports_the_first_failure() {
        let mut attempted = Vec::new();
        let error = super::run_batch((0..3).map(|index| {
            attempted.push(index);
            match index {
                0 => Err(super::ControlError::Unsupported),
                1 => Ok(()),
                _ => Err(super::ControlError::NotFound),
            }
        }));
        assert_eq!(attempted, [0, 1, 2]);
        assert!(matches!(error, Some(super::ControlError::Unsupported)));
    }

    #[test]
    fn discrete_range_rejects_missing_values() {
        let range = ControlRange::new(0..=3, 1, 1, Some((1 << 1) | (1 << 3)));

        assert!(range.supports(1));
        assert!(!range.supports(2));
        assert!(range.supports(3));
    }

    #[test]
    fn reversed_driver_bounds_accept_the_same_values() {
        for (first, last) in [(21, -7), (-7, 21)] {
            let range = ControlRange::new(first..=last, 4, 9, None);
            assert_eq!((range.min(), range.max()), (-7, 21));
            assert_eq!((range.default, range.current), (4, 9));
            for value in [-7, 3, 21] {
                assert!(range.supports(value), "{value} is within the driver bounds");
            }
            for value in [-8, 22] {
                assert!(!range.supports(value));
            }
        }
    }

    #[test]
    fn a_control_handed_to_auto_is_skipped() {
        let autos = [(AutoToggle::Exposure, true)];
        assert!(CameraControl::Exposure.handed_to_auto(&autos));
        assert!(!CameraControl::Zoom.handed_to_auto(&autos));
        assert!(!CameraControl::Focus.handed_to_auto(&autos));
    }

    #[test]
    fn a_control_taken_off_auto_still_applies() {
        let autos = [(AutoToggle::Focus, false)];
        assert!(!CameraControl::Focus.handed_to_auto(&autos));
    }

    #[test]
    fn an_unmentioned_toggle_leaves_its_control_writable() {
        assert!(!CameraControl::WhiteBalance.handed_to_auto(&[]));
    }

    #[test]
    fn a_reset_that_engages_every_auto_writes_only_the_ungated_values() {
        // The controls panel's reset (and the built-in profiles) switch every
        // auto mode on in the same batch as a value for every control. Only
        // the three auto-owned values drop out; everything else still lands.
        let autos = AutoToggle::ALL.map(|toggle| (toggle, true));
        for control in CameraControl::ALL {
            let gated = matches!(
                control,
                CameraControl::Focus | CameraControl::Exposure | CameraControl::WhiteBalance
            );
            assert_eq!(control.handed_to_auto(&autos), gated, "{control:?}");
        }
    }
}
