//! Replay-backed vertical coverage for the agent hardware boundary.

use std::sync::Arc;
use std::time::Duration;

use openlogi_core::config::Config;
use openlogi_core::device::DeviceInventory;
use openlogi_fixture::{
    CassetteExchange, FIXTURE_SCHEMA_VERSION, HidCassette, ReportSupport, RequestMatch,
};
use openlogi_hid::backend::HotplugEvent;
use openlogi_hid::replay::{
    ChannelConnection, NodePresence, OpenOutcome, RawWriterAvailability, ReplayBackend,
    ReplayChannel, ReplayNode, ReplayTopology,
};
use openlogi_hid::{
    ChannelRegistry, DeviceRoute, Dpi, HidppOperation, NodeId, NodeInfo, device_io_channel,
    get_dpi_info_on,
};

use crate::hardware::HardwareContext;
use crate::observable::ObservableState;
use crate::orchestrator::Orchestrator;

use super::{InventoryEvent, InventoryWatcher, spawn_with_hardware};

fn empty_worker(
    registry: ChannelRegistry,
) -> (
    super::InventoryWorker,
    tokio::sync::mpsc::UnboundedReceiver<InventoryEvent>,
    openlogi_hid::DeviceIoSignal,
) {
    use super::schedule::{Schedule, WakeDetector};
    use std::time::{Instant, SystemTime};

    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![],
                channels: vec![],
            },
            vec![],
        )
        .expect("empty replay topology"),
    );
    let (signal, device_io) = device_io_channel();
    let hardware = HardwareContext::injected(backend.clone(), device_io.clone());
    let (events, published) = tokio::sync::mpsc::unbounded_channel();
    let (_refresh, refresh_requests) = tokio::sync::mpsc::channel(1);
    let (_rescan, rescans) = tokio::sync::mpsc::channel(1);
    let (_notifier, hid_events) = openlogi_hid::inventory::events::event_channel();
    let start = Instant::now();
    let worker = super::InventoryWorker {
        events,
        refresh_requests,
        rescans,
        enumerator: hardware.enumerator().with_registry(registry),
        hardware,
        state: super::WatchState::default(),
        hotplug: None,
        hid_events,
        schedule: Schedule::new(start),
        wake_detector: WakeDetector::new(SystemTime::now(), start),
        device_io,
        refresh_open: true,
        rescans_open: true,
    };
    (worker, published, signal)
}

#[tokio::test]
async fn failed_capture_wakes_request_one_settings_replay_before_the_snapshot() {
    let registry = ChannelRegistry::default();
    let (mut worker, mut published, _signal) = empty_worker(registry.clone());
    registry.report_failed_wake();
    registry.report_failed_wake();
    let trigger = tokio::time::timeout(Duration::from_secs(1), worker.next_trigger())
        .await
        .expect("a capture failure wakes inventory");
    assert!(worker.settle_trigger(trigger).await);
    assert!(worker.reconcile(trigger).await);
    assert!(matches!(
        drain(&mut published).as_slice(),
        [InventoryEvent::DeviceWake, InventoryEvent::Snapshot { .. }]
    ));
    tokio::time::timeout(Duration::from_millis(20), worker.next_trigger())
        .await
        .expect_err("duplicate reports must coalesce");
}

