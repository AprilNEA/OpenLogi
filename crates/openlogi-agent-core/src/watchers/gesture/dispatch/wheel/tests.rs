//! Thumb-wheel state-transition tests.

use super::*;

/// The resolutions traced off an MX Master 4 over Bolt: 20 ratchets per
/// revolution natively, 120 increments per revolution diverted.
const TRACED: WheelResolution = WheelResolution {
    native_res: 20,
    diverted_res: 120,
};
const UNSCALED: WheelResolution = WheelResolution {
    native_res: 1,
    diverted_res: 1,
};

fn unscaled(sensitivity: ThumbwheelSensitivity) -> ScrollScale {
    ScrollScale::new(UNSCALED, sensitivity, sensitivity)
}

/// Scroll and zoom sensitivities set independently, to prove which one each
/// path reads.
fn split(scroll: ThumbwheelSensitivity, zoom: ThumbwheelSensitivity) -> ScrollScale {
    ScrollScale::new(UNSCALED, scroll, zoom)
}

fn scroll_delta(output: WheelOutput) -> ScrollDelta {
    let WheelOutput::Scroll(delta) = output else {
        panic!("expected fractional scroll output");
    };
    delta
}

/// A direction whose current roll already cleared the scroll dead zone.
fn rolling(action: &Action, scale: ScrollScale, now: Instant) -> WheelDirection {
    let mut direction = WheelDirection::default();
    direction.advance(action, SCROLL_DEAD_ZONE, scale, now);
    direction
}

fn assert_distance(actual: f64, expected: f64) {
    const EPSILON: f64 = 1.0e-12;
    assert!(
        (actual - expected).abs() < EPSILON,
        "{actual} != {expected}"
    );
}

#[test]
fn multiplier_is_unity_at_default_sensitivity() {
    assert!((unscaled(ThumbwheelSensitivity::DEFAULT).per_increment() - 1.0).abs() < f64::EPSILON);
    assert!(unscaled(ThumbwheelSensitivity::from_rounded(28.0)).per_increment() > 1.9);
    assert!(unscaled(ThumbwheelSensitivity::MIN).per_increment() < 0.1);
}

#[test]
fn action_threshold_drops_with_sensitivity_and_floors_at_one() {
    assert_eq!(
        ThumbwheelSensitivity::DEFAULT.action_threshold(),
        i32::from(ThumbwheelSensitivity::DEFAULT)
    );
    assert!(
        ThumbwheelSensitivity::MIN.action_threshold()
            > ThumbwheelSensitivity::DEFAULT.action_threshold(),
        "low sensitivity needs more increments"
    );
    assert_eq!(
        ThumbwheelSensitivity::MAX.action_threshold(),
        1,
        "high sensitivity floors at one"
    );
}

#[test]
fn an_unreported_resolution_leaves_increments_unscaled() {
    let scale = ScrollScale::new(
        WheelResolution::UNKNOWN,
        ThumbwheelSensitivity::DEFAULT,
        ThumbwheelSensitivity::DEFAULT,
    );
    assert!((scale.per_increment() - 1.0).abs() < f64::EPSILON);
}

#[test]
fn rotation_separates_direction_and_positive_magnitude() {
    let up = WheelRotation::from_increments(3).expect("non-zero rotation");
    assert_eq!(up.button(), ButtonId::ThumbwheelScrollUp);
    assert_eq!(up.magnitude, 3);

    let down = WheelRotation::from_increments(-3).expect("non-zero rotation");
    assert_eq!(down.button(), ButtonId::ThumbwheelScrollDown);
    assert_eq!(down.magnitude, 3);
    assert_eq!(WheelRotation::from_increments(0), None);
}

