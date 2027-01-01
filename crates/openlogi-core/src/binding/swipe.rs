//! The swipe-gesture runtime machinery: travel thresholds, the
//! [`detect_swipe`] classifier, and the [`SwipeAccumulator`] state machine
//! shared by both gesture-capture paths. This is input processing, distinct
//! from the `Action` vocabulary the parent [`binding`](super) module defines.

use std::time::Instant;

use super::GestureDirection;

/// Minimum dominant-axis travel (raw-XY units) before a held gesture commits to
/// a direction. Tuned to match Logitech Options+'s responsiveness.
pub const GESTURE_SWIPE_THRESHOLD: i32 = 50;
/// Maximum cross-axis travel allowed at the threshold, so only a reasonably
/// straight swipe commits. Grows with the dominant axis (`max(deadzone, 35%)`).
pub const GESTURE_SWIPE_DEADZONE: i32 = 40;
/// Net travel that keeps going the committed direction before that direction
/// fires again, so one continuous motion steps through several desktops like
/// Options+. Larger than [`GESTURE_SWIPE_THRESHOLD`] so the overshoot of a
/// single swipe doesn't double-fire; backtracking subtracts from it, so a
/// wobble never accumulates into a repeat.
///
/// A fast hand-width sweep on an MX Master 3 over Bluetooth is about 2000
/// raw-XY units. At 150 (3x the threshold) such a sweep repeated every
/// 30-40 ms and ran past four desktops; 600 gives about three repeats per hand
/// width (#1652).
// ponytail: fixed constant, make it a user setting if people want to tune it.
pub const GESTURE_REPEAT_DISTANCE: i32 = 12 * GESTURE_SWIPE_THRESHOLD;
/// How long the pointer must rest mid-hold to end a stroke: the next swipe then
/// starts fresh and may repeat the last direction at the normal threshold.
pub const GESTURE_REARM_PAUSE: std::time::Duration = std::time::Duration::from_millis(250);
/// Minimum time a gesture button must be held before its travel can commit to a
/// swipe. Distinguishes a deliberate hold-and-swipe from a quick click whose
/// cursor happened to be moving.
pub const GESTURE_HOLD_FOR_SWIPE: std::time::Duration = std::time::Duration::from_millis(160);

/// Callers fire the bound action the moment this returns `Some` — mid-swipe,
/// like Options+ — rather than waiting for the button release.
///
/// Coordinates follow the device's raw-XY convention (`+x` = right, `+y` =
/// down).
#[must_use]
pub fn detect_swipe(dx: i32, dy: i32) -> Option<GestureDirection> {
    // Saturating throughout: a [`SwipeAccumulator`] hold that never commits (a
    // sustained diagonal) keeps summing travel, so `dx`/`dy` can reach the i32
    // bounds. `i32::MIN.abs()` would panic and a plain `dominant * 35` would
    // overflow — and a panic in the input-hook callback is exactly the freeze
    // hazard we must never hit. The clamp is inert in the normal range.
    let (abs_x, abs_y) = (dx.saturating_abs(), dy.saturating_abs());
    let dominant = abs_x.max(abs_y);
    if dominant < GESTURE_SWIPE_THRESHOLD {
        return None;
    }
    let cross_limit = GESTURE_SWIPE_DEADZONE.max(dominant.saturating_mul(35) / 100);
    if abs_x > abs_y {
        if abs_y > cross_limit {
            return None;
        }
        Some(if dx > 0 {
            GestureDirection::Right
        } else {
            GestureDirection::Left
        })
    } else {
        if abs_x > cross_limit {
            return None;
        }
        Some(if dy > 0 {
            GestureDirection::Down
        } else {
            GestureDirection::Up
        })
    }
}

/// Shared by the HID++ and OS-hook gesture-capture paths, which differ only in
/// *what identifies the held control*. Keeping the logic in one place is
/// deliberate: the two copies it replaced had already drifted apart (one
/// resolved a swipe only on release), which mis-fired the click.
#[derive(Debug, Default)]
pub struct SwipeAccumulator {
    held_since: Option<Instant>,
    /// Saturating, so an arbitrarily long hold can never overflow.
    dx: i32,
    dy: i32,
    /// Set once a direction has committed this hold, so the release isn't
    /// then also read as a click.
    fired: bool,
    /// Travel restarts from zero after each commit, so one hold can chain swipes
    /// (left, right, left...) the way Options+ does.
    last: Option<GestureDirection>,
    /// Net travel continuing `last` since it committed.
    repeat: i32,
    /// Signed sideways drift accompanying `repeat`, held to the same
    /// straightness rule as a fresh swipe so a diagonal can't repeat.
    repeat_cross: i32,
    /// Detects the pause that ends a stroke.
    moved_at: Option<Instant>,
}

