use std::time::Duration;

use super::simulation::{REFERENCE_DPI, Stroke, Timeline, following, one_shot};
use super::*;

/// A quick flick: about 12 mm in 130 ms at 1600 DPI, released a moment
/// after it stops.
fn flick() -> Stroke {
    Stroke {
        speeds: vec![
            10, 25, 45, 65, 80, 85, 85, 80, 70, 60, 50, 40, 30, 20, 10, 5,
        ],
        hold: Duration::from_millis(60),
    }
}

/// A slow, deliberate drag across a whole desktop, held for over a second.
fn drag() -> Stroke {
    Stroke {
        speeds: vec![10; 200],
        hold: Duration::from_millis(40),
    }
}

/// Past the direction lock and a little further, slowly, then let go.
fn nudge() -> Stroke {
    Stroke {
        speeds: vec![8; 50],
        hold: Duration::from_millis(40),
    }
}

fn phases(timeline: &Timeline) -> Vec<Phase> {
    timeline.iter().map(|(_, posted)| posted.phase()).collect()
}

fn largest_step(timeline: &Timeline) -> f64 {
    timeline
        .windows(2)
        .map(|pair| (pair[1].1.progress() - pair[0].1.progress()).abs())
        .fold(0.0, f64::max)
}

fn terminal(timeline: &Timeline) -> Posted {
    timeline.last().expect("committed stroke").1
}

#[test]
fn a_one_shot_switch_jumps_while_a_followed_swipe_moves_with_the_hand() {
    for stroke in [flick(), drag()] {
        let jump = one_shot(&stroke);
        assert_eq!(phases(&jump), [Phase::Began, Phase::Ended]);
        assert_eq!(jump[0].0, jump[1].0, "both events at the commit instant");
        assert!((jump[0].1.progress() - 1.0).abs() < f64::EPSILON);

        let glide = following(&stroke);
        assert_eq!(glide[0].0, jump[0].0, "both open at the same commit");
        assert!(glide[0].1.progress().abs() < f64::EPSILON, "opens at rest");
        assert!(glide.len() > 10, "tracks the hold: {} events", glide.len());
        assert!(
            largest_step(&glide) < 0.08,
            "no visible jump: {}",
            largest_step(&glide)
        );
        assert!(
            glide
                .windows(2)
                .all(|pair| pair[1].1.progress() >= pair[0].1.progress()),
            "a forward stroke never moves the desktop backwards"
        );
        assert_eq!(terminal(&glide).phase(), Phase::Ended);
    }
}

#[test]
fn the_desktop_travels_in_proportion_to_the_hand() {
    // Half a desktop of travel, at two very different hand speeds.
    for per_tick in [5, 50] {
        let mut model = SwipeModel::new(REFERENCE_DPI);
        let mut at = Instant::now();
        let mut travelled = 0;
        let mut frame = model.tick();
        while travelled < 800 {
            model.travel(per_tick, at);
            at += TICK;
            travelled += per_tick;
            frame = model.tick();
            assert!(
                frame <= f64::from(travelled) / f64::from(REFERENCE_DPI.get()) + 1e-9,
                "the desktop never runs ahead of the hand"
            );
        }
        for _ in 0..40 {
            frame = model.tick();
        }
        assert!(
            (frame - 0.5).abs() < 0.01,
            "{per_tick} per tick settled at {frame}"
        );
    }
}

#[test]
fn the_desktop_stays_close_behind_a_steady_hand() {
    let mut model = SwipeModel::new(REFERENCE_DPI);
    let mut at = Instant::now();
    let mut hand = 0.0;
    for _ in 0..60 {
        model.travel(8, at);
        at += TICK;
        hand += 8.0 / f64::from(REFERENCE_DPI.get());
        let behind = hand - model.tick();
        assert!((0.0..0.03).contains(&behind), "lag of {behind} desktops");
    }
}

