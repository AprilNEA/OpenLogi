use std::path::PathBuf;
use std::time::Duration;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use openlogi_agent_core::watchers::shutdown::StopOutcome;
use tokio::sync::oneshot;
use tracing::{info, warn};

use crate::startup::HidppWatcherHandles;

const STOP_TIMEOUT: Duration = Duration::from_secs(3);

pub(super) struct Replacement {
    pub(super) path: PathBuf,
    pub(super) retry: oneshot::Sender<()>,
}

pub(super) enum WatcherFleet {
    Inactive,
    Running(HidppWatcherHandles),
    Replacing {
        request: Replacement,
        teardown: BoxFuture<'static, StopOutcome>,
    },
}

impl WatcherFleet {
    /// Does not block the lifecycle's other event sources.
    pub(super) fn begin_replacement(&mut self, request: Replacement) {
        match std::mem::replace(self, Self::Inactive) {
            Self::Running(handles) => {
                info!(path = %request.path.display(), "executable changed — draining HID++ sessions before replacement");
                *self = Self::Replacing {
                    request,
                    teardown: handles.stop_and_wait().boxed(),
                };
            }
            state => {
                // The binary watcher normally has only one outstanding
                // request. Do not discard an existing drain if one overlaps.
                *self = state;
                let _ = request.retry.send(());
            }
        }
    }

    /// Losing a select race drops only this borrow, not the managers' completion
    /// receivers.
    pub(super) async fn replacement_ready(&mut self) -> (Replacement, StopOutcome) {
        let Self::Replacing { teardown, .. } = self else {
            return std::future::pending().await;
        };
        let stopped = teardown.await;
        match std::mem::replace(self, Self::Inactive) {
            Self::Replacing { request, .. } => (request, stopped),
            _ => unreachable!("exclusive borrow preserves the replacement until completion"),
        }
    }

