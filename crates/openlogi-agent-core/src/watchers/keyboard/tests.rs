use super::*;
use crate::receiver_access::ReceiverAccess;
use openlogi_core::binding::Action;
use openlogi_hid::{CaptureChannelSlot, ChannelRegistry};

const SEARCH_KEY: ButtonId = ButtonId::control(0x00d4);

fn target() -> KeyboardTarget {
    KeyboardTarget {
        route: DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc548,
        },
        resumes: 0,
    }
}

fn spec_at(config_key: &ConfigKey, route: DeviceRoute) -> KeyboardSpec {
    KeyboardSpec {
        config_key: config_key.to_owned(),
        route,
        resumes: 0,
        online: true,
        wanted: dispatch(Action::MissionControl).keys.controls,
        grid: dispatch(Action::MissionControl).keys.grid,
        gaming: GamingWanted::default(),
        gaming_mode: GamingKeyMode::default(),
        bindings: dispatch(Action::MissionControl).bindings,
        unit_id: UnitId::UNKNOWN,
    }
}

fn keypad_route() -> DeviceRoute {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc354,
    }
}

fn session_id(epoch: u64) -> HidppSessionId {
    HidppSessionId::with_epoch(&ConfigKey::legacy_model("keyboard-a"), epoch)
}

fn dispatch(action: Action) -> KeyboardDispatchPlan {
    KeyboardDispatchPlan {
        config_key: ConfigKey::legacy_model("keyboard-a"),
        bindings: BTreeMap::from([(SEARCH_KEY, Binding::Single(action))]),
        gaming_mode: GamingKeyMode::default(),
        keys: KeyboardWanted {
            controls: BTreeSet::from([ControlId(0x00d4)]),
            grid: BTreeSet::new(),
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
        spec_at(&ConfigKey::legacy_model("keyboard-a"), target().route),
        spec_at(&ConfigKey::legacy_model("keypad"), keypad_route()),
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

/// A per-app profile that binds one more key changes the plan, not the target
/// (#2140).
#[tokio::test]
async fn divert_set_changes_reach_the_running_session_in_place() {
    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        DeviceAccess {
            receiver_access: access,
            device_io,
            ..crate::test_support::device_access()
        },
        ring,
        Arc::default(),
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
    per_app.keys.controls.insert(ControlId(0x01a1));
    let grid_key = ButtonId::grid(openlogi_core::binding::GridKey::TopLeft);
    per_app
        .bindings
        .insert(grid_key, Binding::Single(Action::Paste));
    per_app.keys.grid.insert(GridKey::TopLeft);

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
    let new_route = KeyboardTarget {
        route: DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc52b,
        },
        ..target()
    };
    let resumed = KeyboardSpec {
        resumes: 1,
        ..spec_at(&ConfigKey::legacy_model("keyboard"), target().route)
    };
    for replacement in [new_route, KeyboardTarget::for_spec(&resumed)] {
        let mut session = live_session(7);
        let old_dispatch = session.dispatch().clone();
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
                ..target()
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
            spec_at(&ConfigKey::legacy_model("keyboard-a"), target().route),
            spec_at(&ConfigKey::legacy_model("keypad"), keypad_route()),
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
            ..crate::test_support::device_access()
        };
        let mut actions = crate::runtime::ActionRuntime::new(
            Arc::default(),
            Arc::default(),
            device_access.clone(),
            ring,
            Arc::default(),
        )
        .unwrap();
        let (shutdown_tx, shutdown) = oneshot::channel();
        // One channel, paired ends: the session's Done reports must reach the
        // event loop for restart recovery to run at all.
        let (events, event_rx) = mpsc::unbounded_channel();
        let mut manager = std::pin::pin!(manage(KeyboardManagerContext {
            specs,
            receiver_requests: access.subscribe_requests(),
            access: device_access,
            dispatcher: actions.dispatcher(),
            backlight_order: BacklightOrder(WriteOrder::default()),
            events,
            event_rx,
            backlight_effects: mpsc::unbounded_channel().0,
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

#[tokio::test(start_paused = true)]
async fn each_published_keyboard_runs_its_own_session() {
    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let device_access = DeviceAccess {
        receiver_access: access.clone(),
        device_io,
        ..crate::test_support::device_access()
    };
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        device_access.clone(),
        ring,
        Arc::default(),
    )
    .unwrap();
    let (events, _event_rx) = mpsc::unbounded_channel();
    let channels = KeyboardSessionChannels {
        access: device_access.clone(),
        events,
    };
    let mut state = KeyboardManagerState::new(
        actions.dispatcher(),
        device_access.clone(),
        BacklightOrder(WriteOrder::default()),
        mpsc::unbounded_channel().0,
        mpsc::unbounded_channel().0,
    );
    let both = Arc::new(vec![
        spec_at(&ConfigKey::legacy_model("keyboard-a"), target().route),
        spec_at(&ConfigKey::legacy_model("keypad"), keypad_route()),
    ]);

    state
        .reconcile(&ReceiverRequestState::default(), &both, &channels)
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
            &Arc::new(both[..1].to_vec()),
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

/// The Search key is the only `0x1b04` control. `setCidReporting` writes are
/// echoed.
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
        registry: registry.clone(),
        receiver_access: access.clone(),
        device_io,
        ..crate::test_support::device_access()
    };
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        device_access.clone(),
        ring,
        Arc::default(),
    )
    .unwrap();
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let channels = KeyboardSessionChannels {
        access: device_access.clone(),
        events,
    };
    let published = Arc::new(vec![spec_at(
        &ConfigKey::legacy_model("keyboard-a"),
        route.clone(),
    )]);
    let (_spec_tx, specs) = watch::channel(published.clone());
    let requests = access.subscribe_requests();
    let mut state = KeyboardManagerState::new(
        actions.dispatcher(),
        device_access.clone(),
        BacklightOrder(WriteOrder::default()),
        mpsc::unbounded_channel().0,
        mpsc::unbounded_channel().0,
    );
    let wait = Duration::from_secs(5);

    tokio::time::timeout(wait, state.reconcile(&idle, &published, &channels))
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
                Some(_) => {}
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
    tokio::time::timeout(wait, state.reconcile(&idle, &published, &channels))
        .await
        .expect("the reconcile after the republish finishes its restore");
    assert!(
        !state.has_pending_restores(),
        "the restore lands on the republished channel"
    );
    assert_eq!(search_key_writes(&handle), [true, false]);

    // Only the restart pacing remains.
    tokio::time::sleep(RETRY_DELAY).await;
    tokio::time::timeout(wait, state.reconcile(&idle, &published, &channels))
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
    let first = session_id(7).epoch();
    let next = session_id(8).epoch();
    let last = session_id(9).epoch();

    assert_eq!(
        profiles.resolve(&keyboard, first, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M1)
    );
    assert_eq!(
        profiles.resolve(&keyboard, first, mode, m2),
        Resolved::SelectedProfile
    );
    assert_eq!(
        profiles.resolve(
            &keyboard,
            first,
            mode,
            CapturedInput::ButtonUp(ButtonId::ModeKey(ModeKey::M2))
        ),
        Resolved::Ignored
    );
    assert_eq!(
        profiles.resolve(&keyboard, first, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M2)
    );
    // Pressing the profile already running changes nothing, so it ends no
    // held G-key.
    assert_eq!(
        profiles.resolve(&keyboard, first, mode, m2),
        Resolved::Ignored
    );
    // A reconnect is a new session: it starts on M1 like the firmware.
    assert_eq!(
        profiles.resolve(&keyboard, next, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M1)
    );
    profiles.resolve(&keyboard, next, mode, m2);
    assert_eq!(
        profiles.resolve(&keyboard, next, mode, CapturedInput::Interrupted),
        Resolved::Dispatch(CapturedInput::Interrupted)
    );
    assert_eq!(
        profiles.resolve(&keyboard, next, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M1)
    );
    profiles.resolve(&keyboard, last, mode, m2);
    assert_eq!(
        profiles.resolve(&keypad_route(), last, mode, CapturedInput::ButtonDown(g1)),
        g1_on(GKeyProfile::M1)
    );
    assert_eq!(
        profiles.resolve(&keyboard, last, GamingKeyMode::NineButtons, m2),
        Resolved::Dispatch(m2)
    );
    assert_eq!(
        profiles.resolve(
            &keyboard,
            last,
            GamingKeyMode::NineButtons,
            CapturedInput::ButtonDown(g1)
        ),
        g1_on(GKeyProfile::M1)
    );
}

/// The registry has no channel, so every arming attempt fails.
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
            receiver_access: access.clone(),
            device_io,
            ..crate::test_support::device_access()
        };
        let (ring, _ring_rx) = mpsc::unbounded_channel();
        let actions = crate::runtime::ActionRuntime::new(
            Arc::default(),
            Arc::default(),
            device_access.clone(),
            ring,
            Arc::default(),
        )
        .unwrap();
        let (events, event_rx) = mpsc::unbounded_channel();
        Self {
            state: KeyboardManagerState::new(
                actions.dispatcher(),
                device_access.clone(),
                BacklightOrder(WriteOrder::default()),
                mpsc::unbounded_channel().0,
                mpsc::unbounded_channel().0,
            ),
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
                &Arc::new(vec![spec.clone()]),
                &self.channels,
            )
            .await;
    }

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
            .deadline(&ReceiverRequestState::default(), true, &specs.borrow())
            .expect("the failed attempt is retried");
        deadline - tokio::time::Instant::now()
    }
}

