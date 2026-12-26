use openlogi_hid::thumbwheel::WheelResolution;

use super::wheel::{ScrollScale, WheelOutput, WheelRotation};
use super::*;
use openlogi_core::binding::{GestureDirection, VolumeDrag};
use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::runtime::scroll::{ScrollPreferences, ScrollRuntime};
use crate::runtime::testing::{ButtonRuntimeEvent, recording_button_runtime};

fn recv_event(receiver: &mpsc::Receiver<ButtonRuntimeEvent>) -> ButtonRuntimeEvent {
    receiver
        .recv_timeout(Duration::from_secs(1))
        .expect("dispatcher should emit a button event")
}

fn assert_action(receiver: &mpsc::Receiver<ButtonRuntimeEvent>, expected: &Action) {
    let ButtonRuntimeEvent::Triggered { action, .. } = recv_event(receiver) else {
        panic!("expected a dispatched action");
    };
    assert_eq!(&action, expected);
}

#[test]
fn captured_volume_motion_dispatches_until_release_or_session_cancellation() {
    for button in [ButtonId::Back, ButtonId::GestureButton] {
        let (mut actions, events) = recording_button_runtime();
        let mut scroll = ScrollRuntime::spawn(Arc::new(ScrollPreferences::new(
            false,
            openlogi_core::config::VerticalScrollSensitivity::default(),
        )))
        .unwrap();
        let mut dispatcher = InputDispatcher::new(GestureOutputs::new(
            actions.dispatcher(),
            scroll.input(),
            Arc::default(),
        ));
        let bindings = BTreeMap::from([
            (GestureDirection::Up, Action::VolumeUp),
            (GestureDirection::Down, Action::VolumeDown),
        ]);
        let mut plan = DispatchPlan {
            config_key: "mouse-a".into(),
            bindings: BTreeMap::new(),
            gesture_bindings: BTreeMap::new(),
            side_gesture_bindings: BTreeMap::new(),
            thumbwheel_sensitivity: ThumbwheelSensitivity::DEFAULT,
            invert_wheel: false,
            momentum: openlogi_core::config::MomentumScrolling::default(),
            volume_drag: VolumeDrag::default(),
            pointer: Some(crate::runtime::PointerSelection::new(
                openlogi_hook::PointerTarget::Unavailable,
                std::collections::BTreeSet::new(),
            )),
            shift_bindings: BTreeMap::new(),
        };
        if button == ButtonId::Back {
            plan.side_gesture_bindings.insert(button, bindings);
        } else {
            plan.gesture_bindings.insert(button, bindings);
        }
        let session = HidppSessionId::with_epoch("mouse-a", 7);
        let motion = |dy| CapturedInput::GestureMotion { button, dx: 0, dy };

        dispatcher.dispatch(&session, &plan, CapturedInput::ButtonDown(button));
        assert!(matches!(
            recv_event(&events),
            ButtonRuntimeEvent::Started(_)
        ));
        dispatcher.dispatch(
            &session,
            &plan,
            CapturedInput::Gesture(button, GestureDirection::Up),
        );
        assert_action(&events, &Action::VolumeUp);
        dispatcher.dispatch(&session, &plan, motion(-100));
        assert_action(&events, &Action::VolumeUp);
        assert_action(&events, &Action::VolumeUp);
        // The capture session keeps chaining swipes for other actions. Here
        // the same travel already moved the volume, so it must not count twice.
        dispatcher.dispatch(
            &session,
            &plan,
            CapturedInput::Gesture(button, GestureDirection::Up),
        );
        dispatcher.dispatch(&session, &plan, motion(-49));
        dispatcher.dispatch(&session, &plan, motion(50));
        assert_action(&events, &Action::VolumeDown);

        dispatcher.dispatch(&session, &plan, CapturedInput::ButtonUp(button));
        assert!(matches!(
            recv_event(&events),
            ButtonRuntimeEvent::Ended { .. }
        ));
        dispatcher.dispatch(&session, &plan, motion(100));
        dispatcher.dispatch(&session, &plan, CapturedInput::ButtonDown(button));
        // The next lifecycle event is an ordered barrier: no motion action was
        // emitted after release, without relying on a sleep or an empty queue.
        assert!(matches!(
            recv_event(&events),
            ButtonRuntimeEvent::Started(_)
        ));
        dispatcher.dispatch(&session, &plan, motion(-100));
        dispatcher.dispatch(
            &session,
            &plan,
            CapturedInput::Gesture(button, GestureDirection::Down),
        );
        assert_action(&events, &Action::VolumeDown);

        dispatcher.cancel_session(&session);
        assert!(matches!(
            recv_event(&events),
            ButtonRuntimeEvent::Ended { .. }
        ));
        dispatcher.dispatch(&session, &plan, motion(-100));
        let replacement = HidppSessionId::with_epoch("mouse-a", 8);
        dispatcher.dispatch(&replacement, &plan, CapturedInput::ButtonDown(button));
        assert!(matches!(
            recv_event(&events),
            ButtonRuntimeEvent::Started(_)
        ));
        dispatcher.dispatch(&replacement, &plan, motion(-100));
        dispatcher.dispatch(&replacement, &plan, CapturedInput::ButtonUp(button));
        assert!(matches!(
            recv_event(&events),
            ButtonRuntimeEvent::Ended { .. }
        ));
        actions.shutdown();
        scroll.shutdown();
    }
}