#[test]
fn a_revolution_scrolls_its_native_amount_however_finely_the_wheel_reports() {
    let scale = ScrollScale::new(
        TRACED,
        ThumbwheelSensitivity::DEFAULT,
        ThumbwheelSensitivity::DEFAULT,
    );
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let mut distance = 0.0;
    for _ in 0..120 {
        if let WheelOutput::Scroll(delta) =
            direction.advance(&Action::HorizontalScrollRight, 1, scale, now)
        {
            distance += delta.x();
        }
    }
    assert_distance(distance, 20.0);
}

#[test]
fn sensitivity_multiplies_the_native_amount() {
    let scale = ScrollScale::new(
        TRACED,
        ThumbwheelSensitivity::from_rounded(28.0),
        ThumbwheelSensitivity::from_rounded(28.0),
    );
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let mut distance = 0.0;
    for _ in 0..120 {
        if let WheelOutput::Scroll(delta) =
            direction.advance(&Action::HorizontalScrollRight, 1, scale, now)
        {
            distance += delta.x();
        }
    }
    assert_distance(distance, 40.0);
}

#[test]
fn sub_tick_distance_is_emitted_without_integer_accumulation() {
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::from_rounded(7.0));
    let output = rolling(&Action::HorizontalScrollRight, scale, now).advance(
        &Action::HorizontalScrollRight,
        1,
        scale,
        now,
    );
    assert_eq!(
        output,
        WheelOutput::Scroll(ScrollDelta::wheel_ticks(0.5, 0.0))
    );
}

#[test]
fn all_scroll_bindings_emit_on_their_configured_axis_and_sign() {
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    for (action, expected) in [
        (Action::ScrollUp, ScrollDelta::wheel_ticks(0.0, 1.0)),
        (Action::ScrollDown, ScrollDelta::wheel_ticks(0.0, -1.0)),
        (
            Action::HorizontalScrollRight,
            ScrollDelta::wheel_ticks(1.0, 0.0),
        ),
        (
            Action::HorizontalScrollLeft,
            ScrollDelta::wheel_ticks(-1.0, 0.0),
        ),
    ] {
        assert_eq!(
            rolling(&action, scale, now).advance(&action, 1, scale, now),
            WheelOutput::Scroll(expected)
        );
    }
}

#[test]
fn scroll_scale_changes_apply_only_to_the_current_delta() {
    let now = Instant::now();
    let traced = ScrollScale::new(
        TRACED,
        ThumbwheelSensitivity::DEFAULT,
        ThumbwheelSensitivity::DEFAULT,
    );
    let mut direction = rolling(&Action::HorizontalScrollRight, traced, now);

    assert_distance(
        scroll_delta(direction.advance(&Action::HorizontalScrollRight, 1, traced, now)).x(),
        1.0 / 6.0,
    );
    assert_eq!(
        direction.advance(
            &Action::HorizontalScrollRight,
            SCROLL_DEAD_ZONE,
            unscaled(ThumbwheelSensitivity::DEFAULT),
            now,
        ),
        WheelOutput::Scroll(ScrollDelta::wheel_ticks(f64::from(SCROLL_DEAD_ZONE), 0.0)),
        "the new resolution must not combine with hidden old-scale progress"
    );
}

#[test]
fn physical_directions_accumulate_independently() {
    let mut wheel = WheelAccumulators::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();
    let up = WheelRotation::from_increments(1).expect("non-zero rotation");
    let down = WheelRotation::from_increments(-1).expect("non-zero rotation");

    assert_eq!(
        wheel.advance(up, &Action::VolumeUp, scale, now),
        WheelOutput::Idle
    );
    assert_eq!(
        wheel.advance(down, &Action::VolumeDown, scale, now),
        WheelOutput::Idle
    );
    assert_eq!(
        wheel.advance(
            WheelRotation {
                magnitude: threshold - 1,
                ..up
            },
            &Action::VolumeUp,
            scale,
            now,
        ),
        WheelOutput::FireAction(1)
    );
    assert_eq!(
        wheel.advance(
            WheelRotation {
                magnitude: threshold - 1,
                ..down
            },
            &Action::VolumeDown,
            scale,
            now,
        ),
        WheelOutput::FireAction(1)
    );
}

