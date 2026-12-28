//! Motion-driven volume adjustment after a held gesture's first committed swipe.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::{Action, GESTURE_SWIPE_THRESHOLD, GestureDirection};

/// How a held volume gesture follows the pointer, set per mouse.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct VolumeDrag {
    /// Keep adjusting volume while the held mouse moves. **On by default.**
    /// Off, a hold changes volume by one step, however far it travels.
    pub enabled: bool,
    /// How much volume one stretch of travel changes.
    pub speed: VolumeDragSpeed,
}

impl Default for VolumeDrag {
    fn default() -> Self {
        Self {
            enabled: true,
            speed: VolumeDragSpeed::default(),
        }
    }
}

impl VolumeDrag {
    /// Whether this is the default, which stays out of `config.toml`.
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// Take over the rest of a hold after `direction` has dispatched its first
    /// volume action. With dragging off the hold is still taken over, but runs
    /// no further step, so chained swipes cannot repeat it. `None` for clicks
    /// and non-volume bindings.
    #[must_use]
    pub fn begin(
        self,
        direction: GestureDirection,
        bindings: &BTreeMap<GestureDirection, Action>,
    ) -> Option<VolumeGesture> {
        let gesture = VolumeGesture::begin(direction, bindings, self.speed)?;
        Some(if self.enabled {
            gesture
        } else {
            VolumeGesture {
                negative: None,
                positive: None,
                ..gesture
            }
        })
    }
}

/// The travel one volume step takes in a held volume gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VolumeDragSpeed {
    /// Twice the travel of [`Normal`](Self::Normal) per step.
    Slow,
    /// One step per swipe threshold.
    #[default]
    Normal,
    /// Half the travel of [`Normal`](Self::Normal) per step.
    Fast,
}

impl VolumeDragSpeed {
    /// Every speed, slowest first.
    pub const ALL: [Self; 3] = [Self::Slow, Self::Normal, Self::Fast];

    /// Raw travel units per volume step.
    fn step_distance(self) -> i32 {
        match self {
            Self::Slow => GESTURE_SWIPE_THRESHOLD * 2,
            Self::Normal => GESTURE_SWIPE_THRESHOLD,
            Self::Fast => GESTURE_SWIPE_THRESHOLD / 2,
        }
    }
}

#[derive(Debug)]
enum Axis {
    Horizontal,
    Vertical,
}

/// A volume binding, kept small because a hold carries two on the hook path.
#[derive(Clone, Copy, Debug)]
enum VolumeStep {
    Up,
    Down,
}

impl VolumeStep {
    fn from_binding(action: Option<&Action>) -> Option<Self> {
        match action? {
            Action::VolumeUp => Some(Self::Up),
            Action::VolumeDown => Some(Self::Down),
            _ => None,
        }
    }

    fn action(self) -> Action {
        match self {
            Self::Up => Action::VolumeUp,
            Self::Down => Action::VolumeDown,
        }
    }
}

/// Additional volume steps during an already-committed gesture hold.
///
/// The first swipe remains owned by [`super::SwipeAccumulator`]. This state is
/// created only for a volume binding; ordinary gestures therefore stay one-shot.
/// It owns the two volume bindings for that hold, so neither a reversal nor a
/// later binding change can repeat a desktop, shortcut, or other unrelated action.
#[derive(Debug)]
pub struct VolumeGesture {
    axis: Axis,
    negative: Option<VolumeStep>,
    positive: Option<VolumeStep>,
    remainder: i32,
    speed: VolumeDragSpeed,
}

impl VolumeGesture {
    fn begin(
        direction: GestureDirection,
        bindings: &BTreeMap<GestureDirection, Action>,
        speed: VolumeDragSpeed,
    ) -> Option<Self> {
        VolumeStep::from_binding(bindings.get(&direction))?;
        let (axis, negative, positive) = match direction {
            GestureDirection::Up | GestureDirection::Down => {
                (Axis::Vertical, GestureDirection::Up, GestureDirection::Down)
            }
            GestureDirection::Left | GestureDirection::Right => (
                Axis::Horizontal,
                GestureDirection::Left,
                GestureDirection::Right,
            ),
            GestureDirection::Click => return None,
        };
        Some(Self {
            axis,
            negative: VolumeStep::from_binding(bindings.get(&negative)),
            positive: VolumeStep::from_binding(bindings.get(&positive)),
            remainder: 0,
            speed,
        })
    }