/// A keyboard paired to two slots of one receiver answers on one of them, and
/// the other stays offline for as long as the pairing exists. Arming it fails
/// every time, so the attempts must thin out instead of repeating every second.
#[tokio::test(start_paused = true)]
async fn an_offline_keyboard_backs_off_until_it_comes_online() {
    let mut keyboard = UnreachableKeyboard::new();
    let offline = KeyboardSpec {
        online: false,
        ..spec_at(&ConfigKey::legacy_model("keyboard-a"), target().route)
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

/// The effect report carries the requesting session's identity: a reply that
/// lands after that session left its slot is dropped instead of shown, so a
/// replaced session never paints its indicator on the overlay.
#[tokio::test]
async fn an_effect_report_from_a_retired_session_is_dropped() {
    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let device_access = DeviceAccess {
        receiver_access: access.clone(),
        device_io,
        ..crate::test_support::device_access()
    };
    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        device_access.clone(),
        ring,
        Arc::default(),
    )
    .unwrap();
    let (events, _event_rx) = mpsc::unbounded_channel();
    let (effects, mut effect_rx) = mpsc::unbounded_channel();
    let mut state = KeyboardManagerState::new(
        actions.dispatcher(),
        device_access,
        BacklightOrder(WriteOrder::default()),
        events,
        effects,
    );
    let (_spec_tx, specs) = watch::channel(Arc::new(Vec::<KeyboardSpec>::new()));
    let route = target().route;
    state
        .slots
        .insert(route.clone(), KeyboardSlot::running(live_session(7)));

    // The session that pressed the key still owns the slot: the effect is
    // forwarded to the overlay.
    state.handle_session_event(
        KeyboardSessionEvent::Effect(KeyboardEffect {
            route: route.clone(),
            session: session_id(7),
            effect: 2,
        }),
        true,
        &access.subscribe_requests(),
        &specs,
    );
    let reported = tokio::time::timeout(std::time::Duration::from_secs(5), effect_rx.recv())
        .await
        .expect("the live session's effect reaches the overlay");
    assert_eq!(reported, Some(2), "the live session reports");

    // A reply from a session that no longer owns the slot is dropped.
    state.handle_session_event(
        KeyboardSessionEvent::Effect(KeyboardEffect {
            route: route.clone(),
            session: session_id(6),
            effect: 3,
        }),
        true,
        &access.subscribe_requests(),
        &specs,
    );
    assert!(
        effect_rx.try_recv().is_err(),
        "a replaced session reports nothing"
    );

    // So is a reply arriving after the slot itself went away.
    state.slots.remove(&route);
    state.handle_session_event(
        KeyboardSessionEvent::Effect(KeyboardEffect {
            route,
            session: session_id(7),
            effect: 4,
        }),
        true,
        &access.subscribe_requests(),
        &specs,
    );
    tokio::task::yield_now().await;
    assert!(
        effect_rx.try_recv().is_err(),
        "a retired slot reports nothing"
    );
    actions.shutdown();
}

async fn publish_cycle_keyboard(
    registry: &ChannelRegistry,
    route: DeviceRoute,
) -> Arc<std::sync::Mutex<Vec<u8>>> {
    use openlogi_device::replay::test_support::{long, short};
    const BACKLIGHT: u8 = 4;
    const DEVICE_INFO: u8 = 3;

    let effect_writes = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let recorded = Arc::clone(&effect_writes);
    openlogi_device::test_support::publish_scripted_channel(
        registry,
        "cycle-keyboard",
        route,
        move |request| {
            if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
                return None;
            }
            let reply = (request[1], request[2], request[3]);
            match (request[2], request[3] >> 4) {
                (0, 1) => Some(short(reply.0, reply.1, reply.2, [BACKLIGHT, 0, 0])),
                (0, 0) if request[4..6] == [0x00, 0x03] => {
                    Some(short(reply.0, reply.1, reply.2, [DEVICE_INFO, 0, 0]))
                }
                (DEVICE_INFO, 0) => {
                    let mut payload = [0u8; 16];
                    payload[0] = 1;
                    payload[1..5].copy_from_slice(crate::test_support::UNIT.as_bytes());
                    Some(long(reply.0, reply.1, reply.2, payload))
                }
                (0, 0) => Some(short(reply.0, reply.1, reply.2, [BACKLIGHT, 0, 3])),
                // v3 config with an empty effect list walks all six effects.
                (BACKLIGHT, 0) => {
                    let mut payload = [0u8; 16];
                    payload[0] = 1;
                    Some(long(reply.0, reply.1, reply.2, payload))
                }
                // Info reports Static (0), so the next effect is Breathing (1).
                (BACKLIGHT, 2) => {
                    let mut payload = [0u8; 16];
                    payload[..4].copy_from_slice(&[8, 4, 2, 0]);
                    Some(long(reply.0, reply.1, reply.2, payload))
                }
                (BACKLIGHT, 3) => {
                    recorded.lock().unwrap().push(request[4]);
                    Some(short(reply.0, reply.1, reply.2, [0, 0, 0]))
                }
                _ => None,
            }
        },
    )
    .await;
    effect_writes
}

