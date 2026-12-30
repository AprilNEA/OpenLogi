//! Synthetic motion-model traces. These values are algorithm fixtures, not
//! measurements captured from physical hardware.

use std::ops::{Deref, DerefMut};

use openlogi_core::config::{GlideShape, MomentumParams, MomentumScrolling};

use super::*;

/// `pulse_curve` fixtures at quarter progress (independently computed).
const PULSE_AT_QUARTER: f64 = 0.379_833_339_323_793;
const PULSE_AT_HALF: f64 = 0.792_393_601_411_713;
const PULSE_AT_EIGHTH: f64 = 0.109_992_273_800_805;

fn source() -> ScrollSource {
    ScrollSource::current_hook()
}

/// The main wheel of a HID++ capture session.
fn hidpp_source(device_key: &str, epoch: u64) -> ScrollSource {
    ScrollSource::Hidpp(
        HidppSessionId::with_epoch(device_key, epoch),
        HidppWheel::Main,
    )
}

/// The thumb wheel of a HID++ capture session.
fn thumb_source(device_key: &str, epoch: u64) -> ScrollSource {
    ScrollSource::Hidpp(
        HidppSessionId::with_epoch(device_key, epoch),
        HidppWheel::Thumb,
    )
}

fn wheel(x: f64, y: f64) -> WheelDelta {
    WheelDelta { x, y }
}

fn tuning(step: f64, duration_ms: u64, max_gain: f64) -> MotionTuning {
    MotionTuning {
        step,
        duration: Duration::from_millis(duration_ms),
        max_gain,
        distance_scale: WheelDelta::UNIT,
        preaccelerated: false,
    }
}

/// Step 1×, pre-accelerated input: gain stays off (as the worker forces on
/// that path) and quick reversals cool down.
fn preaccelerated() -> MotionTuning {
    MotionTuning {
        preaccelerated: true,
        ..tuning(1.0, 100, 1.0)
    }
}

/// Step 1×, no acceleration: every tick animates exactly its own distance.
fn neutral() -> MotionTuning {
    tuning(1.0, 100, 1.0)
}

/// How many pulses a smoothed motion has in flight.
fn pulse_count(motion: &ActiveMotion) -> usize {
    match &motion.shape {
        MotionShape::Pulses { pulses, .. } => pulses.len(),
        MotionShape::Crisp(_) => 0,
    }
}

fn cumulative(frames: &[ScrollFrame]) -> WheelDelta {
    frames
        .iter()
        .fold(WheelDelta::ZERO, |sum, frame| sum.plus(frame.delta))
}

fn assert_delta(actual: WheelDelta, expected: WheelDelta) {
    const EPSILON: f64 = 1.0e-9;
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
fn pulse_curve_is_normalized_clamped_and_monotone() {
    assert!(pulse_curve(-1.0).abs() < f64::EPSILON);
    assert!(pulse_curve(0.0).abs() < f64::EPSILON);
    assert!((pulse_curve(1.0) - 1.0).abs() < f64::EPSILON);
    assert!((pulse_curve(2.0) - 1.0).abs() < f64::EPSILON);
    assert!((pulse_curve(0.125) - PULSE_AT_EIGHTH).abs() < 1.0e-9);
    assert!((pulse_curve(0.25) - PULSE_AT_QUARTER).abs() < 1.0e-9);
    assert!((pulse_curve(0.5) - PULSE_AT_HALF).abs() < 1.0e-9);

    let mut previous = 0.0;
    for sample in 1..=100 {
        let value = pulse_curve(f64::from(sample) / 100.0);
        assert!(value > previous, "curve dips at sample {sample}");
        previous = value;
    }
}

#[test]
fn accel_gain_follows_the_published_curve() {
    // A notched wheel at one tick per `dt` ms fills the window with `70/dt`
    // ticks, reproducing the classic per-interval fixtures.
    assert!(
        (accel_gain(7.0, 7.0) - 2.0).abs() < f64::EPSILON,
        "dt 10 ms"
    );
    assert!(
        (accel_gain(14.0, 7.0) - 3.5).abs() < f64::EPSILON,
        "dt 5 ms"
    );
    assert!(
        (accel_gain(3.5, 7.0) - 1.25).abs() < f64::EPSILON,
        "dt 20 ms"
    );
    assert!(
        (accel_gain(70.0 / 30.0, 7.0) - 1.0).abs() < f64::EPSILON,
        "dt 30 ms is the neutral rate"
    );
    assert!(
        (accel_gain(1.0, 7.0) - 1.0).abs() < f64::EPSILON,
        "a lone tick never gains"
    );
    assert!(
        (accel_gain(0.0, 7.0) - 1.0).abs() < f64::EPSILON,
        "an empty window never gains"
    );
    assert!(
        (accel_gain(70.0, 7.0) - 7.0).abs() < f64::EPSILON,
        "cap binds"
    );
    assert!(
        (accel_gain(70.0, 1.0) - 1.0).abs() < f64::EPSILON,
        "max_gain 1 disables acceleration"
    );
}

#[test]
fn synthetic_ratchet_tick_travels_step_distance_and_finishes_exactly() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(
        source(),
        wheel(0.0, 1.0),
        base,
        tuning(3.0, 100, 1.0),
        &mut |frame| {
            frames.push(frame);
        },
    );

    engine.advance_due(base + Duration::from_millis(25), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 3.0 * PULSE_AT_QUARTER));

    engine.advance_due(base + Duration::from_millis(50), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 3.0 * PULSE_AT_HALF));

    engine.advance_due(base + Duration::from_millis(100), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 3.0));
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
fn synthetic_burst_superposes_and_conserves_scaled_input() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    for (millis, delta) in [(0, 0.25), (10, 0.25), (20, 0.25)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            tuning(2.0, 100, 1.0),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(200), &mut |frame| {
        frames.push(frame);
    });

    assert_delta(cumulative(&frames), wheel(0.0, 1.5));
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_fast_ticks_gain_amplitude_deterministically() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // A notched wheel at 10 ms per tick: the k-th tick sees k ticks in the
    // window, gaining `((1 + 30k/70) / 2).max(1)` — the rate ramps as the
    // window fills and reaches the classic curve's 2× at steady state.
    for millis in (0..=70).step_by(10) {
        engine.impulse(
            source(),
            wheel(0.0, 1.0),
            base + Duration::from_millis(millis),
            tuning(1.0, 100, 7.0),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(300), &mut |frame| {
        frames.push(frame);
    });

    // Gains: 1, 1, 16/14, 19/14, 22/14, 25/14, 28/14, 31/14 → 169/14 total.
    assert_delta(cumulative(&frames), wheel(0.0, 169.0 / 14.0));
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_frame_interval_ticks_coalesce_and_cap_at_max_gain() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // 40 ticks over two frame intervals: a monster free-spin burst. Ticks
    // inside one frame interval coalesce into the newest pulse, and once the
    // window holds `70 × (2×7 − 1) / 30 ≈ 30.3` ticks the configured cap
    // pins every later gain at 7×.
    for tick in 0..40 {
        engine.impulse(
            source(),
            wheel(0.0, 1.0),
            base + Duration::from_micros(tick * 400),
            tuning(1.0, 100, 7.0),
            &mut |frame| frames.push(frame),
        );
    }
    assert_eq!(
        engine.active.values().map(pulse_count).sum::<usize>(),
        2,
        "the 16 ms burst merges into one pulse per frame interval"
    );
    engine.advance_due(base + Duration::from_millis(300), &mut |frame| {
        frames.push(frame);
    });

    // Gains: 1× for ticks 1–2, `(7 + 3k)/14` ramp for 3–30 (sum 113), the
    // 7× cap for 31–40 → 2 + 113 + 70 = 185 total.
    assert_delta(cumulative(&frames), wheel(0.0, 185.0));
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_reversal_superposes_and_conserves_net_input() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, neutral(), &mut |frame| {
        frames.push(frame);
    });
    engine.impulse(
        source(),
        wheel(0.0, -1.5),
        base + Duration::from_millis(40),
        neutral(),
        &mut |frame| frames.push(frame),
    );

    engine.advance_due(base + Duration::from_millis(200), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -0.5));
    assert_eq!(
        frames.last().map(|frame| frame.phase),
        Some(SmoothScrollPhase::Ended)
    );
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_opposing_impulses_cancel_before_output() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, neutral(), &mut |frame| {
        frames.push(frame);
    });
    engine.impulse(source(), wheel(0.0, -1.0), base, neutral(), &mut |frame| {
        frames.push(frame);
    });

    assert!(frames.is_empty());
    assert!(engine.active.is_empty());
}

