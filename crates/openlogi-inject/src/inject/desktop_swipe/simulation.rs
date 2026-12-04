//! Replays one hand stroke through both ways of switching desktops, so their
//! event sequences can be compared without a mouse or a Dock.

use std::num::NonZeroU16;
use std::time::{Duration, Instant};

use openlogi_core::binding::SwipeAccumulator;

use super::{Posted, SwipeSequence, TICK};

/// DPI of the reference stroke recordings.
pub(in crate::inject) const REFERENCE_DPI: NonZeroU16 = NonZeroU16::new(1600).unwrap();

/// Interval between the raw-XY reports of a held gesture button.
pub(in crate::inject) const REPORT_PERIOD: Duration = Duration::from_millis(8);

/// A rightward stroke: `speeds[i]` counts in the report at `i * 8 ms`, then
/// the button comes up `hold` after the last report.
pub(in crate::inject) struct Stroke {
    pub speeds: Vec<i32>,
    pub hold: Duration,
}

impl Stroke {
    fn released_at(&self) -> Duration {
        REPORT_PERIOD * u32::try_from(self.speeds.len()).expect("short stroke") + self.hold
    }

    fn reports(&self) -> impl Iterator<Item = (Duration, i32)> {
        self.speeds
            .iter()
            .zip(0_u32..)
            .map(|(&dx, index)| (REPORT_PERIOD * index, dx))
    }
}

/// When each event is posted, measured from the button press.
pub(in crate::inject) type Timeline = Vec<(Duration, Posted)>;

/// The one-shot switch: nothing until the direction commits, then the whole
/// finished gesture at once. Empty when the stroke never commits.
pub(in crate::inject) fn one_shot(stroke: &Stroke) -> Timeline {
    let mut swipe = SwipeAccumulator::default();
    swipe.begin();
    swipe.backdate_hold_for_test();
    stroke
        .reports()
        .find_map(|(at, dx)| swipe.accumulate(dx, 0).map(|_| at))
        .map_or_else(Vec::new, |at| {
            Posted::ONE_SHOT.map(|posted| (at, posted)).to_vec()
        })
}

/// The hand-following switch: opens at the commit, posts progress every
/// [`TICK`] while travel arrives, and ends when the button comes up.
pub(in crate::inject) fn following(stroke: &Stroke) -> Timeline {
    let mut swipe = SwipeAccumulator::default();
    swipe.begin();
    swipe.backdate_hold_for_test();
    let mut reports = stroke.reports().peekable();
    let Some((committed_at, direction)) = reports
        .by_ref()
        .find_map(|(at, dx)| swipe.accumulate(dx, 0).map(|direction| (at, direction)))
    else {
        return Timeline::new();
    };
    let origin = Instant::now();
    let (mut sequence, began) = SwipeSequence::begin(REFERENCE_DPI);
    let mut timeline = vec![(committed_at, began)];
    let released_at = stroke.released_at();
    let mut tick = committed_at + TICK;
    while tick < released_at {
        while let Some((at, dx)) = reports.next_if(|(at, _)| *at <= tick) {
            sequence.travel(direction.project_travel(dx, 0), origin + at);
        }
        if let Some(posted) = sequence.tick() {
            timeline.push((tick, posted));
        }
        tick += TICK;
    }
    for (at, dx) in reports {
        sequence.travel(direction.project_travel(dx, 0), origin + at);
    }
    timeline.push((released_at, sequence.finish(origin + released_at)));
    timeline
}
