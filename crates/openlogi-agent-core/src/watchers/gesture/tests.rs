use std::time::Duration;

use super::*;
use crate::watchers::capture_session::ReconcileAction;
use crate::watchers::retry::wait_for_deadline;
use openlogi_core::binding::{Action, Binding, ButtonId, GestureDirection};
use openlogi_core::config::{ConfigKey, ThumbwheelSensitivity, VerticalScrollSensitivity};
use openlogi_hid::reprog_controls::ControlId;
use openlogi_hid::session::gesture::{CaptureRole, CapturedControl};
use openlogi_hid::{CaptureChannelSlot, DeviceRoute};

mod ownership;

fn route() -> DeviceRoute {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc548,
    }
}

fn physical_key() -> PhysicalDeviceKey {
    PhysicalDeviceKey::parse("unit:00000001").expect("fixture should be a physical key")
}

fn session_id(epoch: u64) -> HidppSessionId {
    HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse-a"), epoch)
}

fn plan() -> DeviceCapturePlan {
    crate::capture_plan::plan_for_device(
        &openlogi_core::config::Config::default(),
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: &ConfigKey::legacy_model("mouse-a"),
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    )
}

fn diverted_record(id: &HidppSessionId, hook_maps: &SharedHookMaps) -> DivertedButtonRecord {
    DivertedButtonRecord {
        hook_maps: Arc::clone(hook_maps),
        session: id.clone(),
        route: route(),
    }
}

fn live_session_from_plan(epoch: u64, plan: DeviceCapturePlan) -> RunningSession {
    let (stop, _rx) = oneshot::channel();
    CaptureSession::active(session_id(epoch), plan.target, plan.dispatch, stop)
}

fn live_session_with_epoch(epoch: u64) -> RunningSession {
    live_session_from_plan(epoch, plan())
}

fn draining_session_with_epoch(epoch: u64) -> RunningSession {
    let mut session = live_session_with_epoch(epoch);
    assert_eq!(
        session.reconcile_with(None, stop_for_target_change),
        ReconcileAction::Retiring
    );
    session
}

#[tokio::test(start_paused = true)]
async fn planned_done_allows_an_immediate_successor_but_unexpected_done_is_paced() {
    let now = Instant::now();
    let mut planned = GestureSlot::running(draining_session_with_epoch(7));
    let (_, planned_unexpected) = planned
        .complete(&session_id(7), None, Some(now + RETRY_DELAY))
        .expect("the tracked planned completion should settle its session");
    assert!(
        !planned_unexpected
            && planned
                .recovery()
                .is_some_and(|recovery| recovery.restart_at.is_none()),
        "ordered Done after planned retirement must reconcile its successor immediately"
    );

    let mut unexpected = GestureSlot::running(live_session_with_epoch(8));
    let (_, failed) = unexpected
        .complete(&session_id(8), None, Some(now + RETRY_DELAY))
        .expect("the tracked unexpected completion should settle its session");
    assert!(failed);
    assert_eq!(
        unexpected
            .recovery()
            .and_then(|recovery| recovery.restart_at),
        Some(now + RETRY_DELAY)
    );
}

#[tokio::test(start_paused = true)]
async fn retry_deadline_is_not_postponed_by_ready_input() {
    let retry_at = Instant::now() + RETRY_DELAY;
    let (input_tx, mut input_rx) = mpsc::unbounded_channel();
    let waiter = tokio::spawn(async move {
        loop {
            tokio::select! {
                () = wait_for_deadline(Some(retry_at)) => return Instant::now(),
                Some(()) = input_rx.recv() => {}
            }
        }
    });

    for _ in 0..10 {
        input_tx
            .send(())
            .expect("the deadline waiter should remain alive");
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(100)).await;
    }
    tokio::task::yield_now().await;

    assert_eq!(
        waiter.await.expect("deadline waiter should finish"),
        retry_at,
        "recreating an absolute sleep after unrelated input must not postpone it"
    );
}

#[test]
fn suspended_device_io_disables_retry_deadlines() {
    let published = CapturePublication::from_plans(vec![plan()]);
    let retry_at = Instant::now() + RETRY_DELAY;
    let slots = HashMap::from([(
        physical_key(),
        GestureSlot::recovering(None, Some(retry_at)),
    )]);

    assert_eq!(
        next_deadline(&ReceiverRequestState::default(), true, &slots, &published),
        Some(retry_at),
    );
    assert_eq!(
        next_deadline(&ReceiverRequestState::default(), false, &slots, &published),
        None,
        "capture retries must stay dormant until visible resume",
    );
}

#[tokio::test(start_paused = true)]
async fn exclusive_receiver_access_disables_expired_recovery_deadlines() {
    let published = CapturePublication::from_plans(vec![plan()]);
    let access = ReceiverAccess::default();
    let requests = access.subscribe_requests();
    let exclusive = access
        .acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing)
        .await;
    let restart_at = Instant::now();
    let slots = HashMap::from([(
        physical_key(),
        GestureSlot::recovering(None, Some(restart_at)),
    )]);

    assert_eq!(
        next_deadline(&requests.borrow(), true, &slots, &published),
        None
    );
    drop(exclusive);
    assert_eq!(
        next_deadline(&requests.borrow(), true, &slots, &published),
        Some(restart_at),
        "release makes the retry actionable without adding another backoff"
    );
}

#[tokio::test(start_paused = true)]
async fn a_host_transition_does_not_disable_another_routes_recovery_deadline() {
    use crate::receiver_access::ExclusiveAccessReason;

    let published = CapturePublication::from_plans(vec![plan()]);
    let access = ReceiverAccess::default();
    let requests = access.subscribe_requests();
    let other = DeviceRoute::Bolt {
        receiver_uid: "other".into(),
        slot: 2,
    };
    let exclusive = access
        .acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![other]))
        .await;
    let retry_at = Instant::now();
    let slots = HashMap::from([(
        physical_key(),
        GestureSlot::recovering(None, Some(retry_at)),
    )]);
    assert_eq!(
        next_deadline(&requests.borrow(), true, &slots, &published),
        Some(retry_at),
        "an unrelated host transition must not stop timed capture recovery"
    );
    drop(exclusive);
    let exclusive = access
        .acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![route()]))
        .await;
    assert_eq!(
        next_deadline(&requests.borrow(), true, &slots, &published),
        None
    );
    drop(exclusive);
}