#[test]
fn zoom_emits_on_every_increment_instead_of_a_threshold_and_cooldown() {
    // The bug this pins: zoom on the discrete path fired once per threshold
    // and then sat out a cooldown, so a steady spin arrived as a few jumps.
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);

    let WheelOutput::Zoom(first) = direction.advance(&Action::ZoomIn, 1, scale, now) else {
        panic!("a single increment must already produce magnification");
    };
    assert!(first > 0.0, "zoom in magnifies");

    // Immediately again, well inside what would have been the cooldown.
    let WheelOutput::Zoom(second) = direction.advance(&Action::ZoomIn, 1, scale, now) else {
        panic!("consecutive increments must keep producing magnification");
    };
    assert!(
        (first - second).abs() < f64::EPSILON,
        "equal rotation yields equal magnification: {first} vs {second}"
    );

    let WheelOutput::Zoom(out) = direction.advance(&Action::ZoomOut, 1, scale, now) else {
        panic!("zoom out must also be continuous");
    };
    assert!(
        (out + first).abs() < f64::EPSILON,
        "the two directions are symmetric: {out} vs {first}"
    );
}

#[test]
fn zoom_reads_the_zoom_sensitivity_and_scrolling_ignores_it() {
    // Guards against the setting existing but never reaching the wheel: raise
    // only the zoom slider and only zoom may change.
    let now = Instant::now();
    let slow = ThumbwheelSensitivity::DEFAULT;
    let fast = ThumbwheelSensitivity::MAX;

    let mut baseline = WheelDirection::default();
    let WheelOutput::Zoom(at_default) =
        baseline.advance(&Action::ZoomIn, 1, split(slow, slow), now)
    else {
        panic!("expected magnification");
    };

    let mut raised = WheelDirection::default();
    let WheelOutput::Zoom(at_max) = raised.advance(&Action::ZoomIn, 1, split(slow, fast), now)
    else {
        panic!("expected magnification");
    };
    assert!(
        at_max > at_default,
        "raising zoom sensitivity must magnify more per increment: {at_max} vs {at_default}"
    );

    // The scroll path keeps reading the scroll slider, which did not move.
    // Both rolls start past the dead zone, so the comparison is between two
    // real distances rather than two held-back increments.
    let raised_zoom = split(slow, fast);
    let with_zoom_raised = scroll_delta(rolling(&Action::ScrollUp, raised_zoom, now).advance(
        &Action::ScrollUp,
        1,
        raised_zoom,
        now,
    ));
    let default_zoom = split(slow, slow);
    let unchanged = scroll_delta(rolling(&Action::ScrollUp, default_zoom, now).advance(
        &Action::ScrollUp,
        1,
        default_zoom,
        now,
    ));
    assert_eq!(
        with_zoom_raised, unchanged,
        "the zoom slider must not change scroll distance"
    );
}

#[test]
fn zoom_magnification_scales_with_rotation() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);

    let WheelOutput::Zoom(one) = direction.advance(&Action::ZoomIn, 1, scale, now) else {
        panic!("expected magnification");
    };
    let WheelOutput::Zoom(four) = direction.advance(&Action::ZoomIn, 4, scale, now) else {
        panic!("expected magnification");
    };
    assert!(
        (four - one * 4.0).abs() < f64::EPSILON,
        "four increments must magnify four times as much as one: {four} vs {one}"
    );
}

#[test]
fn custom_action_fires_on_threshold_then_respects_its_cooldown() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();

    assert_eq!(
        direction.advance(&Action::NextTab, threshold, scale, now),
        WheelOutput::FireAction(1)
    );
    assert_eq!(
        direction.advance(&Action::NextTab, threshold, scale, now),
        WheelOutput::Idle
    );
    assert_eq!(
        direction.advance(&Action::NextTab, threshold, scale, now + ACTION_COOLDOWN),
        WheelOutput::FireAction(1),
        "the same action may fire again at the cooldown boundary"
    );
}