    /// Convert new motion into bounded volume steps, without any timer or
    /// stationary repeat. Reversing direction discards the old fractional step,
    /// so the mouse need not return to its original position to reverse volume.
    /// At most 16 steps are emitted per sample; excess travel is discarded rather
    /// than queued for a later stationary sample.
    pub fn advance(&mut self, dx: i32, dy: i32) -> Option<(Action, u8)> {
        let delta = match self.axis {
            Axis::Horizontal => dx,
            Axis::Vertical => dy,
        };
        if delta == 0 {
            return None;
        }
        if self.remainder.signum() != delta.signum() {
            self.remainder = 0;
        }
        self.remainder = self.remainder.saturating_add(delta);
        let distance = self.speed.step_distance();
        let steps = self.remainder.unsigned_abs() / distance.cast_unsigned();
        self.remainder %= distance;
        let step = if delta < 0 {
            self.negative
        } else {
            self.positive
        }?;
        // Clamp before the conversion; the fallback cannot be reached.
        let steps = u8::try_from(steps.min(16)).unwrap_or(16);
        (steps != 0).then(|| (step.action(), steps))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bindings() -> BTreeMap<GestureDirection, Action> {
        BTreeMap::from([
            (GestureDirection::Up, Action::VolumeUp),
            (GestureDirection::Down, Action::VolumeDown),
            (GestureDirection::Left, Action::None),
            (GestureDirection::Right, Action::None),
            (GestureDirection::Click, Action::PreviousDesktop),
        ])
    }

    fn begin(
        direction: GestureDirection,
        bindings: &BTreeMap<GestureDirection, Action>,
    ) -> Option<VolumeGesture> {
        VolumeDrag::default().begin(direction, bindings)
    }

    #[test]
    fn speed_sets_the_travel_per_step_and_off_adds_no_step() {
        for (speed, steps) in [
            (VolumeDragSpeed::Slow, 1),
            (VolumeDragSpeed::Normal, 2),
            (VolumeDragSpeed::Fast, 4),
        ] {
            let drag = VolumeDrag {
                enabled: true,
                speed,
            };
            let mut gesture = drag.begin(GestureDirection::Up, &bindings()).unwrap();
            assert_eq!(gesture.advance(0, -100), Some((Action::VolumeUp, steps)));
            let off = VolumeDrag {
                enabled: false,
                speed,
            };
            let mut held = off.begin(GestureDirection::Up, &bindings()).unwrap();
            assert_eq!(held.advance(0, -1000), None);
            assert_eq!(held.advance(0, 1000), None);
        }
    }

    #[test]
    fn motion_accumulates_steps_and_reverses_without_returning_to_origin() {
        let mut gesture = begin(GestureDirection::Up, &bindings()).unwrap();
        assert_eq!(gesture.advance(0, -24), None);
        assert_eq!(gesture.advance(0, -27), Some((Action::VolumeUp, 1)));
        assert_eq!(gesture.advance(0, -100), Some((Action::VolumeUp, 2)));
        assert_eq!(gesture.advance(0, 49), None);
        assert_eq!(gesture.advance(0, 1), Some((Action::VolumeDown, 1)));
        assert_eq!(gesture.advance(0, -50), Some((Action::VolumeUp, 1)));
    }

    #[test]
    fn stationary_or_cross_axis_motion_never_repeats() {
        let mut gesture = begin(GestureDirection::Up, &bindings()).unwrap();
        assert_eq!(gesture.advance(0, -49), None);
        assert_eq!(gesture.advance(1000, 0), None);
        assert_eq!(gesture.advance(-1000, 0), None);
        assert_eq!(gesture.advance(0, 0), None);
    }

    #[test]
    fn only_volume_actions_can_start_or_continue() {
        let mut map = bindings();
        for direction in [
            GestureDirection::Left,
            GestureDirection::Right,
            GestureDirection::Click,
        ] {
            assert!(begin(direction, &map).is_none());
        }
        map.insert(GestureDirection::Down, Action::NextDesktop);
        let mut gesture = begin(GestureDirection::Up, &map).unwrap();
        assert_eq!(gesture.advance(0, 100), None);
        assert_eq!(gesture.advance(0, -50), Some((Action::VolumeUp, 1)));
        assert!(begin(GestureDirection::Down, &map).is_none());
    }

    #[test]
    fn extreme_samples_are_bounded_and_leave_no_stationary_backlog() {
        let mut gesture = begin(GestureDirection::Down, &bindings()).unwrap();
        assert_eq!(gesture.advance(0, i32::MAX), Some((Action::VolumeDown, 16)));
        assert_eq!(gesture.advance(0, 0), None);
        assert_eq!(gesture.advance(0, i32::MIN), Some((Action::VolumeUp, 16)));
        assert_eq!(gesture.advance(0, 0), None);
    }
}