#[test]
fn synthetic_delayed_frames_use_absolute_time_not_frame_count() {
    let base = Instant::now();
    let mut dense = ScrollEngine::default();
    let mut dense_frames = Vec::new();
    dense.impulse(
        source(),
        wheel(0.0, 1.0),
        base,
        tuning(2.0, 100, 1.0),
        &mut |frame| {
            dense_frames.push(frame);
        },
    );
    for millis in (8..=80).step_by(8) {
        dense.advance_due(base + Duration::from_millis(millis), &mut |frame| {
            dense_frames.push(frame);
        });
    }

    let mut delayed = ScrollEngine::default();
    let mut delayed_frames = Vec::new();
    delayed.impulse(
        source(),
        wheel(0.0, 1.0),
        base,
        tuning(2.0, 100, 1.0),
        &mut |frame| {
            delayed_frames.push(frame);
        },
    );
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
    assert_delta(cumulative(&dense_frames), wheel(0.0, 2.0));
    assert_delta(cumulative(&delayed_frames), wheel(0.0, 2.0));
}

#[test]
fn synthetic_sparse_impulses_form_separate_finite_pulses() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, neutral(), &mut |frame| {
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
        neutral(),
        &mut |frame| frames.push(frame),
    );
    engine.advance_due(base + Duration::from_millis(400), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 3.0));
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
    engine.impulse(source(), wheel(1.0, 0.0), base, neutral(), &mut |frame| {
        frames.push(frame);
    });
    engine.cancel_all(&mut |frame| frames.push(frame));
    assert!(frames.is_empty());

    engine.impulse(source(), wheel(1.0, 0.0), base, neutral(), &mut |frame| {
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
    assert_delta(cumulative(&frames), wheel(PULSE_AT_QUARTER, 0.0));
}

#[test]
fn concurrent_sources_share_one_balanced_output_stream() {
    let base = Instant::now();
    let first = hidpp_source("mouse-a", 1);
    let second = hidpp_source("mouse-b", 1);
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(first, wheel(1.0, 0.0), base, neutral(), &mut |frame| {
        frames.push(frame);
    });
    engine.impulse(second, wheel(0.0, 1.0), base, neutral(), &mut |frame| {
        frames.push(frame);
    });
    engine.advance_due(base + Duration::from_millis(25), &mut |frame| {
        frames.push(frame);
    });
    engine.advance_due(base + Duration::from_millis(100), &mut |frame| {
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

/// A session's wheels are separate sources, so each keeps a rate window of
/// its own: with the thumb wheel bound to vertical scrolling, a fast
/// thumb-wheel spin must not raise the gain on a slow main-wheel notch.
#[test]
fn a_thumb_wheel_spin_does_not_accelerate_the_main_wheel() {
    let session = HidppSessionId::with_epoch("mouse-a", 1);
    let main = ScrollSource::Hidpp(session.clone(), HidppWheel::Main);
    let thumb = ScrollSource::Hidpp(session, HidppWheel::Thumb);
    let accelerating = tuning(1.0, 100, 7.0);
    // Twelve thumb-wheel ticks 2 ms apart, then, inside the same rate
    // window, one main-wheel notch.
    let scrolled = |with_main_notch: bool| {
        let base = Instant::now();
        let mut engine = ScrollEngine::default();
        let mut frames = Vec::new();
        for tick in 0..12 {
            engine.impulse(
                thumb.clone(),
                wheel(0.0, 1.0),
                base + Duration::from_millis(2 * tick),
                accelerating,
                &mut |frame| frames.push(frame),
            );
        }
        if with_main_notch {
            engine.impulse(
                main.clone(),
                wheel(0.0, 1.0),
                base + Duration::from_millis(24),
                accelerating,
                &mut |frame| frames.push(frame),
            );
        }
        engine.advance_due(base + Duration::from_millis(400), &mut |frame| {
            frames.push(frame);
        });
        assert!(engine.active.is_empty());
        cumulative(&frames).y
    };
    let spin = scrolled(false);
    assert!(spin > 12.0, "the spin itself accelerates: {spin}");
    let both = scrolled(true);
    assert!(
        (both - (spin + 1.0)).abs() < 1e-9,
        "the notch after a spin scrolled {}, not 1",
        both - spin
    );
}

#[test]
fn source_cancellation_does_not_interrupt_another_source() {
    let base = Instant::now();
    let first = hidpp_source("mouse-a", 1);
    let second = hidpp_source("mouse-b", 1);
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(first.clone(), wheel(1.0, 0.0), base, neutral(), &mut |_| {});
    engine.impulse(
        second.clone(),
        wheel(0.0, 1.0),
        base,
        neutral(),
        &mut |_| {},
    );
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

    engine.advance_due(base + Duration::from_millis(100), &mut |frame| {
        frames.push(frame);
    });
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
    let glide = Duration::from_millis(100);
    engine.impulse(
        hidpp_source("mouse-b", 1),
        wheel(1.0, 0.0),
        base,
        tuning(1.0, 100, 1.0),
        &mut |f| {
            frames.push(f);
        },
    );

    // The smooth motion completes first (100 ms pulse) while the phased gesture
    // is still inside its idle window (120 ms), so the stream must stay open.
    engine.advance_due(base + glide, &mut |f| frames.push(f));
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
    engine.impulse(
        source(),
        wheel(0.0, 1.0),
        base,
        tuning(1.0, 100, 1.0),
        &mut |f| frames.push(f),
    );
    engine.advance_due(base + Duration::from_millis(100), &mut |f| {
        frames.push(f);
    });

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
        tuning(1.0, 100, 1.0),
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

/// An engine whose smoothed main wheels all report one mouse's
/// momentum-scrolling settings, as the dispatcher passes them for it.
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

    /// One main-wheel impulse under this engine's settings.
    fn wheel_impulse(
        &mut self,
        source: ScrollSource,
        impulse: WheelDelta,
        notches: f64,
        at: Instant,
        emit: &mut impl FnMut(ScrollFrame),
    ) {
        self.engine
            .wheel_impulse(source, impulse, notches, self.momentum, at, neutral(), emit);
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

/// An engine with momentum scrolling on at its default settings.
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
    // A wheel that does not use momentum keeps its existing native units.
    let direct = ScrollFrame::new(wheel(0.5, -2.0), SmoothScrollPhase::Changed, false);
    assert_delta(direct.wheel_delta(), wheel(0.5, -2.0));
}

/// A frame's distance in wheel ticks, whatever unit it was posted in.
fn in_ticks(frame: &ScrollFrame) -> f64 {
    match frame.unit {
        FrameUnit::Ticks => frame.delta.y,
        FrameUnit::Pixels { per_tick } => frame.delta.y / per_tick,
    }
}

/// Drive a diverted main wheel through the engine: one report per 7.5 ms
/// poll at `speed(t)` notches/s for `duration`, advancing due frames every
/// millisecond. Answers the instant after the last report.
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

/// [`drive_wheel`] with the wheel turning toward `direction` (±1). Ticks
/// arrive the way dispatch hands them over: raw notches and the scaled
/// impulse both signed in the scroll direction, here at 2× sensitivity.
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

    // The finger stops the wheel: no report after `stopped`. Momentum must
    // end within the detector's latency and never resume, and settling ticks
    // must not scroll.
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
        WheelPhase::Stopped(_)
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

/// A finger catches a free spin to flick it again: the catch ends the glide
/// at once, and the push that follows scrolls straight away — its second
/// notch is no longer the wheel settling — instead of being swallowed until
/// the settle time has run out (#2435).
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
    // The catch: the wheel goes quiet until the detector reads a stop.
    let mut at = caught;
    while !matches!(
        engine.wheels.get(&source).map(|s| s.detector.phase()),
        Some(WheelPhase::Stopped(_))
    ) {
        engine.advance_due(at, &mut |f| frames.push(f));
        at += Duration::from_millis(1);
        assert!(
            at - caught < Duration::from_millis(100),
            "the catch never read as a stop"
        );
    }
    let stopped = at;
    // The flick on: a notch every poll the same way, as the recorded
    // repeated flicks push the wheel right after each catch.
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

/// Momentum scrolling off: the smoothed wheel eases in ticks exactly as any
/// other wheel, however fast it spins.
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
        // Eased ratchet frames before the onset go the same way.
        assert!(frames.iter().all(|f| f.delta.y * direction >= 0.0));
    }
}

fn wheel_delta(notches: f64) -> WheelDelta {
    WheelDelta { x: 0.0, y: notches }
}

/// A ratchet reversal scrolls back smoothly: the page goes forward, turns
/// once and goes back, without lurching back and forth.
#[test]
fn a_confirmed_reversal_turns_the_page_around_once() {
    let mut engine = momentum_engine();
    let source = hidpp_source("mouse", 1);
    let start = Instant::now();
    // Ratchet ticks one way, then the other way soon after.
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

/// Only a wheel a finger stops mid-spin springs back: a one-notch
/// correction right after ratchet scrolling scrolls back, not held and
/// dropped as a bounce.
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

/// With momentum scrolling on, the smoothed wheel's eased output is posted
/// in pixels at the configured distance per notch; any other wheel keeps
/// easing in ticks.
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
        neutral(),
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
    assert!(
        main_wheel
            .iter()
            .all(|f| f.unit == FrameUnit::Pixels { per_tick })
    );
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

/// Momentum scrolling's notch steps are crisp — linear and done within
/// [`CRISP_STEP_DURATION`] — while other wheels keep the pulse model.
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
    while at <= start + Duration::from_millis(100) {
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
    // Linear: every full frame moves the same distance.
    let full = &moved[..moved.len() - 1];
    assert!(
        full.windows(2).all(|w| (w[0] - w[1]).abs() < 1e-9),
        "uneven linear steps: {moved:?}"
    );
}

/// A finger stopping a free-spinning wheel can make it spring back a step:
/// that step never scrolls the page backwards.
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

/// A finger reversing a free-spinning wheel without a pause first ends the
/// glide, and the page turns around with the wheel instead of gliding on
/// the old way.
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
    // poll at this speed) may the old glide run on; once the page turns,
    // it never goes forward again.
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

/// An engine with momentum scrolling on, `change` applied to its defaults.
fn momentum_engine_with(change: impl FnOnce(&mut MomentumScrolling)) -> MomentumEngine {
    let mut momentum = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    };
    change(&mut momentum);
    MomentumEngine::new(momentum)
}

/// Run the engine's frames on from `from` for `duration`, a millisecond at a
/// time, with no wheel reports.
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

/// The glide's pixels across `frames`.
fn glide_pixels(frames: &[ScrollFrame]) -> f64 {
    frames
        .iter()
        .filter(|f| f.kind == FrameKind::Glide)
        .map(|f| f.delta.y)
        .sum()
}

/// The fastest glide frame across `frames`, px/s: frames are a frame
/// period apart, so each carries its speed times that period.
fn top_glide_speed(frames: &[ScrollFrame]) -> f64 {
    frames
        .iter()
        .filter(|f| f.kind == FrameKind::Glide)
        .map(|f| f.delta.y.abs() / FRAME_PERIOD.as_secs_f64())
        .fold(0.0, f64::max)
}

/// Every response shape must sustain a steady wheel instead of exhausting
/// a fixed-distance glide under continued input.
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

/// A wheel held at a steady speed continues scrolling near its configured
/// launch speed, rather than consuming one glide-length distance budget.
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
    let launch = glide::launch_speed(120.0, 2.0, &params);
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

/// Spin, catch the wheel, and spin again: within the repeat window the same
/// way, the second glide launches faster by the repeat speed-up; the other
/// way, or after the window, it launches as any spin does.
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

/// One spin never glides faster than the max glide speed; however often the
/// wheel is spun again, repeats take it at most three times past it.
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

/// Each 60 Hz frame's glide speed, px/s, and when that glide launched
/// (`None` while no glide runs), as `reports` of `(µs, notches)` drive the
/// engine.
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
                    .map(|glide| (glide.speed(at), glide.launched)),
            );
            next_frame += frame;
        }
        t += Duration::from_millis(1);
    }
    speeds
}