#[tokio::test(start_paused = true)]
async fn recovery_manager_waits_for_control_events_and_shutdown_between_retries() {
    use crate::runtime::scroll::{ScrollPreferences, ScrollRuntime};
    use futures_lite::future::poll_once;

    for shutdown_requested in [false, true] {
        let (plans_tx, capture_plans) =
            watch::channel(Arc::new(CapturePublication::from_plans(vec![plan()])));
        let capture = CaptureChannelSlot::default();
        // A missing inventory channel makes the real session task fail without
        // opening hardware; ordered Done then drives normal restart recovery.
        let registry = openlogi_hid::ChannelRegistry::default();
        let access = ReceiverAccess::default();
        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let (ring, _ring_rx) = mpsc::unbounded_channel();
        let device_access = DeviceAccess {
            channel: capture,
            registry,
            receiver_access: access.clone(),
            device_io,
            ..crate::test_support::device_access()
        };
        let mut actions = crate::runtime::ActionRuntime::new(
            Arc::default(),
            Arc::default(),
            device_access.clone(),
            ring,
        )
        .unwrap();
        let mut scroll = ScrollRuntime::spawn(Arc::new(ScrollPreferences::new(
            false,
            VerticalScrollSensitivity::default(),
        )))
        .unwrap();
        let (shutdown_tx, shutdown) = oneshot::channel();
        let mut manager = std::pin::pin!(manage(GestureManagerContext {
            capture_plans,
            receiver_requests: access.subscribe_requests(),
            access: device_access,
            outputs: GestureOutputs::new(actions.dispatcher(), scroll.input(), Arc::default()),
            shutdown,
        }));

        for _ in 0..3 {
            // Through repeated failures, each poll must return to event wait.
            for _ in 0..4 {
                assert!(poll_once(&mut manager).await.is_none());
                tokio::task::yield_now().await;
            }
            tokio::time::advance(RETRY_DELAY).await;
        }
        let before_event = Instant::now();
        if shutdown_requested {
            shutdown_tx.send(()).unwrap();
            assert!(matches!(manager.await, ManagerCompletion::Graceful));
        } else {
            drop(plans_tx);
            assert!(matches!(manager.await, ManagerCompletion::Unexpected));
        }
        assert_eq!(Instant::now(), before_event);
        scroll.shutdown();
        actions.shutdown();
    }
}

#[tokio::test]
async fn input_accepted_during_restoration_precedes_session_done() {
    let id = session_id(7);
    let key = physical_key();
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let (session_tx, session_rx) = mpsc::unbounded_channel();
    let listener_sink = session_tx.clone();
    drop(session_tx);
    let forward_task = spawn_input_forwarder(
        key.clone(),
        id.clone(),
        session_rx,
        events.clone(),
        diverted_record(&id, &SharedHookMaps::default()),
    );
    let completion = tokio::spawn(report_done_after_inputs(
        forward_task,
        events,
        SessionDone {
            physical_key: key.clone(),
            session: id.clone(),
            pending_restore: None,
        },
        diverted_record(&id, &SharedHookMaps::default()),
    ));
    let (restored_tx, restored_rx) = oneshot::channel();
    let listener = tokio::spawn(async move {
        listener_sink
            .send(CapturedInput::ButtonPulse(ButtonId::DpiToggle))
            .expect("the capture forwarder should remain open");
        let _ = restored_rx.await;
        drop(listener_sink);
    });

    match event_rx.recv().await {
        Some(SessionEvent::Input(input)) => {
            assert_eq!(input.physical_key, key);
            assert_eq!(input.session, id);
            assert_eq!(input.input, CapturedInput::ButtonPulse(ButtonId::DpiToggle));
        }
        _ => panic!("captured input must be forwarded first"),
    }
    assert!(
        event_rx.try_recv().is_err(),
        "Done must wait while restoration still holds the listener"
    );

    restored_tx.send(()).expect("restore signal should be open");
    listener.await.expect("listener task should finish");
    completion.await.expect("completion task should finish");
    match event_rx.recv().await {
        Some(SessionEvent::Done(done)) => assert_eq!(done.session, id),
        _ => panic!("Done must follow the last accepted input"),
    }
}

/// #2158: the hook must know a button's owner before the kernel's echo of its
/// first press arrives.
#[tokio::test]
async fn diverted_buttons_are_published_before_the_sessions_presses() {
    let id = session_id(7);
    let key = physical_key();
    let hook_maps = SharedHookMaps::default();
    // The OS input source of `route()`.
    let source = openlogi_hook::EventDevice {
        vendor_id: Some(0x046d),
        product_id: Some(0xc548),
        product_name: None,
    };
    let owned = |maps: &SharedHookMaps| {
        maps.read()
            .unwrap()
            .diverted_buttons
            .owns(&source, ButtonId::Back)
    };
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let (sink, session_rx) = mpsc::unbounded_channel();
    let diverted = diverted_record(&id, &hook_maps);
    let forward_task = spawn_input_forwarder(
        key.clone(),
        id.clone(),
        session_rx,
        events.clone(),
        diverted.clone(),
    );
    sink.send(CapturedInput::ButtonDiverted(ButtonId::Back))
        .expect("the capture forwarder should remain open");
    sink.send(CapturedInput::ButtonPulse(ButtonId::Back))
        .expect("the capture forwarder should remain open");

    match event_rx.recv().await {
        Some(SessionEvent::Input(input)) => {
            assert_eq!(
                input.input,
                CapturedInput::ButtonPulse(ButtonId::Back),
                "the diversion report itself is not forwarded"
            );
            assert!(
                owned(&hook_maps),
                "the hook knows the owner before the manager sees the press"
            );
        }
        _ => panic!("the press must be forwarded"),
    }

    drop(sink);
    report_done_after_inputs(
        forward_task,
        events,
        SessionDone {
            physical_key: key,
            session: id.clone(),
            pending_restore: None,
        },
        diverted,
    )
    .await;
    match event_rx.recv().await {
        Some(SessionEvent::Done(done)) => assert_eq!(done.session, id),
        _ => panic!("Done must follow the last forwarded input"),
    }
    assert!(!owned(&hook_maps), "an ended session owns no button");
}

