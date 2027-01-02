use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus, DeviceKind, LockKey};
use openlogi_ipc::testing::in_memory_agent;
use openlogi_ipc::{
    AgentRequest, AgentResponse, BacklightDisplay, BacklightObservation, LockKeyChange, Notice,
    NoticeKind, RingObservation,
};

use super::*;

#[test]
fn the_first_failed_attempt_only_arms_the_give_up_clock() {
    let mut phase = ConnectionPhase::default();
    let now = Instant::now();
    assert!(!phase.connect_failed(now));
    assert!(matches!(
        phase,
        ConnectionPhase::Reconnecting {
            unreachable_since: Some(armed)
        } if armed == now
    ));
}

#[test]
fn an_agent_that_stays_away_past_the_deadline_ends_the_overlay() {
    let start = Instant::now();
    let mut phase = ConnectionPhase::default();
    assert!(!phase.connect_failed(start));
    assert!(!phase.connect_failed(start + GIVE_UP_AFTER / 2));
    assert!(phase.connect_failed(start + GIVE_UP_AFTER));
}

#[test]
fn an_agent_that_keeps_coming_back_never_accumulates_its_way_to_an_exit() {
    let start = Instant::now();
    let mut phase = ConnectionPhase::default();
    // Each round the agent is gone for half the deadline, then answers —
    // which moves the clock out of the reconnecting phase. Five rounds is
    // two and a half deadlines in total, so a version that kept the clock
    // across transitions would have exited by the third.
    for round in 1..=5 {
        let gone = start + (GIVE_UP_AFTER / 2) * round;
        assert!(
            !phase.connect_failed(gone),
            "a reachable agent must not inherit the previous outage's clock"
        );
        phase.connected(u64::from(round));
        phase.disconnected();
    }
}

#[test]
fn activation_takes_priority_over_queued_hover_updates() {
    let hover = OverlayCommand::Hover {
        session_id: ActionRingSessionId::new(1),
        slot: Some(ActionRingSlot::Top),
    };
    let activation = OverlayCommand::Activate {
        session_id: ActionRingSessionId::new(1),
        slot: ActionRingSlot::Right,
    };
    assert!(matches!(
        coalesce_command(hover, activation),
        OverlayCommand::Activate {
            slot: ActionRingSlot::Right,
            ..
        }
    ));
    assert!(matches!(
        coalesce_command(activation, hover),
        OverlayCommand::Activate { .. }
    ));
}

/// Swallowing the new ring's first hover would lose it entirely for as long as
/// the pointer stays put: no hover buzz, and the agent believing nothing is
/// hovered.
#[test]
fn a_new_sessions_hover_survives_the_previous_sessions_dismissal() {
    let closing = OverlayCommand::Cancel {
        session_id: ActionRingSessionId::new(1),
    };
    let hover = OverlayCommand::Hover {
        session_id: ActionRingSessionId::new(2),
        slot: Some(ActionRingSlot::Top),
    };

    assert!(matches!(
        coalesce_command(closing, hover),
        OverlayCommand::Hover { session_id, .. } if session_id == ActionRingSessionId::new(2)
    ));
}