impl SwipeAccumulator {
    /// Begin a fresh hold, resetting the travel accumulator and commit state.
    pub fn begin(&mut self) {
        self.held_since = Some(Instant::now());
        self.dx = 0;
        self.dy = 0;
        self.fired = false;
        self.last = None;
        self.repeat = 0;
        self.repeat_cross = 0;
        self.moved_at = None;
    }

    /// Returns a direction the instant travel commits, then restarts travel so
    /// the same hold can commit again.
    pub fn accumulate(&mut self, dx: i32, dy: i32) -> Option<GestureDirection> {
        self.held_since?;
        let now = Instant::now();
        if self
            .moved_at
            .is_some_and(|t| now.saturating_duration_since(t) >= GESTURE_REARM_PAUSE)
        {
            // A rest ends the stroke: the next swipe may repeat the last
            // direction. Summed travel the new report heads against is an
            // abandoned partial swipe and is dropped; travel it continues is
            // kept, so a reversal paused halfway still completes.
            if (i64::from(self.dx) * i64::from(dx))
                .saturating_add(i64::from(self.dy) * i64::from(dy))
                < 0
            {
                self.dx = 0;
                self.dy = 0;
            }
            self.last = None;
            self.repeat = 0;
            self.repeat_cross = 0;
        }
        self.moved_at = Some(now);
        if let Some(dir) = self.last {
            // Backtracking takes back repeat progress and its drift alike, so a
            // wobble never repeats and a corrected stroke isn't held to drift
            // it has undone.
            let (a, c) = (along(dir, dx, dy), across(dir, dx, dy));
            let earlier = self.repeat;
            let total = earlier.saturating_add(a);
            // Only backtracking to the start clears drift: a purely
            // sideways report at zero progress is still part of the stroke.
            self.repeat_cross = if a < 0 && total <= 0 {
                0
            } else {
                self.repeat_cross.saturating_add(c)
            };
            self.repeat = total.max(0);
            if continues(dir, dx, dy) {
                // The same straightness rule as a fresh swipe, seen in the
                // committed direction's frame (`Right` = along it).
                let straight =
                    detect_swipe(self.repeat, self.repeat_cross) == Some(GestureDirection::Right);
                if self.repeat >= GESTURE_REPEAT_DISTANCE && straight {
                    // Carry the excess, so a report spanning two repeat
                    // distances fires again on the next report. The excess is
                    // the stroke's tail, so it keeps the tail's drift: this
                    // report's share first, then earlier travel's.
                    let excess = self.repeat - GESTURE_REPEAT_DISTANCE;
                    let tail = excess.min(a);
                    let mut carried = i64::from(c) * i64::from(tail) / i64::from(a);
                    if excess > a && earlier > 0 {
                        carried += i64::from(self.repeat_cross.saturating_sub(c))
                            * i64::from(excess - a)
                            / i64::from(earlier);
                    }
                    self.repeat = excess;
                    self.repeat_cross = i32::try_from(carried).unwrap_or(if carried < 0 {
                        i32::MIN
                    } else {
                        i32::MAX
                    });
                    // The stroke went back past any partial reversal.
                    self.dx = 0;
                    self.dy = 0;
                    return Some(dir);
                }
                // Before any reversal this is the same stroke: drop it from
                // the reversal travel below.
                if reversal(dir, self.dx, self.dy) == 0 {
                    // Forward drift takes back a sideways correction, but
                    // never banks a turn while this stroke keeps going.
                    match dir {
                        GestureDirection::Left | GestureDirection::Right => {
                            if self.dy < 0 && dy > 0 {
                                self.dy = self.dy.saturating_add(dy).min(0);
                            } else if self.dy > 0 && dy < 0 {
                                self.dy = self.dy.saturating_add(dy).max(0);
                            }
                        }
                        GestureDirection::Up | GestureDirection::Down => {
                            if self.dx < 0 && dx > 0 {
                                self.dx = self.dx.saturating_add(dx).min(0);
                            } else if self.dx > 0 && dx < 0 {
                                self.dx = self.dx.saturating_add(dx).max(0);
                            }
                        }
                        GestureDirection::Click => {}
                    }
                    return None;
                }
            }
        }
        self.dx = self.dx.saturating_add(dx);
        self.dy = self.dy.saturating_add(dy);
        // Once reversing, backtracking subtracts, but travel never banks past
        // the turning point: a reversal counts from there at the normal
        // threshold, and a net-zero wobble never fires.
        match self.last {
            Some(GestureDirection::Right) => self.dx = self.dx.min(0),
            Some(GestureDirection::Left) => self.dx = self.dx.max(0),
            Some(GestureDirection::Down) => self.dy = self.dy.min(0),
            Some(GestureDirection::Up) => self.dy = self.dy.max(0),
            Some(GestureDirection::Click) | None => {}
        }
        let held_long_enough = self
            .held_since
            .is_some_and(|t| t.elapsed() >= GESTURE_HOLD_FOR_SWIPE);
        if held_long_enough && let Some(dir) = detect_swipe(self.dx, self.dy) {
            self.fired = true;
            self.last = Some(dir);
            self.repeat = 0;
            self.repeat_cross = 0;
            self.dx = 0;
            self.dy = 0;
            return Some(dir);
        }
        None
    }

