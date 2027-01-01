//! Except for the replayed recordings, these values are algorithm fixtures, not
//! measurements captured from physical hardware.

use std::ops::{Deref, DerefMut};

use openlogi_core::config::{ConfigKey, GlideShape, MomentumParams, MomentumScrolling};

use super::*;

fn source() -> ScrollSource {
    ScrollSource::current_hook()
}

fn hidpp_source(device_key: &str, epoch: u64) -> ScrollSource {
    ScrollSource::Hidpp(
        HidppSessionId::with_epoch(&ConfigKey::legacy_model(device_key), epoch),
        HidppWheel::Main,
    )
}

fn thumb_source(device_key: &str, epoch: u64) -> ScrollSource {
    ScrollSource::Hidpp(
        HidppSessionId::with_epoch(&ConfigKey::legacy_model(device_key), epoch),
        HidppWheel::Thumb,
    )
}

fn wheel(x: f64, y: f64) -> WheelDelta {
    WheelDelta { x, y }
}

fn cumulative(frames: &[ScrollFrame]) -> WheelDelta {
    frames
        .iter()
        .fold(WheelDelta::ZERO, |sum, frame| sum.plus(frame.delta))
}

fn assert_delta(actual: WheelDelta, expected: WheelDelta) {
    const EPSILON: f64 = 1.0e-12;
    assert!(
        (actual.x - expected.x).abs() < EPSILON,
        "x: {} != {}",
        actual.x,
        expected.x
    );
    assert!(
        (actual.y - expected.y).abs() < EPSILON,
        "y: {} != {}",
        actual.y,
        expected.y
    );
}

#[test]
fn synthetic_ratchet_trace_follows_cubic_smoothstep_and_finishes_exactly() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, &mut |frame| {
        frames.push(frame);
    });

    engine.advance_due(base + Duration::from_millis(25), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 0.15625));

    engine.advance_due(base + Duration::from_millis(50), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 0.5));

    engine.advance_due(base + Duration::from_millis(100), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 1.0));
    assert_eq!(
        frames.first().map(|frame| frame.phase),
        Some(SmoothScrollPhase::Began)
    );
    assert_eq!(
        frames.last().map(|frame| frame.phase),
        Some(SmoothScrollPhase::Ended)
    );
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_high_resolution_burst_retargets_without_losing_distance() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    for (millis, delta) in [(0, 0.25), (10, 0.25), (20, 0.25)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(120), &mut |frame| {
        frames.push(frame);
    });

    assert_delta(cumulative(&frames), wheel(0.0, 0.75));
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_reversal_crosses_the_current_position_and_conserves_net_input() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, &mut |frame| {
        frames.push(frame);
    });
    engine.impulse(
        source(),
        wheel(0.0, -1.5),
        base + Duration::from_millis(40),
        &mut |frame| frames.push(frame),
    );
    assert_delta(cumulative(&frames), wheel(0.0, 0.352));

    engine.advance_due(base + Duration::from_millis(140), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -0.5));
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_sparse_impulses_form_separate_finite_segments() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, &mut |frame| {
        frames.push(frame);
    });
    engine.advance_due(base + Duration::from_millis(100), &mut |frame| {
        frames.push(frame);
    });
    assert!(engine.active.is_empty());

    engine.impulse(
        source(),
        wheel(0.0, 2.0),
        base + Duration::from_millis(300),
        &mut |frame| frames.push(frame),
    );
    engine.advance_due(base + Duration::from_millis(400), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 3.0));
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_delayed_frames_use_absolute_time_not_frame_count() {
    let base = Instant::now();
    let mut dense = ScrollEngine::default();
    let mut dense_frames = Vec::new();
    dense.impulse(source(), wheel(0.0, 1.0), base, &mut |frame| {
        dense_frames.push(frame);
    });
    for millis in (8..=80).step_by(8) {
        dense.advance_due(base + Duration::from_millis(millis), &mut |frame| {
            dense_frames.push(frame);
        });
    }

    let mut delayed = ScrollEngine::default();
    let mut delayed_frames = Vec::new();
    delayed.impulse(source(), wheel(0.0, 1.0), base, &mut |frame| {
        delayed_frames.push(frame);
    });
    delayed.advance_due(base + Duration::from_millis(80), &mut |frame| {
        delayed_frames.push(frame);
    });
    assert_delta(cumulative(&dense_frames), cumulative(&delayed_frames));

    dense.advance_due(base + Duration::from_millis(150), &mut |frame| {
        dense_frames.push(frame);
    });
    delayed.advance_due(base + Duration::from_millis(150), &mut |frame| {
        delayed_frames.push(frame);
    });
    assert_delta(cumulative(&dense_frames), wheel(0.0, 1.0));
    assert_delta(cumulative(&delayed_frames), wheel(0.0, 1.0));
}

#[test]
fn synthetic_opposing_impulses_cancel_before_output() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, &mut |frame| {
        frames.push(frame);
    });
    engine.impulse(source(), wheel(0.0, -1.0), base, &mut |frame| {
        frames.push(frame);
    });

    assert!(frames.is_empty());
    assert!(engine.active.is_empty());
}

#[test]
fn only_finite_nonzero_wheel_ticks_enter_the_model() {
    assert_eq!(
        WheelDelta::try_from(ScrollDelta::wheel_ticks(0.25, -1.0)),
        Ok(wheel(0.25, -1.0))
    );
    WheelDelta::try_from(ScrollDelta::pixels(0.0, 1.0)).unwrap_err();
    WheelDelta::try_from(ScrollDelta::wheel_ticks(0.0, 0.0)).unwrap_err();
    WheelDelta::try_from(ScrollDelta::wheel_ticks(f64::NAN, 1.0)).unwrap_err();
}

#[test]
fn cancellation_emits_one_terminal_phase_only_after_output_began() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(1.0, 0.0), base, &mut |frame| {
        frames.push(frame);
    });
    engine.cancel_all(&mut |frame| frames.push(frame));
    assert!(frames.is_empty());

    engine.impulse(source(), wheel(1.0, 0.0), base, &mut |frame| {
        frames.push(frame);
    });
    engine.advance_due(base + Duration::from_millis(25), &mut |frame| {
        frames.push(frame);
    });
    engine.cancel_all(&mut |frame| frames.push(frame));
    assert_eq!(
        frames.last().map(|frame| frame.phase),
        Some(SmoothScrollPhase::Cancelled)
    );
    assert_delta(cumulative(&frames), wheel(0.15625, 0.0));
}

#[test]
fn concurrent_sources_share_one_balanced_output_stream() {
    let base = Instant::now();
    let first = hidpp_source("mouse-a", 1);
    let second = hidpp_source("mouse-b", 1);
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(first, wheel(1.0, 0.0), base, &mut |frame| {
        frames.push(frame);
    });
    engine.impulse(second, wheel(0.0, 1.0), base, &mut |frame| {
        frames.push(frame);
    });
    engine.advance_due(base + Duration::from_millis(25), &mut |frame| {
        frames.push(frame);
    });
    engine.advance_due(base + ANIMATION_DURATION, &mut |frame| {
        frames.push(frame);
    });

    assert_delta(cumulative(&frames), wheel(1.0, 1.0));
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame.phase == SmoothScrollPhase::Began)
            .count(),
        1
    );
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame.phase == SmoothScrollPhase::Ended)
            .count(),
        1
    );
    assert!(
        frames
            .iter()
            .all(|frame| { !matches!(frame.phase, SmoothScrollPhase::Cancelled) })
    );
    assert!(engine.active.is_empty());
}

#[test]
fn source_cancellation_does_not_interrupt_another_source() {
    let base = Instant::now();
    let first = hidpp_source("mouse-a", 1);
    let second = hidpp_source("mouse-b", 1);
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(first.clone(), wheel(1.0, 0.0), base, &mut |_| {});
    engine.impulse(second.clone(), wheel(0.0, 1.0), base, &mut |_| {});
    engine.advance_due(base + Duration::from_millis(25), &mut |frame| {
        frames.push(frame);
    });

    engine.cancel_source(&first, &mut |frame| frames.push(frame));
    assert!(!engine.active.contains_key(&first));
    assert!(engine.active.contains_key(&second));
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame.phase == SmoothScrollPhase::Cancelled)
            .count(),
        0,
        "a source-local cancellation cannot terminate the shared output stream"
    );

    engine.advance_due(base + ANIMATION_DURATION, &mut |frame| frames.push(frame));
    assert!(engine.active.is_empty());
    assert_eq!(
        frames
            .iter()
            .filter(|frame| frame.phase == SmoothScrollPhase::Ended)
            .count(),
        1,
        "the other device completes normally"
    );
}