/// The recorded series of relaxed repeated flicks (`repeat_flicks_recording.txt`),
/// replayed: within a glide every rise of its speed — the measure of a
/// speeding-up spin, a repeat's speed-up — is a ramp over several frames,
/// never a step. A rise taken in one frame snaps the page forward.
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
    // biggest single-frame rise. No single frame may carry most of a run
    // that rose by a good share.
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

/// Active speed transitions preserve velocity, reach their target, and
/// emit the integral of the transition rather than a whole target-speed step.
#[test]
fn a_glide_eases_up_into_its_target_instead_of_jumping() {
    let params = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    }
    .resolve()
    .expect("on");
    let start = Instant::now();
    let mut glide = Glide::new(Direction::Up, 1.0, 1.0, (2000.0, 6000.0), &params, start);
    assert!((glide.speed(start) - 2000.0).abs() < 1e-9);
    assert!(glide.speed(start + FRAME_PERIOD) < 3600.0);
    let ready = start + Duration::from_millis(140);
    assert!(glide.speed(ready) > 5600.0);
    let initial = glide
        .advance(ready, params.pixels_per_notch())
        .expect("motion");
    assert!((280.0..840.0).contains(&initial.delta.y));
    let before = glide.speed(ready);
    glide.retarget(12000.0, &params, ready);
    assert!((glide.speed(ready) - before).abs() < 1e-9);
    assert!(glide.speed(ready + FRAME_PERIOD) < before + (12000.0 - before) * 0.5);
}

/// A wheel flicked again every `gap` seconds: each flick spins it up to 220
/// notches/s, and it slows toward 120 until the next — the finger never lets
/// it stop.
fn repeated_flicks(t: f64, flicks: u32, gap: f64) -> f64 {
    let index = (t / gap).floor().min(f64::from(flicks - 1));
    let since = t - index * gap;
    (220.0 - 250.0 * since).max(120.0)
}

/// `flicks` repeated flicks at `repeat_boost`: the glide's pixels, and
/// whether any frame fell back to ratchet output after the first glide began.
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

/// The worker sleeps until the engine's next deadline. While a glide runs,
/// stepping to that deadline must always leave the next one in the future;
/// an expired deadline would spin the worker on zero timeouts.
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

/// With momentum scrolling on, the main wheel's momentum stays its own: the
/// thumb wheel of the same session keeps easing in ticks, and a main-wheel
/// glide starting does not drop the thumb's unfinished motion.
#[test]
fn momentum_on_the_main_wheel_leaves_the_thumb_wheel_alone() {
    let mut engine = momentum_engine();
    let thumb = thumb_source("mouse", 1);
    let start = Instant::now();
    let mut frames = Vec::new();
    // A main-wheel tick registers the wheel for momentum…
    engine.wheel_impulse(
        hidpp_source("mouse", 1),
        wheel(0.0, 1.0),
        1.0,
        start,
        &mut |f| frames.push(f),
    );
    // …then the thumb scrolls while the main wheel spins up into a glide.
    let at = start + Duration::from_millis(20);
    engine.impulse(thumb, wheel(3.0, 0.0), at, neutral(), &mut |f| {
        frames.push(f);
    });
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

/// A session ending cancels both of its wheels, and another session's
/// motion carries on.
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
    engine.impulse(
        thumb_source("mouse", 1),
        wheel(2.0, 0.0),
        start,
        neutral(),
        &mut |f| {
            frames.push(f);
        },
    );
    engine.impulse(
        thumb_source("other", 1),
        wheel(2.0, 0.0),
        start,
        neutral(),
        &mut |f| {
            frames.push(f);
        },
    );
    engine.cancel_session(&HidppSessionId::with_epoch("mouse", 1), &mut |f| {
        frames.push(f);
    });
    assert!(!engine.active.contains_key(&hidpp_source("mouse", 1)));
    assert!(!engine.active.contains_key(&thumb_source("mouse", 1)));
    assert!(!engine.wheels.contains_key(&hidpp_source("mouse", 1)));
    assert!(engine.active.contains_key(&thumb_source("other", 1)));
}

/// With smoothing off the thumb wheel scrolls in a phased gesture. Main-wheel
/// steps under momentum scrolling stay out of it: phaseless pixels at the
/// configured distance, whether or not the thumb just moved — and the
/// thumb's gesture still ends with its own phase.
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
        main.iter().all(|f| f.kind == FrameKind::Eased
            && f.unit
                == FrameUnit::Pixels {
                    per_tick: f64::from(MomentumScrolling::default().pixels_per_notch)
                }),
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

/// After a long spin, a finger catches the wheel and scrolls on slowly
/// the same way. The catch must end the driven glide so those slow strokes
/// are emitted individually.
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
    // The finger holds the wheel still for 150 ms…
    let resumed = run_on(&mut engine, caught, Duration::from_millis(150), &mut frames);
    // …then scrolls one notch every 70 ms, the same way.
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