    /// `true` when the hold was a plain click; a stray release reports no click.
    pub fn end(&mut self) -> bool {
        let was_click = self.held_since.is_some() && !self.fired;
        self.held_since = None;
        was_click
    }

    /// Test-only seam: satisfies the [`GESTURE_HOLD_FOR_SWIPE`] gate without
    /// sleeping.
    #[doc(hidden)]
    pub fn backdate_hold_for_test(&mut self) {
        if self.held_since.is_some() {
            self.held_since = Instant::now().checked_sub(GESTURE_HOLD_FOR_SWIPE * 2);
        }
    }

    /// Test-only seam: ages the last motion past [`GESTURE_REARM_PAUSE`] without
    /// sleeping.
    #[doc(hidden)]
    pub fn rest_for_test(&mut self) {
        if let Some(moved_at) = self.moved_at {
            self.moved_at = moved_at.checked_sub(GESTURE_REARM_PAUSE * 2);
        }
    }
}

/// Positive continues `direction`.
fn along(direction: GestureDirection, dx: i32, dy: i32) -> i32 {
    match direction {
        GestureDirection::Left => dx.saturating_neg(),
        GestureDirection::Right => dx,
        GestureDirection::Up => dy.saturating_neg(),
        GestureDirection::Down => dy,
        GestureDirection::Click => 0,
    }
}

fn across(direction: GestureDirection, dx: i32, dy: i32) -> i32 {
    match direction {
        GestureDirection::Left | GestureDirection::Right => dy,
        GestureDirection::Up | GestureDirection::Down => dx,
        GestureDirection::Click => 0,
    }
}

/// Positive moves back against the committed `direction`.
fn reversal(direction: GestureDirection, dx: i32, dy: i32) -> i32 {
    match direction {
        GestureDirection::Left => dx,
        GestureDirection::Right => dx.saturating_neg(),
        GestureDirection::Up => dy,
        GestureDirection::Down => dy.saturating_neg(),
        GestureDirection::Click => 0,
    }
    .max(0)
}

