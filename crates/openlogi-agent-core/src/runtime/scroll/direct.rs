//! Direct scrolling of a diverted main wheel: the page follows the wheel with
//! no easing.
//!
//! A free-spinning wheel scrolls every high-resolution report as it arrives.
//! A ratcheting wheel scrolls whole notches only: a push that stays short of
//! the detent falls back into the notch it came from, and its reports cancel
//! out without scrolling anything.
//!
//! The wheel announces a switch made by a button, but not SmartShift letting
//! go of the ratchet on a fast flick. The free-spin detector sees that release
//! in the wheel's speed, and the coast scrolls as a free spin does.

use std::time::{Duration, Instant};

use openlogi_core::config::WheelMode;

use super::free_spin::{FreeSpinDetector, StopReason, WheelPhase};

/// Travel from the last notch that scrolls the next one. Halfway is the top of
/// the detent, where the wheel falls either way; past it the wheel snaps
/// forward by itself. The margin over one half keeps a wheel trembling at the
/// top from scrolling back and forth.
const STEP_AT: f64 = 0.6;
/// Travel up to this is rounding left over from whole notches.
const ROUNDING: f64 = 1e-6;
/// A ratcheting wheel left alone this long is resting in a notch, or a finger
/// is holding it between two.
const REST: Duration = Duration::from_secs(1);
/// A silence this long is a pause between two clicks, not part of one turning
/// the wheel at an ordinary speed.
const PAUSE: Duration = Duration::from_millis(100);
/// A silence this long ends a coast. In high resolution a coasting wheel
/// reports every few milliseconds until it all but stands still.
const COAST_END: Duration = Duration::from_millis(100);
/// After a shorter silence, a report above this fraction of the one before it
/// is the same coast with reports lost in between. A click made after a finger
/// stopped the wheel starts far slower.
const COAST_RESUMES: f64 = 0.5;

/// Signed notches a ratcheting wheel has turned without scrolling them yet.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Travel {
    /// Counted from a notch.
    FromNotch(f64),
    /// Counted from somewhere that may not be one: the ratchet engages at an
    /// unknown position, and travel left over at a rest is a click held
    /// halfway or a miscount. The next rest drops it.
    Adrift(f64),
}

impl Default for Travel {
    fn default() -> Self {
        Self::FromNotch(0.0)
    }
}

impl Travel {
    fn notches(self) -> f64 {
        match self {
            Self::FromNotch(notches) | Self::Adrift(notches) => notches,
        }
    }

    /// Turn the wheel by `notches`, or scroll them with a negative count.
    fn turned(self, notches: f64) -> Self {
        match self {
            Self::FromNotch(travel) => Self::FromNotch(travel + notches),
            Self::Adrift(travel) => Self::Adrift(travel + notches),
        }
    }

    /// What the count says once the wheel stood still for `silence`. Standing
    /// still with nothing left over, it stands in the notch it counts from.
    fn after(self, silence: Duration) -> Self {
        match self {
            Self::Adrift(travel) if silence >= PAUSE && travel.abs() <= ROUNDING => {
                Self::FromNotch(travel)
            }
            Self::Adrift(_) if silence >= REST => Self::FromNotch(0.0),
            Self::FromNotch(travel) if silence >= REST && travel.abs() > ROUNDING => {
                Self::Adrift(travel)
            }
            unchanged => unchanged,
        }
    }
}

/// One directly scrolled main wheel.
#[derive(Default)]
pub struct DirectWheel {
    /// Zero in free spin.
    travel: Travel,
    /// Sees SmartShift release the ratchet while the wheel's mode still says
    /// it ratchets.
    release: FreeSpinDetector,
    /// When the last report came, and its signed notches.
    last_report: Option<(Instant, f64)>,
}

