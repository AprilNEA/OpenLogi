//! Speeds and thresholds of the gesture-driven Spaces / Mission Control pan.

use serde::{Deserialize, Serialize};

/// Tuning for the pointer-following Dock pan. Whole numbers, so settings compare
/// and serialize exactly; [`Self::clamped`] enforces [`Self::RANGES`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PanTuning {
    /// Spaces travel per unit of hand travel, in percent; 100 is one Space per
    /// screen width.
    pub follow_percent: u16,
    /// The same for the Mission Control (vertical) pan.
    pub mission_follow_percent: u16,
    /// Gap between Spaces while switching, in points.
    pub space_gap: u16,
    /// Pan distance, in percent of one Space, past which releasing switches.
    pub commit_distance_percent: u16,
    /// Per-frame progress, in thousandths, above which a release is a flick.
    pub flick_threshold_permille: u16,
    /// Settle speed after a switch, 1 (slowest) to 100 (the Dock's own).
    pub commit_speed: u16,
    /// Settle speed after a pan that returns, on the same scale.
    pub snap_back_speed: u16,
}

impl PanTuning {
    /// Inclusive `(min, max)` of each field, in declaration order.
    pub const RANGES: [(u16, u16); 7] = [
        (10, 500),
        (10, 500),
        (0, 300),
        (5, 95),
        (1, 200),
        (1, 100),
        (1, 100),
    ];

    /// This tuning with every field forced into its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let [follow, mission, gap, distance, flick, commit, snap] = Self::RANGES;
        let fit = |value: u16, (min, max): (u16, u16)| value.clamp(min, max);
        Self {
            follow_percent: fit(self.follow_percent, follow),
            mission_follow_percent: fit(self.mission_follow_percent, mission),
            space_gap: fit(self.space_gap, gap),
            commit_distance_percent: fit(self.commit_distance_percent, distance),
            flick_threshold_permille: fit(self.flick_threshold_permille, flick),
            commit_speed: fit(self.commit_speed, commit),
            snap_back_speed: fit(self.snap_back_speed, snap),
        }
    }

    /// How long a settle at `speed` runs, in milliseconds: 0 at 100 (the Dock's
    /// own settle) up to 4 s at 1, quadratic so the fast end has fine steps.
    #[must_use]
    pub fn settle_duration_ms(speed: u16) -> u32 {
        let slow = f64::from(100 - speed.clamp(1, 100)) / 99.0;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "0..=4000"
        )]
        let ms = (4000.0 * slow * slow).round() as u32;
        ms
    }
}

impl Default for PanTuning {
    fn default() -> Self {
        Self {
            follow_percent: 100,
            mission_follow_percent: 300,
            space_gap: 63,
            commit_distance_percent: 50,
            flick_threshold_permille: 5,
            commit_speed: 70,
            snap_back_speed: 100,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_in_range_and_wild_values_are_clamped() {
        let defaults = PanTuning::default();
        assert_eq!(defaults, defaults.clamped());
        let wild = PanTuning {
            follow_percent: 0,
            mission_follow_percent: u16::MAX,
            space_gap: u16::MAX,
            commit_distance_percent: 0,
            flick_threshold_permille: u16::MAX,
            commit_speed: 0,
            snap_back_speed: u16::MAX,
        };
        let tuned = wild.clamped();
        assert_eq!(tuned.follow_percent, 10);
        assert_eq!(tuned.mission_follow_percent, 500);
        assert_eq!(tuned.space_gap, 300);
        assert_eq!(tuned.commit_distance_percent, 5);
        assert_eq!(tuned.flick_threshold_permille, 200);
        assert_eq!(tuned.commit_speed, 1);
        assert_eq!(tuned.snap_back_speed, 100);
    }

    #[test]
    fn settle_runs_from_the_docks_own_speed_to_four_seconds() {
        assert_eq!(PanTuning::settle_duration_ms(100), 0);
        assert_eq!(PanTuning::settle_duration_ms(1), 4000);
        assert!(PanTuning::settle_duration_ms(50) > PanTuning::settle_duration_ms(70));
    }

    #[test]
    fn a_partial_table_keeps_defaults_and_rejects_unknown_keys() {
        let tuning: PanTuning = toml::from_str("commit_speed = 40").unwrap_or_default();
        assert_eq!(tuning.commit_speed, 40);
        assert_eq!(tuning.follow_percent, PanTuning::default().follow_percent);
        toml::from_str::<PanTuning>("nope = 1").unwrap_err();
    }
}
