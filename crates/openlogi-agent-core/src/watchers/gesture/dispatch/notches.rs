//! Whole notches for [`crate::wheel_zoom`] from a diverted main wheel, whose
//! high-resolution reports each carry only part of a notch.

use std::num::NonZeroU8;

/// One capture session's progress towards the next whole notch.
#[derive(Debug, Default)]
pub(super) struct NotchCounter {
    /// Wheel units moved towards the next notch, signed like the report.
    residue: i32,
}

impl NotchCounter {
    /// Add one report of `delta` units, `per_notch` units to a notch, and
    /// return the whole notches it completes, signed like `delta`. Reversing
    /// mid-notch starts the new direction from zero.
    pub(super) fn add(&mut self, delta: i16, per_notch: NonZeroU8) -> i32 {
        let delta = i32::from(delta);
        if delta.signum() == -self.residue.signum() {
            self.residue = 0;
        }
        self.residue += delta;
        let per_notch = i32::from(per_notch.get());
        let notches = self.residue / per_notch;
        self.residue %= per_notch;
        notches
    }

    /// Forget a partial notch: the wheel scrolled in between.
    pub(super) fn reset(&mut self) {
        self.residue = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: NonZeroU8 = NonZeroU8::MIN;

    fn eight() -> NonZeroU8 {
        NonZeroU8::new(8).unwrap()
    }

    #[test]
    fn each_low_resolution_unit_is_a_notch() {
        let mut notches = NotchCounter::default();
        assert_eq!(notches.add(1, ONE), 1);
        assert_eq!(notches.add(3, ONE), 3);
        assert_eq!(notches.add(-1, ONE), -1);
    }

    #[test]
    fn high_resolution_units_add_up_to_whole_notches() {
        let mut notches = NotchCounter::default();
        assert_eq!(notches.add(3, eight()), 0);
        assert_eq!(notches.add(3, eight()), 0);
        assert_eq!(notches.add(3, eight()), 1);
        assert_eq!(notches.add(15, eight()), 2);
    }

    #[test]
    fn reversing_mid_notch_restarts_from_zero() {
        let mut notches = NotchCounter::default();
        assert_eq!(notches.add(7, eight()), 0);
        assert_eq!(notches.add(-7, eight()), 0);
        assert_eq!(notches.add(-1, eight()), -1);
    }

    #[test]
    fn a_reset_forgets_the_partial_notch() {
        let mut notches = NotchCounter::default();
        assert_eq!(notches.add(5, eight()), 0);
        notches.reset();
        assert_eq!(notches.add(5, eight()), 0);
    }
}