/// The failure behind #1857 and #1849: a session body that panics used to
/// take its completion report down with it, so the manager's slot stayed
/// `Running` and the device was never re-armed.
#[tokio::test]
async fn a_session_body_that_panics_still_reports_done_after_its_inputs() {
    let id = session_id(7);
    let key = physical_key();
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let (sink, session_rx) = mpsc::unbounded_channel();
    let forward_task = spawn_input_forwarder(
        key.clone(),
        id.clone(),
        session_rx,
        events.clone(),
        diverted_record(&id, &SharedHookMaps::default()),
    );
    let (never_restored, restore) = oneshot::channel::<Option<PendingCaptureRestore>>();
    let session_task = tokio::spawn(async move {
        sink.send(CapturedInput::ButtonPulse(ButtonId::DpiToggle))
            .expect("the capture forwarder should remain open");
        drop(never_restored);
        // Dies with the sink still held, the way a panicking body does; the
        // unwind is what closes the forwarder.
        restore.await.expect("simulated capture panic")
    });

    complete_session(
        session_task,
        forward_task,
        events,
        key.clone(),
        id.clone(),
        diverted_record(&id, &SharedHookMaps::default()),
    )
    .await;

    match event_rx.recv().await {
        Some(SessionEvent::Input(input)) => {
            assert_eq!(input.session, id);
            assert_eq!(input.input, CapturedInput::ButtonPulse(ButtonId::DpiToggle));
        }
        _ => panic!("the input accepted before the panic must still be forwarded"),
    }
    match event_rx.recv().await {
        Some(SessionEvent::Done(done)) => {
            assert_eq!(done.session, id);
            assert_eq!(done.physical_key, key);
            assert!(
                done.pending_restore.is_none(),
                "a panicked body has no restoration to hand over"
            );
        }
        _ => panic!("Done must follow the last input even when the body panicked"),
    }
}

#[test]
fn accepts_inputs_from_the_current_session_until_teardown_finishes() {
    assert!(dispatch_context_for(&session_id(7), Some(&live_session_with_epoch(7))).is_some());
    assert!(
        dispatch_context_for(&session_id(6), Some(&live_session_with_epoch(7))).is_none(),
        "a superseded session's queued input is stale"
    );
    assert!(
        dispatch_context_for(&session_id(7), Some(&draining_session_with_epoch(7))).is_some(),
        "a draining session still owns diverted input until restoration completes"
    );
    assert!(dispatch_context_for(&session_id(7), None).is_none());
}

