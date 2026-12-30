use super::*;
use crate::receiver_access::ReceiverAccess;
use crate::test_support::bounded;
use openlogi_core::binding::Action;
use openlogi_hid::{CaptureChannelSlot, ChannelRegistry, ModeMove};

/// The Search key (`0x1b04` control `0x00d4`).
const SEARCH_KEY: ButtonId = ButtonId::control(0x00d4);

fn target() -> KeyboardTarget {
    KeyboardTarget {
        route: DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc548,
        },
    }
}

/// A published spec for the keyboard at `route`, named `config_key`.
fn spec_at(config_key: &str, route: DeviceRoute) -> KeyboardSpec {
    KeyboardSpec {
        config_key: config_key.to_owned(),
        route,
        online: true,
        wanted: dispatch(Action::MissionControl).keys.controls,
        grid: dispatch(Action::MissionControl).keys.grid,
        gaming: GamingWanted::default(),
        gaming_mode: GamingKeyMode::default(),
        bindings: dispatch(Action::MissionControl).bindings,
    }
}

/// A second keyboard: a keypad wired next to the receiver keyboard.
fn keypad_route() -> DeviceRoute {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc354,
    }
}

fn session_id(epoch: u64) -> HidppSessionId {
    HidppSessionId::with_epoch("keyboard-a", epoch)
}

fn dispatch(action: Action) -> KeyboardDispatchPlan {
    KeyboardDispatchPlan {
        config_key: "keyboard-a".to_owned(),
        bindings: BTreeMap::from([(SEARCH_KEY, Binding::Single(action))]),
        gaming_mode: GamingKeyMode::default(),
        keys: KeyboardWanted {
            controls: BTreeMap::from([(0x00d4, SEARCH_KEY)]),
            grid: BTreeMap::new(),
            gaming: GamingWanted::default(),
        },
    }
}

fn live_session(epoch: u64) -> RunningKeyboardSession {
    let (stop, _rx) = oneshot::channel();
    CaptureSession::active(
        session_id(epoch),
        target(),
        dispatch(Action::MissionControl),
        stop,
    )
}

fn draining_session(epoch: u64) -> RunningKeyboardSession {
    let mut session = live_session(epoch);
    assert_eq!(
        session.reconcile_with(None, |_, _| CaptureSessionStop::Shutdown),
        ReconcileAction::Retiring
    );
    session
}

#[tokio::test]
async fn publication_and_receiver_request_change_wanted_state_immediately() {
    let (spec_tx, mut spec_rx) = watch::channel(Arc::new(Vec::new()));
    let access = ReceiverAccess::default();
    let mut requests = access.subscribe_requests();

    spec_tx.send_replace(Arc::new(vec![
        spec_at("keyboard-a", target().route),
        spec_at("keypad", keypad_route()),
    ]));
    spec_rx
        .changed()
        .await
        .expect("spec publication should remain open");
    let wanted = wanted_sessions(&requests.borrow(), &spec_rx.borrow());
    assert_eq!(
        wanted
            .iter()
            .map(|(target, dispatch)| (&target.route, dispatch.config_key.as_str()))
            .collect::<Vec<_>>(),
        [(&target().route, "keyboard-a"), (&keypad_route(), "keypad")],
        "every published keyboard is wanted, each with its own dispatch"
    );

    let session_lease = access
        .try_acquire_for_session(&[target().route])
        .expect("the test session should hold shared access");
    let exclusive = tokio::spawn({
        let access = access.clone();
        async move {
            access
                .acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing)
                .await
        }
    });
    requests
        .changed()
        .await
        .expect("request publication should remain open");
    assert!(
        wanted_sessions(&requests.borrow(), &spec_rx.borrow()).is_empty(),
        "a queued request should retire every keyboard's capture without waiting for a tick"
    );

    exclusive.abort();
    let _ = exclusive.await;
    drop(session_lease);

    let _moving = futures_lite::future::poll_once(access.acquire_exclusive(
        crate::receiver_access::ExclusiveAccessReason::HostTransition(vec![target().route]),
    ))
    .await
    .expect("nothing holds the transition up");
    assert_eq!(
        wanted_sessions(&requests.borrow(), &spec_rx.borrow())
            .iter()
            .map(|(target, _)| target.route.clone())
            .collect::<Vec<_>>(),
        [keypad_route()],
        "a host transition retires only the capture on the keyboard it moves"
    );
}