#[tokio::test]
async fn failed_confirmation_and_repairs_keep_delayed_work_until_recovery() {
    use super::schedule::{DeadlinePurpose, ReconcileTrigger};
    use std::time::Instant;

    async fn fail(worker: &mut super::InventoryWorker, trigger: ReconcileTrigger) {
        assert!(
            worker
                .complete_enumeration(
                    trigger,
                    Err(openlogi_hid::InventoryError::Hid(
                        openlogi_hid::BackendError::Disconnected
                    )),
                    Instant::now()
                )
                .await
        );
    }

    let (mut worker, mut published, _signal) = empty_worker(ChannelRegistry::default());
    let start = Instant::now();
    assert!(worker.reconcile(ReconcileTrigger::Initial).await);
    assert!(matches!(
        published.try_recv().unwrap(),
        InventoryEvent::Snapshot { .. }
    ));
    worker.schedule.request_settings_confirmation(start);
    fail(&mut worker, ReconcileTrigger::SettingsConfirmation).await;
    assert!(
        published.is_empty(),
        "keep the previous inventory after enumeration failure"
    );
    assert_eq!(
        worker.schedule.next_deadline().1,
        DeadlinePurpose::SettingsConfirmation,
        "failure must not consume the only confirmation request"
    );

    // Drive actual scans without sleeping; the scheduler's logical-time tests
    // below cover timer selection and cadence independently of backend I/O.
    fail(&mut worker, ReconcileTrigger::RepairRetry).await;
    for _ in 0..12 {
        let trigger = match worker.schedule.next_deadline().1 {
            DeadlinePurpose::SettingsConfirmation => ReconcileTrigger::SettingsConfirmation,
            DeadlinePurpose::RepairRetry => ReconcileTrigger::RepairRetry,
            DeadlinePurpose::RecoveryScan => break,
        };
        let before = Instant::now();
        fail(&mut worker, trigger).await;
        assert!(
            worker.schedule.next_deadline().0 > before,
            "a failed pass must never leave an immediately due deadline"
        );
    }
    assert_eq!(
        worker.schedule.next_deadline().1,
        DeadlinePurpose::RecoveryScan
    );
    assert!(published.is_empty());

    assert!(worker.reconcile(ReconcileTrigger::RecoveryScan).await);
    assert!(
        matches!(
            published.try_recv().unwrap(),
            InventoryEvent::Snapshot {
                confirms_volatile_settings: true,
                ..
            }
        ),
        "low-frequency recovery must deliver the still-pending confirmation"
    );
}

/// Start at the decoded event boundary, then use the production queue, settle
/// drain, failed-scan completion, successful replay enumeration and the same
/// consumer the running agent calls. Route/online state never changes.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one vertical regression keeps queue, failure, publication and recovery assertions together"
)]
async fn receiver_reconnect_survives_failed_scan_to_refresh() {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        use super::ReapplyReason;
        use super::schedule::{ReconcileTrigger, Schedule, WakeDetector};
        use openlogi_device::test_support::notify_inventory_event;
        use openlogi_hid::inventory::events::HidppEventSource;
        use std::time::{Instant, SystemTime};

        for reconnect_during_settle in [false, true] {
            let node = NodeId::from("reconnect-recovery-mouse".to_string());
            let backend = Arc::new(
                ReplayBackend::new(
                    direct_topology(node),
                    vec![HidCassette {
                        schema_version: FIXTURE_SCHEMA_VERSION,
                        name: "unchanged device across receiver reconnect".to_string(),
                        channel: CHANNEL.to_string(),
                        report_support: ReportSupport::ShortAndLong,
                        exchanges: identified_probe_exchanges(),
                    }],
                )
                .unwrap(),
            );
            let (_signal, device_io) = device_io_channel();
            let hardware = HardwareContext::injected(backend.clone(), device_io.clone());
            let observable = Arc::new(ObservableState::new("test".to_string()));
            let mut orchestrator =
                Orchestrator::with_hardware(Config::default(), observable, hardware.clone());
            let (events, mut published) = tokio::sync::mpsc::unbounded_channel();
            let (sender, refresh_requests) = tokio::sync::mpsc::channel(1);
            let (rescan, rescans) = tokio::sync::mpsc::channel(1);
            let refresh = super::InventoryRefresh { sender, rescan };
            let (notifier, hid_events) = openlogi_hid::inventory::events::event_channel();
            let start = Instant::now();
            let mut worker = super::InventoryWorker {
                events,
                refresh_requests,
                rescans,
                enumerator: hardware.enumerator().with_event_notifier(notifier.clone()),
                hardware,
                state: super::WatchState::default(),
                hotplug: None,
                hid_events,
                schedule: Schedule::new(start),
                wake_detector: WakeDetector::new(SystemTime::now(), start),
                device_io,
                refresh_open: true,
                rescans_open: true,
            };
            assert!(worker.reconcile(ReconcileTrigger::Initial).await);
            assert!(
                orchestrator
                    .apply_inventory_event(published.try_recv().unwrap(), &refresh)
                    .is_none()
            );
            finish_confirmations(&mut worker, &mut published, &mut orchestrator, &refresh).await;
            let before = orchestrator.inventory();
            assert_eq!(before.len(), 1);
            assert!(before[0].paired[0].online);

            notify_inventory_event(&notifier, HidppEventSource::UnifiedBattery);
            if !reconnect_during_settle {
                notify_inventory_event(&notifier, HidppEventSource::ReceiverConnection);
            }
            let trigger = worker.next_trigger().await;
            assert_eq!(
                trigger,
                ReconcileTrigger::HidEvent(if reconnect_during_settle {
                    HidppEventSource::UnifiedBattery
                } else {
                    HidppEventSource::ReceiverConnection
                })
            );
            if reconnect_during_settle {
                notify_inventory_event(&notifier, HidppEventSource::ReceiverConnection);
                notify_inventory_event(&notifier, HidppEventSource::UnifiedBattery);
            }
            assert!(worker.settle_trigger(trigger).await);
            // Inject the fallible enumerator's result at its existing completion
            // boundary, not into WatchState. No result is published on failure.
            assert!(
                worker
                    .complete_enumeration(
                        trigger,
                        Err(openlogi_hid::InventoryError::Hid(
                            openlogi_hid::BackendError::Disconnected
                        )),
                        Instant::now(),
                    )
                    .await
            );
            assert!(published.is_empty());
            assert!(!orchestrator.needs_reapply_confirmation());

            assert!(worker.settle_trigger(ReconcileTrigger::RepairRetry).await);
            assert!(worker.reconcile(ReconcileTrigger::RepairRetry).await);
            let recovered = published.try_recv().unwrap();
            assert!(matches!(&recovered, InventoryEvent::Snapshot {
                inventories, reapply_volatile: Some(ReapplyReason::Volatile), ..
            } if inventories == &before));
            assert!(
                orchestrator
                    .apply_inventory_event(recovered, &refresh)
                    .is_none()
            );
            assert_eq!(orchestrator.inventory(), before);
            assert!(
                orchestrator.needs_reapply_confirmation(),
                "unchanged online devices still need recovery"
            );
            assert!(
                !worker.refresh_requests.is_empty(),
                "the consumer schedules real confirmation work"
            );
            finish_confirmations(&mut worker, &mut published, &mut orchestrator, &refresh).await;

            notify_inventory_event(&notifier, HidppEventSource::UnifiedBattery);
            let trigger = worker.next_trigger().await;
            assert!(worker.settle_trigger(trigger).await);
            assert!(worker.reconcile(trigger).await);
            assert!(
                orchestrator
                    .apply_inventory_event(published.try_recv().unwrap(), &refresh)
                    .is_none()
            );
            assert!(
                !orchestrator.needs_reapply_confirmation(),
                "publishing consumes the reconnect; battery alone must not reapply"
            );
            assert!(worker.refresh_requests.is_empty());
            backend.require_complete().unwrap();
        }
    })
    .await
    .expect("inventory queue, failed scan and recovery must finish within ten seconds");
}