#[tokio::test]
async fn exclusive_request_retires_capture_without_rejecting_owned_input() {
    let access = ReceiverAccess::default();
    let session_lease = access
        .try_acquire_for_session(&[route()])
        .expect("capture should acquire the receiver before pairing");
    let pairing = tokio::spawn({
        let access = access.clone();
        async move {
            access
                .acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(1), access.requested_for(&route()))
        .await
        .expect("pairing should announce its exclusive request");

    let (plans, _) =
        tokio::sync::watch::channel(Arc::new(CapturePublication::from_plans(vec![plan()])));
    let plans = plans.subscribe();
    let requests = access.subscribe_requests();
    assert!(wanted_sessions(&requests.borrow(), &plans.borrow()).is_empty());

    let mut session = live_session_with_epoch(7);
    assert_eq!(
        session.reconcile_with(None, stop_for_target_change),
        ReconcileAction::Retiring
    );
    assert!(!session.is_active());
    assert!(
        dispatch_context_for(&session_id(7), Some(&session)).is_some(),
        "an exclusive request retires capture but must not reject input while firmware remains diverted"
    );

    pairing.abort();
    let _ = pairing.await;
    drop(session_lease);
}

#[test]
fn an_active_session_refreshes_bindings_without_rearming_hardware() {
    let mut old_plan = plan();
    old_plan.dispatch.side_gesture_bindings.insert(
        ButtonId::Forward,
        [(GestureDirection::Click, Action::MissionControl)].into(),
    );
    old_plan.target.spec.controls.push(CapturedControl {
        cid: ControlId(0x0056),
        button: ButtonId::Forward,
        role: CaptureRole::Gesture,
    });
    let mut session = live_session_from_plan(7, old_plan.clone());

    let mut new_plan = old_plan;
    new_plan.dispatch.side_gesture_bindings.insert(
        ButtonId::Forward,
        [(GestureDirection::Click, Action::ShowDesktop)].into(),
    );
    assert_eq!(session.target(), &new_plan.target);

    assert_eq!(
        session.reconcile_with(
            Some((&new_plan.target, &new_plan.dispatch)),
            stop_for_target_change,
        ),
        ReconcileAction::DispatchChanged,
        "a hot plan refresh must cancel input lifecycles admitted under the old action map"
    );

    assert!(session.is_active());
    assert_eq!(
        session.dispatch().side_gesture_bindings[&ButtonId::Forward][&GestureDirection::Click],
        Action::ShowDesktop,
        "an unchanged capture target must still adopt the new app/profile action"
    );
}

#[test]
fn side_gesture_transition_keeps_the_retiring_plan_until_native_restore() {
    let mut old_plan = plan();
    old_plan.dispatch.side_gesture_bindings.insert(
        ButtonId::Forward,
        [(GestureDirection::Click, Action::MissionControl)].into(),
    );
    old_plan.target.spec.controls.push(CapturedControl {
        cid: ControlId(0x0056),
        button: ButtonId::Forward,
        role: CaptureRole::Gesture,
    });
    let mut session = live_session_from_plan(7, old_plan.clone());

    let mut published_without_hook = old_plan;
    published_without_hook
        .dispatch
        .side_gesture_bindings
        .clear();
    published_without_hook
        .target
        .spec
        .controls
        .retain(|control| control.role != CaptureRole::Gesture);
    assert_ne!(session.target(), &published_without_hook.target);
    assert_eq!(
        session.reconcile_with(
            Some((
                &published_without_hook.target,
                &published_without_hook.dispatch,
            )),
            stop_for_target_change,
        ),
        ReconcileAction::Retiring
    );
    assert!(!session.is_active());

    let (_, retained) = dispatch_context_for(session.id(), Some(&session))
        .expect("the draining session must remain an admissible input owner");
    assert!(
        retained
            .side_gesture_bindings
            .contains_key(&ButtonId::Forward)
    );
    assert!(
        session
            .target()
            .spec
            .controls
            .iter()
            .any(|control| control.role == CaptureRole::Gesture
                && control.button == ButtonId::Forward),
        "the retiring target must stay frozen while firmware diversion remains active"
    );
}

#[test]
fn capture_target_changes_schedule_the_old_session_for_retirement() {
    let session = live_session_with_epoch(7);
    let mut plan = crate::capture_plan::plan_for_device(
        &openlogi_core::config::Config::default(),
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: &ConfigKey::legacy_model("mouse-a"),
            route: session.target().route.clone(),
            layout: None,
        },
        None,
        0,
        true,
    );
    assert_eq!(session.target(), &plan.target);

    plan.target.rearm_generation = 1;
    assert_ne!(
        session.target(),
        &plan.target,
        "a capture-target epoch change must retire the old session"
    );
}

#[test]
fn receiver_route_change_requests_a_firmware_handoff() {
    let old_plan = plan();
    let mut new_plan = old_plan.clone();
    let successor_route = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    new_plan.target.route.clone_from(&successor_route);
    let (stop, mut stopped) = oneshot::channel();
    let mut session =
        CaptureSession::active(session_id(7), old_plan.target, old_plan.dispatch, stop);

    assert_eq!(
        session.reconcile_with(
            Some((&new_plan.target, &new_plan.dispatch)),
            stop_for_target_change,
        ),
        ReconcileAction::Retiring
    );
    assert_eq!(
        stopped
            .try_recv()
            .expect("route change should stop the active session"),
        CaptureSessionStop::Handoff(successor_route),
        "teardown must restore through the receiver the mouse moved to"
    );
}

#[test]
fn same_route_rearm_shuts_down_instead_of_handing_off() {
    let old_plan = plan();
    let mut rearmed = old_plan.clone();
    rearmed.target.rearm_generation = old_plan.target.rearm_generation + 1;
    let (stop, mut stopped) = oneshot::channel();
    let mut session =
        CaptureSession::active(session_id(7), old_plan.target, old_plan.dispatch, stop);

    assert_eq!(
        session.reconcile_with(
            Some((&rearmed.target, &rearmed.dispatch)),
            stop_for_target_change,
        ),
        ReconcileAction::Retiring
    );
    assert_eq!(
        stopped
            .try_recv()
            .expect("a reconnect rearm should stop the session"),
        CaptureSessionStop::Shutdown,
        "the same route restores through its current publication"
    );
}

#[test]
fn config_key_adoption_hot_refreshes_the_same_physical_capture_slot() {
    let old_plan = plan();
    let physical_key = old_plan.target.physical_key.clone();
    let mut adopted_plan = old_plan.clone();
    adopted_plan.dispatch.config_key = ConfigKey::legacy_model("unit:00000001");
    assert_eq!(old_plan.target, adopted_plan.target);

    let mut sessions = HashMap::from([(physical_key.clone(), live_session_from_plan(7, old_plan))]);
    let wanted = HashMap::from([(physical_key.clone(), adopted_plan)]);
    let running = sessions
        .get_mut(&physical_key)
        .expect("the physical slot should already be occupied");
    let desired = wanted
        .get(&physical_key)
        .map(|plan| (&plan.target, &plan.dispatch));

    assert_eq!(
        running.reconcile_with(desired, stop_for_target_change),
        ReconcileAction::DispatchChanged
    );
    running.rekey(&wanted[&physical_key].dispatch.config_key);
    assert!(running.is_active());
    assert_eq!(running.id().device_key().as_str(), "unit:00000001");
    assert!(
        sessions.contains_key(&physical_key),
        "the old session must keep the one physical slot until ordered Done"
    );
}

#[test]
fn active_session_adopts_action_only_plan_changes_without_rearming() {
    let mut config = openlogi_core::config::Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse-a"), |device| {
        device
            .bindings
            .insert(ButtonId::DpiToggle, Binding::Single(Action::Copy));
    });
    let first = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: &ConfigKey::legacy_model("mouse-a"),
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    let mut session = live_session_from_plan(7, first.clone());

    config.edit_device(&ConfigKey::legacy_model("mouse-a"), |device| {
        device
            .bindings
            .insert(ButtonId::DpiToggle, Binding::Single(Action::Paste));
    });
    let rebound = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: &ConfigKey::legacy_model("mouse-a"),
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    assert_eq!(first.target, rebound.target);
    assert_eq!(
        session.reconcile_with(
            Some((&rebound.target, &rebound.dispatch)),
            stop_for_target_change,
        ),
        ReconcileAction::DispatchChanged
    );
    assert_eq!(
        session.dispatch().bindings.get(&ButtonId::DpiToggle),
        Some(&Binding::Single(Action::Paste))
    );
}