/// A `Cycle` event is resolved in the manager: it looks up the route's unit ID
/// and running session, writes through the shared backlight order, and its
/// confirmed effect travels back as an `Effect` event before reaching the
/// overlay. Suspended I/O, an unknown config key, a slot without a running
/// session, or a press from a session the slot has since replaced writes
/// nothing at all.
#[tokio::test]
async fn a_cycle_runs_only_for_a_live_owning_keyboard_session() {
    // Breathing's byte is 2; 1 is the excluded None sentinel.
    const BREATHING: u8 = 2;

    let access = ReceiverAccess::default();
    let (_signal, device_io) = openlogi_hid::device_io_channel();
    let device_access = DeviceAccess {
        receiver_access: access.clone(),
        device_io,
        ..crate::test_support::device_access()
    };
    let route = target().route;
    let effect_writes = publish_cycle_keyboard(&device_access.registry, route.clone()).await;

    let (ring, _ring_rx) = mpsc::unbounded_channel();
    let mut actions = crate::runtime::ActionRuntime::new(
        Arc::default(),
        Arc::default(),
        device_access.clone(),
        ring,
        Arc::default(),
    )
    .unwrap();
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let (effects, mut effect_rx) = mpsc::unbounded_channel();
    let mut state = KeyboardManagerState::new(
        actions.dispatcher(),
        device_access,
        BacklightOrder(WriteOrder::default()),
        events,
        effects,
    );
    let config_key = ConfigKey::legacy_model("keyboard-a");
    let mut spec = spec_at(&config_key, route.clone());
    spec.unit_id = crate::test_support::UNIT;
    let (_spec_tx, specs) = watch::channel(Arc::new(vec![spec]));
    let requests = access.subscribe_requests();
    let live = session_id(7);
    state
        .slots
        .insert(route.clone(), KeyboardSlot::running(live_session(7)));

    // 1. Live owning session: cycles Static (0) -> Breathing and reports it.
    assert!(!state.handle_session_event(
        KeyboardSessionEvent::Cycle(KeyboardCycle {
            config_key: config_key.clone(),
            session: live.clone(),
        }),
        true,
        &requests,
        &specs,
    ));
    let report = tokio::time::timeout(std::time::Duration::from_secs(5), event_rx.recv())
        .await
        .expect("the confirmed cycle reaches the manager's event queue")
        .expect("the event channel stays open");
    assert_eq!(effect_writes.lock().unwrap().as_slice(), [BREATHING]);
    assert!(!state.handle_session_event(report, true, &requests, &specs));
    let reported = tokio::time::timeout(std::time::Duration::from_secs(5), effect_rx.recv())
        .await
        .expect("the confirmed effect reaches the overlay channel");
    assert_eq!(reported, Some(BREATHING));

    // 2. Suspended I/O, 3. a non-keyboard config key, and 4. a slot without a
    // running session all leave the keyboard untouched.
    let mouse = HidppSessionId::with_epoch(&ConfigKey::legacy_model("mouse"), 8);
    for (config_key, session, allowed, with_slot) in [
        (config_key.clone(), live.clone(), false, true),
        (ConfigKey::legacy_model("mouse"), mouse, true, true),
        (config_key.clone(), live.clone(), true, false),
    ] {
        if !with_slot {
            state.slots.remove(&route);
        }
        assert!(!state.handle_session_event(
            KeyboardSessionEvent::Cycle(KeyboardCycle {
                config_key,
                session,
            }),
            allowed,
            &requests,
            &specs,
        ));
    }

    // 5. The keyboard reconnected while the press waited: the slot runs a new
    // session, so the old session's cycle is retired before taking a ticket.
    state
        .slots
        .insert(route.clone(), KeyboardSlot::running(live_session(9)));
    assert!(!state.handle_session_event(
        KeyboardSessionEvent::Cycle(KeyboardCycle {
            config_key,
            session: live,
        }),
        true,
        &requests,
        &specs,
    ));

    // Give any wrongly spawned write a chance to land, then check nothing did.
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(effect_writes.lock().unwrap().as_slice(), [BREATHING]);
    assert!(matches!(
        effect_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    assert!(matches!(
        event_rx.try_recv(),
        Err(mpsc::error::TryRecvError::Empty)
    ));
    actions.shutdown();
}