fn identified_probe_exchanges() -> Vec<CassetteExchange> {
    let mut exchanges = direct_probe_exchanges();
    exchanges[2].response = Some(short(0xff, 0x01, 0x00, [3, 0, 0]));
    exchanges.extend([
        h20(
            short(0xff, 0x01, 0x10, [3, 0, 0]),
            short(0xff, 0x01, 0x10, [0, 3, 0]),
        ),
        h20(
            short(0xff, 0x03, 0, [0; 3]),
            long(
                0xff,
                0x03,
                0,
                [
                    1, 0x4f, 0x4c, 0x52, 1, 0, 4, 0xb3, 0x5b, 0, 0, 0, 0, 0, 0, 0,
                ],
            ),
        ),
    ]);
    exchanges
}

async fn finish_confirmations(
    worker: &mut super::InventoryWorker,
    published: &mut tokio::sync::mpsc::UnboundedReceiver<InventoryEvent>,
    orchestrator: &mut Orchestrator,
    refresh: &super::InventoryRefresh,
) {
    // This is a finite confirmation ladder, not a retry-until-green loop.
    for _ in 0..4 {
        if !orchestrator.needs_reapply_confirmation() {
            break;
        }
        assert!(matches!(
            worker.refresh_requests.try_recv().unwrap(),
            super::RefreshRequest::SettingsConfirmation
        ));
        assert!(
            worker
                .reconcile(super::schedule::ReconcileTrigger::SettingsConfirmation)
                .await
        );
        assert!(
            orchestrator
                .apply_inventory_event(published.try_recv().unwrap(), refresh)
                .is_none()
        );
    }
    assert!(
        !orchestrator.needs_reapply_confirmation(),
        "confirmation must remain bounded"
    );
    assert!(worker.refresh_requests.is_empty());
}