#[test]
fn active_session_adopts_gesture_and_per_app_dispatch_changes() {
    let mut config = openlogi_core::config::Config::default();
    let key = ConfigKey::legacy_model("mouse-a");
    let device = || crate::capture_plan::PlanDevice {
        physical_key: physical_key(),
        config_key: &key,
        route: route(),
        layout: None,
    };
    config.edit_device(&ConfigKey::legacy_model("mouse-a"), |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
    });
    let first = crate::capture_plan::plan_for_device(&config, device(), None, 0, true);
    let mut session = live_session_from_plan(7, first.clone());

    config.edit_device(&ConfigKey::legacy_model("mouse-a"), |device| {
        device.set_gesture_direction(
            ButtonId::GestureButton,
            GestureDirection::Right,
            Action::MissionControl,
        );
    });
    let gestured = crate::capture_plan::plan_for_device(&config, device(), None, 0, true);
    assert_eq!(first.target, gestured.target);
    assert_eq!(
        session.reconcile_with(
            Some((&gestured.target, &gestured.dispatch)),
            stop_for_target_change,
        ),
        ReconcileAction::DispatchChanged
    );
    assert_eq!(
        session
            .dispatch()
            .gesture_bindings
            .get(&ButtonId::GestureButton)
            .and_then(|map| map.get(&GestureDirection::Right)),
        Some(&Action::MissionControl)
    );

    config.edit_device(&ConfigKey::legacy_model("mouse-a"), |device| {
        device
            .bindings
            .insert(ButtonId::DpiToggle, Binding::Single(Action::Copy));
    });
    let base = crate::capture_plan::plan_for_device(&config, device(), None, 0, true);
    let mut session = live_session_from_plan(8, base.clone());
    config.edit_device(&ConfigKey::legacy_model("mouse-a"), |device| {
        device.set_per_app_binding(
            &"com.example.Editor".into(),
            ButtonId::DpiToggle,
            Some(Action::Paste),
        );
    });
    let per_app = crate::capture_plan::plan_for_device(
        &config,
        device(),
        Some(&"com.example.Editor".into()),
        0,
        true,
    );
    assert_eq!(base.target, per_app.target);
    assert_eq!(
        session.reconcile_with(
            Some((&per_app.target, &per_app.dispatch)),
            stop_for_target_change,
        ),
        ReconcileAction::DispatchChanged
    );
    assert_eq!(
        session.dispatch().bindings.get(&ButtonId::DpiToggle),
        Some(&Binding::Single(Action::Paste))
    );
}

#[test]
fn wheel_configuration_changes_refresh_without_rearming_hardware() {
    let mut config = openlogi_core::config::Config::default();
    config.edit_device(&ConfigKey::legacy_model("mouse-a"), |device| {
        device.bindings.insert(
            ButtonId::ThumbwheelScrollUp,
            Binding::Single(Action::NextTab),
        );
    });
    let first = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: &ConfigKey::legacy_model("mouse-a"),
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    let mut session = live_session_from_plan(7, first.clone());

    config.edit_device(&ConfigKey::legacy_model("mouse-a"), |device| {
        device.bindings.insert(
            ButtonId::ThumbwheelScrollUp,
            Binding::Single(Action::VolumeUp),
        );
    });
    let rebound = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: &ConfigKey::legacy_model("mouse-a"),
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    assert_eq!(
        first.target, rebound.target,
        "both custom bindings require the same HID++ diversion"
    );
    assert_eq!(
        session.reconcile_with(
            Some((&rebound.target, &rebound.dispatch)),
            stop_for_target_change,
        ),
        ReconcileAction::DispatchChanged,
        "dispatch-only binding changes must not cycle firmware diversion"
    );
    assert!(session.is_active());

    config.set_device_thumbwheel_sensitivity(
        &ConfigKey::legacy_model("mouse-a"),
        ThumbwheelSensitivity::MIN,
    );
    let rescaled = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: &ConfigKey::legacy_model("mouse-a"),
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    assert_eq!(rebound.target, rescaled.target);
    assert_eq!(
        session.reconcile_with(
            Some((&rescaled.target, &rescaled.dispatch)),
            stop_for_target_change,
        ),
        ReconcileAction::DispatchChanged,
        "an already-diverted wheel needs a state reset, not a hardware restart"
    );
    assert!(session.is_active());
}

#[tokio::test]
async fn pending_restore_follows_a_disabled_devices_latest_route() {
    use std::collections::BTreeMap;

    let stale = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    let latest = DeviceRoute::Bolt {
        receiver_uid: "receiver-c".into(),
        slot: 1,
    };
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let access = DeviceAccess {
        device_io,
        ..crate::test_support::device_access()
    };
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let channels = SessionChannels {
        events,
        access,
        hook_maps: SharedHookMaps::default(),
    };
    let key = physical_key();
    let recovering = |route: DeviceRoute| {
        HashMap::from([(
            key.clone(),
            GestureSlot::recovering(
                Some(GestureRestore::Ready(PendingRestore {
                    token: PendingCaptureRestore::detached(route),
                    retry_at: Instant::now(),
                })),
                None,
            ),
        )])
    };

    let mut stuck = recovering(stale.clone());
    retry_pending_restores(
        &mut stuck,
        &channels,
        &CapturePublication::default(),
        Instant::now(),
    );
    let SessionEvent::Restored(done) = event_rx.recv().await.unwrap() else {
        panic!("the restore task must return its debt");
    };
    assert_eq!(
        done.pending_restore.unwrap().route(),
        &stale,
        "without a published route the owed restore stays on its last target"
    );

    let mut followed = recovering(stale);
    let publication =
        CapturePublication::new(Vec::new(), BTreeMap::from([(key.clone(), latest.clone())]));
    retry_pending_restores(&mut followed, &channels, &publication, Instant::now());
    let SessionEvent::Restored(done) = event_rx.recv().await.unwrap() else {
        panic!("the restore task must return its debt");
    };
    assert!(
        publication.plans().is_empty(),
        "capture stays disarmed while the device is disabled"
    );
    assert_eq!(
        done.pending_restore.unwrap().route(),
        &latest,
        "restore must follow the mouse onto the receiver inventory names now"
    );
}

