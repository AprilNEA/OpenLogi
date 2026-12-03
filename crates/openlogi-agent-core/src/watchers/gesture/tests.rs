use std::collections::BTreeMap;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use super::*;
use crate::runtime::scroll::{ScrollPreferences, ScrollRuntime};
use crate::watchers::retry::wait_for_deadline;
use openlogi_core::binding::{Action, Binding, ButtonId, GestureDirection};
use openlogi_core::config::{ThumbwheelSensitivity, VerticalScrollSensitivity};
use openlogi_device::test_support::publish_scripted_channel;
use openlogi_device::thumbwheel::{self, WheelDirection};
use openlogi_hid::session::gesture::ThumbwheelCapture;
use openlogi_hid::{CaptureChannelSlot, DeviceRoute, device_io_channel};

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
    HidppSessionId::with_epoch("mouse-a", epoch)
}

fn plan() -> DeviceCapturePlan {
    crate::capture_plan::plan_for_device(
        &openlogi_core::config::Config::default(),
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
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
    let retry_at = Instant::now() + RETRY_DELAY;
    let slots = HashMap::from([(
        physical_key(),
        GestureSlot::recovering(None, Some(retry_at)),
    )]);

    assert_eq!(
        next_deadline(ReceiverRequestState::default(), true, &slots),
        Some(retry_at),
    );
    assert_eq!(
        next_deadline(ReceiverRequestState::default(), false, &slots),
        None,
        "capture retries must stay dormant until visible resume",
    );
}

#[tokio::test(start_paused = true)]
async fn exclusive_receiver_access_disables_expired_recovery_deadlines() {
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

    assert_eq!(next_deadline(*requests.borrow(), true, &slots), None);
    drop(exclusive);
    assert_eq!(
        next_deadline(*requests.borrow(), true, &slots),
        Some(restart_at),
        "release makes the retry actionable without adding another backoff"
    );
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
            transport_turns: crate::hardware::TransportTurns::default(),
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
            thumbwheel: ThumbwheelCoordinator::default(),
            outputs: GestureOutputs::new(actions.dispatcher(), scroll.input(), Arc::default()),
            shutdown,
        }));

        for _ in 0..3 {
            // Poll the actual manager and its detached forwarder/session tasks
            // through repeated failures. Each poll must return to event wait.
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

/// #2158: the session's own forwarder tells the hook which buttons it
/// diverted, before it forwards any press reported after that, and the hook
/// gets them back once the session's inputs are drained.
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
        .try_acquire_for_session()
        .expect("capture should acquire the receiver before pairing");
    let pairing = tokio::spawn({
        let access = access.clone();
        async move {
            access
                .acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing)
                .await
        }
    });
    tokio::time::timeout(Duration::from_secs(1), async {
        while !access.exclusive_requested() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("pairing should announce its exclusive request");

    let (plans, _) =
        tokio::sync::watch::channel(Arc::new(CapturePublication::from_plans(vec![plan()])));
    let plans = plans.subscribe();
    let requests = access.subscribe_requests();
    assert!(wanted_sessions(*requests.borrow(), &plans).is_empty());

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
    old_plan
        .target
        .spec
        .divert_gesture_buttons
        .push((0x0056, ButtonId::Forward));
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
    old_plan
        .target
        .spec
        .divert_gesture_buttons
        .push((0x0056, ButtonId::Forward));
    let mut session = live_session_from_plan(7, old_plan.clone());

    let mut published_without_hook = old_plan;
    published_without_hook
        .dispatch
        .side_gesture_bindings
        .clear();
    published_without_hook
        .target
        .spec
        .divert_gesture_buttons
        .clear();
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
            .divert_gesture_buttons
            .iter()
            .any(|&(_, button)| button == ButtonId::Forward),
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
            config_key: "mouse-a",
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
        receiver_uid: "receiver-b".to_owned(),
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
    adopted_plan.dispatch.config_key = "unit:00000001".to_owned();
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
    assert_eq!(running.id().device_key(), "unit:00000001");
    assert!(
        sessions.contains_key(&physical_key),
        "the old session must keep the one physical slot until ordered Done"
    );
}

#[test]
fn active_session_adopts_action_only_plan_changes_without_rearming() {
    let mut config = openlogi_core::config::Config::default();
    config.set_binding(
        "mouse-a",
        ButtonId::DpiToggle,
        Binding::Single(Action::Copy),
    );
    let first = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    let mut session = live_session_from_plan(7, first.clone());

    config.set_binding(
        "mouse-a",
        ButtonId::DpiToggle,
        Binding::Single(Action::Paste),
    );
    let rebound = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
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
    config.set_gesture_mode("mouse-a", ButtonId::GestureButton, true);
    let first = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    let mut session = live_session_from_plan(7, first.clone());

    config.set_gesture_direction(
        "mouse-a",
        ButtonId::GestureButton,
        GestureDirection::Right,
        Action::MissionControl,
    );
    let gestured = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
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

    config.set_binding(
        "mouse-a",
        ButtonId::DpiToggle,
        Binding::Single(Action::Copy),
    );
    let base = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    let mut session = live_session_from_plan(8, base.clone());
    config.set_per_app_binding(
        "mouse-a",
        "com.example.Editor",
        ButtonId::DpiToggle,
        Some(Action::Paste),
    );
    let per_app = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
            route: route(),
            layout: None,
        },
        Some("com.example.Editor"),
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
    config.set_binding(
        "mouse-a",
        ButtonId::ThumbwheelScrollUp,
        Binding::Single(Action::NextTab),
    );
    let first = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
            route: route(),
            layout: None,
        },
        None,
        0,
        true,
    );
    let mut session = live_session_from_plan(7, first.clone());

    config.set_binding(
        "mouse-a",
        ButtonId::ThumbwheelScrollUp,
        Binding::Single(Action::VolumeUp),
    );
    let rebound = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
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

    config.set_device_thumbwheel_sensitivity("mouse-a", Some(ThumbwheelSensitivity::MIN));
    let rescaled = crate::capture_plan::plan_for_device(
        &config,
        crate::capture_plan::PlanDevice {
            physical_key: physical_key(),
            config_key: "mouse-a",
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
        receiver_uid: "receiver-b".to_owned(),
        slot: 2,
    };
    let latest = DeviceRoute::Bolt {
        receiver_uid: "receiver-c".to_owned(),
        slot: 1,
    };
    let registry = openlogi_hid::ChannelRegistry::default();
    let key = physical_key();
    let recovering = |route: DeviceRoute| {
        HashMap::from([(
            key.clone(),
            GestureSlot::recovering(
                Some(PendingRestore {
                    token: PendingCaptureRestore::detached(route),
                    retry_at: Instant::now(),
                }),
                None,
            ),
        )])
    };
    let route_of = |slots: &HashMap<PhysicalDeviceKey, GestureSlot>| {
        slots
            .get(&key)
            .and_then(GestureSlot::recovery)
            .and_then(|recovery| recovery.pending_restore.as_ref())
            .map(|pending| pending.token.route().clone())
    };

    let mut stuck = recovering(stale.clone());
    retry_pending_restores(&mut stuck, &registry, None, Instant::now()).await;
    assert_eq!(
        route_of(&stuck),
        Some(stale.clone()),
        "without a published route the owed restore stays on its last target"
    );

    let mut followed = recovering(stale);
    let publication =
        CapturePublication::new(Vec::new(), BTreeMap::from([(key.clone(), latest.clone())]));
    retry_pending_restores(&mut followed, &registry, Some(&publication), Instant::now()).await;
    assert!(
        publication.plans().is_empty(),
        "capture stays disarmed while the device is disabled"
    );
    assert_eq!(
        route_of(&followed),
        Some(latest),
        "restore must follow the mouse onto the receiver inventory names now"
    );
}

