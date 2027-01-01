use super::*;

use openlogi_device::replay::ReplayWriteBarrier;
use openlogi_device::test_support::{ScriptedRawHidHandle, publish_scripted_channel};
use openlogi_fixture::RequestMatch;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::runtime::scroll::{ScrollPreferences, ScrollRuntime};

struct Manager {
    state: GestureManagerState,
    channels: SessionChannels,
    events: mpsc::UnboundedReceiver<SessionEvent>,
    actions: crate::runtime::ActionRuntime,
    scroll: ScrollRuntime,
    _device_io: openlogi_hid::DeviceIoSignal,
}

impl Manager {
    fn new() -> Self {
        let (signal, device_io) = openlogi_hid::device_io_channel();
        let access = DeviceAccess {
            device_io,
            ..crate::test_support::device_access()
        };
        let (ring, _ring_rx) = mpsc::unbounded_channel();
        let actions = crate::runtime::ActionRuntime::new(
            Arc::default(),
            Arc::default(),
            access.clone(),
            ring,
        )
        .unwrap();
        let scroll = ScrollRuntime::spawn(Arc::new(ScrollPreferences::new(
            false,
            VerticalScrollSensitivity::default(),
        )))
        .unwrap();
        let state = GestureManagerState::new(GestureOutputs::new(
            actions.dispatcher(),
            scroll.input(),
            Arc::default(),
        ));
        let (events, event_rx) = mpsc::unbounded_channel();
        Self {
            state,
            channels: SessionChannels {
                events,
                access,
                hook_maps: SharedHookMaps::default(),
            },
            events: event_rx,
            actions,
            scroll,
            _device_io: signal,
        }
    }

    async fn reconcile(&mut self, published: &Arc<CapturePublication>) {
        self.state
            .reconcile(&ReceiverRequestState::default(), published, &self.channels)
            .await;
    }

    async fn done(&mut self, published: &Arc<CapturePublication>) {
        let (_tx, plans) = watch::channel(Arc::clone(published));
        let requests = self.channels.access.receiver_access.subscribe_requests();
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let event = self.events.recv().await.unwrap();
                let done = matches!(&event, SessionEvent::Done(_) | SessionEvent::Restored(_));
                self.state
                    .handle_session_event(event, true, &requests, &plans);
                if done {
                    break;
                }
            }
        })
        .await
        .expect("the retiring session must report ordered completion");
    }

    async fn start_mouse_with_failed_first_restore(
        &mut self,
    ) -> (Arc<tokio::sync::Notify>, ScriptedRawHidHandle) {
        let refused = AtomicBool::new(false);
        let armed = Arc::new(tokio::sync::Notify::new());
        let observed = armed.clone();
        let (_, wire) = publish_scripted_channel(
            &self.channels.access.registry,
            "mouse",
            route(),
            move |request| {
                if request[2] == 2 && request[3] >> 4 == 3 {
                    if request[6] & 1 == 0 && !refused.swap(true, Ordering::SeqCst) {
                        return Some(vec![0x10, request[1], 0xff, 2, request[3], 8, 0]);
                    }
                    if request[6] & 1 != 0 {
                        observed.notify_one();
                    }
                }
                Some(middle_button_mouse(request))
            },
        )
        .await;
        self.reconcile(&publication(vec![bound_plan("unit:00000001", route())]))
            .await;
        tokio::time::timeout(Duration::from_secs(2), armed.notified())
            .await
            .unwrap();
        (armed, wire)
    }

    async fn stall_pending_restore(&mut self) -> ReplayWriteBarrier {
        let (_, wire) = self.start_mouse_with_failed_first_restore().await;
        let empty = publication(Vec::new());
        self.reconcile(&empty).await;
        self.done(&empty).await;
        let mut request = [0; 20];
        request[..7].copy_from_slice(&[0x11, 0xff, 2, 0x30, 0, 0x52, 0x22]);
        let native = wire.hold_next_write_completion(RequestMatch::Hidpp20, &request);
        self.state.expedite_pending_restores();
        self.reconcile(&empty).await;
        tokio::time::timeout(Duration::from_secs(2), native.write_accepted())
            .await
            .unwrap();
        native
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        self.scroll.shutdown();
        self.actions.shutdown();
    }
}