#[tokio::test]
async fn a_pointer_only_plan_refresh_keeps_a_held_gesture() {
    use crate::runtime::scroll::{ScrollPreferences, ScrollRuntime};

    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let device_access = DeviceAccess {
        device_io,
        ..crate::test_support::device_access()
    };
    let mut actions =
        crate::runtime::ActionRuntime::new(Arc::default(), Arc::default(), device_access, ring)
            .unwrap();
    let mut scroll = ScrollRuntime::spawn(Arc::new(ScrollPreferences::new(
        false,
        VerticalScrollSensitivity::default(),
    )))
    .unwrap();
    let mut dispatcher = InputDispatcher::new(GestureOutputs::new(
        actions.dispatcher(),
        scroll.input(),
        Arc::default(),
    ));

    let mut held = plan();
    held.dispatch.gesture_bindings.insert(
        ButtonId::GestureButton,
        [(GestureDirection::Left, Action::PreviousDesktop)].into(),
    );
    let mut session = live_session_from_plan(7, held.clone());
    let id = session.id().clone();
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonDown(ButtonId::GestureButton),
    );
    assert!(dispatcher.holds_gesture_press(&id, ButtonId::GestureButton));

    // The swipe switched desktops, leaving the pointer over another window
    // (#1634): the republished plan differs only in its pointer target.
    let mut moved = held;
    moved.dispatch.pointer = Some(crate::runtime::PointerSelection::new(
        openlogi_hook::PointerTarget::Desktop,
        std::collections::BTreeSet::new(),
    ));
    reconcile_session(
        &mut session,
        Some((&moved.target, &moved.dispatch)),
        &mut dispatcher,
    );
    assert!(
        dispatcher.holds_gesture_press(&id, ButtonId::GestureButton),
        "a pointer-only refresh must not end the hold that caused it"
    );

    let mut rebound = moved;
    rebound.dispatch.gesture_bindings.insert(
        ButtonId::GestureButton,
        [(GestureDirection::Left, Action::Copy)].into(),
    );
    reconcile_session(
        &mut session,
        Some((&rebound.target, &rebound.dispatch)),
        &mut dispatcher,
    );
    assert!(!dispatcher.holds_gesture_press(&id, ButtonId::GestureButton));

    scroll.shutdown();
    actions.shutdown();
}

fn gesture_test_harness(
    hook_maps: SharedHookMaps,
) -> (
    crate::runtime::ActionRuntime,
    crate::runtime::scroll::ScrollRuntime,
    InputDispatcher,
    mpsc::UnboundedReceiver<crate::runtime::ActionRequest>,
) {
    use crate::runtime::scroll::{ScrollPreferences, ScrollRuntime};

    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let (ring, ring_rx) = mpsc::unbounded_channel();
    let device_access = DeviceAccess {
        device_io,
        ..crate::test_support::device_access()
    };
    let actions =
        crate::runtime::ActionRuntime::new(Arc::default(), Arc::default(), device_access, ring)
            .unwrap();
    let scroll = ScrollRuntime::spawn(Arc::new(ScrollPreferences::new(
        false,
        VerticalScrollSensitivity::default(),
    )))
    .unwrap();
    let dispatcher = InputDispatcher::new(GestureOutputs::new(
        actions.dispatcher(),
        scroll.input(),
        hook_maps,
    ));
    (actions, scroll, dispatcher, ring_rx)
}

fn plan_from_config(
    config: &openlogi_core::config::Config,
    key: &ConfigKey,
    app: Option<&openlogi_core::app::AppId>,
) -> DeviceCapturePlan {
    crate::capture_plan::plan_for_device(
        config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: key,
            route: route(),
            layout: None,
        },
        app,
        0,
        true,
    )
}

#[tokio::test]
async fn an_unrelated_profile_change_keeps_a_held_gesture() {
    use crate::runtime::ActionRequest;
    use openlogi_core::app::AppId;
    use openlogi_core::config::Config;

    let (mut actions, mut scroll, mut dispatcher, mut ring_rx) =
        gesture_test_harness(Arc::default());

    let key = ConfigKey::legacy_model("mouse-a");
    let editor_profile = "editor".into();
    let editor_app = AppId::from("editor");
    let mut config = Config::default();
    config.edit_device(&key, |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::ShowActionsRing));
        device.set_per_app_binding(&editor_profile, ButtonId::Back, Some(Action::Undo));
    });
    let mut rebound_config = config.clone();
    rebound_config.edit_device(&key, |device| {
        device.set_gesture_direction(
            ButtonId::GestureButton,
            GestureDirection::Left,
            Action::Copy,
        );
    });

    let default_profile = plan_from_config(&config, &key, None);
    let app_profile = plan_from_config(&config, &key, Some(&editor_app));
    let gesture_rebound = plan_from_config(&rebound_config, &key, Some(&editor_app));
    assert_eq!(
        default_profile.target, app_profile.target,
        "switching between two non-default Single actions keeps the same CaptureTarget"
    );
    assert_eq!(
        app_profile.target, gesture_rebound.target,
        "changing a gesture direction keeps the same CaptureTarget"
    );
    assert_ne!(default_profile.dispatch, app_profile.dispatch);

    let mut session = live_session_from_plan(7, default_profile);
    let id = session.id().clone();
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonDown(ButtonId::GestureButton),
    );
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonDown(ButtonId::Back),
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), ring_rx.recv())
            .await
            .expect("ShowActionsRing should arrive"),
        Some(ActionRequest::ShowActionsRing {
            device_key: Some(key.clone()),
        })
    );
    let gesture_token = dispatcher
        .held_token(&id, ButtonId::GestureButton)
        .expect("gesture press should be held");
    assert!(actions.dispatcher().press_is_current(&gesture_token));

    // Switching into an app profile that only changes Back between two
    // non-default Single actions must keep the held gesture alive while
    // canceling Back's active press (#2835).
    reconcile_session(
        &mut session,
        Some((&app_profile.target, &app_profile.dispatch)),
        &mut dispatcher,
    );
    assert!(
        dispatcher.holds_gesture_press(&id, ButtonId::GestureButton),
        "changing an unrelated button in a per-app profile must not cancel a held gesture"
    );
    assert!(
        actions.dispatcher().press_is_current(&gesture_token),
        "ButtonRuntime must keep the unchanged gesture token current"
    );
    assert!(
        actions
            .dispatcher()
            .try_dispatch_while_pressed(&gesture_token, &Action::NextDesktop),
        "unchanged gesture hold must still dispatch swipes in ButtonRuntime"
    );

    // Releasing Back after reconcile must not emit ActionsRingTriggerReleased
    // because Back's press was canceled by `reconcile_dispatch`.
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonUp(ButtonId::Back),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), ring_rx.recv())
            .await
            .is_err(),
        "canceled Back press must not release the Actions Ring trigger"
    );

    // Switching the gesture button itself still cancels its hold.
    reconcile_session(
        &mut session,
        Some((&gesture_rebound.target, &gesture_rebound.dispatch)),
        &mut dispatcher,
    );
    assert!(!dispatcher.holds_gesture_press(&id, ButtonId::GestureButton));
    assert!(!actions.dispatcher().press_is_current(&gesture_token));

    scroll.shutdown();
    actions.shutdown();
}