/// Each wheel follows the settings its own reports carry: a mouse with
/// momentum scrolling off keeps easing in ticks beside one that glides.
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
    engine.wheel_impulse(
        gliding.clone(),
        wheel(0.0, 1.0),
        1.0,
        on,
        start,
        neutral(),
        &mut |f| {
            frames.push(f);
        },
    );
    engine.wheel_impulse(
        plain.clone(),
        wheel(0.0, 1.0),
        1.0,
        None,
        start,
        neutral(),
        &mut |f| {
            frames.push(f);
        },
    );
    assert!(engine.wheels.contains_key(&gliding));
    assert!(!engine.wheels.contains_key(&plain));
    assert!(engine.pixels_for(&gliding).is_some());
    assert_eq!(engine.pixels_for(&plain), None);
}

/// Replays the high-resolution reports from both observed Chrome slowdowns.
/// A steadily driven wheel must not lose almost all of its scrolling pace.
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

/// A long-running wheel must keep scrolling; stopping it cancels output.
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

/// Steady repeated input must not alternate between boosted surges and a
/// decaying tail. Replay the second live capture, including its idle lead-in.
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

/// Retargeting downward must preserve instantaneous velocity and emit only
/// forward distance while easing into the slower pace.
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
        let mut glide = Glide::new(direction, 1.0, 1.0, (6000.0, 6000.0), &momentum, start);
        let changed = start + Duration::from_millis(20);
        glide
            .advance(changed, momentum.pixels_per_notch())
            .expect("initial motion");
        let before = glide.speed(changed);
        glide.retarget(2000.0, &momentum, changed);
        assert!(
            (glide.speed(changed) - before).abs() < 1e-9,
            "retargeting snapped the velocity"
        );
        let next = glide.speed(changed + FRAME_PERIOD);
        assert!(
            next < before && next > before * 0.5,
            "the slowdown jumped in one frame"
        );
        for frame in 1..=30 {
            if let Some(output) =
                glide.advance(changed + FRAME_PERIOD * frame, momentum.pixels_per_notch())
            {
                assert!(
                    output.delta.y * direction.sign() > 0.0,
                    "the slowdown scrolled backwards"
                );
            }
        }
    }
}

/// A held velocity target must be reached independently of the configured
/// coast shape/length and output cadence.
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
                let mut glide = Glide::new(Direction::Up, 1.0, 1.0, (0.0, 10000.0), &params, start);
                for ms in (step_ms..=4000).step_by(step_ms) {
                    let at = start + Duration::from_millis(u64::try_from(ms).expect("ms"));
                    glide.advance(at, params.pixels_per_notch());
                    glide.retarget(10000.0, &params, at);
                }
                let speed = glide.speed(start + Duration::from_secs(4));
                assert!(
                    (speed - 10000.0).abs() < 0.01,
                    "{shape:?}, {glide_ms}ms, {step_ms}ms cadence: target 10000, got {speed}"
                );
            }
        }
    }
}

/// Target updates between output frames must retain all distance. Different
/// sampling cadences must observe the same integrated velocity trajectory.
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
        let mut glide = Glide::new(Direction::Up, 1.0, 1.0, (1000.0, 8000.0), &params, start);
        let commands = [(103, 12000.0), (307, 4000.0), (709, 10000.0), (911, 0.0)];
        let mut commands = commands.into_iter().peekable();
        let mut distance = 0.0;
        for ms in 1..=2000 {
            let at = start + Duration::from_millis(ms);
            if let Some((_, target)) = commands.next_if(|(when, _)| *when == ms) {
                glide.retarget(target, &params, at);
            }
            if (ms % step_ms == 0 || ms == 2000)
                && let Some(frame) = glide.advance(at, params.pixels_per_notch())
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

/// A naturally slowing wheel may never trigger a finger-stop rule. Once its
/// remaining coast has finished, the worker must return to idle.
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

/// Quiet-input coasting keeps the configured distance and duration for every
/// shape, while active tracking is independent of those coast settings.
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
            let mut velocity = Velocity::new(6000.0, 0.0, &params, start);
            let mut distance = 0.0;
            for ms in (7..7000).step_by(7) {
                let at = start + Duration::from_millis(ms);
                // Repeated zero measurements must not restart the coast.
                velocity.retarget(0.0, &params, at);
                distance += velocity.advance(at);
            }
            let end = start + Duration::from_secs(7);
            distance += velocity.advance(end);
            let expected = 6000.0 * f64::from(glide_ms) / 1000.0;
            assert!(
                (distance - expected).abs() < 1e-6,
                "{shape:?}: {distance} != {expected}"
            );
            assert!(velocity.speed(end).abs() < f64::EPSILON);
            assert!(velocity.finished(end));
        }
    }
}

/// Completion cannot discard a final coast distance that has not reached an
/// output frame yet, even when no frames were sampled during the coast.
#[test]
fn coast_completion_waits_for_its_final_distance_to_be_emitted() {
    let params = MomentumScrolling {
        enabled: true,
        ..MomentumScrolling::default()
    }
    .resolve()
    .expect("on");
    let start = Instant::now();
    let mut velocity = Velocity::new(6000.0, 0.0, &params, start);
    let end = start + Duration::from_secs(7);
    assert!(!velocity.finished(end));
    let distance = velocity.advance(end);
    assert!((distance - 2400.0).abs() < 1e-6);
    assert!(velocity.finished(end));
}

#[test]
fn same_sign_input_never_emits_an_opposing_frame() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    for millis in [0, 10, 20, 50] {
        engine.impulse(
            source(),
            wheel(0.0, 1.0),
            base + Duration::from_millis(millis),
            tuning(3.0, 360, 7.0),
            &mut |frame| frames.push(frame),
        );
    }
    for millis in (8..=600).step_by(8) {
        engine.advance_due(base + Duration::from_millis(millis), &mut |frame| {
            frames.push(frame);
        });
    }

    assert!(frames.iter().all(|frame| frame.delta.y >= 0.0));
    // Window gains: 1, 1, 16/14, 19/14 → 4.5 ticks at step 3.
    assert_delta(cumulative(&frames), wheel(0.0, 3.0 * 4.5));
    assert!(engine.active.is_empty());
}

#[test]
fn free_spin_burst_keeps_the_pulse_count_bounded() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    let long_glide = tuning(1.0, 1000, 1.0);
    for millis in 0..600 {
        engine.impulse(
            source(),
            wheel(0.0, 0.1),
            base + Duration::from_millis(millis),
            long_glide,
            &mut |frame| frames.push(frame),
        );
    }
    let pulses = engine.active.values().map(pulse_count).max().unwrap_or(0);
    assert!(pulses <= MAX_PULSES, "{pulses} pulses exceed the bound");

    engine.advance_due(base + Duration::from_millis(2000), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 60.0));
    assert!(engine.active.is_empty());
}

#[test]
fn a_tick_merged_past_the_pulse_cap_keeps_its_own_duration() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    let long_glide = tuning(1.0, 1000, 1.0);
    // Fill the source to the cap, let it glide for a while, then land one
    // more tick. Only ticks of differing durations can fill it: each gets a
    // pulse of its own instead of merging within the frame window. The extra
    // tick merges into the newest pulse, which by now is well into its
    // animation.
    let ticks = u64::try_from(MAX_PULSES).expect("the cap fits in u64");
    for index in 0..ticks {
        engine.impulse(
            source(),
            wheel(0.0, 0.1),
            base + Duration::from_millis(index),
            tuning(1.0, 1000 - index % 2, 1.0),
            &mut |frame| frames.push(frame),
        );
    }
    let motion = engine.active.get(&source()).expect("source is live");
    assert_eq!(pulse_count(motion), MAX_PULSES);
    engine.advance_due(base + Duration::from_millis(900), &mut |frame| {
        frames.push(frame);
    });
    let before = cumulative(&frames);
    engine.impulse(
        source(),
        wheel(0.0, 10.0),
        base + Duration::from_millis(900),
        long_glide,
        &mut |frame| frames.push(frame),
    );
    let motion = engine.active.get(&source()).expect("source is live");
    // The merged tick starts from rest at its own arrival and animates for
    // its own full duration instead of finishing at the older pulse's
    // deadline (1126 ms).
    assert_eq!(pulse_count(motion), MAX_PULSES);
    assert_eq!(motion.ends_at(), Some(base + Duration::from_millis(1900)));
    // Nothing of the new tick's 10 lines is emitted at its own timestamp.
    let at_arrival = cumulative(&frames).minus(before);
    assert!(at_arrival.y.abs() < 1e-9, "{} jumped ahead", at_arrival.y);

    engine.advance_due(base + Duration::from_millis(2000), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 128.0 * 0.1 + 10.0));
    assert!(engine.active.is_empty());
}