/// Regression for one-flick-once; counter-proof:
/// [`continuous_spin_counter_proof_fire_based_cooldown_refires`].
#[test]
fn a_continuous_spin_fires_a_custom_action_once_until_the_wheel_pauses() {
    let mut direction = WheelDirection::default();
    let start = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::MAX);
    let report_gap = Duration::from_millis(20);

    assert_eq!(
        direction.advance(&Action::NextTab, 1, scale, start),
        WheelOutput::FireAction(1)
    );
    let spin_end = start + report_gap * 30;
    let refires = (1..=30)
        .filter(|&i| {
            direction.advance(&Action::NextTab, 1, scale, start + report_gap * i)
                != WheelOutput::Idle
        })
        .count();
    assert_eq!(
        refires, 0,
        "a spin longer than the cooldown must not refire"
    );
    assert_eq!(
        direction.advance(&Action::NextTab, 1, scale, spin_end + ACTION_COOLDOWN),
        WheelOutput::FireAction(1),
        "a pause as long as the cooldown re-arms the action"
    );
}

/// Reverted line (pre-53b89318): `last_fired.is_some_and(|t| now - t < ACTION_COOLDOWN)`.
/// Twenty-ms reports across 600 ms cross that fire-based window at 200 ms, so a
/// threshold-1 binding refires mid-spin. That is why
/// [`a_continuous_spin_fires_a_custom_action_once_until_the_wheel_pauses`] fails
/// when the fix is reverted.
#[test]
fn continuous_spin_counter_proof_fire_based_cooldown_refires() {
    let start = Instant::now();
    let report_gap = Duration::from_millis(20);
    let threshold = 1_i32;
    let mut increments = 0_i32;
    let mut last_fired: Option<Instant> = None;
    let mut refires = 0_u32;

    for i in 0..=30 {
        let now = start + report_gap * i;
        let cooling_down =
            last_fired.is_some_and(|time| now.saturating_duration_since(time) < ACTION_COOLDOWN);
        if cooling_down {
            continue;
        }
        increments += 1;
        if increments >= threshold {
            increments = 0;
            last_fired = Some(now);
            refires += 1;
        }
    }
    assert!(
        refires >= 2,
        "fire-based cooldown must refire during a continuous spin"
    );
}

#[test]
fn discrete_cooldown_ignores_increments_until_pause() {
    let mut direction = WheelDirection::default();
    let start = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();
    let report_gap = Duration::from_millis(20);

    assert_eq!(
        direction.advance(&Action::NextTab, threshold, scale, start),
        WheelOutput::FireAction(1)
    );
    let subthreshold = threshold - 1;
    assert!(
        (1..=15).all(|i| {
            direction.advance(
                &Action::NextTab,
                subthreshold,
                scale,
                start + report_gap * i,
            ) == WheelOutput::Idle
        }),
        "cooling-down must not accumulate increments toward another fire"
    );
    assert_eq!(
        direction.advance(
            &Action::NextTab,
            threshold,
            scale,
            start + report_gap * 15 + ACTION_COOLDOWN,
        ),
        WheelOutput::FireAction(1)
    );
}

#[test]
fn a_flick_after_a_pause_accumulates_to_the_threshold_again() {
    let mut direction = WheelDirection::default();
    let start = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();
    let report_gap = Duration::from_millis(20);

    assert_eq!(
        direction.advance(&Action::NextTab, threshold, scale, start),
        WheelOutput::FireAction(1)
    );
    let flick = start + Duration::from_secs(1);
    let fires = (0..threshold.cast_unsigned())
        .filter(|&i| {
            direction.advance(&Action::NextTab, 1, scale, flick + report_gap * i)
                != WheelOutput::Idle
        })
        .count();
    assert_eq!(
        fires, 1,
        "a second flick of one increment per report must fire once"
    );
}