fn phases(frames: &[ScrollFrame]) -> Vec<SmoothScrollPhase> {
    frames.iter().map(|frame| frame.phase).collect()
}

#[test]
fn phased_ticks_are_emitted_at_once_and_end_after_the_idle_window() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    for (millis, x) in [(0, 1.0), (30, 2.0), (60, -1.0)] {
        let at = base + Duration::from_millis(millis);
        engine.phased_impulse(source(), wheel(x, 0.0), at, &mut |frame| frames.push(frame));
    }
    assert_eq!(
        phases(&frames),
        [
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Changed,
            SmoothScrollPhase::Changed
        ]
    );
    assert_delta(cumulative(&frames), wheel(2.0, 0.0));

    // Each tick pushes the deadline out, so the gesture is still open just
    // before the window after the last tick closes.
    let last = base + Duration::from_millis(60);
    assert_eq!(engine.next_deadline(), Some(last + PHASED_IDLE));
    let almost = (last + PHASED_IDLE)
        .checked_sub(Duration::from_millis(1))
        .expect("instant stays representable");
    engine.advance_due(almost, &mut |frame| frames.push(frame));
    assert_eq!(frames.len(), 3);

    engine.advance_due(last + PHASED_IDLE, &mut |frame| frames.push(frame));
    assert_eq!(
        frames.last().map(|f| f.phase),
        Some(SmoothScrollPhase::Ended)
    );
    assert_delta(cumulative(&frames), wheel(2.0, 0.0));
    assert_eq!(engine.next_deadline(), None);
    assert!(engine.phased.is_empty());
}

#[test]
fn queued_phased_ticks_start_a_new_gesture_after_an_idle_gap() {
    let base = Instant::now();
    let source = hidpp_source("mouse-a", 1);
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.phased_impulse(source.clone(), wheel(1.0, 0.0), base, &mut |f| {
        frames.push(f);
    });

    let later = base + PHASED_IDLE + Duration::from_millis(1);
    engine.phased_impulse(source, wheel(2.0, 0.0), later, &mut |f| frames.push(f));
    assert_eq!(
        phases(&frames),
        [
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Ended,
            SmoothScrollPhase::Began
        ]
    );
    assert_delta(cumulative(&frames), wheel(3.0, 0.0));

    engine.advance_due(later + PHASED_IDLE, &mut |f| frames.push(f));
    assert_eq!(
        phases(&frames),
        [
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Ended,
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Ended
        ]
    );
    assert_delta(cumulative(&frames), wheel(3.0, 0.0));
}

#[test]
fn queued_phased_tick_keeps_another_active_source_in_the_same_gesture() {
    let base = Instant::now();
    let first = hidpp_source("mouse-a", 1);
    let second = hidpp_source("mouse-b", 1);
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.phased_impulse(first.clone(), wheel(1.0, 0.0), base, &mut |f| {
        frames.push(f);
    });
    engine.phased_impulse(second, wheel(2.0, 0.0), base + PHASED_IDLE / 2, &mut |f| {
        frames.push(f);
    });

    let later = base + PHASED_IDLE + Duration::from_millis(1);
    engine.phased_impulse(first, wheel(3.0, 0.0), later, &mut |f| frames.push(f));
    assert_eq!(
        phases(&frames),
        [
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Changed,
            SmoothScrollPhase::Changed
        ]
    );
    assert_delta(cumulative(&frames), wheel(6.0, 0.0));

    engine.advance_due(later + PHASED_IDLE, &mut |f| frames.push(f));
    assert_eq!(
        phases(&frames),
        [
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Changed,
            SmoothScrollPhase::Changed,
            SmoothScrollPhase::Ended
        ]
    );
    assert_delta(cumulative(&frames), wheel(6.0, 0.0));
}

#[test]
fn a_new_phased_gesture_begins_again_after_the_previous_one_ended() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.phased_impulse(source(), wheel(1.0, 0.0), base, &mut |f| frames.push(f));
    engine.advance_due(base + PHASED_IDLE, &mut |f| frames.push(f));
    let later = base + PHASED_IDLE * 5;
    engine.phased_impulse(source(), wheel(1.0, 0.0), later, &mut |f| frames.push(f));
    engine.advance_due(later + PHASED_IDLE, &mut |f| frames.push(f));
    assert_eq!(
        phases(&frames),
        [
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Ended,
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Ended
        ]
    );
}

#[test]
fn concurrent_phased_sources_share_one_gesture_until_all_are_idle() {
    let base = Instant::now();
    let first = hidpp_source("mouse-a", 1);
    let second = hidpp_source("mouse-b", 1);
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.phased_impulse(first, wheel(1.0, 0.0), base, &mut |f| frames.push(f));
    let later = base + Duration::from_millis(100);
    engine.phased_impulse(second, wheel(1.0, 0.0), later, &mut |f| frames.push(f));

    // The first source is idle here, but the second is not.
    engine.advance_due(base + PHASED_IDLE, &mut |f| frames.push(f));
    assert_eq!(
        phases(&frames),
        [SmoothScrollPhase::Began, SmoothScrollPhase::Changed]
    );

    engine.advance_due(later + PHASED_IDLE, &mut |f| frames.push(f));
    assert_eq!(
        frames.last().map(|f| f.phase),
        Some(SmoothScrollPhase::Ended)
    );
    assert_eq!(
        frames
            .iter()
            .filter(|f| f.phase == SmoothScrollPhase::Ended)
            .count(),
        1
    );
}

#[test]
fn cancelling_a_phased_gesture_emits_one_terminal_phase_and_clears_state() {
    let base = Instant::now();
    let first = hidpp_source("mouse-a", 1);
    let second = hidpp_source("mouse-b", 1);
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.phased_impulse(first.clone(), wheel(1.0, 0.0), base, &mut |f| {
        frames.push(f);
    });
    engine.phased_impulse(second, wheel(1.0, 0.0), base, &mut |f| frames.push(f));

    engine.cancel_source(&first, &mut |f| frames.push(f));
    assert!(
        frames
            .iter()
            .all(|f| f.phase != SmoothScrollPhase::Cancelled),
        "another source is still inside the gesture"
    );

    engine.cancel_all(&mut |f| frames.push(f));
    assert_eq!(
        frames.last().map(|f| f.phase),
        Some(SmoothScrollPhase::Cancelled)
    );
    assert!(engine.phased.is_empty());
    assert_eq!(engine.next_deadline(), None);
}

#[test]
fn a_smooth_motion_finishing_inside_a_phased_gesture_does_not_end_the_stream() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.phased_impulse(
        hidpp_source("mouse-a", 1),
        wheel(1.0, 0.0),
        base,
        &mut |f| frames.push(f),
    );
    engine.impulse(
        hidpp_source("mouse-b", 1),
        wheel(1.0, 0.0),
        base,
        &mut |f| {
            frames.push(f);
        },
    );

    // The smooth motion completes first (100 ms) while the phased gesture is
    // still inside its idle window (120 ms), so the stream must stay open.
    engine.advance_due(base + ANIMATION_DURATION, &mut |f| frames.push(f));
    assert!(
        frames.iter().all(|f| f.phase != SmoothScrollPhase::Ended),
        "the phased source still owns the end of the stream"
    );

    engine.advance_due(base + PHASED_IDLE, &mut |f| frames.push(f));
    assert_eq!(
        frames
            .iter()
            .filter(|f| f.phase == SmoothScrollPhase::Ended)
            .count(),
        1
    );
    assert_eq!(
        frames.last().map(|f| f.phase),
        Some(SmoothScrollPhase::Ended)
    );
    assert_delta(cumulative(&frames), wheel(2.0, 0.0));
}

#[test]
fn phased_gesture_frames_reach_the_phased_injector() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    for millis in [0, 30] {
        engine.phased_impulse(
            hidpp_source("mouse-a", 1),
            wheel(1.0, 0.0),
            base + Duration::from_millis(millis),
            &mut |f| frames.push(f),
        );
    }
    engine.advance_due(base + Duration::from_millis(30) + PHASED_IDLE, &mut |f| {
        frames.push(f);
    });

    assert_eq!(
        phases(&frames),
        [
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Changed,
            SmoothScrollPhase::Ended
        ]
    );
    assert!(
        frames.iter().all(|f| f.kind == FrameKind::Phased),
        "a phased gesture's frames, terminal included, keep their phases"
    );

    frames.clear();
    engine.phased_impulse(
        hidpp_source("mouse-a", 1),
        wheel(1.0, 0.0),
        base,
        &mut |f| {
            frames.push(f);
        },
    );
    engine.cancel_all(&mut |f| frames.push(f));
    assert_eq!(
        phases(&frames),
        [SmoothScrollPhase::Began, SmoothScrollPhase::Cancelled]
    );
    assert!(frames.iter().all(|f| f.kind == FrameKind::Phased));
}