impl DirectWheel {
    /// The signed notches to scroll now for a report of `notches` at `at`.
    pub fn report(&mut self, at: Instant, notches: f64, mode: WheelMode) -> f64 {
        if mode == WheelMode::Free {
            *self = Self {
                travel: Travel::Adrift(0.0),
                ..Self::default()
            };
            return notches;
        }
        let (silence, before) = self
            .last_report
            .replace((at, notches))
            .map_or((Duration::ZERO, 0.0), |(last, before)| {
                (at.saturating_duration_since(last), before)
            });
        self.travel = self.travel.after(silence).turned(notches);
        let travel = self.travel.notches();
        if self.coasts(at, notches, silence, before) {
            // The first report of the spin also scrolls the travel the
            // ratchet still held back.
            self.travel = Travel::Adrift(0.0);
            return travel;
        }
        let whole = (travel.abs() + 1.0 - STEP_AT).floor();
        if whole == 0.0 {
            return 0.0;
        }
        let step = whole.copysign(travel);
        self.travel = self.travel.turned(-step);
        step
    }

    /// Whether a report of `notches`, `silence` after one of `before`, belongs
    /// to a coast with the ratchet released.
    fn coasts(&mut self, at: Instant, notches: f64, silence: Duration, before: f64) -> bool {
        if silence >= COAST_END {
            self.release = FreeSpinDetector::default();
        }
        // The silence before this very report may have ended the spin already.
        // The reports after it follow a click's own, and prove nothing.
        let spun = self.release.phase() == WheelPhase::FreeSpin;
        let paused = self.release.tick(at) == WheelPhase::Stopped(StopReason::Silence) && spun;
        if self.release.report(at, notches) == WheelPhase::FreeSpin {
            return true;
        }
        let resumes = paused && notches * before.signum() > COAST_RESUMES * before.abs();
        if resumes {
            self.release.resume_free_spin(at);
        }
        resumes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A report of 1/8 notch, the resolution of a multiplier-8 wheel.
    const EIGHTH: f64 = 0.125;

    /// Feed `reports` 8 ms apart from `start`, returning what each scrolls.
    fn feed(wheel: &mut DirectWheel, start: Instant, mode: WheelMode, reports: &[f64]) -> Vec<f64> {
        (0u32..)
            .zip(reports)
            .map(|(i, &notches)| wheel.report(start + Duration::from_millis(8) * i, notches, mode))
            .collect()
    }

    /// What a fresh ratcheting wheel scrolls for each of `reports`.
    fn ratchet(reports: &[f64]) -> Vec<f64> {
        let mut wheel = DirectWheel::default();
        feed(&mut wheel, Instant::now(), WheelMode::Ratchet, reports)
    }

    fn scrolled(steps: &[f64]) -> Vec<f64> {
        steps.iter().copied().filter(|&step| step != 0.0).collect()
    }

    #[test]
    fn free_spin_scrolls_every_report_as_it_arrives() {
        let reports = [EIGHTH, 0.5, 2.25, -EIGHTH];
        let steps = feed(
            &mut DirectWheel::default(),
            Instant::now(),
            WheelMode::Free,
            &reports,
        );
        assert_eq!(steps, reports);
    }

    #[test]
    fn a_ratchet_click_scrolls_one_whole_notch_once_past_the_detent() {
        for direction in [1.0, -1.0] {
            let steps = ratchet(&[EIGHTH * direction; 8]);
            assert_eq!(steps[..4], [0.0; 4], "nothing before the detent");
            assert_eq!(steps[4], direction, "the notch at the detent");
            assert_eq!(steps[5..], [0.0; 3], "nothing while it settles");
        }
    }

    #[test]
    fn a_partial_push_that_falls_back_scrolls_nothing() {
        let mut wheel = DirectWheel::default();
        let start = Instant::now();
        for push in 0..5 {
            let steps = feed(
                &mut wheel,
                start + Duration::from_millis(100) * push,
                WheelMode::Ratchet,
                &[EIGHTH, EIGHTH, EIGHTH, EIGHTH, -0.25, -0.25],
            );
            assert_eq!(scrolled(&steps), [0.0; 0], "push {push}");
        }
    }

    #[test]
    fn a_hard_flick_scrolls_every_notch_it_crosses() {
        let steps = ratchet(&[2.5, 3.25, 1.25]);
        assert_eq!(steps, [2.0, 4.0, 1.0]);
    }

    #[test]
    fn reversing_in_ratchet_scrolls_the_same_notches_back() {
        let mut reports = vec![EIGHTH; 24];
        reports.extend([-EIGHTH; 24]);
        let steps = ratchet(&reports);
        assert_eq!(scrolled(&steps), [1.0, 1.0, 1.0, -1.0, -1.0, -1.0]);
    }

    #[test]
    fn trembling_at_the_top_of_the_detent_does_not_scroll_back_and_forth() {
        let mut reports = vec![EIGHTH; 5];
        reports.extend([-EIGHTH, EIGHTH, -EIGHTH, EIGHTH, EIGHTH, EIGHTH, EIGHTH]);
        let steps = ratchet(&reports);
        assert_eq!(scrolled(&steps), [1.0]);
    }

    /// Units that are not a power of two leave rounding error behind; it must
    /// not grow into a lost or an extra notch.
    #[test]
    fn a_multiplier_that_does_not_divide_evenly_keeps_every_notch() {
        let steps = ratchet(&vec![1.0 / 15.0; 15 * 200]);
        assert_eq!(scrolled(&steps), [1.0; 200]);
    }

    #[test]
    fn a_low_resolution_ratchet_report_scrolls_at_once() {
        let steps = ratchet(&[1.0, 1.0, -1.0]);
        assert_eq!(steps, [1.0, 1.0, -1.0]);
    }

    #[test]
    fn a_release_into_free_spin_scrolls_fine_steps_and_back_whole_ones() {
        let mut wheel = DirectWheel::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(wheel.report(at(0), 0.5, WheelMode::Ratchet), 0.0);
        assert_eq!(wheel.report(at(8), EIGHTH, WheelMode::Free), EIGHTH);
        assert_eq!(
            wheel.report(at(16), 0.5, WheelMode::Ratchet),
            0.0,
            "travel from before the free spin no longer counts"
        );
    }

    /// The ratchet engages anywhere between two notches, and the wheel then
    /// falls into one. What that counted says nothing about the next click.
    #[test]
    fn a_rested_wheel_counts_from_the_notch_it_rests_in() {
        let mut wheel = DirectWheel::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(wheel.report(at(0), 0.3, WheelMode::Free), 0.3);
        assert_eq!(wheel.report(at(8), 0.5, WheelMode::Ratchet), 0.0);
        assert_eq!(wheel.report(at(1_100), 0.25, WheelMode::Ratchet), 0.0);
    }

    #[test]
    fn a_click_held_halfway_still_scrolls_its_notch() {
        let mut wheel = DirectWheel::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        for click in 0..3 {
            let pressed = 4_000 * click;
            assert_eq!(wheel.report(at(pressed), 0.5, WheelMode::Ratchet), 0.0);
            assert_eq!(
                wheel.report(at(pressed + 1_500), 0.5, WheelMode::Ratchet),
                1.0,
                "click {click}"
            );
        }
    }

    /// An ordinary pause between clicks leaves nothing behind for the next rest
    /// to drop.
    #[test]
    fn a_click_held_halfway_after_a_finished_one_still_scrolls_its_notch() {
        let mut wheel = DirectWheel::default();
        let start = Instant::now();
        let steps = feed(&mut wheel, start, WheelMode::Ratchet, &[1.0 / 15.0; 15]);
        assert_eq!(scrolled(&steps), [1.0]);
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(wheel.report(at(4_000), 0.5, WheelMode::Ratchet), 0.0);
        assert_eq!(wheel.report(at(5_500), 0.5, WheelMode::Ratchet), 1.0);
    }

    #[test]
    fn travel_changes_what_it_counts_from_only_when_a_silence_says_so() {
        use Travel::{Adrift, FromNotch};
        let moment = PAUSE / 2;
        for (travel, silence, after) in [
            (FromNotch(0.5), moment, FromNotch(0.5)),
            (FromNotch(0.5), PAUSE, FromNotch(0.5)),
            (FromNotch(0.5), REST, Adrift(0.5)),
            (FromNotch(0.0), REST, FromNotch(0.0)),
            (Adrift(0.0), moment, Adrift(0.0)),
            (Adrift(0.0), PAUSE, FromNotch(0.0)),
            (Adrift(0.5), PAUSE, Adrift(0.5)),
            (Adrift(0.5), REST, FromNotch(0.0)),
        ] {
            assert_eq!(travel.after(silence), after, "{travel:?} after {silence:?}");
        }
    }

    /// The first click after a free spin that ends in a notch shows where the
    /// notches are, so the next one may be held as long as any other.
    #[test]
    fn a_click_held_halfway_soon_after_a_free_spin_still_scrolls_its_notch() {
        let mut wheel = DirectWheel::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert_eq!(wheel.report(at(0), 0.3, WheelMode::Free), 0.3);
        assert_eq!(wheel.report(at(500), 1.0, WheelMode::Ratchet), 1.0);
        assert_eq!(wheel.report(at(600), 0.5, WheelMode::Ratchet), 0.0);
        assert_eq!(wheel.report(at(2_100), 0.5, WheelMode::Ratchet), 1.0);
    }

    /// A slow deliberate click pauses between reports without coming to rest.
    #[test]
    fn a_very_slow_click_still_scrolls_its_notch() {
        let mut wheel = DirectWheel::default();
        let start = Instant::now();
        let steps: Vec<f64> = (0..8)
            .map(|i| {
                wheel.report(
                    start + Duration::from_millis(400) * i,
                    EIGHTH,
                    WheelMode::Ratchet,
                )
            })
            .collect();
        assert_eq!(scrolled(&steps), [1.0]);
    }

    /// Turn `wheel` at `speed` notches/s from `start` for `duration`, as a
    /// multiplier-15 wheel in ratchet mode reports it every 7.5 ms. Answers
    /// the next poll and each report with what it scrolled.
    fn turn(
        wheel: &mut DirectWheel,
        start: Instant,
        speed: impl Fn(f64) -> f64,
        duration: Duration,
    ) -> (Instant, Vec<(f64, f64)>) {
        const POLL: Duration = Duration::from_micros(7_500);
        let (mut at, mut units) = (start, 0.0);
        let mut turned = Vec::new();
        while at < start + duration {
            units += speed(at.duration_since(start).as_secs_f64()) * POLL.as_secs_f64() * 15.0;
            let whole = units.trunc();
            if whole != 0.0 {
                units -= whole;
                let notches = whole / 15.0;
                turned.push((notches, wheel.report(at, notches, WheelMode::Ratchet)));
            }
            at += POLL;
        }
        (at, turned)
    }

    /// One slow click, 15 reports of one unit each.
    fn slow_click(wheel: &mut DirectWheel, start: Instant) -> Vec<f64> {
        feed(wheel, start, WheelMode::Ratchet, &[1.0 / 15.0; 15])
    }

    /// The wheel does not announce SmartShift letting go of the ratchet, so
    /// its speed has to show it.
    #[test]
    fn a_flick_that_releases_the_ratchet_coasts_in_fine_steps() {
        for direction in [1.0, -1.0] {
            let (_, turned) = turn(
                &mut DirectWheel::default(),
                Instant::now(),
                |t| direction * (200.0 - 60.0 * t),
                Duration::from_secs(3),
            );
            let (reported, scrolled): (Vec<f64>, Vec<f64>) = turned[14..].iter().copied().unzip();
            assert_eq!(
                scrolled, reported,
                "every report after the first 100 ms scrolls as it arrives"
            );
        }
    }

    #[test]
    fn a_released_ratchet_loses_no_distance() {
        let (_, turned) = turn(
            &mut DirectWheel::default(),
            Instant::now(),
            |_| 170.0,
            Duration::from_millis(300),
        );
        let (reported, scrolled) = turned.iter().fold((0.0, 0.0), |(a, b), (notches, step)| {
            (a + notches, b + step)
        });
        assert!((reported - scrolled).abs() < 1e-6, "{reported} {scrolled}");
    }

    #[test]
    fn clicks_after_a_coast_ends_scroll_whole_notches_again() {
        let mut wheel = DirectWheel::default();
        let (end, _) = turn(
            &mut wheel,
            Instant::now(),
            |t| 200.0 - 60.0 * t,
            Duration::from_secs(3),
        );
        let steps = slow_click(&mut wheel, end + Duration::from_millis(500));
        assert_eq!(scrolled(&steps), [1.0]);
    }

    /// Below the speeds the detector watches for a stop, only the pause
    /// between clicks tells them from the end of the coast.
    #[test]
    fn slow_clicks_soon_after_a_coast_fades_scroll_whole_notches() {
        let mut wheel = DirectWheel::default();
        let (mut at, _) = turn(
            &mut wheel,
            Instant::now(),
            |t| 200.0 - 60.0 * t,
            Duration::from_millis(3_200),
        );
        for click in 0..4 {
            at += Duration::from_millis(120);
            let steps = slow_click(&mut wheel, at);
            assert_eq!(scrolled(&steps), [1.0], "click {click}");
            at += Duration::from_millis(8 * 15);
        }
    }

    #[test]
    fn a_coast_goes_on_in_fine_steps_after_a_gap_in_its_reports() {
        for (speed, gap) in [(70.0, 80), (150.0, 60), (30.0, 50)] {
            let mut wheel = DirectWheel::default();
            let start = Instant::now();
            let (end, _) = turn(&mut wheel, start, |_| 200.0, Duration::from_millis(200));
            let slowing = |t: f64| (200.0 - 100.0 * t).max(speed);
            let (end, _) = turn(&mut wheel, end, slowing, Duration::from_secs(2));
            let resumed = end + Duration::from_millis(gap);
            let (_, turned) = turn(&mut wheel, resumed, |_| speed, Duration::from_millis(500));
            let (reported, scrolled): (Vec<f64>, Vec<f64>) = turned.into_iter().unzip();
            assert_eq!(scrolled, reported, "{gap} ms gap at {speed} notches/s");
        }
    }

    #[test]
    fn a_click_soon_after_a_finger_stops_the_coast_scrolls_a_whole_notch() {
        let mut wheel = DirectWheel::default();
        let (end, _) = turn(
            &mut wheel,
            Instant::now(),
            |_| 200.0,
            Duration::from_millis(500),
        );
        let steps = slow_click(&mut wheel, end + Duration::from_millis(120));
        assert_eq!(scrolled(&steps), [1.0]);
    }

    /// Only a coast's own first report after a gap can show it goes on. Those
    /// of a click are all alike, and prove nothing about the coast.
    #[test]
    fn a_click_right_after_a_finger_stops_the_coast_scrolls_a_whole_notch() {
        for (speed, gap) in [(70.0, 80), (150.0, 60), (200.0, 45)] {
            let mut wheel = DirectWheel::default();
            let slowing = |t: f64| (200.0 - 60.0 * t).max(speed);
            let (end, _) = turn(&mut wheel, Instant::now(), slowing, Duration::from_secs(3));
            let steps = slow_click(&mut wheel, end + Duration::from_millis(gap));
            assert_eq!(scrolled(&steps), [1.0], "{gap} ms after {speed} notches/s");
        }
    }

    /// Quick finger strokes stay below the speed that releases the ratchet.
    #[test]
    fn quick_ratchet_strokes_scroll_whole_notches() {
        let mut wheel = DirectWheel::default();
        let mut at = Instant::now();
        for _ in 0..5 {
            let (end, turned) = turn(&mut wheel, at, |_| 60.0, Duration::from_millis(150));
            assert!(turned.iter().all(|(_, step)| step.fract() == 0.0));
            at = end + Duration::from_millis(80);
        }
    }

    #[test]
    fn a_spin_before_the_ratchet_engages_does_not_count_as_a_flick() {
        let mut wheel = DirectWheel::default();
        let start = Instant::now();
        feed(&mut wheel, start, WheelMode::Free, &[1.6; 40]);
        let steps = slow_click(&mut wheel, start + Duration::from_millis(330));
        assert_eq!(scrolled(&steps), [1.0]);
    }
}