#[test]
fn volume_progress_belongs_to_one_press_and_capture_session() {
    let first = HidppSessionId::with_epoch("mouse-a", 7);
    let replacement = HidppSessionId::with_epoch("mouse-a", 8);
    let bindings = BTreeMap::from([
        (GestureDirection::Up, Action::VolumeUp),
        (GestureDirection::Down, Action::VolumeDown),
    ]);
    let mut presses = HeldPresses::default();
    presses.start(
        &first,
        ButtonId::Back,
        PressToken::hook_for_test(1, ButtonId::Back),
    );
    let press = presses.get_mut(&first, ButtonId::Back).unwrap();
    press.volume = VolumeDrag::default().begin(GestureDirection::Up, &bindings);
    assert_eq!(press.volume.as_mut().unwrap().advance(0, -49), None);

    presses.start(
        &replacement,
        ButtonId::Back,
        PressToken::hook_for_test(2, ButtonId::Back),
    );
    assert!(
        presses
            .get_mut(&replacement, ButtonId::Back)
            .unwrap()
            .volume
            .is_none()
    );
    presses.cancel_session(&first);
    assert!(presses.get_mut(&first, ButtonId::Back).is_none());
    assert!(presses.get_mut(&replacement, ButtonId::Back).is_some());

    presses
        .get_mut(&replacement, ButtonId::Back)
        .unwrap()
        .volume = VolumeDrag::default().begin(GestureDirection::Down, &bindings);
    presses.start(
        &replacement,
        ButtonId::Back,
        PressToken::hook_for_test(3, ButtonId::Back),
    );
    assert!(
        presses
            .get_mut(&replacement, ButtonId::Back)
            .unwrap()
            .volume
            .is_none(),
        "re-press discards the previous volume hold"
    );
    presses.end(&replacement, ButtonId::Back);
    assert!(presses.get_mut(&replacement, ButtonId::Back).is_none());
}

fn rotation(magnitude: i32) -> WheelRotation {
    let increments = i16::try_from(magnitude).expect("test magnitude fits in i16");
    WheelRotation::from_increments(increments).expect("non-zero test rotation")
}

fn scale() -> ScrollScale {
    ScrollScale::new(WheelResolution::UNKNOWN, ThumbwheelSensitivity::DEFAULT)
}

#[test]
fn replacement_session_does_not_inherit_progress_or_cooldown() {
    let old = HidppSessionId::with_epoch("mouse-a", 7);
    let replacement = HidppSessionId::with_epoch("mouse-a", 8);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();
    let now = Instant::now();
    let mut wheels = SessionWheels::default();

    assert_eq!(
        wheels
            .for_session(&old)
            .advance(rotation(threshold), &Action::NextTab, scale(), now,),
        WheelOutput::FireAction(1)
    );
    assert_eq!(
        wheels
            .for_session(&old)
            .advance(rotation(threshold), &Action::NextTab, scale(), now,),
        WheelOutput::Idle,
        "the old session must still be cooling down"
    );
    assert_eq!(
        wheels.for_session(&replacement).advance(
            rotation(threshold),
            &Action::NextTab,
            scale(),
            now,
        ),
        WheelOutput::FireAction(1),
        "a new session must not inherit the old session's cooldown"
    );

    wheels.cancel_session(&old);
    assert!(
        wheels.0.contains_key(&replacement),
        "canceling a stale epoch must not erase its replacement's state"
    );
}

#[test]
fn replacement_session_does_not_inherit_partial_progress() {
    let old = HidppSessionId::with_epoch("mouse-a", 7);
    let replacement = HidppSessionId::with_epoch("mouse-a", 8);
    let threshold = ThumbwheelSensitivity::DEFAULT.action_threshold();
    let now = Instant::now();
    let mut wheels = SessionWheels::default();

    assert_eq!(
        wheels
            .for_session(&old)
            .advance(rotation(threshold - 1), &Action::VolumeUp, scale(), now,),
        WheelOutput::Idle
    );
    assert_eq!(
        wheels
            .for_session(&replacement)
            .advance(rotation(1), &Action::VolumeUp, scale(), now,),
        WheelOutput::Idle,
        "a new session must start with no action progress"
    );
}