const CHANNEL: &str = "agent-direct-mouse";
const PRODUCT_ID: u16 = 0xb35b;

#[tokio::test]
async fn replay_inventory_and_authoritative_read_share_one_injected_backend() {
    let node_id = NodeId::from("agent-direct-node".to_string());
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: PRODUCT_ID,
    };
    let backend = Arc::new(
        ReplayBackend::new(
            direct_topology(node_id.clone()),
            vec![direct_inventory_and_dpi_cassette()],
        )
        .expect("valid agent replay fixture"),
    );
    let (_device_io_signal, device_io) = device_io_channel();
    let hardware = HardwareContext::injected(backend.clone(), device_io);
    let observable = Arc::new(ObservableState::new("test".to_string()));
    let mut orchestrator = Orchestrator::with_hardware(Config::default(), observable, hardware);
    let shared = orchestrator.shared();
    let mut watcher = spawn_with_hardware(shared.hardware(), shared.channel_registry.clone());

    let event = tokio::time::timeout(Duration::from_secs(2), watcher.events.recv())
        .await
        .expect("initial replay inventory must be bounded")
        .expect("inventory watcher must publish its initial snapshot");
    let (inventories, standalone, hid_open_failures) = match event {
        InventoryEvent::Snapshot {
            inventories,
            standalone,
            hid_open_failures,
            ..
        } => (inventories, standalone, hid_open_failures),
        InventoryEvent::Unavailable
        | InventoryEvent::SystemWake
        | InventoryEvent::DeviceWake
        | InventoryEvent::BacklightChanged { .. }
        | InventoryEvent::LockKeyChanged(_) => {
            panic!("initial replay reconciliation must publish a snapshot")
        }
    };
    assert_eq!(inventories.len(), 1);
    assert!(standalone.is_empty());
    assert!(!hid_open_failures);
    assert!(
        shared
            .channel_registry
            .lookup(&route)
            .is_some_and(|channel| channel.matches(&route)),
        "the watcher must publish the exact direct-device route"
    );
    assert!(
        shared
            .channel_registry
            .lookup(&DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: PRODUCT_ID + 1,
            })
            .is_none(),
        "registry lookup must remain exact"
    );

    orchestrator.refresh_inventory(&inventories, &standalone, hid_open_failures);
    assert_eq!(orchestrator.inventory(), inventories);

    let dpi = shared
        .device(&route)
        .run(HidppOperation::ReadDpiCapabilities, |channel| async move {
            get_dpi_info_on(&channel).await
        })
        .await
        .expect("authoritative replay DPI read succeeds");
    assert_eq!(dpi.current, Dpi::new(800));
    assert_eq!(
        dpi.capabilities.values(),
        [Dpi::new(400), Dpi::new(800), Dpi::new(1600)]
    );
    assert_eq!(backend.open_count(&node_id).expect("known replay node"), 1);
    let completion = backend
        .channel_completion(CHANNEL)
        .expect("known replay channel");
    assert_eq!(completion.channel_open_count, 1);
    assert!(completion.unmatched_requests.is_empty());
    backend
        .require_complete()
        .expect("inventory and DPI exchanges fully consumed");
}

fn direct_topology(node_id: NodeId) -> ReplayTopology {
    ReplayTopology {
        nodes: vec![ReplayNode {
            info: NodeInfo {
                id: node_id,
                vendor_id: 0x046d,
                product_id: PRODUCT_ID,
                usage_page: 0xff00,
                usage_id: 0x0002,
                name: "Agent Replay Mouse".to_string(),
                manufacturer: Some("Logitech".to_string()),
                serial_number: None,
            },
            presence: NodePresence::Present,
            open_outcome: OpenOutcome::Hidpp,
            channel: Some(CHANNEL.to_string()),
            raw_writer: RawWriterAvailability::Unavailable,
            receiver_slots: Vec::new(),
        }],
        channels: vec![ReplayChannel {
            id: CHANNEL.to_string(),
            connection: ChannelConnection::Connected,
            report_support: ReportSupport::ShortAndLong,
        }],
    }
}