#[tokio::test]
async fn a_pointer_only_plan_refresh_keeps_a_held_gesture() {
    use crate::runtime::scroll::{ScrollPreferences, ScrollRuntime};

    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let device_access = DeviceAccess {
        channel: CaptureChannelSlot::default(),
        registry: openlogi_hid::ChannelRegistry::default(),
        receiver_access: ReceiverAccess::default(),
        device_io,
        transport_turns: crate::hardware::TransportTurns::default(),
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

    // A real binding change still ends every admitted press.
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

struct TeardownThumbwheelChannel {
    handle: openlogi_hid::replay::ReplayChannelHandle,
    state: Arc<Mutex<[u8; 2]>>,
    delay_teardown: Arc<AtomicBool>,
    restore_entered_rx: oneshot::Receiver<()>,
    restore_release_tx: std::sync::mpsc::Sender<()>,
    post_teardown_rx: oneshot::Receiver<()>,
}

async fn publish_teardown_thumbwheel_channel(
    registry: &openlogi_hid::ChannelRegistry,
    route: DeviceRoute,
) -> TeardownThumbwheelChannel {
    let state = Arc::new(Mutex::new([0x00u8, 0x01]));
    let wire_state = Arc::clone(&state);
    let delay_teardown = Arc::new(AtomicBool::new(false));
    let delay_flag = Arc::clone(&delay_teardown);
    let (restore_entered_tx, restore_entered_rx) = oneshot::channel();
    let restore_entered_tx = Mutex::new(Some(restore_entered_tx));
    let (restore_release_tx, restore_release_rx) = std::sync::mpsc::channel();
    let restore_release_rx = Mutex::new(Some(restore_release_rx));
    let (post_teardown_tx, post_teardown_rx) = oneshot::channel();
    let post_teardown_tx = Mutex::new(Some(post_teardown_tx));

    let (_shared, handle) =
        publish_scripted_channel(registry, "tw-teardown", route, move |request| {
            let mut payload = [0u8; 16];
            match (request[2], request[3] >> 4) {
                (0x00, 0x01) => payload[0] = 4,
                (0x00, 0x00) => {
                    if u16::from_be_bytes([request[4], request[5]]) == thumbwheel::FEATURE_ID {
                        payload[0] = 0x06;
                    }
                }
                (0x06, 0x00) => {
                    payload[0..2].copy_from_slice(&20u16.to_be_bytes());
                    payload[2..4].copy_from_slice(&120u16.to_be_bytes());
                    payload[4] = 1; // positive_is_forward
                    payload[5] = 0;
                }
                (0x06, 0x01) => {
                    let cur = *wire_state.lock().expect("state");
                    payload[0] = cur[0];
                    payload[1] = cur[1];
                }
                (0x06, 0x02) => {
                    if request[4] == 0x00 && request[5] == 0x01 && delay_flag.load(Ordering::SeqCst)
                    {
                        if let Some(tx) = restore_entered_tx.lock().expect("entered").take() {
                            let _ = tx.send(());
                        }
                        if let Some(rx) = restore_release_rx.lock().expect("release").take() {
                            let _ = rx.recv_timeout(Duration::from_secs(3));
                        }
                    }
                    let mut cur = wire_state.lock().expect("state");
                    cur.copy_from_slice(&request[4..6]);
                    if request[4] == 0x00
                        && request[5] == 0x00
                        && let Some(tx) = post_teardown_tx.lock().expect("post").take()
                    {
                        let _ = tx.send(());
                    }
                    payload[0] = cur[0];
                    payload[1] = cur[1];
                }
                _ => return None,
            }
            let mut reply = Vec::with_capacity(20);
            reply.push(0x11);
            reply.extend_from_slice(&request[1..4]);
            reply.extend_from_slice(&payload);
            Some(reply)
        })
        .await;

    TeardownThumbwheelChannel {
        handle,
        state,
        delay_teardown,
        restore_entered_rx,
        restore_release_tx,
        post_teardown_rx,
    }
}

fn start_thumbwheel_gesture_manager(
    device_access: &DeviceAccess,
    receiver_access: &ReceiverAccess,
    capture_plans: SharedCapturePlans,
    thumbwheel: ThumbwheelCoordinator,
) -> (
    crate::runtime::ActionRuntime,
    ScrollRuntime,
    oneshot::Sender<()>,
    tokio::task::JoinHandle<crate::watchers::shutdown::ManagerCompletion>,
) {
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        device_access.clone(),
        ring,
    )
    .unwrap();
    let scroll = ScrollRuntime::spawn(Arc::new(ScrollPreferences::new(
        false,
        VerticalScrollSensitivity::default(),
    )))
    .unwrap();
    let (shutdown_tx, shutdown) = oneshot::channel();
    let manager_task = tokio::spawn(manage(GestureManagerContext {
        capture_plans,
        access: device_access.clone(),
        thumbwheel,
        receiver_requests: receiver_access.subscribe_requests(),
        outputs: GestureOutputs::new(actions.dispatcher(), scroll.input(), Arc::default()),
        shutdown,
    }));
    (actions, scroll, shutdown_tx, manager_task)
}

fn thumbwheel_report_writes(handle: &openlogi_hid::replay::ReplayChannelHandle) -> Vec<[u8; 2]> {
    handle
        .written_reports()
        .into_iter()
        .filter(|report| report.len() >= 7 && report[2] == 0x06 && report[3] >> 4 == 0x02)
        .map(|report| [report[4], report[5]])
        .collect()
}

#[tokio::test]
async fn thumbwheel_capture_to_native_direction() {
    let registry = openlogi_hid::ChannelRegistry::default();
    let route = route();
    let key = physical_key();
    let TeardownThumbwheelChannel {
        handle,
        state,
        delay_teardown,
        restore_entered_rx,
        restore_release_tx,
        post_teardown_rx,
    } = publish_teardown_thumbwheel_channel(&registry, route.clone()).await;

    let (_signal, device_io) = device_io_channel();
    let receiver_access = ReceiverAccess::default();
    let device_access = DeviceAccess {
        channel: CaptureChannelSlot::default(),
        registry,
        receiver_access: receiver_access.clone(),
        device_io,
        transport_turns: crate::hardware::TransportTurns::default(),
    };
    let thumbwheel = ThumbwheelCoordinator::default();

    // 1. Captured plan with inversion ON -> teardown remembers Inverted.
    let mut captured_plan = plan();
    captured_plan.target.spec.thumbwheel =
        ThumbwheelCapture::CaptureAndRestore(WheelDirection::Inverted);
    let mut routes = BTreeMap::new();
    routes.insert(key.clone(), route.clone());
    let (plans_tx, capture_plans) = watch::channel(Arc::new(CapturePublication::new(
        vec![captured_plan],
        routes.clone(),
    )));

    let (mut actions, mut scroll, shutdown_tx, manager_task) = start_thumbwheel_gesture_manager(
        &device_access,
        &receiver_access,
        capture_plans.clone(),
        thumbwheel.clone(),
    );

    // Wait for arm_thumbwheel to divert the wheel ([0x01, 0x00]).
    tokio::time::timeout(Duration::from_secs(2), async {
        while *state.lock().expect("state") != [0x01, 0x00] {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("capture arms thumb wheel");

    // 2. Delay teardown, then reload config to native + Default (inverted = false).
    delay_teardown.store(true, Ordering::SeqCst);
    let mut native_map = BTreeMap::new();
    native_map.insert(
        key,
        NativeThumbwheelTarget {
            route: route.clone(),
            unit_id: None,
            inverted: false,
        },
    );
    let _ = plans_tx.send(Arc::new(
        CapturePublication::new(Vec::new(), routes).with_native_thumbwheel(native_map),
    ));

    // Mirror reload pushing the new native setting while teardown is still running.
    let reload_ticket = thumbwheel.request(&route);
    write_thumbwheel_inversion_in_background(
        device_access.op(&route),
        reload_ticket,
        false,
        capture_plans,
        thumbwheel,
    );

    // Wait until teardown reaches `restore(Inverted)` on the device.
    tokio::time::timeout(Duration::from_secs(2), restore_entered_rx)
        .await
        .expect("teardown enters within 2s")
        .expect("entered channel open");

    // Let teardown write its stale `Inverted` ([0x00, 0x01]).
    let _ = restore_release_tx.send(());

    // Post-teardown reconciliation must overwrite that stale restore with `Default` ([0x00, 0x00]).
    tokio::time::timeout(Duration::from_secs(2), post_teardown_rx)
        .await
        .expect("post-teardown native write arrives")
        .expect("post channel open");

    tokio::time::timeout(
        Duration::from_secs(2),
        receiver_access.acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing),
    )
    .await
    .expect("post-teardown worker completes");

    let _ = shutdown_tx.send(());
    let _ = tokio::time::timeout(Duration::from_secs(2), manager_task).await;
    scroll.shutdown();
    actions.shutdown();

    let writes = thumbwheel_report_writes(&handle);
    assert_eq!(writes, vec![[0x01, 0x00], [0x00, 0x01], [0x00, 0x00]]);
    assert_eq!(*state.lock().expect("state"), [0x00, 0x00]);
}