#[tokio::test]
async fn newer_activation_supersedes_a_stale_retry_immediately() {
    let stale = OverlayCommand::Cancel {
        session_id: ActionRingSessionId::new(1),
    };
    let replacement = OverlayCommand::Activate {
        session_id: ActionRingSessionId::new(2),
        slot: ActionRingSlot::Right,
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    tx.send(replacement).unwrap();

    let (pending, _) = tokio::time::timeout(
        Duration::from_millis(20),
        wait_for_retry(&mut rx, stale, Some(Instant::now() + DISPLAY_LIFETIME)),
    )
    .await
    .expect("queued replacement should interrupt the retry delay")
    .expect("replacement command should remain pending");

    assert_eq!(pending, replacement);
}

#[tokio::test]
async fn newer_activation_supersedes_a_stalled_terminal_request() {
    let stale = OverlayCommand::Cancel {
        session_id: ActionRingSessionId::new(1),
    };
    let replacement = OverlayCommand::Activate {
        session_id: ActionRingSessionId::new(2),
        slot: ActionRingSlot::Right,
    };
    let stale_started = std::sync::Arc::new(tokio::sync::Notify::new());
    let replacement_sent = std::sync::Arc::new(tokio::sync::Notify::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let worker = tokio::spawn({
        let stale_started = std::sync::Arc::clone(&stale_started);
        let replacement_sent = std::sync::Arc::clone(&replacement_sent);
        async move {
            send_commands_with(
                &mut rx,
                |_| Box::pin(async { Some((1, ())) }),
                |_| {},
                move |(), command| {
                    let stale_started = std::sync::Arc::clone(&stale_started);
                    let replacement_sent = std::sync::Arc::clone(&replacement_sent);
                    Box::pin(async move {
                        if command == stale {
                            stale_started.notify_one();
                            std::future::pending().await
                        } else {
                            replacement_sent.notify_one();
                            true
                        }
                    })
                },
            )
            .await;
        }
    });

    tx.send(stale).unwrap();
    tokio::time::timeout(Duration::from_millis(100), stale_started.notified())
        .await
        .expect("stale request should start");
    tx.send(replacement).unwrap();
    tokio::time::timeout(Duration::from_millis(100), replacement_sent.notified())
        .await
        .expect("replacement should cancel the stalled request");
    drop(tx);
    tokio::time::timeout(Duration::from_millis(100), worker)
        .await
        .expect("command worker should stop")
        .expect("command worker should not panic");
}

#[tokio::test]
async fn stalled_hover_stops_when_the_command_channel_closes() {
    let hover = OverlayCommand::Hover {
        session_id: ActionRingSessionId::new(1),
        slot: Some(ActionRingSlot::Top),
    };
    let request_started = std::sync::Arc::new(tokio::sync::Notify::new());
    let (tx, mut rx) = mpsc::unbounded_channel();
    let worker = tokio::spawn({
        let request_started = std::sync::Arc::clone(&request_started);
        async move {
            send_commands_with(
                &mut rx,
                |_| Box::pin(async { Some((1, ())) }),
                |_| {},
                move |(), _| {
                    let request_started = std::sync::Arc::clone(&request_started);
                    Box::pin(async move {
                        request_started.notify_one();
                        std::future::pending().await
                    })
                },
            )
            .await;
        }
    });

    tx.send(hover).unwrap();
    tokio::time::timeout(Duration::from_millis(100), request_started.notified())
        .await
        .expect("hover request should start");
    drop(tx);
    tokio::time::timeout(Duration::from_millis(100), worker)
        .await
        .expect("closing the channel should stop the command worker")
        .expect("command worker should not panic");
}

#[test]
fn only_terminal_commands_are_retryable() {
    let hover = OverlayCommand::Hover {
        session_id: ActionRingSessionId::new(1),
        slot: Some(ActionRingSlot::Top),
    };
    let activation = OverlayCommand::Activate {
        session_id: ActionRingSessionId::new(1),
        slot: ActionRingSlot::Top,
    };
    let cancellation = OverlayCommand::Cancel {
        session_id: ActionRingSessionId::new(1),
    };
    assert!(!hover.is_terminal());
    assert!(activation.is_terminal());
    assert!(cancellation.is_terminal());
}

#[test]
fn terminal_retries_last_only_until_the_session_deadline() {
    assert!(retry_before(Some(Instant::now() + Duration::from_secs(1))));
    let past = Instant::now()
        .checked_sub(Duration::from_secs(1))
        .unwrap_or_else(Instant::now);
    assert!(!retry_before(Some(past)));
    assert!(!retry_before(None));
}

#[test]
fn losing_the_agent_hides_the_backlight_indicator() {
    let lost = BACKLIGHT
        .lost
        .expect("the agent hides the indicator, so losing the agent must too");
    assert_eq!(lost().display, BacklightDisplay::Hidden);
}

fn low_battery_notice() -> NoticeObservation {
    NoticeObservation {
        generation: 1,
        notices: vec![Notice {
            id: 1,
            kind: NoticeKind::LowBattery {
                name: None,
                kind: DeviceKind::Mouse,
                battery: BatteryInfo {
                    percentage: Some(15),
                    level: BatteryLevel::Low,
                    status: BatteryStatus::Discharging,
                },
            },
        }],
        language: None,
    }
}

#[tokio::test(start_paused = true)]
async fn losing_the_agent_clears_the_notices_it_was_showing() {
    // The agent ends its notices on its own timer, so once it is gone nothing
    // else would ever take its card off the screen.
    let (hang_up, agent_gone) = tokio::sync::oneshot::channel::<()>();
    let agent = in_memory_agent(
        |request| {
            Box::pin(async move {
                let AgentRequest::ObserveNotices { since } = request else {
                    panic!("the notice loop sent an unexpected request: {request:?}");
                };
                if since != 0 {
                    // Hold the poll open, as a quiet agent does.
                    return std::future::pending().await;
                }
                Ok(AgentResponse::ObserveNotices(low_battery_notice()))
            })
        },
        async move {
            let _ = agent_gone.await;
        },
    );
    // The first attempt reaches the agent; no replacement ever answers.
    let mut agents = Some(agent);
    let connect = move || {
        let agent = agents.take();
        async move {
            match agent {
                Some(agent) => Some(agent),
                None => std::future::pending().await,
            }
        }
    };
    let mut hang_up = Some(hang_up);
    let mut shown = Vec::new();
    let (link_tx, disconnect_rx, link) = shared_link();
    let running = async {
        tokio::join!(
            drive_connection(connect, link_tx, disconnect_rx, |because| {
                panic!("unexpected give-up: {because}")
            }),
            observe(link, NOTICES, |observed: NoticeObservation| {
                shown.push(observed.notices.len());
                if let Some(hang_up) = hang_up.take() {
                    let _ = hang_up.send(());
                }
                !observed.notices.is_empty()
            }),
        );
    };

    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("a lost agent's notices are cleared");
    assert_eq!(shown, [1, 0]);
}

#[tokio::test(start_paused = true)]
async fn losing_the_agent_hides_the_lock_key_indicator() {
    let caps_lock_on = LockKeyChange {
        key: LockKey::CapsLock,
        engaged: true,
    };
    let (hang_up, agent_gone) = tokio::sync::oneshot::channel::<()>();
    let agent = in_memory_agent(
        move |request| {
            Box::pin(async move {
                let AgentRequest::ObserveLockKeys { since } = request else {
                    panic!("the lock-key loop sent an unexpected request: {request:?}");
                };
                if since != 0 {
                    return std::future::pending().await;
                }
                Ok(AgentResponse::ObserveLockKeys(LockKeyObservation {
                    generation: 1,
                    shown: Some(caps_lock_on),
                    language: None,
                }))
            })
        },
        async move {
            let _ = agent_gone.await;
        },
    );
    let mut agents = Some(agent);
    let connect = move || {
        let agent = agents.take();
        async move {
            match agent {
                Some(agent) => Some(agent),
                None => std::future::pending().await,
            }
        }
    };
    let mut hang_up = Some(hang_up);
    let mut shown = Vec::new();
    let (link_tx, disconnect_rx, link) = shared_link();
    let running = async {
        tokio::join!(
            drive_connection(connect, link_tx, disconnect_rx, |because| {
                panic!("unexpected give-up: {because}")
            }),
            observe(link, LOCK_KEYS, |observed: LockKeyObservation| {
                shown.push(observed.shown);
                if let Some(hang_up) = hang_up.take() {
                    let _ = hang_up.send(());
                }
                observed.shown.is_some()
            }),
        );
    };

    tokio::time::timeout(Duration::from_secs(5), running)
        .await
        .expect("a lost agent's indicator is hidden");
    assert_eq!(shown, [Some(caps_lock_on), None]);
}

fn multiplexed_test_agent(
    disconnect: tokio::sync::oneshot::Receiver<()>,
    activations: Arc<AtomicUsize>,
) -> AgentClient {
    in_memory_agent(
        move |request| {
            let activations = Arc::clone(&activations);
            Box::pin(async move {
                match request {
                    AgentRequest::ObserveActionRing { since: 0 } => {
                        Ok(AgentResponse::ObserveActionRing(RingObservation {
                            generation: 1,
                            invocation: None,
                        }))
                    }
                    AgentRequest::ObserveBacklight { since: 0 } => {
                        Ok(AgentResponse::ObserveBacklight(BacklightObservation {
                            generation: 1,
                            current_level: 3.into(),
                            levels: 7,
                            display: BacklightDisplay::Level,
                        }))
                    }
                    AgentRequest::ObserveNotices { since: 0 } => {
                        Ok(AgentResponse::ObserveNotices(low_battery_notice()))
                    }
                    AgentRequest::ObserveLockKeys { since: 0 } => {
                        Ok(AgentResponse::ObserveLockKeys(LockKeyObservation {
                            generation: 1,
                            shown: Some(LockKeyChange {
                                key: LockKey::CapsLock,
                                engaged: true,
                            }),
                            language: None,
                        }))
                    }
                    AgentRequest::ObserveActionRing { .. }
                    | AgentRequest::ObserveBacklight { .. }
                    | AgentRequest::ObserveNotices { .. }
                    | AgentRequest::ObserveLockKeys { .. } => std::future::pending().await,
                    AgentRequest::ActionRingActivate { .. } => {
                        activations.fetch_add(1, Ordering::AcqRel);
                        Ok(AgentResponse::ActionRingActivate(Ok(())))
                    }
                    other => panic!("unexpected overlay IPC request: {other:?}"),
                }
            })
        },
        async move {
            let _ = disconnect.await;
        },
    )
}

async fn recv_with_timeout<T>(rx: &mut mpsc::UnboundedReceiver<T>, what: &str) -> T {
    tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .unwrap_or_else(|_| panic!("{what} timed out"))
        .unwrap_or_else(|| panic!("{what} channel closed"))
}

async fn wait_for_activations(activations: &AtomicUsize, target: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while activations.load(Ordering::Acquire) < target {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("activation should reach the agent");
}

async fn assert_all_observers_delivered(
    ring_rx: &mut mpsc::UnboundedReceiver<RingObservation>,
    backlight_rx: &mut mpsc::UnboundedReceiver<BacklightObservation>,
    notice_rx: &mut mpsc::UnboundedReceiver<NoticeObservation>,
    lock_rx: &mut mpsc::UnboundedReceiver<LockKeyObservation>,
    stage: &str,
) {
    let _ = recv_with_timeout(ring_rx, &format!("ring {stage}")).await;
    assert_eq!(
        recv_with_timeout(backlight_rx, &format!("backlight {stage}"))
            .await
            .display,
        BacklightDisplay::Level
    );
    assert_eq!(
        recv_with_timeout(notice_rx, &format!("notice {stage}"))
            .await
            .notices
            .len(),
        1
    );
    assert!(
        recv_with_timeout(lock_rx, &format!("lock-key {stage}"))
            .await
            .shown
            .is_some()
    );
}

async fn assert_timed_overlays_cleared(
    backlight_rx: &mut mpsc::UnboundedReceiver<BacklightObservation>,
    notice_rx: &mut mpsc::UnboundedReceiver<NoticeObservation>,
    lock_rx: &mut mpsc::UnboundedReceiver<LockKeyObservation>,
) {
    assert_eq!(
        recv_with_timeout(backlight_rx, "backlight lost")
            .await
            .display,
        BacklightDisplay::Hidden
    );
    assert!(
        recv_with_timeout(notice_rx, "notice lost")
            .await
            .notices
            .is_empty()
    );
    assert!(
        recv_with_timeout(lock_rx, "lock-key lost")
            .await
            .shown
            .is_none()
    );
}

#[tokio::test]
async fn all_observers_and_commands_share_a_single_agent_connection() {
    let connect_calls = Arc::new(AtomicUsize::new(0));
    let activations = Arc::new(AtomicUsize::new(0));
    let (hang_up_first, first_gone) = tokio::sync::oneshot::channel();
    let (hang_up_second, second_gone) = tokio::sync::oneshot::channel();
    let mut queued_agents = std::collections::VecDeque::from([
        multiplexed_test_agent(first_gone, Arc::clone(&activations)),
        multiplexed_test_agent(second_gone, Arc::clone(&activations)),
    ]);
    let connect = {
        let connect_calls = Arc::clone(&connect_calls);
        move || {
            let next = queued_agents.pop_front();
            let connect_calls = Arc::clone(&connect_calls);
            async move {
                if let Some(client) = next {
                    connect_calls.fetch_add(1, Ordering::AcqRel);
                    Some(client)
                } else {
                    std::future::pending().await
                }
            }
        }
    };

    let (link_tx, disconnect_rx, link) = shared_link();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    let (ring_tx, mut ring_rx) = mpsc::unbounded_channel();
    let (backlight_tx, mut backlight_rx) = mpsc::unbounded_channel();
    let (notice_tx, mut notice_rx) = mpsc::unbounded_channel();
    let (lock_tx, mut lock_rx) = mpsc::unbounded_channel();

    let driver = tokio::spawn({
        let ring_link = link.clone();
        let backlight_link = link.clone();
        let notice_link = link.clone();
        let lock_link = link.clone();
        async move {
            tokio::join!(
                drive_connection(connect, link_tx, disconnect_rx, |because| {
                    panic!("unexpected give-up: {because}")
                }),
                observe(ring_link, RING, |r| ring_tx.send(r).is_ok()),
                observe(backlight_link, BACKLIGHT, |b| backlight_tx.send(b).is_ok()),
                observe(notice_link, NOTICES, |n| notice_tx.send(n).is_ok()),
                observe(lock_link, LOCK_KEYS, |l| lock_tx.send(l).is_ok()),
                send_commands(link, &mut cmd_rx),
            );
        }
    });

    assert_all_observers_delivered(
        &mut ring_rx,
        &mut backlight_rx,
        &mut notice_rx,
        &mut lock_rx,
        "initial",
    )
    .await;

    cmd_tx
        .send(OverlayCommand::Activate {
            session_id: ActionRingSessionId::new(1),
            slot: ActionRingSlot::Top,
        })
        .unwrap();
    wait_for_activations(&activations, 1).await;
    assert_eq!(
        connect_calls.load(Ordering::Acquire),
        1,
        "all 4 observers and the command sender must share 1 connection"
    );

    let _ = hang_up_first.send(());
    assert_timed_overlays_cleared(&mut backlight_rx, &mut notice_rx, &mut lock_rx).await;

    assert_all_observers_delivered(
        &mut ring_rx,
        &mut backlight_rx,
        &mut notice_rx,
        &mut lock_rx,
        "reconnect",
    )
    .await;

    cmd_tx
        .send(OverlayCommand::Activate {
            session_id: ActionRingSessionId::new(2),
            slot: ActionRingSlot::Right,
        })
        .unwrap();
    wait_for_activations(&activations, 2).await;
    assert_eq!(
        connect_calls.load(Ordering::Acquire),
        2,
        "reconnect must open exactly 1 replacement connection for all 5 consumers"
    );

    driver.abort();
    let _ = hang_up_second.send(());
}

#[tokio::test]
async fn shared_connection_driver_exits_once_all_consumers_drop() {
    let (link_tx, disconnect_rx, link) = shared_link();
    let driver = tokio::spawn(drive_connection(
        std::future::pending::<Option<AgentClient>>,
        link_tx,
        disconnect_rx,
        |because| panic!("unexpected give-up: {because}"),
    ));

    drop(link);
    tokio::time::timeout(Duration::from_secs(1), driver)
        .await
        .expect("driver should stop once all SharedLink handles drop")
        .expect("driver must not panic");
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn microphone_observer_follows_external_changes_and_hides_on_disconnect() {
    tokio::time::timeout(Duration::from_secs(5), async {
        use openlogi_core::config::{MicrophoneIndicatorAppearance, MicrophoneIndicatorPosition};
        use openlogi_ipc::MicrophoneMuteState;
        let initial = MicrophoneIndicatorObservation {
            state: MicrophoneMuteState::Unmuted,
            ..Default::default()
        };
        let (status_tx, status_rx) = watch::channel(initial.clone());
        let (waiting_tx, mut waiting_rx) = mpsc::unbounded_channel();
        let agent = in_memory_agent(
            move |request| {
                let mut status = status_rx.clone();
                let waiting = waiting_tx.clone();
                Box::pin(async move {
                    let AgentRequest::MicrophoneIndicator { previous } = request else {
                        panic!("unexpected microphone request: {request:?}");
                    };
                    let current = status.borrow_and_update().clone();
                    if previous == current {
                        let _ = waiting.send(());
                        status.changed().await.expect("status remains available");
                    }
                    let current = status.borrow_and_update().clone();
                    Ok(AgentResponse::MicrophoneIndicator(current))
                })
            },
            std::future::pending(),
        );
        let (link_tx, _disconnect_rx, link) = shared_link();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let task = tokio::spawn(observe_microphone(link, tx));
        link_tx.send_replace(Some(LiveConnection {
            id: 1,
            client: agent,
        }));
        assert_eq!(rx.recv().await, Some(initial.clone()));
        waiting_rx
            .recv()
            .await
            .expect("next observation is pending");
        let muted = MicrophoneIndicatorObservation {
            state: MicrophoneMuteState::Muted,
            ..initial.clone()
        };
        status_tx.send_replace(muted.clone());
        assert_eq!(rx.recv().await, Some(muted.clone()));
        waiting_rx
            .recv()
            .await
            .expect("next observation is pending");
        let changed = MicrophoneIndicatorObservation {
            appearance: MicrophoneIndicatorAppearance {
                show_text: false,
                position: MicrophoneIndicatorPosition::BottomCenter,
            },
            ..muted
        };
        status_tx.send_replace(changed.clone());
        assert_eq!(rx.recv().await, Some(changed));
        waiting_rx
            .recv()
            .await
            .expect("next observation is pending");
        status_tx.send_replace(MicrophoneIndicatorObservation::default());
        assert_eq!(
            rx.recv().await,
            Some(MicrophoneIndicatorObservation::default())
        );
        link_tx.send_replace(None);
        assert_eq!(
            rx.recv().await,
            Some(MicrophoneIndicatorObservation::default())
        );
        task.abort();
    })
    .await
    .expect("microphone observer scenario must complete");
}