/// A wheel reporting faster than the frame cadence, under the longest
/// duration, never fills the pulse cap, so its steady input scrolls at a
/// steady speed: once the first pulses have run out, every stretch of input
/// scrolls exactly its own distance.
#[test]
fn steady_input_under_the_longest_duration_scrolls_steadily() {
    let longest = u64::from(u16::from(
        openlogi_core::config::SmoothScrollDurationMs::MAX,
    ));
    let frame = u64::try_from(FRAME_PERIOD.as_millis()).expect("a frame is milliseconds");
    for spacing in [1, 3, frame] {
        // Ticks inside a frame of a pulse's first tick merge into it, so the
        // stream starts a pulse every `stretch` and repeats with that period.
        let ticks_per_stretch = frame.div_ceil(spacing);
        let stretch = ticks_per_stretch * spacing;
        let base = Instant::now();
        let mut engine = ScrollEngine::default();
        let mut most_pulses = 0;
        let mut scrolled = 0.0;
        for index in 0..3 * longest / spacing {
            let millis = index * spacing;
            engine.impulse(
                source(),
                wheel(0.0, 1.0),
                base + Duration::from_millis(millis),
                tuning(1.0, longest, 1.0),
                &mut |frame| scrolled += frame.delta.y,
            );
            most_pulses = most_pulses.max(engine.active.values().map(pulse_count).sum());
            if (millis + spacing) % stretch == 0 {
                if millis > longest + 2 * stretch {
                    #[expect(clippy::cast_precision_loss, reason = "a handful of ticks")]
                    let expected = ticks_per_stretch as f64;
                    assert!(
                        (scrolled - expected).abs() < 1e-6,
                        "{scrolled} lines for {expected} ticks, {spacing} ms apart, at {millis} ms"
                    );
                }
                scrolled = 0.0;
            }
        }
        assert!(
            most_pulses < MAX_PULSES,
            "{most_pulses} pulses at {spacing} ms spacing reach the cap"
        );
    }
}

#[test]
fn a_live_duration_change_gives_the_next_tick_its_own_pulse() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, 1.0), base, neutral(), &mut |frame| {
        frames.push(frame);
    });
    // Reloaded to a 500 ms glide 4 ms later: inside the frame window, yet the
    // tick must not merge into (and re-time) motion accepted under the old
    // duration. It animates on its own for the new duration; the first
    // pulse still ends at its original 100 ms.
    engine.impulse(
        source(),
        wheel(0.0, 1.0),
        base + Duration::from_millis(4),
        tuning(1.0, 500, 1.0),
        &mut |frame| frames.push(frame),
    );
    let motion = engine.active.get(&source()).expect("source is live");
    assert_eq!(pulse_count(motion), 2);
    let MotionShape::Pulses { pulses, .. } = &motion.shape else {
        panic!("a smoothed wheel moves by pulses");
    };
    assert_eq!(
        pulses.iter().map(Pulse::ends_at).collect::<Vec<_>>(),
        [
            base + Duration::from_millis(100),
            base + Duration::from_millis(504)
        ]
    );

    engine.advance_due(base + Duration::from_millis(600), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 2.0));
    assert!(engine.active.is_empty());
}

/// Acceleration rates each direction of a wheel on its own. A tick against
/// a fast spin, whether a flick back or a free-spin wheel's backward jitter,
/// starts unaccelerated instead of inheriting the spin's gain, and it takes
/// nothing from the spin when that resumes.
#[test]
fn a_tick_against_a_fast_spin_starts_unaccelerated() {
    let accelerating = tuning(1.0, 100, 7.0);
    let scrolled = |ticks: &[(u64, f64)]| {
        let base = Instant::now();
        let mut engine = ScrollEngine::default();
        let mut frames = Vec::new();
        for &(millis, lines) in ticks {
            engine.impulse(
                source(),
                wheel(0.0, lines),
                base + Duration::from_millis(millis),
                accelerating,
                &mut |frame| frames.push(frame),
            );
        }
        engine.advance_due(base + Duration::from_millis(400), &mut |frame| {
            frames.push(frame);
        });
        assert!(engine.active.is_empty());
        cumulative(&frames).y
    };
    let spin: Vec<(u64, f64)> = (0..10).map(|tick| (5 * tick, -1.0)).collect();
    let spin_alone = scrolled(&spin);
    assert!(
        spin_alone < -10.0,
        "the spin itself accelerates: {spin_alone}"
    );

    let flicked_back = scrolled(&[spin.as_slice(), &[(55, 1.0)]].concat());
    assert!(
        (flicked_back - (spin_alone + 1.0)).abs() < 1e-9,
        "the tick back scrolled {}, not 1",
        flicked_back - spin_alone
    );

    // The spin resumes after the stray tick as if it had not happened.
    let resumed = scrolled(&[spin.as_slice(), &[(52, 1.0), (55, -1.0)]].concat());
    let unbroken = scrolled(&[spin.as_slice(), &[(55, -1.0)]].concat());
    assert!(
        (resumed - (unbroken + 1.0)).abs() < 1e-9,
        "resumed {resumed}, unbroken {unbroken}"
    );
}

#[test]
fn acceleration_windows_are_kept_per_axis() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // The same vertical ramp as `synthetic_fast_ticks_gain_amplitude_deterministically`
    // (169/14 total), interleaved with one slow horizontal tick: its own axis
    // window holds a single tick, so it gains nothing from the fast vertical
    // stream sharing the source.
    for millis in (0..=70).step_by(10) {
        engine.impulse(
            source(),
            wheel(0.0, 1.0),
            base + Duration::from_millis(millis),
            tuning(1.0, 100, 7.0),
            &mut |frame| frames.push(frame),
        );
    }
    engine.impulse(
        source(),
        wheel(1.0, 0.0),
        base + Duration::from_millis(72),
        tuning(1.0, 100, 7.0),
        &mut |frame| frames.push(frame),
    );
    engine.advance_due(base + Duration::from_millis(300), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(1.0, 169.0 / 14.0));
    assert!(engine.active.is_empty());
}

#[test]
fn reversal_cooldown_scales_by_time_since_the_departed_direction() {
    const EPSILON: f64 = 1.0e-9;
    let base = Instant::now();
    let at = |millis| base + Duration::from_millis(millis);
    let mut cooldown = ReversalCooldown::default();
    // First input commits a direction unscaled.
    assert!((cooldown.attenuate(-5.0, at(0)) + 5.0).abs() < EPSILON);
    // A flip 68 ms later (the measured hot case) passes 68/400 of its value.
    assert!((cooldown.attenuate(4.0, at(68)) - 4.0 * 0.17).abs() < EPSILON);
    // The committed new direction keeps ramping against the same reference
    // (2.0 stays below the knee, so only the ramp scales it).
    assert!((cooldown.attenuate(4.0, at(200)) - 4.0 * 0.5).abs() < EPSILON);
    // Once the ramp elapses only the knee compression remains, fading with
    // the corrective burst's age (332 ms of the 2000 ms recovery).
    let compressed = 3.25 + (4.0 - 3.25) * (332.0 / 2000.0);
    assert!((cooldown.attenuate(4.0, at(400)) - compressed).abs() < EPSILON);
    // Ticks under a cooldown apart keep the axis warm, so the recovery
    // window, not a cold restart, decides when the compression ends: still
    // fading late in the window (1832 ms of 2000)…
    for millis in [700, 1000, 1300, 1600] {
        cooldown.attenuate(4.0, at(millis));
    }
    let fading = 3.25 + (4.0 - 3.25) * (1832.0 / 2000.0);
    assert!((cooldown.attenuate(4.0, at(1900)) - fading).abs() < EPSILON);
    // …and unscaled once the corrective burst is a full recovery old.
    assert!((cooldown.attenuate(4.0, at(2068)) - 4.0).abs() < EPSILON);
}

/// Instants, in milliseconds, for the reversal state tables below.
struct Reversals {
    base: Instant,
}

impl Reversals {
    /// When every tick of the tables arrives.
    const NOW: u64 = 1000;

    fn at(&self, millis: u64) -> Instant {
        self.base + Duration::from_millis(millis)
    }

    fn flip(&self, departed_at: u64, started_at: u64) -> Flip {
        Flip {
            departed_at: self.at(departed_at),
            started_at: self.at(started_at),
        }
    }