fn direct_inventory_and_dpi_cassette() -> HidCassette {
    let mut exchanges = direct_probe_exchanges();
    exchanges.extend([
        h20(
            short(0xff, 0x00, 0x10, [0, 0, 0]),
            short(0xff, 0x00, 0x10, [4, 0, 0]),
        ),
        h20(
            short(0xff, 0x00, 0x00, [0x22, 0x01, 0]),
            short(0xff, 0x00, 0x00, [0x02, 0, 0]),
        ),
        h20(
            short(0xff, 0x02, 0x00, [0, 0, 0]),
            short(0xff, 0x02, 0x00, [1, 0, 0]),
        ),
        h20(
            short(0xff, 0x02, 0x20, [0, 0, 0]),
            short(0xff, 0x02, 0x20, [0, 0x03, 0x20]),
        ),
        h20(
            short(0xff, 0x02, 0x10, [0, 0, 0]),
            long(
                0xff,
                0x02,
                0x10,
                [
                    0, 0x01, 0x90, 0x03, 0x20, 0x06, 0x40, 0, 0, 0, 0, 0, 0, 0, 0, 0,
                ],
            ),
        ),
    ]);
    HidCassette {
        schema_version: FIXTURE_SCHEMA_VERSION,
        name: "agent inventory and DPI read".to_string(),
        channel: CHANNEL.to_string(),
        report_support: ReportSupport::ShortAndLong,
        exchanges,
    }
}