#[test]
fn accepts_inputs_from_the_current_session_until_teardown_finishes() {
    assert!(live_session(7).owns(&session_id(7)));
    assert!(
        !live_session(7).owns(&session_id(6)),
        "a superseded session's queued input is stale"
    );
    assert!(
        draining_session(7).owns(&session_id(7)),
        "the draining keyboard remains the sole owner until restore and ordered Done"
    );
}

#[test]
fn binding_changes_refresh_without_rearming_hardware() {
    let mut session = live_session(7);
    let current_target = session.target().clone();
    let new_dispatch = dispatch(Action::ShowDesktop);

    assert_eq!(
        session.reconcile_with(Some((&current_target, &new_dispatch)), |_, _| {
            CaptureSessionStop::Shutdown
        }),
        ReconcileAction::DispatchChanged
    );
    assert!(session.is_active());
    assert_eq!(session.dispatch(), &new_dispatch);
}

/// A per-app profile that binds one more key changes the plan, not the
/// target (#2140): the session stays active, and the new divert set reaches
/// it. A plan with the same divert set publishes nothing.
#[tokio::test]
async fn divert_set_changes_reach_the_running_session_in_place() {
    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        DeviceAccess {
            channel: CaptureChannelSlot::default(),
            registry: ChannelRegistry::default(),
            receiver_access: access,
            device_io,
            transport_turns: crate::hardware::TransportTurns::default(),
        },
        ring,
    )
    .unwrap();
    let keys = watch::Sender::new(dispatch(Action::MissionControl).keys);
    let mut session_view = keys.subscribe();
    let mut session = live_session(7);
    let mut per_app = dispatch(Action::ShowDesktop);
    let backlight_down = ButtonId::control(0x01a1);
    per_app
        .bindings
        .insert(backlight_down, Binding::Single(Action::Copy));
    per_app.keys.controls.insert(0x01a1, backlight_down);
    // A keypad grid key bound by the same profile joins in place too.
    let grid_key = ButtonId::grid(openlogi_core::binding::GridKey::TopLeft);
    per_app
        .bindings
        .insert(grid_key, Binding::Single(Action::Paste));
    per_app.keys.grid.insert(1, grid_key);

    let resets_profile = reconcile_session(
        &mut session,
        Some((&target(), &per_app)),
        &actions.dispatcher(),
        &keys,
    );
    assert!(!resets_profile, "the gaming cluster did not change");
    assert!(session.is_active(), "a divert-set change must not restart");
    assert_eq!(session.dispatch(), &per_app);
    assert!(session_view.has_changed().unwrap());
    assert_eq!(*session_view.borrow_and_update(), per_app.keys);

    let mut same_keys = per_app.clone();
    same_keys
        .bindings
        .insert(backlight_down, Binding::Single(Action::Paste));
    reconcile_session(
        &mut session,
        Some((&target(), &same_keys)),
        &actions.dispatcher(),
        &keys,
    );
    assert!(
        !session_view.has_changed().unwrap(),
        "an action-only change must not write firmware"
    );

    // Handing the G-key row over or back, or changing what M1–M3 do, leaves
    // the M profile the agent selected stale: the keyboard's own M keys may
    // have run in between.
    let mut taken = same_keys.clone();
    taken.keys.gaming.take_g_row = true;
    let mut nine = taken.clone();
    nine.gaming_mode = GamingKeyMode::NineButtons;
    for (plan, why) in [
        (&taken, "taking the row"),
        (&nine, "changing the mode"),
        (&same_keys, "handing the row back"),
    ] {
        assert!(
            reconcile_session(
                &mut session,
                Some((&target(), plan)),
                &actions.dispatcher(),
                &keys
            ),
            "{why} resets the selected profile"
        );
        assert!(session.is_active(), "{why} must not restart");
    }
    actions.shutdown();
}