fn bound_plan(key: &str, route: DeviceRoute) -> DeviceCapturePlan {
    let mut plan = plan();
    plan.target.physical_key = PhysicalDeviceKey::parse(key).unwrap();
    plan.target.route = route;
    plan.target.spec.controls = vec![CapturedControl {
        cid: ControlId(MIDDLE_BUTTON),
        button: ButtonId::MiddleClick,
        role: CaptureRole::Press,
    }];
    plan.target.spec.release_leaks = true;
    plan
}

fn publication(plans: Vec<DeviceCapturePlan>) -> Arc<CapturePublication> {
    Arc::new(CapturePublication::from_plans(plans))
}

#[tokio::test]
async fn a_changed_physical_key_waits_for_the_old_keys_failed_restore() {
    for next_key in ["unit:00000001", "serial:abc123"] {
        let mut manager = Manager::new();
        let (armed, wire) = manager.start_mouse_with_failed_first_restore().await;
        let mut next = bound_plan(next_key, route());
        next.target.rearm_generation = 1;
        let after = publication(vec![next]);
        manager.reconcile(&after).await;
        assert_eq!(manager.state.slots.len(), 1, "no overlapping successor");
        manager.done(&after).await;
        manager.reconcile(&after).await;
        let retry_at = next_deadline(
            &ReceiverRequestState::default(),
            true,
            &manager.state.slots,
            &after,
        )
        .unwrap();
        tokio::time::sleep_until(retry_at).await;
        manager.reconcile(&after).await;
        manager.done(&after).await;
        manager.reconcile(&after).await;
        tokio::time::timeout(Duration::from_secs(5), armed.notified())
            .await
            .unwrap();
        let writes: Vec<_> = wire
            .written_reports()
            .into_iter()
            .filter(|r| r[2] == 2 && r[3] >> 4 == 3)
            .map(|r| r[6] & 1 != 0)
            .collect();
        assert_eq!(writes, [true, false, false, true], "{next_key}");
    }
}

#[tokio::test]
async fn identical_direct_routes_admit_only_one_capture_session() {
    let mut manager = Manager::new();
    let both = publication(vec![
        bound_plan("unit:00000001", route()),
        bound_plan("unit:00000002", route()),
    ]);
    manager.reconcile(&both).await;
    assert_eq!(
        manager.state.slots.len(),
        1,
        "a twin must not release live controls"
    );

    let other = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    let separate = publication(vec![
        bound_plan("unit:00000001", route()),
        bound_plan("unit:00000002", other),
    ]);
    manager.reconcile(&separate).await;
    assert_eq!(
        manager.state.slots.len(),
        2,
        "unrelated routes still run concurrently"
    );
}

#[tokio::test]
async fn a_restore_cannot_retarget_onto_another_running_session() {
    let mut manager = Manager::new();
    let occupied = route();
    let origin = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    let plans = publication(vec![bound_plan("unit:00000002", occupied.clone())]);
    manager.reconcile(&plans).await;
    let key = physical_key();
    manager.state.slots.insert(
        key.clone(),
        GestureSlot::recovering(
            Some(GestureRestore::Ready(PendingRestore {
                token: PendingCaptureRestore::detached(origin.clone()),
                retry_at: Instant::now(),
            })),
            None,
        ),
    );
    let published = CapturePublication::new(
        plans.plans().to_vec(),
        BTreeMap::from([(key.clone(), occupied)]),
    );
    retry_pending_restores(
        &mut manager.state.slots,
        &manager.channels,
        &published,
        Instant::now(),
    );
    let GestureRestore::Ready(pending) = manager.state.slots[&key]
        .recovery()
        .unwrap()
        .pending_restore
        .as_ref()
        .unwrap()
    else {
        panic!("the occupied destination must delay the retry")
    };
    assert_eq!(
        pending.token.route(),
        &origin,
        "the busy destination is not acquired"
    );
}