#[tokio::test]
async fn config_key_adoption_cancels_and_rekeys_the_session() {
    let (mut actions, mut scroll, mut dispatcher, _ring_rx) = gesture_test_harness(Arc::default());

    let mut original = plan();
    original.dispatch.gesture_bindings.insert(
        ButtonId::GestureButton,
        [(GestureDirection::Left, Action::Copy)].into(),
    );
    let mut session = live_session_from_plan(8, original.clone());
    let id = session.id().clone();
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonDown(ButtonId::GestureButton),
    );
    assert!(dispatcher.holds_gesture_press(&id, ButtonId::GestureButton));

    let mut rekeyed = original;
    rekeyed.dispatch.config_key = ConfigKey::legacy_model("adopted-mouse");
    reconcile_session(
        &mut session,
        Some((&rekeyed.target, &rekeyed.dispatch)),
        &mut dispatcher,
    );
    assert!(!dispatcher.holds_gesture_press(&id, ButtonId::GestureButton));
    assert_eq!(session.id().device_key(), &rekeyed.dispatch.config_key);

    scroll.shutdown();
    actions.shutdown();
}

#[tokio::test]
async fn profile_switch_with_gshift_configured_but_not_held_keeps_unchanged_button() {
    use crate::runtime::ActionRequest;
    use openlogi_core::app::AppId;
    use openlogi_core::config::Config;

    let (mut actions, mut scroll, mut dispatcher, mut ring_rx) =
        gesture_test_harness(Arc::default());

    let key = ConfigKey::legacy_model("mouse-a");
    let editor_profile = "editor".into();
    let editor_app = AppId::from("editor");
    let mut config = Config::default();
    config.edit_device(&key, |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::GShift));
        device
            .bindings
            .insert(ButtonId::Forward, Binding::Single(Action::ShowActionsRing));
        device.set_gshift_binding(ButtonId::Forward, Some(Action::Copy));
        device.set_per_app_binding(&editor_profile, ButtonId::Back, Some(Action::Undo));
    });

    let default_profile = plan_from_config(&config, &key, None);
    let app_profile = plan_from_config(&config, &key, Some(&editor_app));
    assert_eq!(
        default_profile.target, app_profile.target,
        "overriding GShift to Undo keeps both buttons plain-diverted"
    );

    // G-Shift is configured on Back but NOT held. Holding only Forward across
    // the profile switch must keep Forward's unchanged normal press alive.
    let mut session = live_session_from_plan(9, default_profile);
    let id = session.id().clone();
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonDown(ButtonId::Forward),
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), ring_rx.recv())
            .await
            .expect("unshifted ShowActionsRing should arrive"),
        Some(ActionRequest::ShowActionsRing {
            device_key: Some(key.clone()),
        })
    );
    reconcile_session(
        &mut session,
        Some((&app_profile.target, &app_profile.dispatch)),
        &mut dispatcher,
    );
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonUp(ButtonId::Forward),
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), ring_rx.recv())
            .await
            .expect("unshifted Forward must survive when G-Shift was not held"),
        Some(ActionRequest::ActionsRingTriggerReleased)
    );

    scroll.shutdown();
    actions.shutdown();
}