#[test]
fn smoothed_wheel_frames_stay_phaseless() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, &mut |f| frames.push(f));
    engine.advance_due(base + ANIMATION_DURATION, &mut |f| frames.push(f));

    assert_eq!(
        frames.last().map(|f| f.phase),
        Some(SmoothScrollPhase::Ended)
    );
    assert!(frames.iter().all(|f| f.kind != FrameKind::Phased));
}

#[test]
fn smooth_output_inside_an_open_phased_gesture_stays_phased() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.phased_impulse(
        hidpp_source("mouse-a", 1),
        wheel(1.0, 0.0),
        base,
        &mut |f| frames.push(f),
    );
    engine.impulse(
        hidpp_source("mouse-b", 1),
        wheel(1.0, 0.0),
        base,
        &mut |f| {
            frames.push(f);
        },
    );
    engine.advance_due(base + PHASED_IDLE, &mut |f| frames.push(f));

    assert_eq!(
        frames.last().map(|f| f.phase),
        Some(SmoothScrollPhase::Ended)
    );
    assert!(
        frames.iter().all(|f| f.kind == FrameKind::Phased),
        "the stream keeps the kind it opened with, so the gesture never changes kind"
    );
}

struct MomentumEngine {
    engine: ScrollEngine,
    momentum: Option<MomentumParams>,
}

impl MomentumEngine {
    fn new(momentum: MomentumScrolling) -> Self {
        Self {
            engine: ScrollEngine::default(),
            momentum: momentum.resolve(),
        }
    }

    fn wheel_impulse(
        &mut self,
        source: ScrollSource,
        impulse: WheelDelta,
        notches: f64,
        at: Instant,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        self.engine
            .wheel_impulse(source, impulse, notches, self.momentum, at, emit);
    }
}

impl Deref for MomentumEngine {
    type Target = ScrollEngine;

    fn deref(&self) -> &ScrollEngine {
        &self.engine
    }
}

impl DerefMut for MomentumEngine {
    fn deref_mut(&mut self) -> &mut ScrollEngine {
        &mut self.engine
    }
}

fn momentum_engine() -> MomentumEngine {
    MomentumEngine::new(MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    })
}

#[test]
fn wheel_output_preserves_the_configured_distance_per_notch() {
    let defaults = MomentumScrolling::default();
    let baseline = f64::from(defaults.pixels_per_notch);
    for distance in [16_u16, defaults.pixels_per_notch, 52] {
        let mut engine = MomentumEngine::new(MomentumScrolling {
            enabled: true,
            pixels_per_notch: distance,
            ..defaults
        });
        let start = Instant::now();
        let mut frames = Vec::new();
        engine.wheel_impulse(
            hidpp_source("mouse", 1),
            wheel(0.0, 1.0),
            1.0,
            start,
            &mut |frame| frames.push(frame),
        );
        engine.advance_due(start + Duration::from_millis(300), &mut |frame| {
            frames.push(frame);
        });
        let output = frames
            .into_iter()
            .fold(WheelDelta::ZERO, |sum, frame| sum.plus(frame.wheel_delta()));
        assert_delta(output, wheel(0.0, f64::from(distance) / baseline));
    }
    let direct = ScrollFrame::new(wheel(0.5, -2.0), SmoothScrollPhase::Changed, false);
    assert_delta(direct.wheel_delta(), wheel(0.5, -2.0));
}

fn in_ticks(frame: &ScrollFrame) -> f64 {
    match frame.unit {
        FrameUnit::Ticks => frame.delta.y,
        FrameUnit::Pixels => {
            frame.delta.y / f64::from(MomentumScrolling::default().pixels_per_notch)
        }
    }
}

/// `speed` is in notches/s. Answers the instant after the last report.
fn drive_wheel(
    engine: &mut MomentumEngine,
    source: &ScrollSource,
    start: Instant,
    speed: impl Fn(f64) -> f64,
    duration: Duration,
    frames: &mut Vec<ScrollFrame>,
) -> Instant {
    drive_wheel_toward(engine, source, start, 1.0, speed, duration, frames)
}

/// `direction` is ±1. Ticks arrive the way dispatch hands them over: raw
/// notches and the scaled impulse both signed in the scroll direction, here at
/// 2× sensitivity.
fn drive_wheel_toward(
    engine: &mut MomentumEngine,
    source: &ScrollSource,
    start: Instant,
    direction: f64,
    speed: impl Fn(f64) -> f64,
    duration: Duration,
    frames: &mut Vec<ScrollFrame>,
) -> Instant {
    let poll = Duration::from_micros(7_500);
    let mut carried = 0.0;
    let mut next_poll = start;
    let mut at = start;
    let end = start + duration;
    while at < end {
        if at >= next_poll {
            carried += speed(at.duration_since(start).as_secs_f64()) * poll.as_secs_f64();
            let notches = carried.floor();
            if notches >= 1.0 {
                carried -= notches;
                let notches = direction * notches;
                engine.wheel_impulse(
                    source.clone(),
                    wheel(0.0, 2.0 * notches),
                    notches,
                    at,
                    &mut |f| frames.push(f),
                );
            }
            next_poll += poll;
        }
        engine.advance_due(at, &mut |f| frames.push(f));
        at += Duration::from_millis(1);
    }
    at
}

#[test]
fn windows_momentum_keeps_scrolling_during_a_sustained_spin() {
    let mut engine = momentum_engine_with(|settings| settings.max_glide_speed = 15000);
    engine.report_driven_momentum = true;
    let source = hidpp_source("mouse", 1);
    let start = Instant::now();
    let mut frames = Vec::new();
    let end = drive_wheel(
        &mut engine,
        &source,
        start,
        |_| 180.0,
        Duration::from_secs(2),
        &mut frames,
    );
    frames.clear();
    let stopped = drive_wheel(
        &mut engine,
        &source,
        end,
        |_| 180.0,
        Duration::from_millis(80),
        &mut frames,
    );
    assert!(
        frames.iter().map(in_ticks).sum::<f64>() > 34.0,
        "a sustained fast spin must still scroll farther than its ~29 input ticks"
    );
    assert!(frames.iter().all(|frame| frame.kind == FrameKind::Eased));
    let settled = run_on(&mut engine, stopped, Duration::from_millis(80), &mut frames);
    frames.clear();
    run_on(
        &mut engine,
        settled,
        Duration::from_millis(100),
        &mut frames,
    );
    assert!(frames.is_empty(), "output must stop once the wheel stops");
}

#[test]
fn ratchet_wheel_scrolling_eases_as_before() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let mut frames = Vec::new();
    drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 60.0,
        Duration::from_millis(150),
        &mut frames,
    );
    assert!(!frames.is_empty());
    assert!(
        frames.iter().all(|f| f.kind != FrameKind::Glide),
        "ratchet produced momentum"
    );
}

#[test]
fn a_free_spin_scrolls_by_momentum_and_a_finger_stop_ends_it_at_once() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let mut frames = Vec::new();
    let stopped = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(600),
        &mut frames,
    );
    let momentum = frames.iter().filter(|f| f.kind == FrameKind::Glide).count();
    assert!(momentum > 40, "only {momentum} momentum frames");
    assert!(
        frames
            .iter()
            .filter(|f| f.kind == FrameKind::Glide)
            .all(|f| f.delta.y > 0.0)
    );

    // The finger stops the wheel: no report after `stopped`.
    let mut after = Vec::new();
    let mut at = stopped;
    while at < stopped + Duration::from_millis(300) {
        engine.advance_due(at, &mut |f| after.push((at, f)));
        at += Duration::from_millis(1);
    }
    let last_momentum = after
        .iter()
        .filter(|(_, f)| f.kind == FrameKind::Glide)
        .map(|(at, _)| *at)
        .max()
        .unwrap_or(stopped);
    assert!(
        last_momentum.saturating_duration_since(stopped) <= Duration::from_millis(50),
        "momentum ran {:?} past the stop",
        last_momentum.saturating_duration_since(stopped)
    );
    let mut settling = Vec::new();
    engine.wheel_impulse(
        source.clone(),
        wheel(0.0, 1.0),
        1.0,
        stopped + Duration::from_millis(60),
        &mut |f| settling.push(f),
    );
    engine.advance_due(stopped + Duration::from_millis(200), &mut |f| {
        settling.push(f);
    });
    assert!(settling.is_empty(), "settling tick scrolled: {settling:?}");
}