#[test]
fn target_changes_freeze_dispatch_until_teardown_finishes() {
    let mut session = live_session(7);
    let old_dispatch = session.dispatch().clone();
    let replacement = KeyboardTarget {
        route: DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc52b,
        },
    };
    let new_dispatch = dispatch(Action::ShowDesktop);

    assert!(
        replacement != *session.target(),
        "the test must require different firmware capture"
    );
    assert_eq!(
        session.reconcile_with(Some((&replacement, &new_dispatch)), |_, _| {
            CaptureSessionStop::Shutdown
        }),
        ReconcileAction::Retiring
    );
    assert!(!session.is_active());
    assert_eq!(session.dispatch(), &old_dispatch);
}

#[test]
fn suspended_device_io_disables_retry_deadlines() {
    let now = tokio::time::Instant::now();
    let retry_at = now + RETRY_DELAY;
    let slots = HashMap::new();
    let mut rearm = RearmPacing::default();
    rearm.failed_online(&target().route, now);

    assert_eq!(
        next_deadline(&ReceiverRequestState::default(), true, &slots, &rearm),
        Some(retry_at),
    );
    assert_eq!(
        next_deadline(&ReceiverRequestState::default(), false, &slots, &rearm),
        None,
        "keyboard retries must stay dormant until visible resume",
    );
}

#[tokio::test(start_paused = true)]
async fn exclusive_receiver_access_disables_expired_recovery_deadlines() {
    let access = ReceiverAccess::default();
    let requests = access.subscribe_requests();
    let exclusive = access
        .acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing)
        .await;
    let slots = HashMap::new();
    let mut rearm = RearmPacing::default();
    rearm.failed_online(&target().route, tokio::time::Instant::now());
    tokio::time::advance(RETRY_DELAY).await;
    let restart_at = tokio::time::Instant::now();

    assert_eq!(
        next_deadline(&requests.borrow(), true, &slots, &rearm),
        None
    );
    drop(exclusive);
    assert_eq!(
        next_deadline(&requests.borrow(), true, &slots, &rearm),
        Some(restart_at),
        "release makes the retry actionable without adding another backoff"
    );
}

#[test]
fn the_earliest_keyboard_retry_sets_the_deadline() {
    let now = tokio::time::Instant::now();
    let slots = HashMap::new();
    let mut rearm = RearmPacing::default();
    rearm.failed_online(&target().route, now + RETRY_DELAY);
    rearm.failed_online(&keypad_route(), now);

    assert_eq!(
        next_deadline(&ReceiverRequestState::default(), true, &slots, &rearm),
        Some(now + RETRY_DELAY)
    );
}

#[test]
fn input_is_matched_to_its_own_keyboard_route() {
    let wanted = vec![
        (target(), dispatch(Action::MissionControl)),
        (
            KeyboardTarget {
                route: keypad_route(),
            },
            dispatch(Action::ShowDesktop),
        ),
    ];

    let (found, plan) = wanted_for(&wanted, &keypad_route()).expect("the keypad is wanted");
    assert_eq!(found.route, keypad_route());
    assert_eq!(plan, &dispatch(Action::ShowDesktop));
    assert!(
        wanted_for(
            &wanted,
            &DeviceRoute::Bolt {
                receiver_uid: "AA00".into(),
                slot: 3,
            }
        )
        .is_none()
    );
}