    fn run(&self, distance: f64, last_at: u64) -> Run {
        Run {
            distance,
            last_at: self.at(last_at),
        }
    }

    fn starting(&self, heading: Heading, distance: f64, last_at: u64) -> ReversalCooldown {
        ReversalCooldown::Starting {
            heading,
            run: self.run(distance, last_at),
        }
    }

    fn travel(&self, heading: Heading, last_at: u64, recovering: Option<Flip>) -> Travel {
        Travel {
            heading,
            last_at: self.at(last_at),
            recovering,
        }
    }

    /// The state a tick of the tables leaves when it goes on in, or takes, a
    /// direction.
    fn scrolling(&self, heading: Heading, recovering: Option<Flip>) -> ReversalCooldown {
        ReversalCooldown::Scrolling(self.travel(heading, Self::NOW, recovering))
    }

    fn flipping(&self, from: Travel, started_at: u64, run: Run) -> ReversalCooldown {
        ReversalCooldown::Flipping {
            from,
            started_at: self.at(started_at),
            run,
        }
    }

    /// Check what +0.125, −0.125, +1 and −1 lead to from `state`, and that
    /// neither an empty tick nor time short of a cooldown moves it.
    fn assert_edges(&self, state: ReversalCooldown, nexts: &[ReversalCooldown; 4]) {
        let now = self.at(Self::NOW);
        for (value, expected) in [0.125, -0.125, 1.0, -1.0].into_iter().zip(nexts) {
            let mut cooldown = state;
            cooldown.attenuate(value, now);
            assert_eq!(cooldown, *expected, "{state:?} after {value}");
        }
        let mut cooldown = state;
        cooldown.attenuate(0.0, self.at(5000));
        assert_eq!(cooldown, state, "an empty tick changes nothing");
        assert_eq!(state.settled(now), state, "{state:?} is still warm");
    }
}

#[test]
fn an_axis_without_a_direction_takes_one_only_at_the_commit_floor() {
    use Heading::{Negative, Positive};
    const NOW: u64 = Reversals::NOW;

    let t = Reversals {
        base: Instant::now(),
    };
    t.assert_edges(
        ReversalCooldown::Cold,
        &[
            t.starting(Positive, 0.125, NOW),
            t.starting(Negative, 0.125, NOW),
            t.scrolling(Positive, None),
            t.scrolling(Negative, None),
        ],
    );
    t.assert_edges(
        t.starting(Positive, 0.25, 950),
        &[
            t.starting(Positive, 0.375, NOW),
            t.starting(Negative, 0.125, NOW),
            t.scrolling(Positive, None),
            t.scrolling(Negative, None),
        ],
    );
    // Small ticks take the direction together.
    let mut summed = t.starting(Positive, 0.4, 950);
    summed.attenuate(0.125, t.at(NOW));
    assert_eq!(summed, t.scrolling(Positive, None));
}

#[test]
fn a_committed_direction_yields_only_to_a_committed_flip() {
    use Heading::{Negative, Positive};
    const NOW: u64 = Reversals::NOW;

    let t = Reversals {
        base: Instant::now(),
    };
    for recovering in [None, Some(t.flip(800, 850))] {
        let from = t.travel(Positive, 900, recovering);
        t.assert_edges(
            ReversalCooldown::Scrolling(from),
            &[
                t.scrolling(Positive, recovering),
                t.flipping(from, NOW, t.run(0.125, NOW)),
                t.scrolling(Positive, recovering),
                t.scrolling(Negative, Some(t.flip(900, NOW))),
            ],
        );
        t.assert_edges(
            t.flipping(from, 920, t.run(0.25, 950)),
            &[
                t.scrolling(Positive, recovering),
                t.flipping(from, 920, t.run(0.375, NOW)),
                t.scrolling(Positive, recovering),
                t.scrolling(Negative, Some(t.flip(900, 920))),
            ],
        );
        // Small ticks take the direction together, the flip dated from the first.
        let mut summed = t.flipping(from, 920, t.run(0.4, 950));
        summed.attenuate(-0.125, t.at(NOW));
        assert_eq!(summed, t.scrolling(Negative, Some(t.flip(900, 920))));
    }
}

#[test]
fn time_alone_only_ever_cools_an_axis_down() {
    use Heading::{Negative, Positive};

    let t = Reversals {
        base: Instant::now(),
    };
    for recovering in [None, Some(t.flip(800, 850))] {
        let from = t.travel(Positive, 900, recovering);
        let flipping = t.flipping(from, 920, t.run(0.25, 950));
        assert_eq!(flipping.settled(t.at(1299)), flipping);
        // The departed direction goes cold before the run against it does:
        // the run goes on, with nothing left to reverse, for a full cooldown
        // from its latest tick.
        for millis in [1300, 1349] {
            assert_eq!(
                flipping.settled(t.at(millis)),
                t.starting(Negative, 0.25, 950)
            );
        }
        assert_eq!(flipping.settled(t.at(1350)), ReversalCooldown::Cold);
        let scrolling = ReversalCooldown::Scrolling(from);
        assert_eq!(scrolling.settled(t.at(1299)), scrolling);
        assert_eq!(scrolling.settled(t.at(1300)), ReversalCooldown::Cold);
    }
    let starting = t.starting(Positive, 0.25, 950);
    assert_eq!(starting.settled(t.at(1349)), starting);
    assert_eq!(starting.settled(t.at(1350)), ReversalCooldown::Cold);

    // A recovery lasts its full window from the flip's first tick, and is
    // dropped when its direction goes on after that.
    let recovering = Some(t.flip(800, 850));
    let from = t.travel(Positive, 2800, recovering);
    for state in [
        ReversalCooldown::Scrolling(from),
        t.flipping(from, 2810, t.run(0.25, 2820)),
    ] {
        for (millis, kept) in [(2849, recovering), (2850, None)] {
            let mut cooldown = state;
            cooldown.attenuate(1.0, t.at(millis));
            assert_eq!(
                cooldown,
                ReversalCooldown::Scrolling(t.travel(Positive, millis, kept))
            );
        }
    }
}

#[test]
fn jitter_during_a_committed_reversal_keeps_its_recovery() {
    const EPSILON: f64 = 1.0e-9;
    let base = Instant::now();
    let at = |millis| base + Duration::from_millis(millis);
    let mut steady = ReversalCooldown::default();
    let mut jittered = ReversalCooldown::default();
    for cooldown in [&mut steady, &mut jittered] {
        cooldown.attenuate(8.0, at(0));
        cooldown.attenuate(-8.0, at(40));
    }
    // A sub-commit tick back the old way is itself cooled, but the corrective
    // direction resuming must still ramp from the original flip.
    jittered.attenuate(0.2, at(60));
    let expected = steady.attenuate(-8.0, at(80));
    assert!((expected + 8.0 * 0.2).abs() < EPSILON, "{expected}");
    let resumed = jittered.attenuate(-8.0, at(80));
    assert!(
        (resumed - expected).abs() < EPSILON,
        "{resumed} vs {expected}"
    );
}

#[test]
fn jitter_does_not_keep_the_departed_direction_warm() {
    const EPSILON: f64 = 1.0e-9;
    let base = Instant::now();
    let at = |millis| base + Duration::from_millis(millis);
    let mut cooldown = ReversalCooldown::default();
    cooldown.attenuate(-5.0, at(0));
    // Free-spin jitter at the end of the flick is cooled, but it is not
    // scrolling: it must not extend the departed direction's window.
    assert!((cooldown.attenuate(0.2, at(50)) - 0.2 * 0.125).abs() < EPSILON);
    // 420 ms after the departed direction's last tick the flip is cold, so
    // it starts fresh: neither ramped nor knee-compressed, and nor is the
    // burst that follows.
    let flip = cooldown.attenuate(8.0, at(420));
    assert!((flip - 8.0).abs() < EPSILON, "{flip}");
    let burst = cooldown.attenuate(8.0, at(500));
    assert!((burst - 8.0).abs() < EPSILON, "{burst}");
}