#[test]
fn windows_momentum_ignores_settling_and_accepts_the_next_push() {
    let mut engine = momentum_engine();
    engine.report_driven_momentum = true;
    let source = hidpp_source("mouse", 1);
    let mut frames = Vec::new();
    let caught = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(600),
        &mut frames,
    );
    let settling = run_on(&mut engine, caught, Duration::from_millis(60), &mut frames);
    assert!(matches!(
        engine.wheels[&source].detector.phase(),
        WheelPhase::Stopped
    ));
    frames.clear();
    engine.wheel_impulse(source.clone(), wheel(0.0, 1.0), 1.0, settling, &mut |f| {
        frames.push(f);
    });
    let push = run_on(&mut engine, settling, Duration::from_millis(8), &mut frames);
    assert!(frames.is_empty(), "settling report scrolled: {frames:?}");

    engine.wheel_impulse(source, wheel(0.0, 1.0), 1.0, push, &mut |f| {
        frames.push(f);
    });
    run_on(&mut engine, push, Duration::from_millis(48), &mut frames);
    assert_delta(
        wheel(0.0, frames.iter().map(in_ticks).sum()),
        wheel(0.0, 1.0),
    );
}

/// The push after the catch was swallowed until the settle time had run out
/// (#2435).
#[test]
fn a_push_right_after_a_catch_scrolls_at_once() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let mut frames = Vec::new();
    let caught = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(600),
        &mut frames,
    );
    let mut at = caught;
    while !matches!(
        engine.wheels.get(&source).map(|s| s.detector.phase()),
        Some(WheelPhase::Stopped)
    ) {
        engine.advance_due(at, &mut |f| frames.push(f));
        at += Duration::from_millis(1);
        assert!(
            at - caught < Duration::from_millis(100),
            "the catch never read as a stop"
        );
    }
    let stopped = at;
    // A notch every poll, as the recorded repeated flicks push the wheel
    // right after each catch.
    let poll = Duration::from_micros(7_500);
    let mut pushed = Vec::new();
    let mut next_report = stopped + poll;
    while at < stopped + Duration::from_millis(60) {
        if at >= next_report {
            engine.wheel_impulse(source.clone(), wheel(0.0, 2.0), 1.0, at, &mut |f| {
                pushed.push((at, f));
            });
            next_report += poll;
        }
        engine.advance_due(at, &mut |f| pushed.push((at, f)));
        at += Duration::from_millis(1);
    }
    let first = pushed
        .iter()
        .find(|(_, f)| f.delta.y > 0.0)
        .map(|(when, _)| *when - stopped);
    assert!(
        first.is_some_and(|after| after <= Duration::from_millis(30)),
        "the push first scrolled {first:?} after the catch"
    );
}

#[test]
fn momentum_scrolling_off_eases_every_tick_in_ticks() {
    let mut engine = MomentumEngine::new(MomentumScrolling::default());
    let mut frames = Vec::new();
    drive_wheel(
        &mut engine,
        &hidpp_source("mouse", 1),
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(400),
        &mut frames,
    );
    assert!(!frames.is_empty());
    assert!(
        frames
            .iter()
            .all(|f| f.kind != FrameKind::Glide && f.unit == FrameUnit::Ticks)
    );
}

#[test]
fn momentum_follows_the_wheel_direction() {
    for direction in [1.0, -1.0] {
        let mut engine = momentum_engine();
        let mut frames = Vec::new();
        drive_wheel_toward(
            &mut engine,
            &hidpp_source("mouse", 1),
            Instant::now(),
            direction,
            |_| 200.0,
            Duration::from_millis(500),
            &mut frames,
        );
        let momentum: Vec<f64> = frames
            .iter()
            .filter(|f| f.kind == FrameKind::Glide)
            .map(|f| f.delta.y)
            .collect();
        assert!(!momentum.is_empty());
        assert!(
            momentum.iter().all(|y| y * direction > 0.0),
            "direction {direction}: momentum went {momentum:?}"
        );
        assert!(frames.iter().all(|f| f.delta.y * direction >= 0.0));
    }
}

fn wheel_delta(notches: f64) -> WheelDelta {
    WheelDelta { x: 0.0, y: notches }
}

#[test]
fn a_confirmed_reversal_turns_the_page_around_once() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let start = Instant::now();
    let ticks: Vec<(u64, f64)> = vec![
        (0, 1.0),
        (40, 1.0),
        (80, 1.0),
        (120, 1.0),
        (160, 1.0),
        (200, -1.0),
        (230, -1.0),
        (260, -1.0),
        (290, -1.0),
    ];
    let mut position = 0.0_f64;
    let mut path = Vec::new();
    for ms in 0..1200 {
        let at = start + Duration::from_millis(ms);
        let mut record = |f: ScrollFrame| {
            position += in_ticks(&f);
            path.push(position);
        };
        for (_, notches) in ticks.iter().filter(|(when, _)| *when == ms) {
            engine.wheel_impulse(
                source.clone(),
                wheel_delta(*notches),
                *notches,
                at,
                &mut record,
            );
        }
        engine.advance_due(at, &mut record);
    }
    let peak = path.iter().copied().fold(f64::MIN, f64::max);
    let end = *path.last().expect("output");
    let travelled: f64 = path.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() + path[0].abs();
    let ideal = peak + (peak - end);
    assert!(
        travelled <= ideal + 1e-6,
        "the page lurched: travelled {travelled:.3} notches for an ideal {ideal:.3} \
         (peak {peak:.3}, end {end:.3})"
    );
    assert!(end < peak, "the reversal never scrolled back");
    // No catch-up burst at the release: no frame moves further than the
    // eased output's own steps.
    let biggest = path
        .windows(2)
        .map(|w| (w[1] - w[0]).abs())
        .fold(0.0, f64::max);
    assert!(biggest < 0.45, "a {biggest:.2}-notch jump in one frame");
}

/// Only a wheel a finger stops mid-spin springs back.
#[test]
fn a_ratchet_correction_right_after_scrolling_scrolls_back() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let start = Instant::now();
    let ticks: Vec<(u64, f64)> = vec![
        (0, 1.0),
        (40, 1.0),
        (80, 1.0),
        (120, 1.0),
        (160, 1.0),
        (220, -1.0),
    ];
    let mut back = 0.0_f64;
    for ms in 0..1200 {
        let at = start + Duration::from_millis(ms);
        let mut record = |f: ScrollFrame| back += in_ticks(&f).min(0.0);
        for (_, notches) in ticks.iter().filter(|(when, _)| *when == ms) {
            engine.wheel_impulse(
                source.clone(),
                wheel_delta(*notches),
                *notches,
                at,
                &mut record,
            );
        }
        engine.advance_due(at, &mut record);
    }
    assert!(
        back < -0.9,
        "the correction scrolled {back:.2} notches back"
    );
}

#[test]
fn only_the_smoothed_wheel_scrolls_in_pixels() {
    let mut engine = momentum_engine();
    let start = Instant::now();
    let mut main_wheel = Vec::new();
    engine.wheel_impulse(
        hidpp_source("mouse", 1),
        wheel(0.0, 1.0),
        1.0,
        start,
        &mut |f| main_wheel.push(f),
    );
    let mut other = Vec::new();
    engine.impulse(
        ScrollSource::current_hook(),
        wheel(0.0, 1.0),
        start,
        &mut |f| other.push(f),
    );
    let mut at = start;
    while at < start + Duration::from_millis(300) {
        engine.advance_due(at, &mut |f| {
            if f.unit == FrameUnit::Ticks {
                other.push(f);
            } else {
                main_wheel.push(f);
            }
        });
        at += Duration::from_millis(1);
    }
    let per_tick = f64::from(MomentumScrolling::default().pixels_per_notch);
    assert!(main_wheel.iter().all(|f| f.unit == FrameUnit::Pixels));
    let main_px: f64 = main_wheel.iter().map(|f| f.delta.y).sum();
    assert!(
        (main_px - per_tick).abs() < 1e-9,
        "one notch moved {main_px} px"
    );
    assert!(other.iter().all(|f| f.unit == FrameUnit::Ticks));
    let other_ticks: f64 = other.iter().map(|f| f.delta.y).sum();
    assert!(
        (other_ticks - 1.0).abs() < 1e-9,
        "one tick moved {other_ticks}"
    );
}

#[test]
fn momentum_scrolling_steps_crisply() {
    let mut engine = momentum_engine();
    let start = Instant::now();
    let mut steps = Vec::new();
    engine.wheel_impulse(
        hidpp_source("mouse", 1),
        wheel(0.0, 1.0),
        1.0,
        start,
        &mut |f| steps.push((start, f)),
    );
    let mut at = start;
    while at <= start + ANIMATION_DURATION {
        engine.advance_due(at, &mut |f| steps.push((at, f)));
        at += Duration::from_millis(1);
    }
    let last = steps
        .iter()
        .filter(|(_, f)| f.delta.y != 0.0)
        .map(|(at, _)| *at)
        .max()
        .expect("the step moved");
    assert!(
        last <= start + CRISP_STEP_DURATION,
        "the step ran {:?}",
        last - start
    );
    let moved: Vec<f64> = steps
        .iter()
        .map(|(_, f)| in_ticks(f))
        .filter(|y| *y != 0.0)
        .collect();
    let full = &moved[..moved.len() - 1];
    assert!(
        full.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-9),
        "uneven linear steps: {moved:?}"
    );
}