#[tokio::test(start_paused = true)]
async fn recovery_manager_waits_for_control_events_and_shutdown_between_retries() {
    use futures_lite::future::poll_once;

    for shutdown_requested in [false, true] {
        let (spec_tx, specs) = watch::channel(Arc::new(vec![
            spec_at("keyboard-a", target().route),
            spec_at("keypad", keypad_route()),
        ]));
        let capture = CaptureChannelSlot::default();
        // A missing inventory channel makes the real session task fail without
        // opening hardware; ordered Done then drives normal restart recovery.
        let registry = ChannelRegistry::default();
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
        let (shutdown_tx, shutdown) = oneshot::channel();
        let mut manager = std::pin::pin!(manage(KeyboardManagerContext {
            specs,
            receiver_requests: access.subscribe_requests(),
            access: device_access,
            dispatcher: actions.dispatcher(),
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
        let before_event = tokio::time::Instant::now();
        if shutdown_requested {
            shutdown_tx.send(()).unwrap();
            assert!(matches!(manager.await, ManagerCompletion::Graceful));
        } else {
            drop(spec_tx);
            assert!(matches!(manager.await, ManagerCompletion::Unexpected));
        }
        assert_eq!(tokio::time::Instant::now(), before_event);
        actions.shutdown();
    }
}

/// A session reports its mode moves as input, also while it drains: the last
/// one is the teardown's.
#[tokio::test]
async fn a_mode_move_is_handed_to_the_agent() {
    use crate::runtime::ActionRequest;
    use openlogi_core::hid::OnboardMode;

    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let (requests, mut received) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        DeviceAccess {
            channel: CaptureChannelSlot::default(),
            registry: ChannelRegistry::default(),
            receiver_access: access.clone(),
            device_io,
            transport_turns: crate::hardware::TransportTurns::default(),
        },
        requests,
    )
    .unwrap();
    let (_specs_tx, specs) = watch::channel(Arc::new(Vec::new()));
    let (keyboard, _handle) =
        openlogi_device::test_support::scripted_shared_channel(target().route, |_| None).await;
    for (session, mode) in [
        (live_session(7), OnboardMode::Host),
        (draining_session(7), OnboardMode::Onboard),
    ] {
        let mut state = KeyboardManagerState::new(actions.dispatcher());
        state
            .slots
            .insert(target().route, KeyboardSlot::running(session));
        state.handle_session_event(
            KeyboardSessionEvent::Input(KeyboardInput {
                route: target().route,
                session: session_id(7),
                input: CapturedInput::OnboardModeSet(ModeMove::through(&keyboard, mode)),
            }),
            true,
            &access.subscribe_requests(),
            &specs,
        );
        assert_eq!(
            received.try_recv(),
            Ok(ActionRequest::OnboardModeSet {
                route: target().route,
                moved: ModeMove::through(&keyboard, mode),
            })
        );
    }
    actions.shutdown();
}

/// A registry publishing a G-key keyboard at [`target`] that refuses to take
/// its row back.
async fn keyboard_refusing_its_row() -> ChannelRegistry {
    const G_ROW: u8 = 3;
    const ONBOARD: u8 = 6;
    let registry = ChannelRegistry::default();
    let keyboard = openlogi_device::test_support::publish_scripted_channel(
        &registry,
        "g-keyboard",
        target().route,
        |request| {
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(request.get(..4)?);
            response[0] = 0x11;
            match (request[2], request[3] >> 4) {
                (0, 0) => {
                    response[4] = match request[4..6] {
                        [0x80, 0x10] => G_ROW,
                        [0x81, 0x00] => ONBOARD,
                        _ => 0,
                    }
                }
                (0, 1) => response[4] = 4,
                (G_ROW, 0) => response[4] = 5,
                (G_ROW, 2) if request[4] == 0 => {
                    response[2..6].copy_from_slice(&[0xff, G_ROW, request[3], 2]);
                }
                (G_ROW, 2) | (ONBOARD, 1) => {}
                _ => return None,
            }
            Some(response)
        },
    );
    bounded("publishing the keyboard", keyboard).await;
    registry
}

/// A late restore returns the mode while the row keeps refusing its release.
/// No session is left to report it, so the retry does.
#[tokio::test]
async fn a_late_restore_hands_its_mode_move_to_the_agent() {
    use crate::runtime::ActionRequest;
    use openlogi_core::hid::OnboardMode;

    let registry = keyboard_refusing_its_row().await;
    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let (requests, mut received) = mpsc::unbounded_channel();
    let device_access = DeviceAccess {
        channel: CaptureChannelSlot::default(),
        registry: registry.clone(),
        receiver_access: access,
        device_io: device_io.clone(),
        transport_turns: crate::hardware::TransportTurns::default(),
    };
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        device_access.clone(),
        requests,
    )
    .unwrap();
    let wanted = watch::channel(KeyboardWanted {
        gaming: GamingWanted {
            take_g_row: true,
            ..GamingWanted::default()
        },
        ..KeyboardWanted::default()
    });
    let (sink, mut inputs) = mpsc::unbounded_channel();
    let (stop, shutdown) = oneshot::channel();
    let session = run_keyboard_capture_session(
        target().route,
        wanted.1,
        CaptureHost {
            sink,
            shutdown,
            channel_slot: CaptureChannelSlot::default(),
            registry: &registry,
            device_io,
        },
    );
    // A stop that is already there ends arming before the first write, so it
    // goes out once arming has reported taking the row.
    let mut session = Box::pin(session);
    let session = async {
        let mut stop = Some(stop);
        loop {
            tokio::select! {
                outcome = &mut session => break outcome,
                Some(_) = inputs.recv() => {
                    if let Some(stop) = stop.take() {
                        let _ = stop.send(CaptureSessionStop::Shutdown);
                    }
                }
            }
        }
    };
    let outcome = bounded("running the capture session", session).await;
    let Ok(CaptureSessionOutcome::RestorePending(token)) = outcome else {
        panic!("the refused release leaves the restore owed");
    };

    let now = tokio::time::Instant::now();
    let pending = PendingRestore {
        token,
        retry_at: now,
    };
    let mut slots: HashMap<DeviceRoute, KeyboardSlot> = [(
        target().route,
        KeyboardSlot::recovering(Some(pending), None),
    )]
    .into_iter()
    .collect();
    let dispatcher = actions.dispatcher();
    let retry = retry_pending_restores(&mut slots, &device_access, &dispatcher, now);
    bounded("retrying the restore", retry).await;
    assert_eq!(
        received.try_recv(),
        Ok(ActionRequest::OnboardModeSet {
            route: target().route,
            moved: ModeMove::through(
                &registry.lookup(&target().route).expect("the keyboard"),
                OnboardMode::Onboard
            ),
        })
    );
    assert!(
        slots[&target().route]
            .recovery()
            .is_some_and(|recovery| recovery.pending_restore.is_some()),
        "the row is still owed"
    );
    actions.shutdown();
}

/// Two published keyboards get two concurrent sessions, one per route, and
/// withdrawing one retires only its own.
#[tokio::test(start_paused = true)]
async fn each_published_keyboard_runs_its_own_session() {
    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let device_access = DeviceAccess {
        channel: CaptureChannelSlot::default(),
        registry: ChannelRegistry::default(),
        receiver_access: access.clone(),
        device_io,
        transport_turns: crate::hardware::TransportTurns::default(),
    };
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        device_access.clone(),
        ring,
    )
    .unwrap();
    let (events, _event_rx) = mpsc::unbounded_channel();
    let channels = KeyboardSessionChannels {
        access: device_access,
        events,
    };
    let mut state = KeyboardManagerState::new(actions.dispatcher());
    let both = [
        spec_at("keyboard-a", target().route),
        spec_at("keypad", keypad_route()),
    ];

    state
        .reconcile(&ReceiverRequestState::default(), true, &both, &channels)
        .await;
    for route in [target().route, keypad_route()] {
        assert!(
            state
                .slots
                .get(&route)
                .and_then(KeyboardSlot::session)
                .is_some(),
            "{route:?} has its own session"
        );
    }

    state
        .reconcile(
            &ReceiverRequestState::default(),
            true,
            &both[..1],
            &channels,
        )
        .await;
    assert!(
        state.slots[&target().route]
            .session()
            .is_some_and(CaptureSession::is_active),
        "the still-published keyboard keeps capturing"
    );
    assert!(
        state.slots[&keypad_route()]
            .session()
            .is_some_and(|session| !session.is_active()),
        "the withdrawn keypad's session retires"
    );
    actions.shutdown();
}