#[test]
fn jitter_on_a_cold_axis_cannot_take_the_direction() {
    const EPSILON: f64 = 1.0e-9;
    let base = Instant::now();
    let at = |millis| base + Duration::from_millis(millis);
    let mut cooldown = ReversalCooldown::default();
    cooldown.attenuate(-5.0, at(0));
    cooldown.attenuate(0.2, at(300));
    // The departed direction goes cold under this tick, which passes whole,
    // but 0.4 of jitter in all is still below the commit floor…
    assert!((cooldown.attenuate(0.2, at(420)) - 0.2).abs() < EPSILON);
    // …so the main direction resuming is not a reversal.
    for millis in [440, 520] {
        let resumed = cooldown.attenuate(-8.0, at(millis));
        assert!((resumed + 8.0).abs() < EPSILON, "{millis} ms: {resumed}");
    }

    // Likewise for jitter that outlasts a committed reversal's warm axis:
    // the corrective direction resuming after it starts fresh.
    let mut cooldown = ReversalCooldown::default();
    cooldown.attenuate(8.0, at(0));
    cooldown.attenuate(-8.0, at(40));
    cooldown.attenuate(0.1, at(300));
    cooldown.attenuate(0.1, at(450));
    let resumed = cooldown.attenuate(-8.0, at(470));
    assert!((resumed + 8.0).abs() < EPSILON, "{resumed}");
}

#[test]
fn a_slow_flip_keeps_its_distance_when_the_departed_direction_goes_cold() {
    const EPSILON: f64 = 1.0e-9;
    let base = Instant::now();
    let at = |millis| base + Duration::from_millis(millis);
    let mut cooldown = ReversalCooldown::default();
    cooldown.attenuate(-5.0, at(0));
    assert!((cooldown.attenuate(0.3, at(300)) - 0.3 * 0.75).abs() < EPSILON);
    // The departed direction is cold by now, so this tick passes whole, and
    // with the first one it crosses the commit floor: the flip is committed,
    // fresh, with nothing left to recover from…
    assert!((cooldown.attenuate(0.3, at(420)) - 0.3).abs() < EPSILON);
    // …so a counter-tick is jitter against the new direction, and the burst
    // that follows runs unscaled.
    assert!((cooldown.attenuate(-0.1, at(440)) + 0.1 * 0.05).abs() < EPSILON);
    for millis in [460, 540] {
        let burst = cooldown.attenuate(8.0, at(millis));
        assert!((burst - 8.0).abs() < EPSILON, "{millis} ms: {burst}");
    }
}

#[test]
fn opposing_ticks_a_cooldown_apart_do_not_add_up_to_a_flip() {
    const EPSILON: f64 = 1.0e-9;
    let base = Instant::now();
    let at = |millis| base + Duration::from_millis(millis);
    let mut cooldown = ReversalCooldown::default();
    cooldown.attenuate(-5.0, at(0));
    // Stray ticks seconds apart are each jitter on their own: together they
    // cross the commit floor, but they never take the direction…
    assert!((cooldown.attenuate(0.3, at(500)) - 0.3).abs() < EPSILON);
    assert!((cooldown.attenuate(0.3, at(5000)) - 0.3).abs() < EPSILON);
    // …so the main direction resuming right after is not a reversal.
    let resumed = cooldown.attenuate(-8.0, at(5020));
    assert!((resumed + 8.0).abs() < EPSILON, "{resumed}");
}

#[test]
fn a_cold_axis_has_no_direction_to_reverse() {
    const EPSILON: f64 = 1.0e-9;
    let base = Instant::now();
    let at = |millis| base + Duration::from_millis(millis);
    let mut cooldown = ReversalCooldown::default();
    cooldown.attenuate(-5.0, at(0));
    // Once the axis is cold, ticks either way below the commit floor pass
    // whole, and a sub-commit tick the old way does not revive the old
    // direction for the burst after it to reverse.
    assert!((cooldown.attenuate(0.3, at(500)) - 0.3).abs() < EPSILON);
    assert!((cooldown.attenuate(-0.1, at(520)) + 0.1).abs() < EPSILON);
    for millis in [540, 620] {
        let burst = cooldown.attenuate(8.0, at(millis));
        assert!((burst - 8.0).abs() < EPSILON, "{millis} ms: {burst}");
    }
}

#[test]
fn reversal_compression_tames_the_corrective_burst_and_fades() {
    const EPSILON: f64 = 1.0e-9;
    let base = Instant::now();
    let at = |millis| base + Duration::from_millis(millis);
    let mut cooldown = ReversalCooldown::default();
    assert!((cooldown.attenuate(-5.0, at(0)) + 5.0).abs() < EPSILON);
    // A flip 300 ms later is still on the ramp (3/4) and fully compressed:
    // 8 × 0.75 = 6 lines → 3 + 3/4 at the burst's start.
    assert!((cooldown.attenuate(8.0, at(300)) - 3.75).abs() < EPSILON);
    // The burst keeps the axis warm. Past the ramp it is still compressed
    // above the knee (8 → 3 + 5/4), and halfway through recovery the
    // compression has faded halfway.
    for millis in (400..1300).step_by(100) {
        cooldown.attenuate(8.0, at(millis));
    }
    assert!((cooldown.attenuate(8.0, at(1300)) - (4.25 + 3.75 * 0.5)).abs() < EPSILON);
    // Past recovery the burst runs at full magnitude again.
    for millis in (1400..2300).step_by(100) {
        cooldown.attenuate(8.0, at(millis));
    }
    assert!((cooldown.attenuate(8.0, at(2300)) - 8.0).abs() < EPSILON);
}

#[test]
fn quick_reversal_of_preaccelerated_input_restarts_cold() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // Hot downward stream, then an opposing tick 40 ms after its last tick:
    // the reversal passes only 40/400 of its pre-accelerated magnitude.
    for (millis, delta) in [(0, -5.0), (50, -5.0), (90, 5.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            preaccelerated(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(300), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -5.0 - 5.0 + 0.5));
    assert!(engine.active.is_empty());
}

#[test]
fn leisurely_reversal_starts_fresh_and_unscaled() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // The opposing tick arrives a full cooldown after the departed
    // direction's last tick: the OS curve is cold again, the source's
    // reversal state has expired, and the tick passes whole — not even the
    // knee compression applies to a flip that is not a corrective flick.
    for (millis, delta) in [(0, -5.0), (50, -5.0), (460, 5.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            preaccelerated(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(700), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -10.0 + 5.0));
    assert!(engine.active.is_empty());
}

#[test]
fn end_of_flick_jitter_does_not_turn_the_resumed_scroll_into_a_reversal() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // Two jitter ticks back up, the second a full cooldown after the
    // flick: it passes whole, and the downward scroll resuming 20 ms later
    // is not cooled as a flip away from it.
    for (millis, delta) in [(0, -5.0), (300, 0.2), (420, 0.2), (440, -8.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            preaccelerated(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(900), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -5.0 + 0.15 + 0.2 - 8.0));
    assert!(engine.active.is_empty());
}