    /// Does not wait indefinitely for disconnected hardware. Never use this for
    /// replacement.
    pub(super) async fn stop_for_exit(self) {
        let teardown = match self {
            Self::Inactive => return,
            Self::Running(handles) => handles.stop_and_wait().boxed(),
            Self::Replacing { teardown, .. } => teardown,
        };
        if tokio::time::timeout(STOP_TIMEOUT, teardown).await.is_err() {
            warn!(timeout = ?STOP_TIMEOUT, "watcher teardown exceeded the process-exit deadline");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shutdown::{ShutdownRequest, request_channel};

    fn replacing() -> (
        WatcherFleet,
        oneshot::Sender<StopOutcome>,
        oneshot::Receiver<()>,
    ) {
        let (completed, completion) = oneshot::channel();
        let (retry, retried) = oneshot::channel();
        let fleet = WatcherFleet::Replacing {
            request: Replacement {
                path: PathBuf::from("replacement-agent"),
                retry,
            },
            teardown: async move { completion.await.expect("test controls completion") }.boxed(),
        };
        (fleet, completed, retried)
    }

    #[test]
    fn a_handoff_that_waits_for_a_held_key_leaves_room_to_restore_before_exit() {
        // A quit cannot cut the wait short, so the restore after it needs the
        // rest of the exit deadline.
        assert!(
            openlogi_hid::HELD_KEY_RELEASE_TIMEOUT * 2 <= STOP_TIMEOUT,
            "the held-key wait takes at most half of the exit deadline"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn pending_replacement_keeps_accepting_exit_requests_and_bounds_the_same_drain() {
        let (mut fleet, completed, _retried) = replacing();
        let (requests, mut incoming) = request_channel();
        let quit = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await;
            requests.send(ShutdownRequest::Uninstalled).unwrap();
        });

        tokio::select! {
            _ = fleet.replacement_ready() => panic!("replacement cannot proceed without teardown"),
            request = incoming.recv() => assert!(matches!(request, Some(ShutdownRequest::Uninstalled))),
        }
        quit.await.unwrap();
        assert!(
            !completed.is_closed(),
            "accepting Quit must retain the existing cleanup"
        );

        let started = tokio::time::Instant::now();
        fleet.stop_for_exit().await;
        assert_eq!(started.elapsed(), STOP_TIMEOUT);
        assert!(
            completed.is_closed(),
            "terminal timeout may abandon completion before exit"
        );
    }

    #[tokio::test]
    async fn losing_select_polls_retains_completion_and_its_failure_status() {
        for stopped in [
            StopOutcome::Unclean,
            StopOutcome::CompletionLost,
            StopOutcome::Stopped,
        ] {
            let (mut fleet, completed, mut retried) = replacing();
            for _ in 0..3 {
                assert!(fleet.replacement_ready().now_or_never().is_none());
            }
            completed.send(stopped).unwrap();
            let (request, actual) = fleet.replacement_ready().await;
            assert_eq!(actual, stopped);
            assert_eq!(request.path, PathBuf::from("replacement-agent"));
            assert!(matches!(fleet, WatcherFleet::Inactive));
            assert!(matches!(
                retried.try_recv(),
                Err(oneshot::error::TryRecvError::Empty)
            ));
            request.retry.send(()).unwrap();
            retried.await.unwrap();
        }
    }

    #[tokio::test(start_paused = true)]
    async fn terminal_exit_accepts_existing_cleanup_before_its_deadline() {
        let (fleet, completed, _retried) = replacing();
        let started = tokio::time::Instant::now();
        let completion = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(1200)).await;
            completed.send(StopOutcome::Stopped).unwrap();
        });
        fleet.stop_for_exit().await;
        completion.await.unwrap();
        assert_eq!(started.elapsed(), Duration::from_millis(1200));
    }

    #[expect(
        clippy::too_many_lines,
        reason = "the exit regression includes real inventory publication, watcher startup and a stalled native restore"
    )]
    #[tokio::test]
    async fn terminal_exit_bounds_a_real_gesture_watchers_stalled_restore() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        use openlogi_agent_core::observable::ObservableState;
        use openlogi_agent_core::orchestrator::Orchestrator;
        use openlogi_agent_core::receiver_access::ExclusiveAccessReason;
        use openlogi_agent_core::runtime::ActionRuntime;
        use openlogi_agent_core::runtime::scroll::ScrollRuntime;
        use openlogi_agent_core::watchers::gesture::{self, GestureOutputs};
        use openlogi_agent_core::watchers::inventory::{InventoryRefreshKind, InventorySnapshot};
        use openlogi_core::device::{
            Capabilities, DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports,
            PairedDevice, ReceiverInfo,
        };
        use openlogi_device::test_support::publish_scripted_channel;
        use openlogi_fixture::RequestMatch;

        let mut orchestrator = Orchestrator::new(
            openlogi_core::config::Config::default(),
            Arc::new(ObservableState::new("test".into())),
        );
        let shared = orchestrator.shared();
        let route = openlogi_device::DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb023,
        };
        let armed = Arc::new(tokio::sync::Notify::new());
        let observed = armed.clone();
        let refused = AtomicBool::new(false);
        let (_, wire) = publish_scripted_channel(
            &shared.channel_registry,
            "exit-mouse",
            route,
            move |request| {
                let mut response = vec![0; 20];
                response[0] = 0x11;
                response[1..4].copy_from_slice(&request[1..4]);
                match (request[2], request[3] >> 4) {
                    (0, 1) => {
                        response[4] = 4;
                        response[6] = request[6];
                    }
                    (0, 0) if request[4..6] == [0x1b, 0x04] => response[4] = 2,
                    (2, 0) => response[4] = 1,
                    (2, 1) => {
                        response[4..6].copy_from_slice(&[0, 0xc3]);
                        response[8] = 0x20;
                        response[12] = 1;
                    }
                    (2, 2) => response[4..6].copy_from_slice(&request[4..6]),
                    (2, 3) => {
                        if request[6] & 1 != 0 {
                            observed.notify_one();
                        } else if !refused.swap(true, Ordering::SeqCst) {
                            return Some(vec![0x10, request[1], 0xff, 2, request[3], 8, 0]);
                        }
                        return Some(request.to_vec());
                    }
                    _ => {}
                }
                Some(response)
            },
        )
        .await;
        orchestrator.refresh_inventory(
            InventorySnapshot {
                inventories: vec![DeviceInventory {
                    receiver: ReceiverInfo {
                        name: "exit-mouse".into(),
                        vendor_id: 0x046d,
                        product_id: 0xb023,
                        unique_id: None,
                    },
                    paired: vec![PairedDevice {
                        slot: openlogi_device::DIRECT_DEVICE_INDEX,
                        codename: None,
                        wpid: None,
                        kind: DeviceKind::Mouse,
                        online: true,
                        battery: None,
                        model_info: Some(DeviceModelInfo {
                            entity_count: 1,
                            serial_number: None,
                            unit_id: [1, 2, 3, 4].into(),
                            transports: DeviceTransports::default(),
                            model_ids: [0xb023, 0, 0],
                            extended_model_id: 0,
                        }),
                        capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Mouse)),
                        settings_revision: 0,
                        hidpp10: false,
                    }],
                }],
                standalone: Vec::new(),
                hid_open_failures: false,
            },
            InventoryRefreshKind::Observed,
        );
        let (ring, _ring_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut actions =
            ActionRuntime::new(Arc::default(), Arc::default(), shared.device_access(), ring)
                .unwrap();
        let mut scroll = ScrollRuntime::spawn(shared.scroll_preferences.clone()).unwrap();
        let watcher = gesture::spawn(
            &shared.capture_plans,
            shared.device_access(),
            GestureOutputs::new(
                actions.dispatcher(),
                scroll.input(),
                shared.hook_maps.clone(),
            ),
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(2), armed.notified())
                .await
                .is_ok(),
            "plans: {:?}; reports: {:?}",
            shared.capture_plans.borrow(),
            wire.written_reports()
        );
        let mut request = [0; 20];
        request[..7].copy_from_slice(&[0x11, 0xff, 2, 0x30, 0, 0xc3, 0x22]);
        let native = wire.hold_next_write_completion(RequestMatch::Hidpp20, &request);
        let (retry, _retried) = oneshot::channel();
        let fleet = WatcherFleet::Replacing {
            request: Replacement {
                path: PathBuf::from("replacement-agent"),
                retry,
            },
            teardown: async move { watcher.stop_and_wait("gesture").await }.boxed(),
        };
        let started = tokio::time::Instant::now();
        let exit = tokio::spawn(fleet.stop_for_exit());
        tokio::time::timeout(Duration::from_secs(2), native.write_accepted())
            .await
            .unwrap();
        assert!(
            !exit.is_finished(),
            "the watcher must not falsely acknowledge a live native writer"
        );
        tokio::time::timeout(STOP_TIMEOUT + Duration::from_secs(1), exit)
            .await
            .unwrap()
            .unwrap();
        assert!(started.elapsed() >= STOP_TIMEOUT);
        native.release();
        let lease = tokio::time::timeout(
            Duration::from_secs(2),
            shared
                .receiver_access
                .acquire_exclusive(ExclusiveAccessReason::Pairing),
        )
        .await
        .unwrap();
        drop(lease);
        scroll.shutdown();
        actions.shutdown();
    }
}