#[test]
fn a_spring_back_as_a_finger_stops_a_spin_is_dropped() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let mut forward = Vec::new();
    let stopped_at = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(400),
        &mut forward,
    );
    assert!(
        forward.iter().any(|f| f.kind == FrameKind::Glide),
        "no glide to stop"
    );
    let mut after = Vec::new();
    let bounce_at = stopped_at + Duration::from_millis(50);
    run_on(
        &mut engine,
        stopped_at,
        Duration::from_millis(50),
        &mut after,
    );
    engine.wheel_impulse(source, wheel(0.0, -2.0), -1.0, bounce_at, &mut |f| {
        after.push(f);
    });
    run_on(&mut engine, bounce_at, Duration::from_secs(1), &mut after);
    assert!(
        after.iter().all(|f| f.delta.y >= 0.0),
        "the spring-back scrolled the page backwards"
    );
}

#[test]
fn a_reversal_during_a_glide_ends_it_and_scrolls_back() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let mut forward = Vec::new();
    let reversed_at = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(400),
        &mut forward,
    );
    assert!(
        forward.iter().any(|f| f.kind == FrameKind::Glide),
        "no glide to reverse"
    );
    let mut back = Vec::new();
    drive_wheel_toward(
        &mut engine,
        &source,
        reversed_at,
        -1.0,
        |_| 200.0,
        Duration::from_millis(200),
        &mut back,
    );
    let net: f64 = back.iter().map(in_ticks).sum();
    assert!(net < 0.0, "the page kept going the old way: net {net:.2}");
    // Only while the spring-back guard holds the first step back (one
    // poll at this speed) may the old glide run on.
    let turned = back
        .iter()
        .position(|f| f.delta.y < 0.0)
        .expect("the page never turned around");
    let held = back[..turned]
        .iter()
        .filter(|f| f.kind == FrameKind::Glide)
        .count();
    assert!(
        held <= 3,
        "the old glide ran {held} frames past the reversal"
    );
    assert!(
        back[turned..].iter().all(|f| f.delta.y <= 0.0),
        "the page went forward again after turning"
    );
}

fn momentum_engine_with(change: impl FnOnce(&mut MomentumScrolling)) -> MomentumEngine {
    let mut momentum = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    };
    change(&mut momentum);
    MomentumEngine::new(momentum)
}

fn run_on(
    engine: &mut ScrollEngine,
    from: Instant,
    duration: Duration,
    frames: &mut Vec<ScrollFrame>,
) -> Instant {
    let mut at = from;
    while at < from + duration {
        engine.advance_due(at, &mut |f| frames.push(f));
        at += Duration::from_millis(1);
    }
    at
}

fn glide_pixels(frames: &[ScrollFrame]) -> f64 {
    frames
        .iter()
        .filter(|f| f.kind == FrameKind::Glide)
        .map(|f| f.delta.y)
        .sum()
}

/// px/s. Frames are a frame period apart, so each carries its speed times that
/// period.
fn top_glide_speed(frames: &[ScrollFrame]) -> f64 {
    frames
        .iter()
        .filter(|f| f.kind == FrameKind::Glide)
        .map(|f| f.delta.y.abs() / FRAME_PERIOD.as_secs_f64())
        .fold(0.0, f64::max)
}

/// Continued input must not exhaust a fixed-distance glide.
#[test]
fn every_glide_shape_sustains_a_spinning_wheel() {
    for shape in GlideShape::ALL {
        let mut engine = momentum_engine_with(|m| {
            m.glide_shape = shape;
            m.max_glide_speed = MomentumScrolling::MAX_GLIDE_SPEED_MAX;
        });
        let source = hidpp_source("mouse", 1);
        let at = drive_wheel(
            &mut engine,
            &source,
            Instant::now(),
            |_| 150.0,
            Duration::from_secs(4),
            &mut Vec::new(),
        );
        let mut late = Vec::new();
        drive_wheel(
            &mut engine,
            &source,
            at,
            |_| 150.0,
            Duration::from_millis(500),
            &mut late,
        );
        // At 2x sensitivity, the base wheel pace alone is 8400 px/s.
        assert!(
            glide_pixels(&late) > 8400.0 * 0.5 * 0.9,
            "{shape:?}: continued input ran out of motion"
        );
    }
}

#[test]
fn a_steady_wheel_continues_at_its_configured_speed() {
    let mut engine = momentum_engine_with(|m| {
        m.max_glide_speed = MomentumScrolling::MAX_GLIDE_SPEED_MAX;
    });
    let mut frames = Vec::new();
    let source = hidpp_source("mouse", 1);
    let at = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 120.0,
        Duration::from_secs(4),
        &mut frames,
    );
    let params = MomentumScrolling {
        enabled: true,
        max_glide_speed: MomentumScrolling::MAX_GLIDE_SPEED_MAX,
        ..MomentumScrolling::default()
    }
    .resolve()
    .expect("on");
    // `drive_wheel` scrolls at 2× sensitivity.
    let launch = glide::launch_speed(WheelSpeed(120.0), 2.0, &params).0;
    let mut late = Vec::new();
    drive_wheel(
        &mut engine,
        &source,
        at,
        |_| 120.0,
        Duration::from_millis(500),
        &mut late,
    );
    let glided = glide_pixels(&late);
    let (least, most) = (launch * 0.5 * 0.85, launch * 0.5 * 1.05);
    assert!(
        (least..=most).contains(&glided),
        "glided {glided:.0} px, expected {least:.0}–{most:.0}"
    );
}

#[test]
fn a_repeated_spin_speeds_the_glide_up_only_the_same_way_and_soon() {
    let spin_twice = |direction: f64, gap: Duration| {
        let mut engine = momentum_engine_with(|m| {
            m.max_glide_speed = MomentumScrolling::MAX_GLIDE_SPEED_MAX;
            m.repeat_boost = 135;
        });
        let source = hidpp_source("mouse", 1);
        let mut first = Vec::new();
        let stopped = drive_wheel(
            &mut engine,
            &source,
            Instant::now(),
            |_| 120.0,
            Duration::from_millis(500),
            &mut first,
        );
        let resumed = run_on(&mut engine, stopped, gap, &mut first);
        let mut second = Vec::new();
        drive_wheel_toward(
            &mut engine,
            &source,
            resumed,
            direction,
            |_| 120.0,
            Duration::from_millis(500),
            &mut second,
        );
        top_glide_speed(&second) / top_glide_speed(&first)
    };
    let soon = Duration::from_millis(150);
    let repeated = spin_twice(1.0, soon);
    assert!(repeated > 1.25, "a repeat sped up only ×{repeated:.2}");
    let reversed = spin_twice(-1.0, soon);
    assert!(
        (reversed - 1.0).abs() < 0.1,
        "the other way sped up ×{reversed:.2}"
    );
    let late = spin_twice(1.0, Duration::from_secs(1));
    assert!(
        (late - 1.0).abs() < 0.1,
        "after the window sped up ×{late:.2}"
    );
}

#[test]
fn spins_glide_no_faster_than_the_max_speed_and_repeats_three_times_it() {
    let mut engine = momentum_engine_with(|m| {
        m.max_glide_speed = MomentumScrolling::MAX_GLIDE_SPEED_MIN;
        m.repeat_boost = MomentumScrolling::REPEAT_BOOST_MAX;
    });
    let source = hidpp_source("mouse", 1);
    let mut frames = Vec::new();
    let mut at = Instant::now();
    for _ in 0..6 {
        at = drive_wheel(
            &mut engine,
            &source,
            at,
            |_| 250.0,
            Duration::from_millis(300),
            &mut frames,
        );
        at = run_on(&mut engine, at, Duration::from_millis(100), &mut frames);
    }
    let top = top_glide_speed(&frames);
    let max = f64::from(MomentumScrolling::MAX_GLIDE_SPEED_MIN);
    assert!(
        top > max * 1.5,
        "repeats never sped past one spin: {top:.0}"
    );
    assert!(
        top <= 3.0 * max * 1.01,
        "glided at {top:.0} px/s past 3 × {max}"
    );

    let mut engine = momentum_engine_with(|m| {
        m.max_glide_speed = MomentumScrolling::MAX_GLIDE_SPEED_MIN;
    });
    let mut one = Vec::new();
    drive_wheel(
        &mut engine,
        &hidpp_source("mouse", 1),
        Instant::now(),
        |_| 250.0,
        Duration::from_millis(300),
        &mut one,
    );
    let top = top_glide_speed(&one);
    assert!(
        top <= max * 1.01,
        "one spin glided at {top:.0} px/s past {max}"
    );
}

