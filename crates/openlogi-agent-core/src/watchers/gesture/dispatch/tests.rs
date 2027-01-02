use openlogi_core::config::ConfigKey;
use openlogi_hid::thumbwheel::WheelResolution;

use super::wheel::{ScrollScale, WheelOutput, WheelRotation};
use super::*;

fn rotation(magnitude: i32) -> WheelRotation {
    let increments = i16::try_from(magnitude).expect("test magnitude fits in i16");
    WheelRotation::from_increments(increments).expect("non-zero test rotation")
}

fn scale() -> ScrollScale {
    ScrollScale::new(WheelResolution::UNKNOWN, ThumbwheelSensitivity::DEFAULT)
}

#[test]
fn replacement_session_does_not_inherit_progress_or_cooldown() {
    let old = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 7);
    let replacement = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 8);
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
    let old = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 7);
    let replacement = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 8);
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
/// the virtual one does too.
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

/// As the native wheel does with neither OpenLogi's inversion nor natural
/// scrolling on.
#[test]
fn a_diverted_main_wheel_scrolls_up_away_from_the_user() {
    let away = main_wheel_scroll(1, NonZeroU8::MIN, false, false);
    assert!((vertical(away) - 1.0).abs() < f64::EPSILON);
    let toward = main_wheel_scroll(-12, per_notch(8), false, false);
    assert!((vertical(toward) + 1.5).abs() < f64::EPSILON);
}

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
    config.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device
            .bindings
            .insert(ButtonId::G8, Binding::Single(Action::Copy));
    });
    config.edit_device(&ConfigKey::legacy_model("g502"), |device| {
        device.set_gshift_binding(ButtonId::G8, Some(Action::Paste));
    });
    let plan = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: openlogi_core::device_order::PhysicalDeviceKey::parse(
                "receiver:cafe:slot:1",
            )
            .expect("physical key"),
            config_key: &ConfigKey::legacy_model("g502"),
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
    let session = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), 1);
    let mut held = HeldShift::default();
    held.press(&session, ButtonId::Forward);
    held.press(&session, ButtonId::G9);
    assert!(held.release(&session, ButtonId::G9));
    assert!(held.active(&session));
    assert!(!held.release(&session, ButtonId::G7));
    assert!(held.release(&session, ButtonId::Forward));
    assert!(!held.active(&session));
}

/// Counts the drags that started, and plays none of them.
#[derive(Default)]
struct StartedDrags(std::sync::atomic::AtomicUsize);

impl super::held::DragOutput for StartedDrags {
    fn begin(
        &self,
        _: openlogi_core::binding::HeldDrag,
        _: f64,
        _: f64,
        _: Instant,
    ) -> Option<Box<dyn super::held::PlayingDrag>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        None
    }
}

/// The chosen DPI stays at 1600, as it does while precision mode is on.
#[tokio::test]
async fn a_drag_hold_starts_by_the_dpi_the_mouse_took() {
    use openlogi_core::binding::{DragHoldBinding, HeldDrag};
    use openlogi_hid::{DeviceRoute, Dpi, DpiTarget};

    let key = ConfigKey::legacy_model("mouse-a");
    let route = DeviceRoute::Bolt {
        receiver_uid: "AA00".into(),
        slot: 1,
    };
    let access = crate::test_support::device_access();
    crate::test_support::publish_dpi_mouse(&access.registry, route.clone(), || true).await;
    let mouse = access.registry.lookup(&route).unwrap();
    let mut state = crate::DpiCycleState::new(Vec::new(), route.clone());
    state.reapplied(Dpi::new(1600));
    let mut cycles = crate::DpiCycles::default();
    cycles.by_key.insert(key.clone(), state);
    let (requests, _received) = tokio::sync::mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        std::sync::Arc::new(std::sync::RwLock::new(cycles)),
        std::sync::Arc::default(),
        access.clone(),
        requests,
    )
    .unwrap();
    let mut scroll = crate::runtime::scroll::ScrollRuntime::spawn(std::sync::Arc::new(
        crate::runtime::scroll::ScrollPreferences::new(
            false,
            openlogi_core::config::VerticalScrollSensitivity::default(),
        ),
    ))
    .unwrap();
    let started = std::sync::Arc::new(StartedDrags::default());
    let mut outputs = GestureOutputs::new(
        actions.dispatcher(),
        scroll.input(),
        SharedHookMaps::default(),
    );
    outputs.drags = started.clone();
    let mut dispatcher = InputDispatcher::new(outputs);
    let mut plan = crate::capture_plan::plan_for_device(
        &openlogi_core::config::Config::default(),
        crate::capture_plan::PlanDevice {
            physical_key: openlogi_core::device_order::PhysicalDeviceKey::parse("unit:00000001")
                .unwrap(),
            config_key: &key,
            route,
            layout: None,
        },
        None,
        0,
        true,
    )
    .dispatch;
    plan.bindings.insert(
        ButtonId::Back,
        Binding::DragHold(DragHoldBinding::new(
            Action::Paste,
            HeldDrag::ThreeFingerSwipe,
        )),
    );

    // 0.3 mm is about 10 counts at 800 DPI and about 19 at 1600.
    for (epoch, dpi, counts, starts) in [(1, 800, 10, 1), (2, 1600, 15, 0), (3, 1600, 20, 1)] {
        crate::test_support::in_time(
            "the DPI write",
            access
                .sensor_dpis
                .write(&mouse, DpiTarget::Value(Dpi::new(dpi))),
        )
        .await
        .unwrap();
        let session = HidppSessionId::with_epoch(&key, epoch);
        let before = started.0.load(std::sync::atomic::Ordering::SeqCst);
        dispatcher.dispatch(&session, &plan, CapturedInput::ButtonDown(ButtonId::Back));
        dispatcher.dispatch(
            &session,
            &plan,
            CapturedInput::Motion {
                button: ButtonId::Back,
                dx: 0,
                dy: counts,
                at: Instant::now(),
            },
        );
        let after = started.0.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(after - before, starts, "{counts} counts at {dpi} DPI");
        dispatcher.cancel_session(&session);
    }

    scroll.shutdown();
    actions.shutdown();
}