#[test]
fn custom_binding_changes_discard_progress_and_cooldown() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();

    assert_eq!(
        direction.advance(&Action::NextTab, threshold - 1, scale, now),
        WheelOutput::Idle
    );
    assert_eq!(
        direction.advance(&Action::PrevTab, 1, scale, now),
        WheelOutput::Idle,
        "the new action must not inherit the previous action's progress"
    );
    assert_eq!(
        direction.advance(&Action::PrevTab, threshold - 1, scale, now),
        WheelOutput::FireAction(1)
    );
    assert_eq!(
        direction.advance(&Action::NextTab, threshold, scale, now),
        WheelOutput::FireAction(1),
        "the new binding must not inherit another action's cooldown"
    );
}

#[test]
fn sensitivity_changes_discard_progress_and_cooldown() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let default = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();

    assert_eq!(
        direction.advance(&Action::NextTab, threshold - 1, default, now),
        WheelOutput::Idle
    );
    assert_eq!(
        direction.advance(
            &Action::NextTab,
            1,
            unscaled(ThumbwheelSensitivity::MIN),
            now,
        ),
        WheelOutput::Idle,
        "a new threshold must not inherit progress earned under the old one"
    );

    assert_eq!(
        direction.advance(
            &Action::NextTab,
            ThumbwheelSensitivity::MIN.action_threshold(),
            unscaled(ThumbwheelSensitivity::MIN),
            now,
        ),
        WheelOutput::FireAction(1)
    );
    assert_eq!(
        direction.advance(
            &Action::NextTab,
            ThumbwheelSensitivity::MAX.action_threshold(),
            unscaled(ThumbwheelSensitivity::MAX),
            now,
        ),
        WheelOutput::FireAction(1),
        "a sensitivity change must not inherit the old threshold's cooldown"
    );
}

#[test]
fn a_repeatable_action_fires_once_per_threshold_crossed_in_one_swipe() {
    // Volume bindings repeat across thresholds and bypass the discrete cooldown.
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();

    assert_eq!(
        direction.advance(&Action::VolumeUp, threshold * 3, scale, now),
        WheelOutput::FireAction(3),
        "a swipe spanning three thresholds at once must fire three times"
    );
    // The very next event, an instant later, still fires — no cooldown gate.
    assert_eq!(
        direction.advance(&Action::VolumeUp, threshold, scale, now),
        WheelOutput::FireAction(1),
        "a repeatable action must not be cooldown-gated like an ordinary one"
    );
}

#[test]
fn a_single_event_never_fires_more_than_the_repeat_cap() {
    // A maximum report at threshold 1 must still respect the per-event cap.
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::MAX);
    assert_eq!(ThumbwheelSensitivity::MAX.action_threshold(), 1);

    assert_eq!(
        direction.advance(&Action::VolumeUp, i32::from(i16::MAX), scale, now),
        WheelOutput::FireAction(MAX_REPEATS_PER_EVENT.cast_unsigned())
    );
}

#[test]
fn a_capped_event_discards_its_excess_distance_instead_of_carrying_it_over() {
    // Distance discarded by the cap must not create another burst on a later nudge.
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::MAX);
    assert_eq!(ThumbwheelSensitivity::MAX.action_threshold(), 1);

    assert_eq!(
        direction.advance(&Action::VolumeUp, i32::from(i16::MAX), scale, now),
        WheelOutput::FireAction(MAX_REPEATS_PER_EVENT.cast_unsigned())
    );
    assert_eq!(
        direction.advance(&Action::VolumeUp, 1, scale, now),
        WheelOutput::FireAction(1),
        "one more small nudge must fire once, not re-trigger another capped burst \
         from the previous report's leftover distance"
    );
}