#[test]
fn a_slow_flip_that_commits_after_the_cooldown_starts_fresh() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // The opposing run starts warm and commits once the departed direction
    // is cold: the counter-tick after it is jitter, and the burst is whole.
    for (millis, delta) in [(0, -5.0), (300, 0.3), (420, 0.3), (440, -0.1), (460, 8.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            preaccelerated(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(900), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(
        cumulative(&frames),
        wheel(0.0, -5.0 + 0.225 + 0.3 - 0.005 + 8.0),
    );
    assert!(engine.active.is_empty());
}

#[test]
fn the_other_axis_does_not_change_how_a_cold_axis_restarts() {
    // The same vertical input, with and without a horizontal tick keeping
    // the source alive while the vertical axis goes cold: either way the
    // vertical axis restarts uncommitted, and the burst passes whole.
    let vertical = [(0, -5.0), (500, 0.3), (520, -0.1), (540, 8.0)];
    for horizontal in [None, Some((300, 1.0))] {
        let base = Instant::now();
        let mut engine = ScrollEngine::default();
        let mut frames = Vec::new();
        let mut ticks: Vec<_> = vertical
            .iter()
            .map(|&(millis, delta)| (millis, wheel(0.0, delta)))
            .chain(horizontal.map(|(millis, delta)| (millis, wheel(delta, 0.0))))
            .collect();
        ticks.sort_by_key(|&(millis, _)| millis);
        for (millis, delta) in ticks {
            engine.impulse(
                source(),
                delta,
                base + Duration::from_millis(millis),
                preaccelerated(),
                &mut |frame| frames.push(frame),
            );
        }
        engine.advance_due(base + Duration::from_millis(1000), &mut |frame| {
            frames.push(frame);
        });
        let x = horizontal.map_or(0.0, |(_, delta)| delta);
        assert_delta(cumulative(&frames), wheel(x, -5.0 + 0.3 - 0.1 + 8.0));
        assert!(engine.active.is_empty());
    }
}

#[test]
fn reversal_cooldown_outlives_a_finished_animation() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // A 100 ms pulse finishes long before the 400 ms cooldown does. The
    // source is retired at the frame that completes it, yet an opposing tick
    // 168 ms after the departed direction's last tick still ramps: it passes
    // 168/400 of its magnitude (below the knee, so the ramp alone applies).
    for (millis, delta) in [(0, -5.0), (50, -5.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            preaccelerated(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(200), &mut |frame| {
        frames.push(frame);
    });
    assert!(engine.active.is_empty(), "animation finished and retired");
    engine.impulse(
        source(),
        wheel(0.0, 4.0),
        base + Duration::from_millis(218),
        preaccelerated(),
        &mut |frame| frames.push(frame),
    );
    engine.advance_due(base + Duration::from_millis(400), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -10.0 + 4.0 * 0.42));
    assert!(engine.active.is_empty());
}

#[test]
fn free_spin_jitter_never_scales_the_resumed_direction() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // A sub-commit opposing jitter tick is itself attenuated (0.2 × 30/400)
    // but must not cool the main direction when it resumes.
    for (millis, delta) in [(0, -5.0), (50, -5.0), (80, 0.2), (120, -5.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            preaccelerated(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(400), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -15.0 + 0.2 * 0.075));
    assert!(engine.active.is_empty());
}

/// Pre-accelerated OS-hook input at vertical sensitivity 28: each line is
/// queued as two.
fn preaccelerated_at_double_sensitivity() -> MotionTuning {
    MotionTuning {
        distance_scale: wheel(1.0, 2.0),
        ..preaccelerated()
    }
}

/// A tick the cooldown scales to nothing (an opposing tick taken at the very
/// instant of the departed direction's last one) animates nothing: it must
/// not leave a pulse behind that keeps the source, and the output, open.
#[test]
fn a_tick_cooled_to_nothing_starts_no_motion() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(
        source(),
        wheel(0.0, -5.0),
        base,
        preaccelerated(),
        &mut |frame| {
            frames.push(frame);
        },
    );
    // Under a longer duration it would get a pulse of its own.
    let gliding = MotionTuning {
        duration: Duration::from_millis(1000),
        ..preaccelerated()
    };
    engine.impulse(source(), wheel(0.0, 0.25), base, gliding, &mut |frame| {
        frames.push(frame);
    });
    engine.advance_due(base + Duration::from_millis(150), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -5.0));
    assert!(engine.active.is_empty(), "only the first tick's pulse ran");
}

/// A flip commits at the same distance in the wheel's own lines whatever the
/// sensitivity. The cooldown sees each tick with its sensitivity divided
/// back out, which can leave a run of exactly the commit distance a float
/// step short of it: at sensitivity 100 these two ticks sum to
/// 0.49999999999999994 lines.
#[test]
fn a_flip_of_exactly_the_commit_distance_commits_at_any_sensitivity() {
    // What the macOS hook reports: 16.16 fixed-point lines.
    const HOOK_STEP: f64 = 1.0 / 65536.0;
    let scrolled = |scale: f64, second_opposing_tick: f64| {
        let base = Instant::now();
        let mut engine = ScrollEngine::default();
        let mut frames = Vec::new();
        for (millis, lines) in [
            (0, -5.0),
            (40, 13.0 / 128.0),
            (60, second_opposing_tick),
            (80, -8.0),
        ] {
            engine.impulse(
                source(),
                wheel(0.0, lines * scale),
                base + Duration::from_millis(millis),
                MotionTuning {
                    distance_scale: wheel(1.0, scale),
                    ..preaccelerated()
                },
                &mut |frame| frames.push(frame),
            );
        }
        engine.advance_due(base + Duration::from_millis(400), &mut |frame| {
            frames.push(frame);
        });
        assert!(engine.active.is_empty());
        cumulative(&frames).y / scale
    };
    for scale in [1.0, 2.0, 100.0 / 14.0] {
        // 13/128 + 51/128 lines is the commit distance: the upward run takes
        // the direction, so the tick back down is a quick flip of its own,
        // 20 ms after it, and passes 20/400 of its 8 lines.
        let committed = scrolled(scale, 51.0 / 128.0);
        let expected = -5.0 + (13.0 / 128.0) * 0.1 + (51.0 / 128.0) * 0.15 - 8.0 * 0.05;
        assert!(
            (committed - expected).abs() < 1e-9,
            "at {scale}× the committed flip scrolled {committed}, expected {expected}"
        );
        // One hook step less stays jitter: the downward direction resumes
        // and its tick passes whole.
        let jitter = 51.0 / 128.0 - HOOK_STEP;
        let resumed = scrolled(scale, jitter);
        let expected = -5.0 + (13.0 / 128.0) * 0.1 + jitter * 0.15 - 8.0;
        assert!(
            (resumed - expected).abs() < 1e-9,
            "at {scale}× the jitter scrolled {resumed}, expected {expected}"
        );
    }
}

#[test]
fn sensitivity_never_turns_jitter_into_a_reversal() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // A 0.3-line backward jitter arrives as 0.6 at double sensitivity. It is
    // still below the commit floor in the wheel's own lines, so the resumed
    // main direction passes whole instead of cooling to 40/400 of itself.
    for (millis, delta) in [(0, -10.0), (50, -10.0), (80, 0.6), (120, -10.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            preaccelerated_at_double_sensitivity(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(400), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -30.0 + 0.6 * 0.075));
    assert!(engine.active.is_empty());
}

#[test]
fn reversal_knee_compresses_the_same_motion_at_any_sensitivity() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // The flip from `reversal_compression_tames_the_corrective_burst_and_fades`
    // at double sensitivity: 8 lines × 3/4 ramp = 6 → 3.75 at the knee, then
    // doubled, rather than knee-compressing the doubled 12 to 5.25.
    for (millis, delta) in [(0, -10.0), (100, -10.0), (400, 16.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            preaccelerated_at_double_sensitivity(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(700), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, -20.0 + 3.75 * 2.0));
    assert!(engine.active.is_empty());
}

#[test]
fn raw_input_reverses_without_attenuation() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // Non-pre-accelerated sources (HID++ divert, other platforms) keep the
    // exact conserve-net-distance reversal semantics.
    for (millis, delta) in [(0, -5.0), (8, 5.0)] {
        engine.impulse(
            source(),
            wheel(0.0, delta),
            base + Duration::from_millis(millis),
            neutral(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(300), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, 0.0));
    assert!(engine.active.is_empty());
}

#[test]
fn sensitivity_scales_distance_but_not_acceleration() {
    // An OS hook at sensitivity 100 queues each notch as 100/14 lines.
    let scale = 100.0 / 14.0;
    let scaled = MotionTuning {
        distance_scale: wheel(1.0, scale),
        ..tuning(1.0, 100, 7.0)
    };

    // One isolated notch is still one notch of wheel rate: no gain.
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    engine.impulse(source(), wheel(0.0, scale), base, scaled, &mut |frame| {
        frames.push(frame);
    });
    engine.advance_due(base + Duration::from_millis(300), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, scale));

    // The fast ramp from `synthetic_fast_ticks_gain_amplitude_deterministically`
    // gains exactly as it does at the default sensitivity, scaled by it.
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    for millis in (0..=70).step_by(10) {
        engine.impulse(
            source(),
            wheel(0.0, scale),
            base + Duration::from_millis(millis),
            scaled,
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(300), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(0.0, scale * 169.0 / 14.0));
    assert!(engine.active.is_empty());
}

#[test]
fn another_axis_never_keeps_a_cold_reversal_hot() {
    let base = Instant::now();
    let mut engine = ScrollEngine::default();
    let mut frames = Vec::new();
    // Scroll down, then sideways for longer than a cooldown, then flip the
    // vertical direction with a big tick. The horizontal ticks keep the
    // source alive, but the vertical axis has been quiet for 550 ms, so the
    // flip is cold and must pass whole rather than knee-compressed to 4.25.
    let ticks = [
        (0, wheel(0.0, -5.0)),
        (50, wheel(0.0, -5.0)),
        (150, wheel(1.0, 0.0)),
        (300, wheel(1.0, 0.0)),
        (450, wheel(1.0, 0.0)),
        (600, wheel(0.0, 8.0)),
    ];
    for (millis, delta) in ticks {
        engine.impulse(
            source(),
            delta,
            base + Duration::from_millis(millis),
            preaccelerated(),
            &mut |frame| frames.push(frame),
        );
    }
    engine.advance_due(base + Duration::from_millis(900), &mut |frame| {
        frames.push(frame);
    });
    assert_delta(cumulative(&frames), wheel(3.0, -5.0 - 5.0 + 8.0));
    assert!(engine.active.is_empty());
}