fn continues(direction: GestureDirection, dx: i32, dy: i32) -> bool {
    let (ax, ay) = (dx.saturating_abs(), dy.saturating_abs());
    match direction {
        GestureDirection::Left => dx < 0 && ax >= ay,
        GestureDirection::Right => dx > 0 && ax >= ay,
        GestureDirection::Up => dy < 0 && ay >= ax,
        GestureDirection::Down => dy > 0 && ay >= ax,
        GestureDirection::Click => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_swipe_below_threshold_keeps_accumulating() {
        assert_eq!(detect_swipe(40, 5), None);
        assert_eq!(detect_swipe(0, 0), None);
    }

    #[test]
    fn detect_swipe_commits_clean_direction() {
        assert_eq!(detect_swipe(120, 5), Some(GestureDirection::Right));
        assert_eq!(detect_swipe(-120, 5), Some(GestureDirection::Left));
        assert_eq!(detect_swipe(5, 120), Some(GestureDirection::Down));
        assert_eq!(detect_swipe(5, -120), Some(GestureDirection::Up));
    }

    #[test]
    fn detect_swipe_rejects_diagonal() {
        assert_eq!(detect_swipe(60, 60), None);
        assert_eq!(detect_swipe(-60, -60), None);
    }

    #[test]
    fn detect_swipe_threshold_and_cross_band_boundaries() {
        assert_eq!(
            detect_swipe(GESTURE_SWIPE_THRESHOLD, 0),
            Some(GestureDirection::Right)
        );
        assert_eq!(detect_swipe(GESTURE_SWIPE_THRESHOLD - 1, 0), None);

        // For a large dominant the 35% term wins (200 → 70).
        assert_eq!(detect_swipe(200, 69), Some(GestureDirection::Right));
        assert_eq!(detect_swipe(200, 71), None);
        // For a small dominant the 40-unit floor wins (100 → max(40, 35) = 40).
        assert_eq!(detect_swipe(100, 39), Some(GestureDirection::Right));
        assert_eq!(detect_swipe(100, 41), None);
    }

    #[test]
    fn detect_swipe_does_not_panic_on_extreme_values() {
        // Saturated accumulator travel can reach the i32 bounds. `i32::MIN.abs()`
        // panics and `dominant * 35` overflows — both must be clamped, not crash.
        assert_eq!(detect_swipe(i32::MAX, 0), Some(GestureDirection::Right));
        assert_eq!(detect_swipe(i32::MIN, 0), Some(GestureDirection::Left));
        assert_eq!(detect_swipe(0, i32::MAX), Some(GestureDirection::Down));
        assert_eq!(detect_swipe(0, i32::MIN), Some(GestureDirection::Up));
        assert_eq!(detect_swipe(i32::MIN, i32::MIN), None);
    }

    #[test]
    fn accumulator_commits_a_direction_once_after_the_hold_gate() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        assert_eq!(acc.accumulate(50, 0), None);
    }

    #[test]
    fn accumulator_chains_reversals_within_one_hold() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        let t = GESTURE_SWIPE_THRESHOLD + 10;
        // Each reversal fires at the normal threshold (issue #1634).
        assert_eq!(acc.accumulate(-t, 0), Some(GestureDirection::Left));
        assert_eq!(acc.accumulate(t, 0), Some(GestureDirection::Right));
        assert_eq!(acc.accumulate(-t, 0), Some(GestureDirection::Left));
        assert!(!acc.end(), "a hold that swiped is not a click");
    }

    #[test]
    fn accumulator_continuous_swipe_keeps_stepping() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        // The slight upward drift never fires Up.
        let mut fired = Vec::new();
        for _ in 0..(2 * GESTURE_REPEAT_DISTANCE / 10) {
            fired.extend(acc.accumulate(10, -3));
        }
        assert_eq!(fired, [GestureDirection::Right, GestureDirection::Right]);
    }

    #[test]
    fn accumulator_sideways_corrections_do_not_bank_a_false_turn() {
        for (dx, dy, direction) in [
            (60, 0, GestureDirection::Right),
            (-60, 0, GestureDirection::Left),
            (0, 60, GestureDirection::Down),
            (0, -60, GestureDirection::Up),
        ] {
            for sign in [-1, 1] {
                let mut acc = SwipeAccumulator::default();
                acc.begin();
                acc.backdate_hold_for_test();
                assert_eq!(acc.accumulate(dx, dy), Some(direction));
                let (cross_x, cross_y) = (-dy / 12 * sign, dx / 12 * sign);
                let mut fired = Vec::new();
                for _ in 0..120 {
                    fired.extend(acc.accumulate(dx / 6 + cross_x, dy / 6 + cross_y));
                    fired.extend(acc.accumulate(-cross_x, -cross_y));
                }
                assert_eq!(fired, [direction; 2]);
            }
        }
    }

    #[test]
    fn accumulator_slow_oblique_turn_keeps_its_progress() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(acc.accumulate(60, 0), Some(GestureDirection::Right));

        let mut fired = Vec::new();
        for _ in 0..10 {
            for (dx, dy) in [(0, -1), (0, -2), (1, -1), (0, -2)] {
                fired.extend(acc.accumulate(dx, dy));
            }
        }
        assert_eq!(fired, [GestureDirection::Up]);
    }

    #[test]
    fn accumulator_extreme_diagonal_survives_a_rest() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(acc.accumulate(i32::MIN, i32::MIN), None);
        acc.rest_for_test();
        assert_eq!(acc.accumulate(i32::MIN, i32::MIN), None);
        assert!(acc.end());
    }

    #[test]
    fn accumulator_diagonal_motion_does_not_repeat() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        // Each report leans right, but together they are too diagonal to be a
        // swipe.
        for _ in 0..(GESTURE_REPEAT_DISTANCE / 10 + 5) {
            assert_eq!(acc.accumulate(10, 9), None);
        }
    }

    #[test]
    fn accumulator_large_report_carries_into_the_next_repeat() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        assert_eq!(
            acc.accumulate(2 * GESTURE_REPEAT_DISTANCE, 0),
            Some(GestureDirection::Right)
        );
        assert_eq!(acc.accumulate(1, 0), Some(GestureDirection::Right));
    }

    #[test]
    fn accumulator_carried_travel_keeps_its_drift() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        assert_eq!(acc.accumulate(GESTURE_REPEAT_DISTANCE - 10, 0), None);
        // Straight enough overall to repeat, but the carried tail is this
        // diagonal report, so it must not fire again on a nudge.
        assert_eq!(
            acc.accumulate(
                GESTURE_REPEAT_DISTANCE + 10,
                GESTURE_REPEAT_DISTANCE * 2 / 5
            ),
            Some(GestureDirection::Right)
        );
        assert_eq!(acc.accumulate(1, 0), None);
    }

    #[test]
    fn accumulator_backtracking_takes_back_drift() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        // A repeat distance along with 40% of it as drift: too diagonal to
        // repeat yet.
        for _ in 0..(GESTURE_REPEAT_DISTANCE / 10) {
            assert_eq!(acc.accumulate(10, -4), None);
        }
        assert_eq!(acc.accumulate(-20, 40), None);
        assert_eq!(acc.accumulate(20, 0), Some(GestureDirection::Right));
    }

    #[test]
    fn accumulator_keeps_sideways_drift_at_zero_progress() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        // 1.2 repeat distances along: the last report's drift alone is
        // straight enough to repeat, but with the sideways report at zero
        // progress the stroke is too diagonal. The sideways report stays
        // under the threshold so it commits no Up of its own.
        let half = GESTURE_REPEAT_DISTANCE * 3 / 5;
        assert_eq!(acc.accumulate(0, -40), None);
        assert_eq!(acc.accumulate(half, 0), None);
        assert_eq!(
            acc.accumulate(half, -(GESTURE_REPEAT_DISTANCE * 2 / 5 - 20)),
            None
        );
    }

    #[test]
    fn accumulator_overshoot_alone_does_not_repeat() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        assert_eq!(acc.accumulate(GESTURE_REPEAT_DISTANCE - 1, 0), None);
    }

    #[test]
    fn accumulator_reverses_from_the_turning_point_after_an_overshoot() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(-(GESTURE_SWIPE_THRESHOLD + 10), 0),
            Some(GestureDirection::Left)
        );
        for _ in 0..10 {
            assert_eq!(acc.accumulate(-10, 0), None);
        }
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
    }

    #[test]
    fn accumulator_reversal_survives_jitter_back_toward_the_last_swipe() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        assert_eq!(acc.accumulate(-30, 0), None);
        assert_eq!(acc.accumulate(1, 0), None);
        assert_eq!(acc.accumulate(-30, 0), Some(GestureDirection::Left));
    }

    #[test]
    fn accumulator_reversal_survives_a_rest_halfway() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
        assert_eq!(acc.accumulate(-30, 0), None);
        acc.rest_for_test();
        assert_eq!(acc.accumulate(-30, 0), Some(GestureDirection::Left));
    }

    #[test]
    fn accumulator_repeats_a_direction_after_a_rest() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        let t = GESTURE_SWIPE_THRESHOLD + 10;
        assert_eq!(acc.accumulate(t, 0), Some(GestureDirection::Right));
        assert_eq!(acc.accumulate(t, 0), None, "still the same stroke");
        acc.rest_for_test();
        assert_eq!(acc.accumulate(t, 0), Some(GestureDirection::Right));
    }

    #[test]
    fn accumulator_repeat_after_a_rest_ignores_an_abandoned_reversal() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        let t = GESTURE_SWIPE_THRESHOLD + 10;
        assert_eq!(acc.accumulate(t, 0), Some(GestureDirection::Right));
        assert_eq!(acc.accumulate(-30, 0), None);
        acc.rest_for_test();
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD, 0),
            Some(GestureDirection::Right)
        );
    }

    #[test]
    fn accumulator_backtracking_counts_against_a_reversal() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        let t = GESTURE_SWIPE_THRESHOLD + 10;
        assert_eq!(acc.accumulate(t, 0), Some(GestureDirection::Right));
        // Net Left travel is only 40.
        assert_eq!(acc.accumulate(-30, 0), None);
        assert_eq!(acc.accumulate(25, 0), None);
        assert_eq!(acc.accumulate(-35, 0), None);
    }

    #[test]
    fn accumulator_net_zero_wobble_after_a_swipe_never_fires() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        let t = GESTURE_SWIPE_THRESHOLD + 10;
        assert_eq!(acc.accumulate(t, 0), Some(GestureDirection::Right));
        for _ in 0..20 {
            assert_eq!(acc.accumulate(-15, 0), None);
            assert_eq!(acc.accumulate(15, 0), None);
        }
    }

    #[test]
    fn accumulator_does_not_commit_before_the_hold_gate() {
        let mut acc = SwipeAccumulator::default();
        acc.begin(); // held_since = now, so the gate is not yet satisfied
        assert_eq!(acc.accumulate(GESTURE_SWIPE_THRESHOLD + 100, 0), None);
        acc.backdate_hold_for_test();
        assert!(acc.accumulate(GESTURE_SWIPE_THRESHOLD + 100, 0).is_some());
    }

    #[test]
    fn accumulator_end_reports_click_only_when_no_swipe_fired() {
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(acc.accumulate(2, -1), None);
        assert!(acc.end(), "a hold that never swiped is a click");

        acc.begin();
        acc.backdate_hold_for_test();
        assert!(acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0).is_some());
        assert!(!acc.end(), "a committed swipe must not also click");
    }

    #[test]
    fn accumulator_ignores_motion_when_not_holding() {
        let mut acc = SwipeAccumulator::default();
        assert_eq!(acc.accumulate(GESTURE_SWIPE_THRESHOLD + 100, 0), None);
    }

    #[test]
    fn accumulator_sums_sub_threshold_deltas_until_they_commit() {
        // Several deltas each too small to commit on their own must sum across the
        // hold: the whole reason for an accumulator (vs. detect_swipe on one delta).
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        // Just under half the threshold: one or two steps never reach it, three do.
        let step = GESTURE_SWIPE_THRESHOLD / 2 - 1;
        assert_eq!(acc.accumulate(step, 0), None, "one step is sub-threshold");
        assert_eq!(acc.accumulate(step, 0), None, "two steps still under");
        assert_eq!(
            acc.accumulate(step, 0),
            Some(GestureDirection::Right),
            "the running sum finally crosses the threshold"
        );
    }

    #[test]
    fn accumulator_saturates_instead_of_overflowing() {
        // A perfect diagonal never commits, so travel keeps summing; feed deltas
        // that would overflow both an i32 sum and a naive cross-band multiply — both
        // must saturate, not panic (debug builds panic on overflow).
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(i32::MAX, i32::MAX),
            None,
            "a diagonal never commits"
        );
        assert_eq!(
            acc.accumulate(i32::MAX, i32::MAX),
            None,
            "the saturating sum must not panic"
        );
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(acc.accumulate(i32::MAX, 0), Some(GestureDirection::Right));
    }

    #[test]
    fn accumulator_begin_recovers_a_stale_hold() {
        // A missed release (e.g. focus loss between press and release) can leave
        // a dangling hold that already fired with travel in some direction. A
        // fresh begin() must wipe both the `fired` latch and the travel, so the
        // next press isn't poisoned by the old one.
        let mut acc = SwipeAccumulator::default();
        acc.begin();
        acc.backdate_hold_for_test();
        assert_eq!(
            acc.accumulate(-(GESTURE_SWIPE_THRESHOLD + 10), 0),
            Some(GestureDirection::Left)
        );
        acc.begin();
        acc.backdate_hold_for_test();
        // Had `fired` leaked this would be None; had the negative travel leaked it
        // would commit Left. Committing Right proves begin() reset both.
        assert_eq!(
            acc.accumulate(GESTURE_SWIPE_THRESHOLD + 10, 0),
            Some(GestureDirection::Right)
        );
    }

    #[test]
    fn accumulator_end_without_a_hold_is_not_a_click() {
        let mut acc = SwipeAccumulator::default();
        assert!(!acc.end(), "a release with no hold is not a click");
        acc.begin();
        assert!(acc.end(), "the held release is a click");
        assert!(!acc.end(), "the redundant second release is not a click");
    }
}