/// `0x1b04` index of the keyboard [`publish_search_keyboard`] scripts.
const REPROG: u8 = 2;

/// A keyboard at `route` whose only `0x1b04` control is the divertable
/// Search key. `setCidReporting` writes are echoed.
async fn publish_search_keyboard(
    registry: &ChannelRegistry,
    node_id: &str,
    route: DeviceRoute,
) -> (
    openlogi_device::SharedChannel,
    openlogi_device::replay::ReplayChannelHandle,
) {
    let [cid_high, cid_low] = 0x00d4u16.to_be_bytes();
    openlogi_device::test_support::publish_scripted_channel(
        registry,
        node_id,
        route,
        move |request| {
            if request.len() < 7 {
                return None;
            }
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(&request[..4]);
            response[0] = 0x11;
            match (request[2], request[3] >> 4) {
                (0, 1) => response[4] = 4,
                (0, 0) if request[4..6] == [0x1b, 0x04] => response[4] = REPROG,
                (REPROG, 0) => response[4] = 1,
                (REPROG, 1) => {
                    response[4..6].copy_from_slice(&[cid_high, cid_low]);
                    // Flags: divertable.
                    response[8] = 0x20;
                }
                (REPROG, 2) => response[4..6].copy_from_slice(&[cid_high, cid_low]),
                (REPROG, 3) => return Some(request.to_vec()),
                _ => {}
            }
            Some(response)
        },
    )
    .await
}