#[tokio::test]
async fn a_busy_handoff_restores_the_original_route_instead() {
    for via_input in [false, true] {
        for pending_destination in [false, true] {
            let mut manager = Manager::new();
            let key = physical_key();
            let other_key = PhysicalDeviceKey::parse("unit:00000002").unwrap();
            let destination = DeviceRoute::Bolt {
                receiver_uid: "next".into(),
                slot: 2,
            };
            let original = bound_plan(key.as_str(), route());
            let (stop, mut stopped) = oneshot::channel();
            manager.state.slots.insert(
                key.clone(),
                GestureSlot::running(CaptureSession::active(
                    session_id(1),
                    original.target,
                    original.dispatch,
                    stop,
                )),
            );
            let other = bound_plan(other_key.as_str(), destination.clone());
            let occupied = if pending_destination {
                GestureSlot::recovering(
                    Some(GestureRestore::Ready(PendingRestore {
                        token: PendingCaptureRestore::detached(destination.clone()),
                        retry_at: Instant::now() + RETRY_DELAY,
                    })),
                    None,
                )
            } else {
                GestureSlot::running(live_session_from_plan(2, other.clone()))
            };
            manager.state.slots.insert(other_key, occupied);
            let published = publication(vec![bound_plan(key.as_str(), destination), other]);
            if via_input {
                let (_tx, plans) = watch::channel(published);
                let requests = manager.channels.access.receiver_access.subscribe_requests();
                manager.state.handle_session_event(
                    SessionEvent::Input(CapturedEvent {
                        physical_key: key.clone(),
                        session: session_id(1),
                        input: CapturedInput::ButtonPulse(ButtonId::GestureButton),
                    }),
                    true,
                    &requests,
                    &plans,
                );
            } else {
                manager.reconcile(&published).await;
            }
            assert!(
                matches!(stopped.try_recv(), Ok(CaptureSessionStop::Shutdown)),
                "an occupied route must not receive a handoff: input={via_input}, pending={pending_destination}"
            );
        }
    }
}

#[tokio::test]
async fn a_handoff_keeps_both_routes_reserved_until_ordered_completion() {
    let mut manager = Manager::new();
    let key = physical_key();
    let original = bound_plan(key.as_str(), route());
    let destination = DeviceRoute::Bolt {
        receiver_uid: "next".into(),
        slot: 2,
    };
    let (stop, mut stopped) = oneshot::channel();
    manager.state.slots.insert(
        key.clone(),
        GestureSlot::running(CaptureSession::active(
            session_id(1),
            original.target,
            original.dispatch,
            stop,
        )),
    );
    let moved = publication(vec![bound_plan(key.as_str(), destination.clone())]);
    manager.reconcile(&moved).await;
    assert!(matches!(stopped.try_recv(), Ok(CaptureSessionStop::Handoff(r)) if r == destination));
    let contenders = publication(vec![
        bound_plan("unit:00000002", route()),
        bound_plan("unit:00000003", destination),
    ]);
    manager.reconcile(&contenders).await;
    assert_eq!(
        manager.state.slots.len(),
        1,
        "neither route is free before Done"
    );
    let (_tx, plans) = watch::channel(contenders.clone());
    let requests = manager.channels.access.receiver_access.subscribe_requests();
    manager.state.handle_session_event(
        SessionEvent::Done(SessionDone {
            physical_key: key,
            session: session_id(1),
            pending_restore: None,
        }),
        true,
        &requests,
        &plans,
    );
    manager.reconcile(&contenders).await;
    assert_eq!(
        manager.state.slots.len(),
        2,
        "completion releases both reservations"
    );
}

