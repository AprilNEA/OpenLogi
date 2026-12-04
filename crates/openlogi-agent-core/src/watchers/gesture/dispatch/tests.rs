use openlogi_core::config::MouseModifier;
use openlogi_hid::thumbwheel::WheelResolution;

use super::wheel::{ScrollScale, WheelOutput, WheelRotation};
use super::*;

#[test]
fn modifier_action_pointer_scope() {
    use std::collections::BTreeSet;

    use crate::runtime::{FocusBinding, PointerSelection};
    use openlogi_hook::PointerTarget;

    let mut plan = crate::capture_plan::plan_for_device(
        &openlogi_core::config::Config::default(),
        crate::capture_plan::PlanDevice {
            physical_key: openlogi_core::device_order::PhysicalDeviceKey::parse(
                "receiver:cafe:slot:1",
            )
            .expect("physical key"),
            config_key: "mouse",
            route: openlogi_hid::DeviceRoute::Bolt {
                receiver_uid: "cafe".into(),
                slot: 1,
            },
            layout: None,
        },
        None,
        0,
        true,
    )
    .dispatch;
    plan.bindings.insert(ButtonId::Back, Action::Paste.into());
    plan.modifier_bindings
        .entry(MouseModifier::Control)
        .or_default()
        .insert(ButtonId::Back, Action::Copy);
    plan.pointer = Some(PointerSelection::new(
        PointerTarget::Desktop,
        BTreeSet::from([ButtonId::Back]),
    ));

    let (plain_binding, pointer, _, _) =
        press_selection(&plan, ButtonId::Back, false, KeyModifiers::default());
    assert_eq!(plain_binding, Some(Action::Paste.into()));
    assert_eq!(
        pointer.map(|pointer| pointer.focus),
        Some(FocusBinding::Distinct)
    );

    let (modified_binding, pointer, _, selected_modifier) = press_selection(
        &plan,
        ButtonId::Back,
        false,
        KeyModifiers {
            control: true,
            shift: true,
            ..KeyModifiers::default()
        },
    );
    assert_eq!(modified_binding, Some(Action::Copy.into()));
    assert_eq!(
        selected_modifier,
        Some(KeyModifiers {
            control: true,
            shift: true,
            ..KeyModifiers::default()
        })
    );
    assert_eq!(
        pointer.map(|pointer| pointer.focus),
        Some(FocusBinding::Shared)
    );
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

#[test]
fn modifier_gshift_press_boundary() {
    use std::sync::Arc;

    use crate::hardware::DeviceAccess;
    use crate::receiver_access::ReceiverAccess;
    use crate::runtime::scroll::{ScrollPreferences, ScrollRuntime};

    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let (ring, _ring_rx) = tokio::sync::mpsc::unbounded_channel();
    let access = DeviceAccess {
        channel: openlogi_hid::CaptureChannelSlot::default(),
        registry: openlogi_hid::ChannelRegistry::default(),
        receiver_access: ReceiverAccess::default(),
        device_io,
        transport_turns: crate::hardware::TransportTurns::default(),
    };
    let mut actions =
        crate::runtime::ActionRuntime::new(Arc::default(), Arc::default(), access, ring)
            .expect("action runtime");
    let mut scroll = ScrollRuntime::spawn(Arc::new(ScrollPreferences::new(
        false,
        openlogi_core::config::VerticalScrollSensitivity::default(),
    )))
    .expect("scroll runtime");
    let mut dispatcher = InputDispatcher::new(GestureOutputs::new(
        actions.dispatcher(),
        scroll.input(),
        Arc::default(),
    ));
    let session = HidppSessionId::with_epoch("mouse", 1);
    let modified = openlogi_core::config::KeyModifiers {
        control: true,
        ..Default::default()
    };
    let mut plan = crate::capture_plan::plan_for_device(
        &openlogi_core::config::Config::default(),
        crate::capture_plan::PlanDevice {
            physical_key: openlogi_core::device_order::PhysicalDeviceKey::parse(
                "receiver:cafe:slot:1",
            )
            .expect("physical key"),
            config_key: "mouse",
            route: openlogi_hid::DeviceRoute::Bolt {
                receiver_uid: "cafe".into(),
                slot: 1,
            },
            layout: None,
        },
        None,
        0,
        true,
    )
    .dispatch;
    plan.bindings.insert(ButtonId::G8, Action::GShift.into());
    plan.modifier_bindings
        .entry(MouseModifier::Control)
        .or_default()
        .insert(ButtonId::G8, Action::None);
    dispatcher.dispatch_sampled(
        &session,
        &plan,
        CapturedInput::ButtonDown(ButtonId::G8),
        modified,
    );
    assert!(!dispatcher.shift_held.active(&session));
    dispatcher.dispatch_sampled(
        &session,
        &plan,
        CapturedInput::ButtonUp(ButtonId::G8),
        KeyModifiers::default(),
    );

    plan.bindings.insert(ButtonId::G8, Action::None.into());
    plan.modifier_bindings
        .entry(MouseModifier::Control)
        .or_default()
        .insert(ButtonId::G8, Action::GShift);
    dispatcher.dispatch_sampled(
        &session,
        &plan,
        CapturedInput::ButtonDown(ButtonId::G8),
        modified,
    );
    assert!(dispatcher.shift_held.active(&session));
    dispatcher.dispatch_sampled(
        &session,
        &plan,
        CapturedInput::ButtonUp(ButtonId::G8),
        KeyModifiers::default(),
    );
    assert!(!dispatcher.shift_held.active(&session));
    scroll.shutdown();
    actions.shutdown();
}