fn per_notch(units: u8) -> NonZeroU8 {
    NonZeroU8::new(units).expect("non-zero test multiplier")
}

fn horizontal(delta: ScrollDelta) -> f64 {
    assert!(
        delta.y().abs() < f64::EPSILON,
        "a held wheel never scrolls vertically"
    );
    delta.x()
}

/// The thumb wheel's default bindings scroll left for its "up" direction, so
/// the virtual one does too: away from the user is left, toward is right.
#[test]
fn a_held_wheel_scrolls_left_away_from_the_user_and_right_toward() {
    assert!((horizontal(held_wheel_scroll(1, NonZeroU8::MIN, false)) + 1.0).abs() < f64::EPSILON);
    assert!((horizontal(held_wheel_scroll(-3, NonZeroU8::MIN, false)) - 3.0).abs() < f64::EPSILON);
}

#[test]
fn a_high_resolution_held_wheel_scrolls_its_share_of_a_notch() {
    assert!((horizontal(held_wheel_scroll(4, per_notch(8), false)) + 0.5).abs() < f64::EPSILON);
    assert!((horizontal(held_wheel_scroll(-16, per_notch(8), false)) - 2.0).abs() < f64::EPSILON);
}

#[test]
fn an_inverted_wheel_inverts_its_held_scroll() {
    assert!((horizontal(held_wheel_scroll(1, NonZeroU8::MIN, true)) - 1.0).abs() < f64::EPSILON);
    assert!((horizontal(held_wheel_scroll(-8, per_notch(8), true)) + 1.0).abs() < f64::EPSILON);
}

fn vertical(delta: ScrollDelta) -> f64 {
    assert!(
        delta.x().abs() < f64::EPSILON,
        "a diverted main wheel never scrolls sideways"
    );
    delta.y()
}

/// A diverted main wheel turned away from the user scrolls up, as the native
/// wheel does with neither OpenLogi's inversion nor natural scrolling on, and
/// a high-resolution report moves its share of a notch.
#[test]
fn a_diverted_main_wheel_scrolls_up_away_from_the_user() {
    let away = main_wheel_scroll(1, NonZeroU8::MIN, false, false);
    assert!((vertical(away) - 1.0).abs() < f64::EPSILON);
    let toward = main_wheel_scroll(-12, per_notch(8), false, false);
    assert!((vertical(toward) + 1.5).abs() < f64::EPSILON);
}

/// macOS reverses the wheel's own events for natural scrolling but not the
/// ones OpenLogi posts in their place, and the wheel's invert bit is off
/// while diverted: each reverses the scroll once, and both together cancel.
#[test]
fn inversion_and_natural_scrolling_each_reverse_a_diverted_main_wheel() {
    for (inverted, natural, expected) in [
        (false, false, 2.0),
        (true, false, -2.0),
        (false, true, -2.0),
        (true, true, 2.0),
    ] {
        let scroll = main_wheel_scroll(16, per_notch(8), inverted, natural);
        assert!(
            (vertical(scroll) - expected).abs() < f64::EPSILON,
            "inverted {inverted}, natural {natural}"
        );
    }
}

#[test]
fn shifted_presses_use_the_gshift_layer_and_fall_back_to_normal() {
    let mut config = openlogi_core::config::Config::default();
    config.set_binding("g502", ButtonId::G8, Binding::Single(Action::Copy));
    config.set_gshift_binding("g502", ButtonId::G8, Some(Action::Paste));
    let plan = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: openlogi_core::device_order::PhysicalDeviceKey::parse(
                "receiver:cafe:slot:1",
            )
            .expect("physical key"),
            config_key: "g502",
            route: openlogi_hid::DeviceRoute::Bolt {
                receiver_uid: "cafe".into(),
                slot: 1,
            },
            layout: Some(&openlogi_core::binding::G502_LIGHTSPEED),
        },
        None,
        0,
        true,
    )
    .dispatch;

    let action = |button, shifted| press_binding(&plan, button, shifted).map(Binding::click_action);
    assert_eq!(action(ButtonId::G8, false), Some(Action::Copy));
    assert_eq!(action(ButtonId::G8, true), Some(Action::Paste));
    assert_eq!(action(ButtonId::G7, true), Some(Action::PreviousDpiPreset));
}

#[test]
fn shift_layer_stays_on_until_every_shift_button_is_released() {
    let session = HidppSessionId::with_epoch("mouse-a", 1);
    let mut held = HeldShift::default();
    held.press(&session, ButtonId::Forward);
    held.press(&session, ButtonId::G9);
    assert!(held.release(&session, ButtonId::G9));
    assert!(held.active(&session));
    assert!(!held.release(&session, ButtonId::G7));
    assert!(held.release(&session, ButtonId::Forward));
    assert!(!held.active(&session));
}