#[test]
fn every_followed_swipe_is_one_balanced_gesture() {
    for stroke in [flick(), drag(), nudge()] {
        let timeline = following(&stroke);
        let phases = phases(&timeline);
        let (terminal, body) = phases.split_last().expect("committed stroke");
        assert_eq!(body[0], Phase::Began);
        assert!(body[1..].iter().all(|phase| *phase == Phase::Changed));
        assert!(matches!(terminal, Phase::Ended | Phase::Cancelled));
        assert!(timeline.windows(2).all(|pair| pair[0].0 <= pair[1].0));
        assert!(
            timeline
                .iter()
                .all(|(_, posted)| (0.0..=1.0).contains(&posted.progress()))
        );
    }
}

#[test]
fn a_slow_nudge_springs_back() {
    let terminal = terminal(&following(&nudge()));
    assert_eq!(terminal.phase(), Phase::Cancelled);
    assert_eq!(terminal.legacy_velocity(), None);
}

#[test]
fn a_flick_completes_from_well_short_of_the_slow_threshold() {
    let mut model = SwipeModel::new(REFERENCE_DPI);
    let mut at = Instant::now();
    for _ in 0..4 {
        model.travel(60, at);
        at += TICK;
        let _ = model.tick();
    }
    // The hand stops, and the button comes up a few updates later.
    at += 6 * TICK;
    assert!(model.hand < COMPLETE_FROM, "short of the slow threshold");
    assert_eq!(model.release(at), Release::Complete);

    // The same distance, slowly, is not a flick.
    let mut model = SwipeModel::new(REFERENCE_DPI);
    let mut at = Instant::now();
    for _ in 0..40 {
        model.travel(6, at);
        at += TICK;
        let _ = model.tick();
    }
    assert_eq!(model.release(at), Release::Cancel);
}

#[test]
fn release_follows_where_the_hand_is_and_which_way_it_is_going() {
    // `forward` updates of slow travel toward the target, then `back` updates
    // of retracing it twice as fast.
    let dragged = |forward: usize, back: usize| {
        let mut model = SwipeModel::new(REFERENCE_DPI);
        let mut at = Instant::now();
        for along in std::iter::repeat_n(8, forward).chain(std::iter::repeat_n(-16, back)) {
            at += TICK;
            model.travel(along, at);
            let _ = model.tick();
        }
        model.release(at + Duration::from_millis(2))
    };
    assert_eq!(dragged(40, 0), Release::Cancel, "0.2 across, slowly");
    assert_eq!(dragged(55, 0), Release::Complete, "0.275 across");
    assert_eq!(dragged(90, 5), Release::Cancel, "0.4 across, heading back");
    assert_eq!(
        dragged(150, 5),
        Release::Complete,
        "0.7 across, heading back"
    );
    assert_eq!(dragged(60, 40), Release::Cancel, "retraced past the start");
}

#[test]
fn retracing_brings_the_desktop_back_without_overshooting_the_origin() {
    let (mut sequence, _) = SwipeSequence::begin(REFERENCE_DPI);
    let mut at = Instant::now();
    let mut last = 0.0;
    for along in std::iter::repeat_n(12, 20).chain(std::iter::repeat_n(-12, 60)) {
        sequence.travel(along, at);
        at += TICK;
        if let Some(posted) = sequence.tick() {
            assert!(posted.progress() >= 0.0);
            last = posted.progress();
        }
    }
    assert!(last < 0.01, "back at the origin: {last}");
    assert_eq!(sequence.finish(at).phase(), Phase::Cancelled);
}

#[test]
fn a_held_swipe_settles_and_stops_posting_once_the_hand_stops() {
    let (mut sequence, _) = SwipeSequence::begin(REFERENCE_DPI);
    let at = Instant::now();
    for i in 0..10 {
        sequence.travel(10, at + TICK * i);
        let _ = sequence.tick();
    }
    let posted: Vec<_> = (0..400).filter_map(|_| sequence.tick()).collect();
    assert!(!posted.is_empty(), "the desktop catches up with the hand");
    assert!(posted.len() < 40, "then rests: {} events", posted.len());
}