/// One entry per 60 Hz frame: the glide's speed in px/s and when it launched,
/// `None` while no glide runs.
fn glide_speeds(
    engine: &mut MomentumEngine,
    reports: &[(Duration, f64)],
) -> Vec<Option<(f64, Instant)>> {
    let source = hidpp_source("mouse", 1);
    let start = Instant::now();
    let end = reports.last().map_or(Duration::ZERO, |r| r.0) + Duration::from_millis(300);
    let mut next = reports.iter().peekable();
    let frame = Duration::from_micros(16_667);
    let mut next_frame = frame;
    let mut t = Duration::ZERO;
    let mut speeds = Vec::new();
    while t <= end {
        let at = start + t;
        while let Some((when, notches)) = next.next_if(|(when, _)| *when <= t) {
            engine.wheel_impulse(
                source.clone(),
                wheel_delta(*notches),
                *notches,
                start + *when,
                &mut |_| {},
            );
        }
        engine.advance_due(at, &mut |_| {});
        if t >= next_frame {
            speeds.push(
                engine
                    .wheels
                    .get(&source)
                    .and_then(WheelState::gliding)
                    .map(|glide| (glide.speed(at).0, glide.launched)),
            );
            next_frame += frame;
        }
        t += Duration::from_millis(1);
    }
    speeds
}

/// The recorded series is of relaxed repeated flicks. A rise in glide speed
/// taken in one frame snaps the page forward.
#[test]
fn recorded_repeated_flicks_glide_without_jumps() {
    let reports: Vec<(Duration, f64)> = include_str!("repeat_flicks_recording.txt")
        .lines()
        .filter(|l| !l.starts_with('#'))
        .flat_map(str::split_whitespace)
        .map(|item| {
            let (us, notches) = item.split_once(':').expect("µs:notches");
            (
                Duration::from_micros(us.parse().expect("µs")),
                notches.parse().expect("notches"),
            )
        })
        .collect();
    let speeds = glide_speeds(&mut momentum_engine(), &reports);
    let glides = speeds
        .windows(2)
        .filter(|w| {
            matches!((w[0], w[1]), (None, Some(_)))
                || matches!((w[0], w[1]), (Some((_, a)), Some((_, b))) if a != b)
        })
        .count();
    assert!(glides >= 5, "only {glides} glides in five series of flicks");
    // A run of rising frames: where it starts, its first speed, and its
    // biggest single-frame rise.
    let mut jumps = Vec::new();
    let mut run: Option<(usize, f64, f64)> = None;
    for (i, w) in speeds.windows(2).enumerate() {
        let rise = match (w[0], w[1]) {
            (Some((before, launched)), Some((after, same)))
                if launched == same && after > before =>
            {
                Some((before, after))
            }
            _ => None,
        };
        run = match (rise, run) {
            (Some((before, after)), Some((start, from, biggest))) => {
                Some((start, from, biggest.max(after - before)))
            }
            (Some((before, after)), None) => Some((i + 1, before, after - before)),
            (None, Some((start, from, biggest))) => {
                let total = w[0].map_or(from, |(speed, _)| speed) - from;
                if total > from * 0.3 && biggest > total * 0.7 {
                    jumps.push((start, from, from + total, biggest));
                }
                None
            }
            (None, None) => None,
        };
    }
    assert!(
        jumps.is_empty(),
        "the glide jumped between frames: {jumps:?}"
    );
}

#[test]
fn a_glide_eases_up_into_its_target_instead_of_jumping() {
    let params = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    }
    .resolve()
    .expect("on");
    let start = Instant::now();
    let mut glide = Glide::new(
        GlideLaunch {
            direction: Direction::Up,
            sensitivity: 1.0,
            boost: 1.0,
            pace: PageSpeed(2000.0),
            speed: PageSpeed(6000.0),
        },
        &params,
        start,
    );
    assert!((glide.speed(start).0 - 2000.0).abs() < 1e-9);
    assert!(glide.speed(start + FRAME_PERIOD).0 < 3600.0);
    let ready = start + Duration::from_millis(140);
    assert!(glide.speed(ready).0 > 5600.0);
    let initial = glide.advance(ready).expect("motion");
    assert!((280.0..840.0).contains(&initial.delta.y));
    let before = glide.speed(ready).0;
    glide.retarget(PageSpeed(12000.0), &params, ready);
    assert!((glide.speed(ready).0 - before).abs() < 1e-9);
    assert!(glide.speed(ready + FRAME_PERIOD).0 < before + (12000.0 - before) * 0.5);
}

/// In notches/s. The finger never lets the wheel stop between flicks.
fn repeated_flicks(t: f64, flicks: u32, gap: f64) -> f64 {
    let index = (t / gap).floor().min(f64::from(flicks - 1));
    let since = t - index * gap;
    (220.0 - 250.0 * since).max(120.0)
}

/// The glide's pixels, and whether any frame fell back to ratchet output after
/// the first glide began.
fn glide_with_chain(repeat_boost: u16, flicks: u32) -> (f64, bool) {
    let mut engine = momentum_engine_with(|m| {
        m.repeat_boost = repeat_boost;
        m.max_glide_speed = MomentumScrolling::MAX_GLIDE_SPEED_MAX;
    });
    let mut frames = Vec::new();
    drive_wheel(
        &mut engine,
        &hidpp_source("mouse", 1),
        Instant::now(),
        |t| repeated_flicks(t, flicks, 0.4),
        Duration::from_secs_f64(0.4 * f64::from(flicks)),
        &mut frames,
    );
    let first_glide = frames
        .iter()
        .position(|f| f.kind == FrameKind::Glide)
        .unwrap_or(frames.len());
    let fell_back = frames[first_glide..]
        .iter()
        .any(|f| f.kind != FrameKind::Glide && f.delta.y != 0.0);
    (glide_pixels(&frames), fell_back)
}

#[test]
fn repeated_flicks_chain_and_speed_the_glide_up() {
    for flicks in [3, 6] {
        let (plain, _) = glide_with_chain(100, flicks);
        let (chained, chained_fell_back) = glide_with_chain(135, flicks);
        assert!(
            !chained_fell_back,
            "{flicks} flicks: a chained re-flick fell back to ratchet output"
        );
        assert!(
            chained > plain * 1.25,
            "{flicks} flicks: chained glide {chained:.0} px vs plain {plain:.0} px"
        );
    }
}

/// The worker sleeps until the engine's next deadline, so an expired deadline
/// would spin it on zero timeouts.
#[test]
fn a_glide_never_leaves_an_expired_deadline_behind() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let mut at = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(400),
        &mut Vec::new(),
    );
    assert!(engine.next_deadline().is_some(), "no glide to step");
    let mut steps = 0;
    while let Some(deadline) = engine.next_deadline() {
        assert!(deadline >= at, "deadline {:?} behind", at - deadline);
        at = deadline;
        engine.advance_due(at, &mut |_| {});
        if let Some(next) = engine.next_deadline() {
            assert!(next > at, "the deadline did not move past {at:?}");
        }
        steps += 1;
        assert!(steps < 10_000, "the glide never ended");
    }
}

#[test]
fn momentum_on_the_main_wheel_leaves_the_thumb_wheel_alone() {
    let mut engine = momentum_engine();
    let thumb = thumb_source("mouse", 1);
    let start = Instant::now();
    let mut frames = Vec::new();
    // Registers the wheel for momentum.
    engine.wheel_impulse(
        hidpp_source("mouse", 1),
        wheel(0.0, 1.0),
        1.0,
        start,
        &mut |f| frames.push(f),
    );
    let at = start + Duration::from_millis(20);
    engine.impulse(thumb, wheel(3.0, 0.0), at, &mut |f| frames.push(f));
    drive_wheel(
        &mut engine,
        &hidpp_source("mouse", 1),
        at,
        |_| 200.0,
        Duration::from_millis(400),
        &mut frames,
    );
    assert!(
        frames.iter().any(|f| f.kind == FrameKind::Glide),
        "the main wheel never glided"
    );
    let thumb_frames: Vec<&ScrollFrame> = frames.iter().filter(|f| f.delta.x != 0.0).collect();
    assert!(
        thumb_frames
            .iter()
            .all(|f| f.unit == FrameUnit::Ticks && f.kind == FrameKind::Eased),
        "the thumb wheel took the main wheel's momentum output"
    );
    let thumb_total: f64 = thumb_frames.iter().map(|f| f.delta.x).sum();
    assert!(
        (thumb_total - 3.0).abs() < 1e-9,
        "the thumb wheel scrolled {thumb_total} of 3 ticks"
    );
}