#[tokio::test]
async fn an_expired_cooldown_cannot_spin_while_another_key_owns_the_route() {
    let mut manager = Manager::new();
    let original = plan();
    let key = original.target.physical_key.clone();
    manager.state.slots.insert(
        key.clone(),
        GestureSlot::running(live_session_from_plan(1, original.clone())),
    );
    let both = publication(vec![original, bound_plan("unit:00000002", route())]);
    let (_tx, plans) = watch::channel(both.clone());
    let requests = manager.channels.access.receiver_access.subscribe_requests();
    manager.state.handle_session_event(
        SessionEvent::Done(SessionDone {
            physical_key: key.clone(),
            session: session_id(1),
            pending_restore: None,
        }),
        true,
        &requests,
        &plans,
    );
    let deadline = next_deadline(
        &ReceiverRequestState::default(),
        true,
        &manager.state.slots,
        &both,
    )
    .unwrap();
    manager.reconcile(&both).await;
    tokio::time::sleep_until(deadline).await;
    manager.reconcile(&both).await;
    assert!(
        next_deadline(
            &ReceiverRequestState::default(),
            true,
            &manager.state.slots,
            &both,
        )
        .is_none(),
        "route completion, not an expired cooldown, must wake the manager"
    );
}

#[tokio::test]
async fn a_stalled_restore_does_not_stop_another_mouse() {
    let mut manager = Manager::new();
    let native = manager.stall_pending_restore().await;
    let empty = publication(Vec::new());
    let contender = bound_plan("serial:successor", route());
    manager
        .reconcile(&publication(vec![contender.clone()]))
        .await;
    assert!(
        !manager
            .state
            .slots
            .contains_key(&contender.target.physical_key)
    );
    assert!(
        next_deadline(
            &ReceiverRequestState::default(),
            true,
            &manager.state.slots,
            &empty,
        )
        .is_none()
    );
    let other_route = DeviceRoute::Bolt {
        receiver_uid: "healthy".into(),
        slot: 2,
    };
    let other_armed = Arc::new(tokio::sync::Notify::new());
    let observed = other_armed.clone();
    publish_scripted_channel(
        &manager.channels.access.registry,
        "healthy",
        other_route.clone(),
        move |request| {
            if request[2] == 2 && request[3] >> 4 == 3 && request[6] & 1 != 0 {
                observed.notify_one();
            }
            Some(middle_button_mouse(request))
        },
    )
    .await;
    let mut other = bound_plan("unit:00000002", other_route.clone());
    manager.reconcile(&publication(vec![other.clone()])).await;
    tokio::time::timeout(Duration::from_secs(2), other_armed.notified())
        .await
        .unwrap();
    other
        .dispatch
        .bindings
        .insert(ButtonId::MiddleClick, Binding::Single(Action::Paste));
    manager.reconcile(&publication(vec![other.clone()])).await;
    assert_eq!(
        manager.state.slots[&other.target.physical_key]
            .session()
            .unwrap()
            .dispatch()
            .bindings
            .get(&ButtonId::MiddleClick),
        Some(&Binding::Single(Action::Paste))
    );
    manager.reconcile(&empty).await;
    manager.done(&empty).await;
    assert!(
        manager
            .state
            .slots
            .get(&other.target.physical_key)
            .and_then(GestureSlot::session)
            .is_none()
    );
    native.release();
    manager.done(&empty).await;
}

#[tokio::test]
async fn a_stalled_restore_keeps_only_its_routes_leased() {
    use crate::receiver_access::ExclusiveAccessReason;

    let mut manager = Manager::new();
    let native = manager.stall_pending_restore().await;
    let access = manager.channels.access.receiver_access.clone();
    let healthy = tokio::time::timeout(
        Duration::from_secs(1),
        access.acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![
            DeviceRoute::Bolt {
                receiver_uid: "healthy".into(),
                slot: 2,
            },
        ])),
    )
    .await
    .unwrap();
    drop(healthy);
    assert!(
        tokio::time::timeout(
            Duration::from_millis(50),
            access.acquire_exclusive(ExclusiveAccessReason::Pairing)
        )
        .await
        .is_err(),
        "a native writer must retain its shared lease"
    );
    assert!(
        tokio::time::timeout(
            Duration::from_millis(50),
            access.acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![route()]))
        )
        .await
        .is_err(),
        "a covered host transition must not overtake a native writer"
    );
    native.release();
    manager.done(&publication(Vec::new())).await;
    let lease = tokio::time::timeout(
        Duration::from_secs(1),
        access.acquire_exclusive(ExclusiveAccessReason::Pairing),
    )
    .await
    .unwrap();
    drop(lease);
}