/// The feature walk one inventory probe of the replay mouse performs.
fn direct_probe_exchanges() -> Vec<CassetteExchange> {
    vec![
        h20(
            short(0xff, 0x00, 0x10, [0, 0, 0]),
            short(0xff, 0x00, 0x10, [4, 0, 0]),
        ),
        h20(
            short(0xff, 0x00, 0x00, [0x00, 0x01, 0]),
            short(0xff, 0x00, 0x00, [0x01, 0, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x00, [0, 0, 0]),
            short(0xff, 0x01, 0x00, [2, 0, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [1, 0, 0]),
            short(0xff, 0x01, 0x10, [0x00, 0x01, 0]),
        ),
        h20(
            short(0xff, 0x01, 0x10, [2, 0, 0]),
            short(0xff, 0x01, 0x10, [0x22, 0x01, 0]),
        ),
    ]
}

/// A Bluetooth-direct mouse across one idle sleep. macOS tears down a BLE
/// peripheral's HID node when the link drops and publishes a new one, under a
/// new registry id, when it reconnects; both lifetimes speak for the same
/// logical channel, so the cassette holds one probe for each.
struct SleepingMouse {
    backend: Arc<ReplayBackend>,
    before_sleep: NodeId,
    after_wake: NodeId,
}

impl SleepingMouse {
    fn new() -> Self {
        let before_sleep = NodeId::from("agent-ble-mouse-before-sleep".to_string());
        let after_wake = NodeId::from("agent-ble-mouse-after-wake".to_string());
        let mut topology = direct_topology(before_sleep.clone());
        let mut woken = topology.nodes[0].clone();
        woken.info.id = after_wake.clone();
        woken.presence = NodePresence::Absent;
        topology.nodes.push(woken);
        let mut exchanges = direct_probe_exchanges();
        exchanges.extend(direct_probe_exchanges());
        let cassette = HidCassette {
            schema_version: FIXTURE_SCHEMA_VERSION,
            name: "agent BLE mouse across an idle sleep".to_string(),
            channel: CHANNEL.to_string(),
            report_support: ReportSupport::ShortAndLong,
            exchanges,
        };
        let backend = Arc::new(
            ReplayBackend::new(topology, vec![cassette]).expect("valid sleeping-mouse replay"),
        );
        Self {
            backend,
            before_sleep,
            after_wake,
        }
    }

    /// The link drops: the old node leaves the OS tree and its open handle
    /// goes dead.
    fn sleep(&self) {
        self.backend
            .set_node_presence(&self.before_sleep, NodePresence::Absent)
            .expect("known node");
        self.backend
            .set_channel_connection(CHANNEL, ChannelConnection::Disconnected)
            .expect("known channel");
        self.backend.emit_hotplug(HotplugEvent::Disconnected);
    }

    /// The link comes back as a new node.
    fn wake(&self) {
        self.backend
            .set_channel_connection(CHANNEL, ChannelConnection::Connected)
            .expect("known channel");
        self.backend
            .set_node_presence(&self.after_wake, NodePresence::Present)
            .expect("known node");
        self.backend.emit_hotplug(HotplugEvent::Connected);
    }
}

/// Long enough for a hotplug-triggered reconciliation to settle and publish.
const PUBLISH_WINDOW: Duration = Duration::from_secs(5);

/// Shorter than [`PUBLISH_WINDOW`], still well past the watcher's settle
/// delays: a reconciliation the gate failed to hold would publish inside it.
const PAUSED_WINDOW: Duration = Duration::from_secs(1);

/// The first inventory snapshot within `window` that satisfies `wanted`.
/// Repair retries publish their own snapshots, so the one a test waits for is
/// not necessarily the next one.
async fn published_within(
    watcher: &mut InventoryWatcher,
    window: Duration,
    wanted: impl Fn(&[DeviceInventory]) -> bool,
) -> Option<Vec<DeviceInventory>> {
    tokio::time::timeout(window, async {
        loop {
            match watcher.events.recv().await {
                Some(InventoryEvent::Snapshot { inventories, .. }) if wanted(&inventories) => {
                    return inventories;
                }
                Some(
                    InventoryEvent::Snapshot { .. }
                    | InventoryEvent::SystemWake
                    | InventoryEvent::DeviceWake
                    | InventoryEvent::BacklightChanged { .. }
                    | InventoryEvent::LockKeyChanged(_),
                ) => {}
                Some(InventoryEvent::Unavailable) => {
                    panic!("a replay backend never makes enumeration unavailable")
                }
                None => panic!("the inventory watcher stopped"),
            }
        }
    })
    .await
    .ok()
}

async fn published(
    watcher: &mut InventoryWatcher,
    wanted: impl Fn(&[DeviceInventory]) -> bool,
) -> Vec<DeviceInventory> {
    published_within(watcher, PUBLISH_WINDOW, wanted)
        .await
        .expect("the wanted inventory snapshot must arrive")
}

fn has_devices(inventories: &[DeviceInventory]) -> bool {
    !inventories.is_empty()
}

fn direct_route() -> DeviceRoute {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: PRODUCT_ID,
    }
}

#[tokio::test]
async fn a_bluetooth_mouse_that_wakes_as_a_new_node_is_published_again() {
    let mouse = SleepingMouse::new();
    let (_device_io_signal, device_io) = device_io_channel();
    let registry = ChannelRegistry::default();
    let mut watcher = spawn_with_hardware(
        HardwareContext::injected(mouse.backend.clone(), device_io),
        registry.clone(),
    );
    let awake = published(&mut watcher, has_devices).await;
    // A capture session still holds the channel when the link drops; the
    // inventory must not need it released to publish the absence.
    let capture = registry
        .lookup(&direct_route())
        .expect("the awake mouse is published");

    mouse.sleep();
    published(&mut watcher, <[DeviceInventory]>::is_empty).await;
    assert!(registry.lookup(&direct_route()).is_none());
    drop(capture);

    mouse.wake();
    let woken = published(&mut watcher, has_devices).await;

    assert_eq!(woken, awake);
    assert!(
        registry.lookup(&direct_route()).is_some(),
        "capture must find a channel for the woken mouse"
    );
    assert_eq!(
        mouse
            .backend
            .open_count(&mouse.after_wake)
            .expect("known node"),
        1,
        "the published channel is the woken node's own open"
    );
}

#[tokio::test]
async fn a_mouse_that_wakes_while_device_io_is_paused_is_published_on_resume() {
    let mouse = SleepingMouse::new();
    let (device_io_signal, device_io) = device_io_channel();
    let registry = ChannelRegistry::default();
    let mut watcher = spawn_with_hardware(
        HardwareContext::injected(mouse.backend.clone(), device_io),
        registry.clone(),
    );
    let awake = published(&mut watcher, has_devices).await;
    mouse.sleep();
    published(&mut watcher, <[DeviceInventory]>::is_empty).await;

    // The mouse wakes while device I/O is paused: the inventory keeps serving
    // its last snapshot, empty here, until the gate reopens.
    assert!(device_io_signal.suspend());
    mouse.wake();
    assert!(
        published_within(&mut watcher, PAUSED_WINDOW, has_devices)
            .await
            .is_none(),
        "a paused gate must not publish the woken mouse"
    );
    assert_eq!(
        mouse
            .backend
            .open_count(&mouse.after_wake)
            .expect("known node"),
        0,
        "a paused gate must not open the woken mouse either"
    );
    assert!(device_io_signal.resume());
    let woken = published(&mut watcher, has_devices).await;

    assert_eq!(woken, awake);
    assert!(registry.lookup(&direct_route()).is_some());
}

/// Windows can drop and re-create a Bluetooth HID node faster than one
/// reconciliation, so the node stays listed while its handle is dead. The
/// enumerator retires the channel after repeated failed probes and reopens it,
/// and the published inventory never shows the mouse offline: only a
/// `DeviceWake` ahead of the snapshot that publishes the replacement makes the
/// orchestrator re-apply the settings the firmware lost.
#[tokio::test]
async fn reopening_a_retired_channel_requests_device_wake_before_its_snapshot() {
    use super::schedule::{ReconcileTrigger, Schedule, WakeDetector};
    use std::time::{Instant, SystemTime};

    let node_id = NodeId::from("agent-stale-mouse".to_string());
    // The replacement is probed inside the cache window, so only the first
    // open walks the feature table.
    let cassette = HidCassette {
        schema_version: FIXTURE_SCHEMA_VERSION,
        name: "agent mouse across a dead handle".to_string(),
        channel: CHANNEL.to_string(),
        report_support: ReportSupport::ShortAndLong,
        exchanges: direct_probe_exchanges(),
    };
    let backend = Arc::new(
        ReplayBackend::new(direct_topology(node_id.clone()), vec![cassette])
            .expect("valid stale-mouse replay"),
    );
    let (_signal, device_io) = device_io_channel();
    let hardware = HardwareContext::injected(backend.clone(), device_io.clone());
    let registry = ChannelRegistry::default();
    let (events, mut published) = tokio::sync::mpsc::unbounded_channel();
    let (_refresh, refresh_requests) = tokio::sync::mpsc::channel(1);
    let (_rescan, rescans) = tokio::sync::mpsc::channel(1);
    let (_notifier, hid_events) = openlogi_hid::inventory::events::event_channel();
    let start = Instant::now();
    let mut worker = super::InventoryWorker {
        events,
        refresh_requests,
        rescans,
        enumerator: hardware.enumerator().with_registry(registry.clone()),
        hardware,
        state: super::WatchState::default(),
        hotplug: None,
        hid_events,
        schedule: Schedule::new(start),
        wake_detector: WakeDetector::new(SystemTime::now(), start),
        device_io,
        refresh_open: true,
        rescans_open: true,
    };
    let is_device_wake = |event: &InventoryEvent| matches!(event, InventoryEvent::DeviceWake);

    assert!(worker.reconcile(ReconcileTrigger::Initial).await);
    assert!(
        !drain(&mut published).iter().any(is_device_wake),
        "a first open replaces nothing"
    );

    // The handle dies while the node stays listed: two failed probes retire it.
    backend
        .set_channel_connection(CHANNEL, ChannelConnection::Disconnected)
        .expect("known channel");
    for _ in 0..2 {
        assert!(worker.reconcile(ReconcileTrigger::RepairRetry).await);
    }
    assert!(
        !drain(&mut published).iter().any(is_device_wake),
        "failed probes must not request a re-apply"
    );
    assert!(registry.lookup(&direct_route()).is_none());

    // The mouse answers again on the same node: one pass drains the retired
    // channel, the next opens its replacement.
    backend
        .set_channel_connection(CHANNEL, ChannelConnection::Connected)
        .expect("known channel");
    let mut recovery = Vec::new();
    for _ in 0..2 {
        assert!(worker.reconcile(ReconcileTrigger::RepairRetry).await);
        recovery.extend(drain(&mut published));
    }

    assert_eq!(
        backend.open_count(&node_id).expect("known node"),
        2,
        "the retired channel must have been reopened"
    );
    let wakes: Vec<usize> = recovery
        .iter()
        .enumerate()
        .filter_map(|(at, event)| is_device_wake(event).then_some(at))
        .collect();
    assert_eq!(
        wakes.len(),
        1,
        "the replacement requests exactly one re-apply"
    );
    assert!(
        matches!(
            recovery.get(wakes[0] + 1),
            Some(InventoryEvent::Snapshot { inventories, .. }) if !inventories.is_empty()
        ),
        "DeviceWake must come right before the snapshot that publishes the replacement"
    );
    assert!(
        registry
            .lookup(&direct_route())
            .is_some_and(|channel| channel.matches(&direct_route())),
        "the replacement channel is published"
    );
    backend
        .require_complete()
        .expect("the probe exchanges are consumed");
}

/// After a wake the capture watchdog can find a direct channel dead long
/// before inventory's own probes would (#2020). Its report must wake the
/// worker, which retires the channel without probing it and reopens it, with
/// the same single `DeviceWake` as the probe-driven path above.
#[tokio::test]
async fn a_capture_dead_channel_report_wakes_the_worker_and_replaces_the_channel() {
    use super::schedule::{ReconcileTrigger, Schedule, WakeDetector};
    use std::time::{Instant, SystemTime};

    let node_id = NodeId::from("agent-dead-report-mouse".to_string());
    let cassette = HidCassette {
        schema_version: FIXTURE_SCHEMA_VERSION,
        name: "agent mouse reported dead by capture".to_string(),
        channel: CHANNEL.to_string(),
        report_support: ReportSupport::ShortAndLong,
        exchanges: direct_probe_exchanges(),
    };
    let backend = Arc::new(
        ReplayBackend::new(direct_topology(node_id.clone()), vec![cassette])
            .expect("valid dead-report replay"),
    );
    let (_signal, device_io) = device_io_channel();
    let hardware = HardwareContext::injected(backend.clone(), device_io.clone());
    let registry = ChannelRegistry::default();
    let (events, mut published) = tokio::sync::mpsc::unbounded_channel();
    let (_refresh, refresh_requests) = tokio::sync::mpsc::channel(1);
    let (_rescan, rescans) = tokio::sync::mpsc::channel(1);
    let (_notifier, hid_events) = openlogi_hid::inventory::events::event_channel();
    let start = Instant::now();
    let mut worker = super::InventoryWorker {
        events,
        refresh_requests,
        rescans,
        enumerator: hardware.enumerator().with_registry(registry.clone()),
        hardware,
        state: super::WatchState::default(),
        hotplug: None,
        hid_events,
        schedule: Schedule::new(start),
        wake_detector: WakeDetector::new(SystemTime::now(), start),
        device_io,
        refresh_open: true,
        rescans_open: true,
    };
    let is_device_wake = |event: &InventoryEvent| matches!(event, InventoryEvent::DeviceWake);

    assert!(worker.reconcile(ReconcileTrigger::Initial).await);
    drain(&mut published);
    let stale = registry
        .lookup(&direct_route())
        .expect("direct route published");

    assert!(registry.report_dead(&stale));
    let trigger = tokio::time::timeout(Duration::from_secs(1), worker.next_trigger())
        .await
        .expect("the report wakes the worker");
    assert_eq!(trigger, ReconcileTrigger::DeadChannel);
    assert!(worker.reconcile(trigger).await);
    assert!(
        registry.lookup(&direct_route()).is_none(),
        "the reported channel is withdrawn in that same pass"
    );
    drop(stale);

    let mut recovery = drain(&mut published);
    for _ in 0..2 {
        assert!(worker.reconcile(ReconcileTrigger::RepairRetry).await);
        recovery.extend(drain(&mut published));
    }

    assert_eq!(
        backend.open_count(&node_id).expect("known node"),
        2,
        "the reported channel must have been reopened"
    );
    assert_eq!(
        recovery
            .iter()
            .filter(|event| is_device_wake(event))
            .count(),
        1,
        "the replacement requests exactly one re-apply"
    );
    assert!(
        registry.lookup(&direct_route()).is_some(),
        "the replacement channel is published"
    );
}

fn drain(
    published: &mut tokio::sync::mpsc::UnboundedReceiver<InventoryEvent>,
) -> Vec<InventoryEvent> {
    std::iter::from_fn(|| published.try_recv().ok()).collect()
}

fn h20(request: Vec<u8>, response: Vec<u8>) -> CassetteExchange {
    CassetteExchange {
        request_match: RequestMatch::Hidpp20,
        request,
        response: Some(response),
        required: true,
    }
}

fn short(device: u8, feature: u8, function: u8, payload: [u8; 3]) -> Vec<u8> {
    vec![
        0x10, device, feature, function, payload[0], payload[1], payload[2],
    ]
}

fn long(device: u8, feature: u8, function: u8, payload: [u8; 16]) -> Vec<u8> {
    let mut report = vec![0x11, device, feature, function];
    report.extend_from_slice(&payload);
    report
}
