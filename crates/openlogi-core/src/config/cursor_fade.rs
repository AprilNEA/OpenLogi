//! How pointer motion fades back in after a gesture.

use serde::{Deserialize, Serialize};

/// After a gesture the cursor starts slow and speeds up to full, so a hand
/// still moving as the gesture ends does not throw the cursor across the
/// screen. [`Self::clamped`] enforces [`Self::RANGES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CursorFade {
    /// How long the fade lasts, in milliseconds; 0 turns it off.
    pub duration_ms: u16,
    /// Cursor speed when the fade begins, in percent of its normal speed.
    pub start_percent: u16,
    /// How the speed rises from the start speed to normal.
    pub easing: FadeEasing,
}

/// The CSS timing functions, applied to the cursor's speed over the fade.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FadeEasing {
    /// Even: the speed rises at a constant rate.
    Linear,
    /// CSS `ease`: quick at first, then settles.
    #[default]
    Ease,
    /// CSS `ease-in`: stays slow, then catches up.
    EaseIn,
    /// CSS `ease-out`: rises fast, then settles.
    EaseOut,
    /// CSS `ease-in-out`: slow at both ends.
    EaseInOut,
}

impl FadeEasing {
    /// Every easing, in the order a picker shows them.
    pub const ALL: [Self; 5] = [
        Self::Linear,
        Self::Ease,
        Self::EaseIn,
        Self::EaseOut,
        Self::EaseInOut,
    ];

    /// The CSS `cubic-bezier(x1, y1, x2, y2)` control points.
    const fn control_points(self) -> [f64; 4] {
        match self {
            Self::Linear => [0.0, 0.0, 1.0, 1.0],
            Self::Ease => [0.25, 0.1, 0.25, 1.0],
            Self::EaseIn => [0.42, 0.0, 1.0, 1.0],
            Self::EaseOut => [0.0, 0.0, 0.58, 1.0],
            Self::EaseInOut => [0.42, 0.0, 0.58, 1.0],
        }
    }

    /// Progress from 0.0 to 1.0 at time `x` (0.0 to 1.0), as CSS computes it.
    #[must_use]
    pub fn progress(self, x: f64) -> f64 {
        let [x1, y1, x2, y2] = self.control_points();
        let x = x.clamp(0.0, 1.0);
        // One coordinate of the curve at parameter `t`; ends at (0,0) and (1,1).
        let bezier = |t: f64, p1: f64, p2: f64| {
            let u = 1.0 - t;
            3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
        };
        // x(t) rises monotonically for every CSS curve, so bisection finds
        // the parameter whose x is `x`.
        let (mut low, mut high) = (0.0, 1.0);
        for _ in 0..40 {
            let mid = f64::midpoint(low, high);
            if bezier(mid, x1, x2) < x {
                low = mid;
            } else {
                high = mid;
            }
        }
        bezier(f64::midpoint(low, high), y1, y2)
    }
}

impl CursorFade {
    /// Inclusive `(min, max)` of the numeric fields, in declaration order.
    pub const RANGES: [(u16, u16); 2] = [(0, 1000), (0, 100)];

    /// This fade with every field forced into its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let [duration, start] = Self::RANGES;
        let fit = |value: u16, (min, max): (u16, u16)| value.clamp(min, max);
        Self {
            duration_ms: fit(self.duration_ms, duration),
            start_percent: fit(self.start_percent, start),
            easing: self.easing,
        }
    }

    /// Cursor speed, from 0.0 to 1.0 of normal, `elapsed_ms` into the fade.
    #[must_use]
    pub fn speed_at(self, elapsed_ms: u64) -> f64 {
        let fade = self.clamped();
        if elapsed_ms >= u64::from(fade.duration_ms) {
            return 1.0;
        }
        #[expect(clippy::cast_precision_loss, reason = "under a second of milliseconds")]
        let t = elapsed_ms as f64 / f64::from(fade.duration_ms);
        let start = f64::from(fade.start_percent) / 100.0;
        start + (1.0 - start) * fade.easing.progress(t)
    }
}

impl Default for CursorFade {
    fn default() -> Self {
        Self {
            duration_ms: 1000,
            start_percent: 2,
            easing: FadeEasing::default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn the_easings_match_css() {
        for easing in FadeEasing::ALL {
            assert!(close(easing.progress(0.0), 0.0), "{easing:?} starts at 0");
            assert!(close(easing.progress(1.0), 1.0), "{easing:?} ends at 1");
        }
        assert!(close(FadeEasing::Linear.progress(0.5), 0.5));
        assert!(close(FadeEasing::EaseInOut.progress(0.5), 0.5));
        // Reference values of the CSS curves at the midpoint.
        assert!(close(FadeEasing::EaseIn.progress(0.5), 0.3153));
        assert!(close(FadeEasing::EaseOut.progress(0.5), 0.6847));
        assert!(close(FadeEasing::Ease.progress(0.5), 0.8024));
    }

    #[test]
    fn the_cursor_speeds_up_from_the_start_speed_to_full() {
        let fade = CursorFade {
            duration_ms: 200,
            start_percent: 20,
            easing: FadeEasing::Linear,
        };
        assert!(close(fade.speed_at(0), 0.2));
        assert!(close(fade.speed_at(100), 0.6));
        assert!(close(fade.speed_at(200), 1.0));
        assert!(close(fade.speed_at(5_000), 1.0));
        // Ease-in stays slower than linear early on.
        let eased = CursorFade {
            easing: FadeEasing::EaseIn,
            ..fade
        };
        assert!(eased.speed_at(100) < fade.speed_at(100));
        // Off: full speed at once.
        let off = CursorFade {
            duration_ms: 0,
            ..fade
        };
        assert!(close(off.speed_at(0), 1.0));
    }

    #[test]
    fn defaults_are_in_range_and_wild_values_are_clamped() {
        assert_eq!(CursorFade::default(), CursorFade::default().clamped());
        let wild = CursorFade {
            duration_ms: u16::MAX,
            start_percent: u16::MAX,
            easing: FadeEasing::Ease,
        }
        .clamped();
        assert_eq!((wild.duration_ms, wild.start_percent), (1000, 100));
    }

    #[test]
    fn easing_is_written_as_its_css_name() {
        let fade: CursorFade = toml::from_str(r#"easing = "ease_in_out""#).unwrap();
        assert_eq!(fade.easing, FadeEasing::EaseInOut);
        assert_eq!(fade.duration_ms, CursorFade::default().duration_ms);
    }
}