#[test]
fn cancelling_a_session_cancels_both_its_wheels() {
    let mut engine = momentum_engine();
    let start = Instant::now();
    let mut frames = Vec::new();
    engine.wheel_impulse(
        hidpp_source("mouse", 1),
        wheel(0.0, 1.0),
        1.0,
        start,
        &mut |f| {
            frames.push(f);
        },
    );
    engine.impulse(thumb_source("mouse", 1), wheel(2.0, 0.0), start, &mut |f| {
        frames.push(f);
    });
    engine.impulse(thumb_source("other", 1), wheel(2.0, 0.0), start, &mut |f| {
        frames.push(f);
    });
    engine.cancel_session(
        &HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse"), 1),
        &mut |f| {
            frames.push(f);
        },
    );
    assert!(!engine.active.contains_key(&hidpp_source("mouse", 1)));
    assert!(!engine.active.contains_key(&thumb_source("mouse", 1)));
    assert!(!engine.wheels.contains_key(&hidpp_source("mouse", 1)));
    assert!(engine.active.contains_key(&thumb_source("other", 1)));
}

/// With smoothing off the thumb wheel scrolls in a phased gesture.
#[test]
fn momentum_steps_stay_out_of_the_thumb_wheels_phased_gesture() {
    let mut engine = momentum_engine();
    let start = Instant::now();
    let mut frames = Vec::new();
    engine.phased_impulse(thumb_source("mouse", 1), wheel(1.0, 0.0), start, &mut |f| {
        frames.push(f);
    });
    engine.wheel_impulse(
        hidpp_source("mouse", 1),
        wheel(0.0, 1.0),
        1.0,
        start + Duration::from_millis(10),
        &mut |f| frames.push(f),
    );
    let mut at = start;
    while at < start + Duration::from_millis(400) {
        engine.advance_due(at, &mut |f| frames.push(f));
        at += Duration::from_millis(1);
    }
    let main: Vec<&ScrollFrame> = frames.iter().filter(|f| f.delta.y != 0.0).collect();
    assert!(!main.is_empty());
    assert!(
        main.iter()
            .all(|f| f.kind == FrameKind::Eased && f.unit == FrameUnit::Pixels),
        "a main-wheel step joined the thumb's phased gesture: {main:?}"
    );
    let px: f64 = main.iter().map(|f| f.delta.y).sum();
    let per_notch = f64::from(MomentumScrolling::default().pixels_per_notch);
    assert!(
        (px - per_notch).abs() < 1e-9,
        "scrolled {px} px of {per_notch}"
    );
    let thumb: Vec<SmoothScrollPhase> = frames
        .iter()
        .filter(|f| f.kind == FrameKind::Phased)
        .map(|f| f.phase)
        .collect();
    assert_eq!(thumb.first(), Some(&SmoothScrollPhase::Began));
    assert_eq!(thumb.last(), Some(&SmoothScrollPhase::Ended));
}

/// The catch must end the driven glide so the slow strokes are emitted
/// individually.
#[test]
fn slow_strokes_after_a_long_spin_and_a_catch_still_scroll() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let mut frames = Vec::new();
    // Spinning on well past the default glide's 1.2 s.
    let caught = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(2500),
        &mut frames,
    );
    assert!(
        matches!(
            engine.wheels.get(&source).map(|s| &s.glide),
            Some(GlideState::Gliding(_))
        ),
        "the glide stopped under the spinning wheel"
    );
    let resumed = run_on(&mut engine, caught, Duration::from_millis(150), &mut frames);
    let mut strokes = Vec::new();
    let mut at = resumed;
    for _ in 0..5 {
        engine.wheel_impulse(source.clone(), wheel(0.0, 1.0), 1.0, at, &mut |f| {
            strokes.push(f);
        });
        at = run_on(&mut engine, at, Duration::from_millis(70), &mut strokes);
    }
    let scrolled: f64 = strokes
        .iter()
        .filter(|f| f.kind != FrameKind::Glide)
        .map(in_ticks)
        .sum();
    assert!(
        (scrolled - 5.0).abs() < 1e-6,
        "only {scrolled} of 5 slow notches scrolled after the catch"
    );
}

#[test]
fn each_wheel_follows_its_own_devices_momentum_settings() {
    let mut engine = ScrollEngine::default();
    let gliding = hidpp_source("mouse", 1);
    let plain = hidpp_source("other", 1);
    let on = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    }
    .resolve();
    let start = Instant::now();
    let mut frames = Vec::new();
    engine.wheel_impulse(gliding.clone(), wheel(0.0, 1.0), 1.0, on, start, &mut |f| {
        frames.push(f);
    });
    engine.wheel_impulse(plain.clone(), wheel(0.0, 1.0), 1.0, None, start, &mut |f| {
        frames.push(f);
    });
    assert!(engine.wheels.contains_key(&gliding));
    assert!(!engine.wheels.contains_key(&plain));
    assert!(engine.pixels_for(&gliding).is_some());
    assert_eq!(engine.pixels_for(&plain), None);
}

/// The high-resolution reports from both observed Chrome slowdowns.
#[test]
fn recorded_sustained_flicks_do_not_crawl_while_the_wheel_keeps_turning() {
    let reports: Vec<(Duration, f64)> = include_str!("sustained_flicks_recording.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .flat_map(str::split_whitespace)
        .map(|item| {
            let (us, notches) = item.split_once(':').expect("timestamp:notches");
            (
                Duration::from_micros(us.parse().expect("microseconds")),
                notches.parse().expect("notches"),
            )
        })
        .collect();
    for sign in [1.0, -1.0] {
        let mut engine = momentum_engine_with(|m| {
            m.pixels_per_notch = 52;
            m.max_glide_speed = 15000;
            m.glide_ms = 550;
            m.repeat_boost = 150;
        });
        let source = hidpp_source("mouse", 1);
        let start = Instant::now();
        let mut next = reports.iter().peekable();
        let mut bins = [0.0_f64; 100];
        for ms in 0..10000 {
            let t = Duration::from_millis(ms);
            let at = start + t;
            while let Some((when, notches)) = next.next_if(|(when, _)| *when <= t) {
                engine.wheel_impulse(
                    source.clone(),
                    wheel(0.0, *notches * sign),
                    *notches * sign,
                    start + *when,
                    &mut |frame| {
                        bins[usize::try_from(ms / 100).expect("bin")] += frame.delta.y.abs() * 10.0;
                    },
                );
            }
            engine.advance_due(at, &mut |frame| {
                bins[usize::try_from(ms / 100).expect("bin")] += frame.delta.y.abs() * 10.0;
            });
        }
        let lows = [
            bins[60..65].iter().copied().fold(f64::MAX, f64::min),
            bins[84..89].iter().copied().fold(f64::MAX, f64::min),
        ];
        // Wheel input stays around 100 notches/s: a 52px notch gives roughly
        // 5200px/s even without the repeat boost. Allow 20% for the varying input.
        assert!(
            lows.iter().all(|speed| *speed >= 4160.0),
            "continued input crawled: {lows:?} px/s"
        );
        assert!(
            bins[99].abs() < f64::EPSILON,
            "output continued after the finger stop"
        );
    }
}

#[test]
fn a_long_glide_keeps_wheel_movement_and_still_stops() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let start = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |_| 200.0,
        Duration::from_millis(2500),
        &mut Vec::new(),
    );
    assert!(matches!(
        engine.wheels.get(&source).map(|s| &s.glide),
        Some(GlideState::Gliding(_))
    ));
    let mut frames = Vec::new();
    let stopped = drive_wheel(
        &mut engine,
        &source,
        start,
        |_| 200.0,
        Duration::from_millis(100),
        &mut frames,
    );
    let pixels: f64 = frames.iter().map(|frame| frame.delta.y).sum();
    assert!(
        pixels > f64::from(MomentumScrolling::default().max_glide_speed) * 0.1 * 0.9,
        "continued wheel movement only scrolled {pixels} px"
    );
    let mut late = Vec::new();
    let from = run_on(
        &mut engine,
        stopped,
        Duration::from_millis(100),
        &mut Vec::new(),
    );
    run_on(&mut engine, from, Duration::from_millis(100), &mut late);
    assert!(
        late.iter().all(|frame| frame.delta.is_zero()),
        "wheel output continued after a stop"
    );
}