#[tokio::test]
async fn dropping_gshift_in_profile_switch_cancels_shifted_buttons_and_keeps_gestures() {
    use crate::runtime::ActionRequest;
    use openlogi_core::app::AppId;
    use openlogi_core::config::Config;

    let hook_maps = SharedHookMaps::default();
    let (mut actions, mut scroll, mut dispatcher, mut ring_rx) =
        gesture_test_harness(hook_maps.clone());

    let key = ConfigKey::legacy_model("mouse-a");
    let editor_profile = "editor".into();
    let editor_app = AppId::from("editor");
    let mut shifted_config = Config::default();
    shifted_config.edit_device(&key, |device| {
        device.set_gesture_mode(ButtonId::GestureButton, true);
        device
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::GShift));
        device
            .bindings
            .insert(ButtonId::Forward, Binding::Single(Action::Copy));
        device.set_gshift_binding(ButtonId::Forward, Some(Action::ShowActionsRing));
        device.set_per_app_binding(&editor_profile, ButtonId::Back, Some(Action::Undo));
    });
    let shifted_default = plan_from_config(&shifted_config, &key, None);
    let shifted_app = plan_from_config(&shifted_config, &key, Some(&editor_app));
    assert_eq!(shifted_default.target, shifted_app.target);

    let mut session = live_session_from_plan(10, shifted_default);
    let id = session.id().clone();
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonDown(ButtonId::Back),
    );
    assert!(
        hook_maps
            .read()
            .unwrap()
            .shift_held
            .contains(id.device_key())
    );
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonDown(ButtonId::Forward),
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), ring_rx.recv())
            .await
            .expect("shifted ShowActionsRing should arrive"),
        Some(ActionRequest::ShowActionsRing {
            device_key: Some(key.clone()),
        })
    );
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonDown(ButtonId::GestureButton),
    );
    let gesture_token = dispatcher
        .held_token(&id, ButtonId::GestureButton)
        .expect("gesture hold should be tracked");

    // Profile overrides Back from G-Shift to Undo: G-Shift drops, shifted
    // Forward must cancel, and the gesture hold stays alive.
    reconcile_session(
        &mut session,
        Some((&shifted_app.target, &shifted_app.dispatch)),
        &mut dispatcher,
    );

    assert!(
        !hook_maps
            .read()
            .unwrap()
            .shift_held
            .contains(id.device_key()),
        "dropping G-Shift must clear hook_maps.shift_held"
    );
    dispatcher.dispatch(
        &id,
        session.dispatch(),
        CapturedInput::ButtonUp(ButtonId::Forward),
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), ring_rx.recv())
            .await
            .is_err(),
        "canceled shifted Forward press must not release the Actions Ring trigger"
    );
    assert!(dispatcher.holds_gesture_press(&id, ButtonId::GestureButton));
    assert!(actions.dispatcher().press_is_current(&gesture_token));

    scroll.shutdown();
    actions.shutdown();
}

/// A mouse whose one `0x1b04` control, the middle button, can be diverted.
fn middle_button_mouse(request: &[u8]) -> Vec<u8> {
    const REPROG_CONTROLS: u8 = 2;
    const DIVERTABLE: u8 = 0x20;

    let mut response = vec![0; 20];
    response[0] = 0x11;
    response[1..4].copy_from_slice(&request[1..4]);
    match (request[2], request[3] >> 4) {
        (0, 1) => {
            response[4] = 4; // HID++ protocol version
            response[6] = request[6];
        }
        (0, 0) if request[4..6] == [0x1b, 0x04] => response[4] = REPROG_CONTROLS,
        (REPROG_CONTROLS, 0) => response[4] = 1,
        (REPROG_CONTROLS, 1) => {
            response[4..6].copy_from_slice(&MIDDLE_BUTTON.to_be_bytes());
            response[8] = DIVERTABLE;
        }
        (REPROG_CONTROLS, 2) => response[4..6].copy_from_slice(&request[4..6]),
        (REPROG_CONTROLS, 3) => return request.to_vec(),
        _ => {}
    }
    response
}

const MIDDLE_BUTTON: u16 = 0x0052;

/// A mouse that moved to another receiver gets its buttons back through that
/// receiver. A crossing from there must not take the mouse before that is done,
/// or the other computer gets a mouse with a dead button.
#[tokio::test]
async fn a_crossing_waits_for_the_restore_on_the_receiver_the_mouse_moved_to() {
    use openlogi_device::test_support::publish_scripted_channel;
    use openlogi_fixture::RequestMatch;

    use crate::receiver_access::ExclusiveAccessReason;

    const WAIT: Duration = Duration::from_secs(2);

    let next = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let access = DeviceAccess {
        device_io,
        ..crate::test_support::device_access()
    };
    let registry = &access.registry;
    let mouse = |request: &[u8]| Some(middle_button_mouse(request));
    let (_, first_wire) = publish_scripted_channel(registry, "first", route(), mouse).await;
    let (_, next_wire) = publish_scripted_channel(registry, "next", next.clone(), mouse).await;
    let [cid_high, cid_low] = MIDDLE_BUTTON.to_be_bytes();
    let mut undivert = [0; 20];
    undivert[..7].copy_from_slice(&[0x11, 2, 2, 0x30, cid_high, cid_low, 0x22]);
    let restore = next_wire.hold_next_response(RequestMatch::Hidpp20, &undivert);

    let (events, _event_rx) = mpsc::unbounded_channel();
    let channels = SessionChannels {
        events,
        access: access.clone(),
        hook_maps: SharedHookMaps::default(),
    };
    let mut plan = plan();
    plan.target.spec.controls = vec![CapturedControl {
        cid: ControlId(MIDDLE_BUTTON),
        button: ButtonId::MiddleClick,
        role: CaptureRole::Press,
    }];
    let mut moved = plan.clone();
    moved.target.route.clone_from(&next);
    let lease = access
        .receiver_access
        .try_acquire_for_session(&[route()])
        .expect("nothing else wants the mouse");
    let mut session = spawn_session(session_id(7), plan, lease, &channels);
    tokio::time::timeout(WAIT, async {
        while !first_wire
            .written_reports()
            .iter()
            .any(|report| report[2] == 2 && report[3] >> 4 == 3)
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the session diverts the button");

    session.reconcile_with(
        Some((&moved.target, &moved.dispatch)),
        stop_for_target_change,
    );
    tokio::time::timeout(WAIT, restore.request_written())
        .await
        .expect("the session restores the button through the next receiver");
    let mut crossing = std::pin::pin!(
        access
            .receiver_access
            .acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![next]))
    );
    assert!(
        futures_lite::future::poll_once(&mut crossing)
            .await
            .is_none(),
        "the button is not back yet"
    );
    restore.release();
    tokio::time::timeout(WAIT, crossing)
        .await
        .expect("the crossing goes ahead once the button is back");
}