struct TrackingGlide(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl super::held::RunningGlide for TrackingGlide {
    fn stop(self: Box<Self>) {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn is_running(&self) -> bool {
        true
    }
}

struct TrackingDrag {
    canceled: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    glides_stopped: Option<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
}

impl super::held::PlayingDrag for TrackingDrag {
    fn moved(&mut self, _: f64, _: f64, _: Instant) {}

    fn release(self: Box<Self>, _: Instant) -> Option<Box<dyn super::held::RunningGlide>> {
        self.glides_stopped
            .map(|stopped| Box::new(TrackingGlide(stopped)) as _)
    }

    fn cancel(self: Box<Self>) {
        self.canceled
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(Default)]
struct TrackingDrags {
    canceled: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    glides_stopped: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    emit_glides: bool,
}

impl super::held::DragOutput for TrackingDrags {
    fn begin(
        &self,
        _: openlogi_core::binding::HeldDrag,
        _: f64,
        _: f64,
        _: Instant,
    ) -> Option<Box<dyn super::held::PlayingDrag>> {
        Some(Box::new(TrackingDrag {
            canceled: self.canceled.clone(),
            glides_stopped: self.emit_glides.then(|| self.glides_stopped.clone()),
        }))
    }
}

fn drag_test_fixture(
    key: &ConfigKey,
    unit: &str,
) -> (
    crate::runtime::ActionRuntime,
    crate::runtime::scroll::ScrollRuntime,
    std::sync::Arc<TrackingDrags>,
    InputDispatcher,
    DispatchPlan,
) {
    use openlogi_core::binding::{DragHoldBinding, GestureDirection, HeldDrag, WheelHoldBinding};
    use openlogi_hid::DeviceRoute;

    let route = DeviceRoute::Bolt {
        receiver_uid: "AA01".into(),
        slot: 1,
    };
    let (requests, _received) = tokio::sync::mpsc::unbounded_channel();
    let actions = crate::runtime::ActionRuntime::new(
        std::sync::Arc::default(),
        std::sync::Arc::default(),
        crate::test_support::device_access(),
        requests,
    )
    .unwrap();
    let scroll = crate::runtime::scroll::ScrollRuntime::spawn(std::sync::Arc::new(
        crate::runtime::scroll::ScrollPreferences::new(
            false,
            openlogi_core::config::VerticalScrollSensitivity::default(),
        ),
    ))
    .unwrap();
    let drags = std::sync::Arc::new(TrackingDrags::default());
    let mut outputs = GestureOutputs::new(
        actions.dispatcher(),
        scroll.input(),
        SharedHookMaps::default(),
    );
    outputs.drags = drags.clone();
    let dispatcher = InputDispatcher::new(outputs);

    let mut base_plan = crate::capture_plan::plan_for_device(
        &openlogi_core::config::Config::default(),
        crate::capture_plan::PlanDevice {
            physical_key: openlogi_core::device_order::PhysicalDeviceKey::parse(unit).unwrap(),
            config_key: key,
            route,
            layout: None,
        },
        None,
        0,
        true,
    )
    .dispatch;
    base_plan.gesture_bindings.insert(
        ButtonId::GestureButton,
        [(GestureDirection::Right, Action::NextDesktop)].into(),
    );
    base_plan.bindings.insert(
        ButtonId::Back,
        Binding::DragHold(DragHoldBinding::new(
            Action::BrowserBack,
            HeldDrag::ThreeFingerSwipe,
        )),
    );
    base_plan.bindings.insert(
        ButtonId::Forward,
        Binding::WheelHold(WheelHoldBinding::horizontal_scroll(Action::BrowserForward)),
    );

    (actions, scroll, drags, dispatcher, base_plan)
}

#[tokio::test]
async fn reconcile_dispatch_cancels_active_drag_when_rebound_to_single_or_gesture() {
    use openlogi_core::binding::GestureDirection;

    let key = ConfigKey::legacy_model("mouse-a");
    let (mut actions, mut scroll, drags, mut dispatcher, base_plan) =
        drag_test_fixture(&key, "unit:00000002");
    let session = HidppSessionId::with_epoch(&key, 31);

    dispatcher.dispatch(
        &session,
        &base_plan,
        CapturedInput::ButtonDown(ButtonId::GestureButton),
    );
    let gesture_token = dispatcher
        .held_token(&session, ButtonId::GestureButton)
        .expect("gesture held");

    let mut single_plan = base_plan.clone();
    single_plan
        .bindings
        .insert(ButtonId::Back, Binding::Single(Action::Undo));

    let mut gesture_plan = base_plan.clone();
    gesture_plan.bindings.remove(&ButtonId::Back);
    gesture_plan.side_gesture_bindings.insert(
        ButtonId::Back,
        [(GestureDirection::Left, Action::PreviousDesktop)].into(),
    );

    for (expected_cancels, next_plan) in [(1, single_plan), (2, gesture_plan)] {
        dispatcher.dispatch(
            &session,
            &base_plan,
            CapturedInput::ButtonDown(ButtonId::Back),
        );
        dispatcher.dispatch(
            &session,
            &base_plan,
            CapturedInput::Motion {
                button: ButtonId::Back,
                dx: 20,
                dy: 0,
                at: Instant::now(),
            },
        );
        let drag_token = dispatcher
            .held_token(&session, ButtonId::Back)
            .expect("drag held");

        dispatcher.reconcile_dispatch(&session, &base_plan, &next_plan);
        assert_eq!(
            drags.canceled.load(std::sync::atomic::Ordering::SeqCst),
            expected_cancels,
            "PlayingDrag must be canceled when DragHold is rebound"
        );
        assert!(!dispatcher.holds_gesture_press(&session, ButtonId::Back));
        assert!(!actions.dispatcher().press_is_current(&drag_token));
        assert!(dispatcher.holds_gesture_press(&session, ButtonId::GestureButton));
        assert!(actions.dispatcher().press_is_current(&gesture_token));
    }

    scroll.shutdown();
    actions.shutdown();
}

#[tokio::test]
async fn reconcile_dispatch_cancels_wheel_hold_when_invert_wheel_changes() {
    let key = ConfigKey::legacy_model("mouse-a");
    let (mut actions, mut scroll, _drags, mut dispatcher, base_plan) =
        drag_test_fixture(&key, "unit:00000003");
    let session = HidppSessionId::with_epoch(&key, 32);

    dispatcher.dispatch(
        &session,
        &base_plan,
        CapturedInput::ButtonDown(ButtonId::GestureButton),
    );
    dispatcher.dispatch(
        &session,
        &base_plan,
        CapturedInput::ButtonDown(ButtonId::Forward),
    );
    let gesture_token = dispatcher
        .held_token(&session, ButtonId::GestureButton)
        .expect("gesture held");
    let wheel_token = dispatcher
        .held_token(&session, ButtonId::Forward)
        .expect("wheel hold held");

    let mut inverted_plan = base_plan.clone();
    inverted_plan.invert_wheel = !base_plan.invert_wheel;
    dispatcher.reconcile_dispatch(&session, &base_plan, &inverted_plan);

    assert!(!dispatcher.holds_gesture_press(&session, ButtonId::Forward));
    assert!(!actions.dispatcher().press_is_current(&wheel_token));
    assert!(dispatcher.holds_gesture_press(&session, ButtonId::GestureButton));
    assert!(actions.dispatcher().press_is_current(&gesture_token));

    scroll.shutdown();
    actions.shutdown();
}

fn drag_hold_plan(
    key: &ConfigKey,
    unit: &str,
    back_drag: openlogi_core::binding::HeldDrag,
) -> crate::capture_plan::DeviceCapturePlan {
    use openlogi_core::binding::{DragHoldBinding, HeldDrag};
    use openlogi_hid::DeviceRoute;

    let mut config = openlogi_core::config::Config::default();
    config.edit_device(key, |device| {
        device.bindings.insert(
            ButtonId::Back,
            Binding::DragHold(DragHoldBinding::new(Action::BrowserBack, back_drag)),
        );
        device.bindings.insert(
            ButtonId::Forward,
            Binding::DragHold(DragHoldBinding::new(
                Action::BrowserForward,
                HeldDrag::ThreeFingerSwipe,
            )),
        );
    });
    crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: openlogi_core::device_order::PhysicalDeviceKey::parse(unit).unwrap(),
            config_key: key,
            route: DeviceRoute::Bolt {
                receiver_uid: "AA02".into(),
                slot: 1,
            },
            layout: None,
        },
        None,
        0,
        true,
    )
}

fn release_drag_for_glide(
    dispatcher: &mut InputDispatcher,
    session: &HidppSessionId,
    plan: &DispatchPlan,
    button: ButtonId,
) {
    dispatcher.dispatch(session, plan, CapturedInput::ButtonDown(button));
    dispatcher.dispatch(
        session,
        plan,
        CapturedInput::Motion {
            button,
            dx: 20,
            dy: 0,
            at: Instant::now(),
        },
    );
    dispatcher.dispatch(session, plan, CapturedInput::ButtonUp(button));
}

#[tokio::test]
async fn reconcile_dispatch_stops_running_glide_when_drag_hold_is_rebound() {
    use openlogi_core::binding::HeldDrag;

    let key = ConfigKey::legacy_model("mouse-a");
    let (requests, _received) = tokio::sync::mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        std::sync::Arc::default(),
        std::sync::Arc::default(),
        crate::test_support::device_access(),
        requests,
    )
    .unwrap();
    let mut scroll = crate::runtime::scroll::ScrollRuntime::spawn(std::sync::Arc::new(
        crate::runtime::scroll::ScrollPreferences::new(
            false,
            openlogi_core::config::VerticalScrollSensitivity::default(),
        ),
    ))
    .unwrap();
    let drags = std::sync::Arc::new(TrackingDrags {
        emit_glides: true,
        ..TrackingDrags::default()
    });
    let mut outputs = GestureOutputs::new(
        actions.dispatcher(),
        scroll.input(),
        SharedHookMaps::default(),
    );
    outputs.drags = drags.clone();
    let mut dispatcher = InputDispatcher::new(outputs);

    let default_plan = drag_hold_plan(&key, "unit:00000004", HeldDrag::TwoFingerSwipe);
    let editor_plan = drag_hold_plan(&key, "unit:00000004", HeldDrag::ThreeFingerSwipe);
    assert_eq!(
        default_plan.target, editor_plan.target,
        "changing TwoFingerSwipe to ThreeFingerSwipe keeps the same CaptureTarget"
    );

    let session = HidppSessionId::with_epoch(&key, 33);
    release_drag_for_glide(
        &mut dispatcher,
        &session,
        &default_plan.dispatch,
        ButtonId::Back,
    );
    assert_eq!(
        drags
            .glides_stopped
            .load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    // Rebinding Back from TwoFingerSwipe to ThreeFingerSwipe stops Back's glide.
    dispatcher.reconcile_dispatch(&session, &default_plan.dispatch, &editor_plan.dispatch);
    assert_eq!(
        drags
            .glides_stopped
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "rebound DragHold must stop momentum glide from its previous drag"
    );

    // An unchanged Forward drag's running glide survives when only Back changes.
    release_drag_for_glide(
        &mut dispatcher,
        &session,
        &default_plan.dispatch,
        ButtonId::Forward,
    );
    dispatcher.reconcile_dispatch(&session, &default_plan.dispatch, &editor_plan.dispatch);
    assert_eq!(
        drags
            .glides_stopped
            .load(std::sync::atomic::Ordering::SeqCst),
        1,
        "unchanged Forward glide must not be stopped by rebinding Back"
    );

    scroll.shutdown();
    actions.shutdown();
}