/// Must not alternate between boosted surges and a decaying tail. The recording
/// is the second live capture, including its idle lead-in.
#[test]
fn recorded_steady_input_does_not_make_scroll_speed_pulse() {
    let reports: Vec<(Duration, f64)> = include_str!("uneven_flicks_recording.txt")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .flat_map(str::split_whitespace)
        .map(|item| {
            let (us, n) = item.split_once(':').expect("timestamp:notches");
            (
                Duration::from_micros(us.parse().expect("microseconds")),
                n.parse().expect("notches"),
            )
        })
        .collect();
    for sign in [1.0, -1.0] {
        let mut engine = momentum_engine_with(|m| {
            m.pixels_per_notch = 52;
            m.max_glide_speed = 15000;
            m.glide_ms = 550;
            m.repeat_boost = 150;
        });
        let source = hidpp_source("mouse", 1);
        let start = Instant::now();
        let mut next = reports.iter().peekable();
        let mut bins = [0.0_f64; 155];
        let mut last_output = None;
        for ms in 0..15500 {
            let t = Duration::from_millis(ms);
            let at = start + t;
            let bin = usize::try_from(ms / 100).expect("bin");
            let mut emit = |frame: ScrollFrame| {
                if ms >= 7500 {
                    assert!(
                        frame.delta.y * sign >= 0.0,
                        "output reversed against the wheel"
                    );
                }
                if (10000..13000).contains(&ms) && !frame.delta.is_zero() {
                    assert_eq!(
                        frame.kind,
                        FrameKind::Glide,
                        "a second output stream interrupted the glide"
                    );
                    if let Some(last) = last_output {
                        assert!(
                            at.duration_since(last) >= FRAME_PERIOD,
                            "wheel input emitted between scheduled frames"
                        );
                    }
                    last_output = Some(at);
                }
                bins[bin] += frame.delta.y.abs() * 10.0;
            };
            while let Some((when, n)) = next.next_if(|(when, _)| *when <= t) {
                engine.wheel_impulse(
                    source.clone(),
                    wheel(0.0, *n * sign),
                    *n * sign,
                    start + *when,
                    &mut emit,
                );
            }
            engine.advance_due(at, &mut emit);
        }
        let low = bins[100..130].iter().copied().fold(f64::MAX, f64::min);
        let high = bins[100..130].iter().copied().fold(0.0, f64::max);
        assert!(
            high / low < 1.8,
            "steady wheel input produced a speed swing of {:.2}×",
            high / low
        );
        assert!(
            bins[154].abs() < f64::EPSILON,
            "output continued after the wheel stopped"
        );
    }
}

#[test]
fn a_slower_wheel_target_eases_down_without_a_jump_or_reversal() {
    let momentum = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    }
    .resolve()
    .expect("on");
    for direction in [Direction::Up, Direction::Down] {
        let start = Instant::now();
        let mut glide = Glide::new(
            GlideLaunch {
                direction,
                sensitivity: 1.0,
                boost: 1.0,
                pace: PageSpeed(6000.0),
                speed: PageSpeed(6000.0),
            },
            &momentum,
            start,
        );
        let changed = start + Duration::from_millis(20);
        glide.advance(changed).expect("initial motion");
        let before = glide.speed(changed).0;
        glide.retarget(PageSpeed(2000.0), &momentum, changed);
        assert!(
            (glide.speed(changed).0 - before).abs() < 1e-9,
            "retargeting snapped the velocity"
        );
        let next = glide.speed(changed + FRAME_PERIOD).0;
        assert!(
            next < before && next > before * 0.5,
            "the slowdown jumped in one frame"
        );
        for frame in 1..=30 {
            if let Some(output) = glide.advance(changed + FRAME_PERIOD * frame) {
                assert!(
                    output.delta.y * direction.sign() > 0.0,
                    "the slowdown scrolled backwards"
                );
            }
        }
    }
}

#[test]
fn tracking_reaches_its_target_for_every_coast_setting_and_cadence() {
    for shape in GlideShape::ALL {
        for glide_ms in [150, 400, 1200] {
            let params = MomentumScrolling {
                enabled: true,
                glide_shape: shape,
                glide_ms,
                ..MomentumScrolling::default()
            }
            .resolve()
            .expect("on");
            for step_ms in [8, 16, 33] {
                let start = Instant::now();
                let mut glide = Glide::new(
                    GlideLaunch {
                        direction: Direction::Up,
                        sensitivity: 1.0,
                        boost: 1.0,
                        pace: PageSpeed(0.0),
                        speed: PageSpeed(10000.0),
                    },
                    &params,
                    start,
                );
                for ms in (step_ms..=4000).step_by(step_ms) {
                    let at = start + Duration::from_millis(u64::try_from(ms).expect("ms"));
                    glide.advance(at);
                    glide.retarget(PageSpeed(10000.0), &params, at);
                }
                let speed = glide.speed(start + Duration::from_secs(4)).0;
                assert!(
                    (speed - 10000.0).abs() < 0.01,
                    "{shape:?}, {glide_ms}ms, {step_ms}ms cadence: target 10000, got {speed}"
                );
            }
        }
    }
}

#[test]
fn tracking_conserves_distance_across_target_changes_and_frame_cadences() {
    let params = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    }
    .resolve()
    .expect("on");
    let mut distances = Vec::new();
    for step_ms in [8_u64, 16, 33] {
        let start = Instant::now();
        let mut glide = Glide::new(
            GlideLaunch {
                direction: Direction::Up,
                sensitivity: 1.0,
                boost: 1.0,
                pace: PageSpeed(1000.0),
                speed: PageSpeed(8000.0),
            },
            &params,
            start,
        );
        let commands = [(103, 12000.0), (307, 4000.0), (709, 10000.0), (911, 0.0)];
        let mut commands = commands.into_iter().peekable();
        let mut distance = 0.0;
        for ms in 1..=2000 {
            let at = start + Duration::from_millis(ms);
            if let Some((_, target)) = commands.next_if(|(when, _)| *when == ms) {
                glide.retarget(PageSpeed(target), &params, at);
            }
            if (ms % step_ms == 0 || ms == 2000)
                && let Some(frame) = glide.advance(at)
            {
                assert!(frame.delta.y >= 0.0);
                distance += frame.delta.y;
            }
        }
        distances.push(distance);
    }
    for distance in &distances[1..] {
        assert!(
            (distance - distances[0]).abs() < 1e-6,
            "output cadence changed travelled distance: {distances:?}"
        );
    }
}

/// A naturally slowing wheel may never trigger a finger-stop rule.
#[test]
fn a_natural_spin_down_finishes_and_leaves_no_frame_deadline() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let mut frames = Vec::new();
    let end = drive_wheel(
        &mut engine,
        &source,
        Instant::now(),
        |t| (200.0 - 33.0 * t).max(0.0),
        Duration::from_secs(7),
        &mut frames,
    );
    run_on(&mut engine, end, Duration::from_secs(3), &mut frames);
    assert!(frames.iter().any(|frame| frame.kind == FrameKind::Glide));
    assert!(
        engine.next_deadline().is_none(),
        "natural coast kept the worker ticking forever"
    );
    assert!(matches!(
        engine.wheels.get(&source).map(|state| &state.glide),
        Some(GlideState::Idle { .. })
    ));
}

#[test]
fn quiet_input_coasts_with_the_configured_shape_and_length() {
    for shape in GlideShape::ALL {
        for glide_ms in [150, 400, 1200] {
            let params = MomentumScrolling {
                enabled: true,
                glide_shape: shape,
                glide_ms,
                ..MomentumScrolling::default()
            }
            .resolve()
            .expect("on");
            let start = Instant::now();
            let mut velocity = Velocity::new(PageSpeed(6000.0), PageSpeed(0.0), &params, start);
            let mut distance = 0.0;
            for ms in (7..7000).step_by(7) {
                let at = start + Duration::from_millis(ms);
                // Repeated zero measurements must not restart the coast.
                velocity.retarget(PageSpeed(0.0), &params, at);
                distance += velocity.advance(at);
            }
            let end = start + Duration::from_secs(7);
            distance += velocity.advance(end);
            let expected = 6000.0 * f64::from(glide_ms) / 1000.0;
            assert!(
                (distance - expected).abs() < 1e-6,
                "{shape:?}: {distance} != {expected}"
            );
            assert!(velocity.speed(end).0.abs() < f64::EPSILON);
            assert!(velocity.finished(end));
        }
    }
}

#[test]
fn coast_completion_waits_for_its_final_distance_to_be_emitted() {
    let params = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    }
    .resolve()
    .expect("on");
    let start = Instant::now();
    let mut velocity = Velocity::new(PageSpeed(6000.0), PageSpeed(0.0), &params, start);
    let end = start + Duration::from_secs(7);
    assert!(!velocity.finished(end));
    let distance = velocity.advance(end);
    assert!((distance - 2400.0).abs() < 1e-6);
    assert!(velocity.finished(end));
}