#[test]
fn repeatable_action_progress_below_threshold_carries_over() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();

    assert_eq!(
        direction.advance(&Action::VolumeUp, threshold - 1, scale, now),
        WheelOutput::Idle
    );
    assert_eq!(
        direction.advance(&Action::VolumeUp, 1, scale, now),
        WheelOutput::FireAction(1),
        "the carried-over increment plus one more must cross the threshold"
    );
}

#[test]
fn changing_modes_discards_discrete_progress() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();

    assert_eq!(
        direction.advance(&Action::VolumeUp, threshold - 1, scale, now),
        WheelOutput::Idle
    );
    assert_eq!(
        direction.advance(&Action::HorizontalScrollRight, SCROLL_DEAD_ZONE, scale, now),
        WheelOutput::Scroll(ScrollDelta::wheel_ticks(f64::from(SCROLL_DEAD_ZONE), 0.0))
    );
    assert_eq!(
        direction.advance(&Action::VolumeUp, 1, scale, now),
        WheelOutput::Idle,
        "returning to an action must not recover progress from before scrolling"
    );
}

#[test]
fn none_suppresses_input_and_clears_retained_progress() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();

    assert_eq!(
        direction.advance(&Action::VolumeUp, threshold - 1, scale, now),
        WheelOutput::Idle
    );
    assert_eq!(
        direction.advance(&Action::None, 1, scale, now),
        WheelOutput::Idle
    );
    assert_eq!(
        direction.advance(&Action::VolumeUp, 1, scale, now),
        WheelOutput::Idle
    );
}

#[test]
fn stale_custom_progress_decays() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();

    assert_eq!(
        direction.advance(&Action::VolumeUp, threshold - 1, scale, now),
        WheelOutput::Idle
    );
    let after_decay = now + ACTION_DECAY + Duration::from_millis(1);
    assert_eq!(
        direction.advance(&Action::VolumeUp, 1, scale, after_decay),
        WheelOutput::Idle,
        "the stale partial action must have been discarded"
    );
    assert_eq!(
        direction.advance(&Action::VolumeUp, threshold - 1, scale, after_decay),
        WheelOutput::FireAction(1)
    );
}

#[test]
fn a_touch_below_the_dead_zone_does_not_scroll() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let later = now + ACTION_DECAY + Duration::from_millis(1);

    for (magnitude, at) in [(SCROLL_DEAD_ZONE - 1, now), (SCROLL_DEAD_ZONE - 1, later)] {
        assert_eq!(
            direction.advance(&Action::HorizontalScrollRight, magnitude, scale, at),
            WheelOutput::Idle,
            "touches separated by a pause must not add up to a scroll"
        );
    }
}

#[test]
fn a_touch_after_a_finished_roll_does_not_scroll() {
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);
    let mut direction = rolling(&Action::HorizontalScrollRight, scale, now);
    let later = now + ACTION_DECAY + Duration::from_millis(1);

    assert_eq!(
        direction.advance(&Action::HorizontalScrollRight, 1, scale, later),
        WheelOutput::Idle,
        "a pause must end the roll, so the next touch meets the dead zone again"
    );
}

#[test]
fn a_roll_crossing_the_dead_zone_scrolls_its_full_distance() {
    let mut direction = WheelDirection::default();
    let now = Instant::now();
    let scale = unscaled(ThumbwheelSensitivity::DEFAULT);

    for _ in 1..SCROLL_DEAD_ZONE {
        assert_eq!(
            direction.advance(&Action::HorizontalScrollLeft, 1, scale, now),
            WheelOutput::Idle
        );
    }
    assert_eq!(
        direction.advance(&Action::HorizontalScrollLeft, 1, scale, now),
        WheelOutput::Scroll(ScrollDelta::wheel_ticks(-f64::from(SCROLL_DEAD_ZONE), 0.0)),
        "the crossing report releases the held increments"
    );
    assert_eq!(
        direction.advance(&Action::HorizontalScrollLeft, 1, scale, now),
        WheelOutput::Scroll(ScrollDelta::wheel_ticks(-1.0, 0.0))
    );
}