/// Prints the event sequences side by side; run with `--nocapture`.
#[test]
fn simulated_comparison() {
    for (name, stroke) in [("flick", flick()), ("drag", drag()), ("nudge", nudge())] {
        for (strategy, timeline) in [
            ("one-shot", one_shot(&stroke)),
            ("following", following(&stroke)),
        ] {
            for (at, posted) in &timeline {
                eprintln!(
                    "{name},{strategy},{},{:?},{:.4},{}",
                    at.as_millis(),
                    posted.phase(),
                    posted.progress(),
                    posted
                        .legacy_velocity()
                        .map_or_else(String::new, |v| format!("{v:.2}"))
                );
            }
        }
    }
}

#[test]
fn equal_physical_motion_has_equal_progress_and_release_at_different_dpi() {
    for counts_at_1600 in [4, 16] {
        let (mut reference, _) = SwipeSequence::begin(REFERENCE_DPI);
        let (mut low, _) = SwipeSequence::begin(NonZeroU16::new(800).expect("nonzero DPI"));
        let (mut high, _) = SwipeSequence::begin(NonZeroU16::new(3200).expect("nonzero DPI"));
        let mut at = Instant::now();
        for _ in 0..30 {
            reference.travel(counts_at_1600, at);
            low.travel(counts_at_1600 / 2, at);
            high.travel(counts_at_1600 * 2, at);
            at += TICK;
            let frame = reference.tick();
            assert_eq!(low.tick(), frame);
            assert_eq!(high.tick(), frame);
        }
        let terminal = reference.finish(at);
        assert_eq!(low.finish(at), terminal);
        assert_eq!(high.finish(at), terminal);
    }
}

#[test]
fn interrupting_a_full_drag_sends_cancelled() {
    let (mut swipe, _) = SwipeSequence::begin(REFERENCE_DPI);
    swipe.travel(i32::from(REFERENCE_DPI.get()), Instant::now());
    let last = swipe.tick().expect("the swipe moved");
    assert_eq!(swipe.cancel(), Posted::Cancelled(last.progress()));
}

// No frame deadlines occur while the queued reports are being drained.
fn replay_queued_reports(
    reports: impl IntoIterator<Item = (Instant, i32)>,
    released: Instant,
) -> Vec<Posted> {
    let (track, input) = super::super::desktop_swipe_pair(
        openlogi_core::binding::Action::NextDesktop,
        REFERENCE_DPI,
    );
    for (at, along) in reports {
        assert!(track.travel(along, at));
    }
    track.release(released);
    let mut events = Vec::new();
    super::follow(
        &input,
        || {
            input
                .travel
                .try_recv()
                .map_err(|_| RecvTimeoutError::Disconnected)
        },
        |event| {
            events.push(event);
            true
        },
    );
    events
}

#[test]
fn release_before_next_frame_still_counts_recent_retracing() {
    let pressed = Instant::now();
    let reverse = pressed + TICK * 130;
    let reports = (0..100)
        .map(|i| (pressed + TICK * i, 8))
        .chain([(reverse, -160)]);
    let events = replay_queued_reports(reports, reverse + Duration::from_millis(2));
    assert!(matches!(
        events.as_slice(),
        [Posted::Began { .. }, Posted::Cancelled(_)]
    ));
}

#[test]
fn captured_pauses_do_not_turn_queued_reports_into_a_flick() {
    let pressed = Instant::now();
    let reports = (0..10).map(|i| (pressed + Duration::from_millis(100 * i), 30));
    let events = replay_queued_reports(reports, pressed + Duration::from_millis(902));
    assert!(matches!(
        events.as_slice(),
        [Posted::Began { .. }, Posted::Cancelled(_)]
    ));
}

#[test]
fn interrupted_preparation_disregards_queued_movement() {
    let at = Instant::now();
    let (track, input) = super::super::desktop_swipe_pair(
        openlogi_core::binding::Action::NextDesktop,
        REFERENCE_DPI,
    );
    assert!(track.travel(120, at));
    drop(track);
    let phase = super::follow(
        &input,
        || panic!("an interrupted hold cannot consume queued reports"),
        |_| panic!("an interrupted hold cannot post a frame"),
    );
    assert_eq!(phase, Phase::Cancelled);
}