/// The diversion bit of every `setCidReporting` written to the Search key.
fn search_key_writes(handle: &openlogi_device::replay::ReplayChannelHandle) -> Vec<bool> {
    handle
        .written_reports()
        .into_iter()
        .filter(|report| report[2] == REPROG && report[3] >> 4 == 3)
        .map(|report| report[6] & 0x01 != 0)
        .collect()
}

/// #2674: inventory unpublishes the keyboard's node for one pass (a probe
/// with nothing to show after resume) and then publishes the same open
/// channel again. The session stops on the withdrawal with its restore owed;
/// that restore must land on the republished channel and let the keyboard
/// re-arm, instead of waiting forever for a "replacement" that never comes.
#[tokio::test]
async fn a_restore_owed_to_a_republished_channel_lands_and_rearms() {
    use openlogi_device::test_support::{republish_scripted_channel, withdraw_scripted_channel};
    use std::time::Duration;

    let idle = ReceiverRequestState::default();
    let route = target().route;
    let registry = ChannelRegistry::default();
    let (shared, handle) = tokio::time::timeout(
        Duration::from_secs(5),
        publish_search_keyboard(&registry, "keyboard", route.clone()),
    )
    .await
    .expect("the scripted keyboard publishes");
    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let device_access = DeviceAccess {
        channel: CaptureChannelSlot::default(),
        registry: registry.clone(),
        receiver_access: access.clone(),
        device_io,
        transport_turns: crate::hardware::TransportTurns::default(),
    };
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        device_access.clone(),
        ring,
    )
    .unwrap();
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let channels = KeyboardSessionChannels {
        access: device_access,
        events,
    };
    let published = [spec_at("keyboard-a", route.clone())];
    let (_spec_tx, specs) = watch::channel(Arc::new(published.to_vec()));
    let requests = access.subscribe_requests();
    let mut state = KeyboardManagerState::new(actions.dispatcher());
    let wait = Duration::from_secs(5);

    tokio::time::timeout(wait, state.reconcile(&idle, true, &published, &channels))
        .await
        .expect("the first reconcile arms the keyboard");
    tokio::time::timeout(wait, async {
        while search_key_writes(&handle).is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the session diverts the Search key");
    assert_eq!(search_key_writes(&handle), [true]);

    withdraw_scripted_channel(&registry, "keyboard");
    let done = tokio::time::timeout(wait, async {
        loop {
            match event_rx.recv().await {
                Some(KeyboardSessionEvent::Done(done)) => break done,
                Some(KeyboardSessionEvent::Input(_)) => {}
                None => panic!("the manager keeps its event channel"),
            }
        }
    })
    .await
    .expect("the withdrawal stops the session");
    assert!(
        done.pending_restore.is_some(),
        "a withdrawn channel cannot take the restore yet"
    );
    assert!(state.handle_session_event(KeyboardSessionEvent::Done(done), true, &requests, &specs,));

    // The production loop expedites owed restores on a registry change.
    republish_scripted_channel(&registry, "keyboard", &shared);
    state.expedite_pending_restores();
    tokio::time::timeout(wait, state.reconcile(&idle, true, &published, &channels))
        .await
        .expect("the reconcile after the republish finishes its restore");
    assert!(
        !state.has_pending_restores(),
        "the restore lands on the republished channel"
    );
    assert_eq!(search_key_writes(&handle), [true, false]);

    // Only the restart pacing remains; once it elapses the keyboard re-arms.
    tokio::time::sleep(RETRY_DELAY).await;
    tokio::time::timeout(wait, state.reconcile(&idle, true, &published, &channels))
        .await
        .expect("the reconcile after the restart pacing finishes");
    assert!(
        state
            .slots
            .get(&route)
            .and_then(KeyboardSlot::session)
            .is_some_and(CaptureSession::is_active),
        "a successor session captures the keyboard again"
    );
    actions.shutdown();
}

/// A session body that panics used to take its completion report down with
/// it, leaving the keyboard slot `Running` and the keys never re-armed.
#[tokio::test]
async fn a_session_body_that_panics_still_reports_done_after_its_inputs() {
    let id = session_id(3);
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let (sink, session_rx) = mpsc::unbounded_channel();
    let forward = spawn_input_forwarder(target().route, id.clone(), session_rx, events.clone());
    let (never_restored, restore) = oneshot::channel::<Option<PendingCaptureRestore>>();
    let session_task = tokio::spawn(async move {
        sink.send(CapturedInput::ButtonPulse(SEARCH_KEY))
            .expect("the capture forwarder should remain open");
        drop(never_restored);
        // Dies with the sink still held, the way a panicking body does; the
        // unwind is what closes the forwarder.
        restore.await.expect("simulated capture panic")
    });

    complete_session(session_task, forward, events, target().route, id.clone()).await;

    match event_rx.recv().await {
        Some(KeyboardSessionEvent::Input(input)) => {
            assert_eq!(input.session, id);
            assert_eq!(input.route, target().route);
            assert_eq!(input.input, CapturedInput::ButtonPulse(SEARCH_KEY));
        }
        _ => panic!("the input accepted before the panic must still be forwarded"),
    }
    match event_rx.recv().await {
        Some(KeyboardSessionEvent::Done(done)) => {
            assert_eq!(done.session, id);
            assert_eq!(done.route, target().route);
            assert!(
                done.pending_restore.is_none(),
                "a panicked body has no restoration to hand over"
            );
        }
        _ => panic!("Done must follow the last input even when the body panicked"),
    }
}

#[test]
fn a_selected_g_key_profile_belongs_to_the_session_that_selected_it() {
    use openlogi_core::binding::{GKey, GKeySlot, ModeKey};
    let mode = GamingKeyMode::Profiles;
    let g1 = ButtonId::g_key(GKey::G1);
    let g1_on = |profile| {
        Resolved::Dispatch(CapturedInput::ButtonDown(ButtonId::GKey(GKeySlot {
            profile,
            key: GKey::G1,
        })))
    };
    let m2 = CapturedInput::ButtonDown(ButtonId::ModeKey(ModeKey::M2));
    let mut profiles = GKeyProfiles::default();
    let keyboard = target().route;

    assert_eq!(
        profiles.resolve(&keyboard, 7, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M1)
    );
    assert_eq!(
        profiles.resolve(&keyboard, 7, mode, m2),
        Resolved::SelectedProfile
    );
    assert_eq!(
        profiles.resolve(
            &keyboard,
            7,
            mode,
            CapturedInput::ButtonUp(ButtonId::ModeKey(ModeKey::M2))
        ),
        Resolved::Ignored
    );
    assert_eq!(
        profiles.resolve(&keyboard, 7, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M2)
    );
    // Pressing the profile already running changes nothing, so it ends no
    // held G-key.
    assert_eq!(profiles.resolve(&keyboard, 7, mode, m2), Resolved::Ignored);
    // A reconnect is a new session: it starts on M1 like the firmware.
    assert_eq!(
        profiles.resolve(&keyboard, 8, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M1)
    );
    // A wake inside the same session puts the keyboard back on M1 too.
    profiles.resolve(&keyboard, 8, mode, m2);
    assert_eq!(
        profiles.resolve(&keyboard, 8, mode, CapturedInput::Interrupted),
        Resolved::Dispatch(CapturedInput::Interrupted)
    );
    assert_eq!(
        profiles.resolve(&keyboard, 8, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M1)
    );
    // Another keyboard never runs this one's profile.
    profiles.resolve(&keyboard, 9, mode, m2);
    assert_eq!(
        profiles.resolve(&keypad_route(), 9, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M1)
    );
    // Nine keys: M2 is a key of its own and G1 stays on its M1 binding.
    assert_eq!(
        profiles.resolve(&keyboard, 9, GamingKeyMode::NineButtons, m2),
        Resolved::Dispatch(m2)
    );
    assert_eq!(
        profiles.resolve(
            &keyboard,
            9,
            GamingKeyMode::NineButtons,
            CapturedInput::ButtonDown(g1)
        ),
        g1_on(GKeyProfile::M1)
    );
}

/// Drive the real manager against a registry with no channel, so every
/// arming attempt fails, and report when each attempt after the first is due.
struct UnreachableKeyboard {
    state: KeyboardManagerState,
    channels: KeyboardSessionChannels,
    event_rx: mpsc::UnboundedReceiver<KeyboardSessionEvent>,
    requests: watch::Receiver<ReceiverRequestState>,
    actions: crate::runtime::ActionRuntime,
}

impl UnreachableKeyboard {
    fn new() -> Self {
        let access = ReceiverAccess::default();
        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let device_access = DeviceAccess {
            channel: CaptureChannelSlot::default(),
            registry: ChannelRegistry::default(),
            receiver_access: access.clone(),
            device_io,
            transport_turns: crate::hardware::TransportTurns::default(),
        };
        let (ring, _ring_rx) = mpsc::unbounded_channel();
        let actions = crate::runtime::ActionRuntime::new(
            Arc::default(),
            Arc::default(),
            device_access.clone(),
            ring,
        )
        .unwrap();
        let (events, event_rx) = mpsc::unbounded_channel();
        Self {
            state: KeyboardManagerState::new(actions.dispatcher()),
            channels: KeyboardSessionChannels {
                access: device_access,
                events,
            },
            event_rx,
            requests: access.subscribe_requests(),
            actions,
        }
    }

    async fn reconcile(&mut self, spec: &KeyboardSpec) {
        self.state
            .reconcile(
                &ReceiverRequestState::default(),
                true,
                std::slice::from_ref(spec),
                &self.channels,
            )
            .await;
    }

    /// Let one attempt fail, and return how long the manager waits after it.
    async fn delay_after_failure(&mut self, spec: &KeyboardSpec) -> std::time::Duration {
        self.reconcile(spec).await;
        assert!(
            self.state.slots.contains_key(&spec.route),
            "a due attempt starts a session"
        );
        let event = tokio::time::timeout(std::time::Duration::from_secs(5), self.event_rx.recv())
            .await
            .expect("the failed attempt reports its completion within 5 s")
            .expect("the manager keeps its event channel");
        let (_spec_tx, specs) = watch::channel(Arc::new(vec![spec.clone()]));
        assert!(
            self.state
                .handle_session_event(event, true, &self.requests, &specs)
        );
        let deadline = self
            .state
            .deadline(&ReceiverRequestState::default(), true)
            .expect("the failed attempt is retried");
        deadline - tokio::time::Instant::now()
    }
}

/// A keyboard paired to two slots of one receiver answers on one of them, and
/// the other stays offline for as long as the pairing exists. Arming it fails
/// every time, so the attempts must thin out instead of repeating every
/// second. Coming online ends the wait and the backoff.
#[tokio::test(start_paused = true)]
async fn an_offline_keyboard_backs_off_until_it_comes_online() {
    let mut keyboard = UnreachableKeyboard::new();
    let offline = KeyboardSpec {
        online: false,
        ..spec_at("keyboard-a", target().route)
    };
    let mut delays = Vec::new();
    for _ in 0..8 {
        let delay = keyboard.delay_after_failure(&offline).await;
        delays.push(delay.as_secs());
        tokio::time::advance(delay).await;
    }
    assert_eq!(delays, [1, 2, 4, 8, 16, 32, 60, 60]);

    let delay = keyboard.delay_after_failure(&offline).await;
    assert_eq!(delay.as_secs(), 60);
    keyboard.reconcile(&offline).await;
    assert!(
        !keyboard.state.slots.contains_key(&offline.route),
        "a republished offline keyboard keeps waiting"
    );

    let online = KeyboardSpec {
        online: true,
        ..offline.clone()
    };
    assert_eq!(
        keyboard.delay_after_failure(&online).await,
        RETRY_DELAY,
        "coming online arms at once, and an online keyboard keeps the short delay"
    );
    tokio::time::advance(RETRY_DELAY).await;
    assert_eq!(keyboard.delay_after_failure(&online).await, RETRY_DELAY);
    tokio::time::advance(RETRY_DELAY).await;
    assert_eq!(
        keyboard.delay_after_failure(&offline).await,
        RETRY_DELAY,
        "going offline again starts a new backoff"
    );
    keyboard.actions.shutdown();
}
