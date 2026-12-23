//! How the mic-mute watcher schedules its reads and watches: spawn on
//! publish, abort on removal, stop on shutdown, a press reported as it
//! happens, a read on the interval and on reconnection, and every event
//! stamped with the connection it was followed on.
//!
//! Centurion's raw-IO protocol has no public replay/cassette support (unlike
//! the HID++ path `watchers::light`'s tests use over `openlogi_hid::replay`),
//! so this uses a minimal backend double that counts raw opens and either
//! fails them or answers each with frames captured from a G PRO X3. The
//! frames' own decoding is covered by `openlogi_device::write::centurion`'s
//! capture-replay tests; this only proves the scheduling around them.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hidpp::async_trait;
use hidpp::channel::HidppChannel;
use openlogi_core::device::RawDeviceAddress;
use openlogi_hid::backend::{
    BackendError, HidBackend, HotplugStream, NodeId, NodeInfo, RawIo, RawWriter,
};
use openlogi_hid::{DeviceRoute, device_io_channel};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use super::{MicMuteEvent, MicMuteReport, POLL_INTERVAL, WatchedHeadset, manage};
use crate::hardware::HardwareContext;
use crate::watchers::shutdown::ManagerCompletion;

/// Wrap one Centurion payload in the 64-byte report hidraw hands back: the
/// report id, the magic, the length byte (payload plus flags), the flags.
fn wrap(payload: &[u8]) -> Vec<u8> {
    let mut report = vec![0x50, 0x23];
    report.push(u8::try_from(payload.len() + 1).expect("a test payload fits one report"));
    report.push(0x00);
    report.extend_from_slice(payload);
    report.resize(64, 0x00);
    report
}

/// The frames a G PRO X3 answers one mic-mute read with: bridge 3, the
/// mic-mute feature at index 0x12, then the switch position.
fn read_answer(muted: bool) -> Vec<Vec<u8>> {
    vec![
        wrap(&[0x00, 0x01, 0x03, 0x00, 0x01]),
        wrap(&[0x03, 0x11]),
        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x00, 0x01, 0x12, 0x00, 0x03]),
        wrap(&[0x03, 0x11]),
        wrap(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x01, u8::from(muted)]),
    ]
}

/// The notification the headset sends when its mute button is pressed.
fn press(muted: bool) -> Vec<u8> {
    wrap(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x00, u8::from(muted)])
}

/// The dongle's event for the headset powering on behind it.
fn reconnection() -> Vec<u8> {
    wrap(&[0x03, 0x00, 0x00, 0x01])
}

/// A scripted headset behind the dongle: its switch position, and the frames
/// it sends on its own, which the first channel opened on it hears.
struct Headset {
    muted: AtomicBool,
    sent: Mutex<Option<mpsc::UnboundedReceiver<Vec<u8>>>>,
}

/// One raw channel: the answer to its own request, then whatever the headset
/// sends on its own when this is the channel that hears it.
struct ScriptedIo {
    answer: VecDeque<Vec<u8>>,
    sent: Option<mpsc::UnboundedReceiver<Vec<u8>>>,
}

#[async_trait]
impl RawWriter for ScriptedIo {
    async fn write_output_report(&mut self, _report: &[u8]) -> Result<(), BackendError> {
        Ok(())
    }
}

#[async_trait]
impl RawIo for ScriptedIo {
    async fn read_input_report(&mut self, buf: &mut [u8]) -> Result<usize, BackendError> {
        let frame = match self.answer.pop_front() {
            Some(frame) => Some(frame),
            None => match &mut self.sent {
                Some(sent) => sent.recv().await,
                None => None,
            },
        };
        let Some(frame) = frame else {
            return std::future::pending().await;
        };
        buf[..frame.len()].copy_from_slice(&frame);
        Ok(frame.len())
    }
}

/// Always enumerates one node and counts every raw open: without a headset
/// each one fails, with one each is answered as the headset would.
struct CountingBackend {
    node: NodeInfo,
    attempts: AtomicUsize,
    present: AtomicBool,
    headset: Option<Headset>,
}

impl CountingBackend {
    fn new(node: NodeInfo) -> Self {
        Self {
            node,
            attempts: AtomicUsize::new(0),
            present: AtomicBool::new(true),
            headset: None,
        }
    }

    /// A backend with a headset behind its dongle, and the sender of the
    /// frames that headset sends on its own.
    fn with_headset(node: NodeInfo) -> (Self, mpsc::UnboundedSender<Vec<u8>>) {
        let (sender, sent) = mpsc::unbounded_channel();
        let backend = Self {
            headset: Some(Headset {
                muted: AtomicBool::new(false),
                sent: Mutex::new(Some(sent)),
            }),
            ..Self::new(node)
        };
        (backend, sender)
    }

    /// Move the headset's switch without it saying so.
    fn set_muted(&self, muted: bool) {
        let headset = self.headset.as_ref().expect("a backend with a headset");
        headset.muted.store(muted, Ordering::Release);
    }

    fn attempts(&self) -> usize {
        self.attempts.load(Ordering::Acquire)
    }
}

#[async_trait]
impl HidBackend for CountingBackend {
    async fn enumerate(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(if self.present.load(Ordering::Acquire) {
            vec![self.node.clone()]
        } else {
            vec![]
        })
    }

    async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, BackendError> {
        unimplemented!("a raw-HID mic-mute poll never resolves a HID++ channel")
    }

    async fn open_hidpp(
        &self,
        _node: &NodeInfo,
    ) -> Result<Option<Arc<HidppChannel>>, BackendError> {
        unimplemented!("a raw-HID mic-mute poll never resolves a HID++ channel")
    }

    async fn open_raw_writer(
        &self,
        _node: &NodeInfo,
    ) -> Result<Box<dyn openlogi_hid::backend::RawWriter>, BackendError> {
        unimplemented!("a mic-mute poll only opens bidirectional raw IO")
    }

    async fn open_raw_io(&self, _node: &NodeInfo) -> Result<Box<dyn RawIo>, BackendError> {
        self.attempts.fetch_add(1, Ordering::AcqRel);
        let Some(headset) = &self.headset else {
            return Err(BackendError::Backend(
                "test double has no raw IO channel".to_string(),
            ));
        };
        Ok(Box::new(ScriptedIo {
            answer: read_answer(headset.muted.load(Ordering::Acquire)).into(),
            sent: headset
                .sent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(),
        }))
    }

    fn watch(&self) -> Result<HotplugStream, BackendError> {
        unimplemented!("the mic-mute watcher polls; it does not subscribe to hotplug")
    }
}

fn centurion_node(tag: &str) -> NodeInfo {
    NodeInfo {
        id: NodeId::from(format!("mic-mute-test-{tag}")),
        vendor_id: 0x046d,
        product_id: 0x0b45,
        usage_page: 0xffa0,
        usage_id: 0x0001,
        name: "Test G PRO X3 LIGHTSPEED".into(),
        manufacturer: Some("Logitech".into()),
        serial_number: Some(tag.to_string()),
    }
}

fn route_for(node: &NodeInfo) -> DeviceRoute {
    DeviceRoute::from(&RawDeviceAddress {
        vendor_id: node.vendor_id,
        product_id: node.product_id,
        usage_page: node.usage_page,
        usage_id: node.usage_id,
        identity: node.identity(),
    })
}

/// A manager running in the test's runtime, so paused time drives its polls.
struct Running {
    backend: Arc<CountingBackend>,
    headset: WatchedHeadset,
    headsets: watch::Sender<Arc<Vec<WatchedHeadset>>>,
    events: mpsc::UnboundedReceiver<MicMuteEvent>,
    stop: oneshot::Sender<()>,
    manager: JoinHandle<ManagerCompletion>,
}

impl Running {
    fn start(tag: &str) -> Self {
        let node = centurion_node(tag);
        Self::start_on(Arc::new(CountingBackend::new(node.clone())), &node)
    }

    /// Start a manager whose headset answers, and return the sender of the
    /// frames it sends on its own.
    fn start_with_headset(tag: &str) -> (Self, mpsc::UnboundedSender<Vec<u8>>) {
        let node = centurion_node(tag);
        let (backend, sender) = CountingBackend::with_headset(node.clone());
        (Self::start_on(Arc::new(backend), &node), sender)
    }

    fn start_on(backend: Arc<CountingBackend>, node: &NodeInfo) -> Self {
        let headset = WatchedHeadset {
            route: route_for(node),
            connection: 7,
        };
        let (_, device_io) = device_io_channel();
        let hardware = HardwareContext::injected(backend.clone(), device_io);
        let (headsets, wanted) = watch::channel(Arc::new(vec![headset.clone()]));
        let (events_tx, events) = mpsc::unbounded_channel();
        let (stop, shutdown) = oneshot::channel();
        let manager = tokio::spawn(manage(hardware, wanted, events_tx, shutdown));
        Self {
            backend,
            headset,
            headsets,
            events,
            stop,
            manager,
        }
    }

    fn publish(&self, headsets: Vec<WatchedHeadset>) {
        self.headsets.send_replace(Arc::new(headsets));
    }

    /// The next report since the last call, if any; every event must be
    /// stamped with the headset as it is currently watched.
    fn next_report(&mut self) -> Option<MicMuteReport> {
        let event = self.events.try_recv().ok()?;
        assert_eq!(
            event.headset, self.headset,
            "stamped with the watched connection"
        );
        Some(event.report)
    }

    /// The position read since the last call, if any.
    fn reported(&mut self) -> Option<bool> {
        match self.next_report()? {
            MicMuteReport::Read { muted } => Some(muted),
            MicMuteReport::ConnectionChanged => {
                panic!("expected a reading, got a connection change")
            }
        }
    }

    /// Stop the manager. Every test consumes what it expects reported, so
    /// nothing else may be left.
    async fn stop(mut self) {
        let _ = self.stop.send(());
        let completion = tokio::time::timeout(Duration::from_secs(5), self.manager)
            .await
            .expect("the manager stops within 5 s of its stop request")
            .expect("the manager does not panic");
        assert!(matches!(completion, ManagerCompletion::Graceful));
        if let Ok(event) = self.events.try_recv() {
            panic!("the headset reported {event:?} no test expected");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_watched_headset_is_polled_repeatedly() {
    let running = Running::start("POLL");
    tokio::time::sleep(Duration::from_millis(100)).await;
    let first = running.backend.attempts();
    assert!(first >= 1, "the headset is polled as soon as it is watched");

    tokio::time::sleep(POLL_INTERVAL * 3).await;
    assert!(
        running.backend.attempts() > first,
        "a watched headset keeps being polled on the interval"
    );

    running.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_unwatched_headset_stops_being_polled() {
    let running = Running::start("UNWATCH");
    tokio::time::sleep(Duration::from_millis(100)).await;
    running.publish(Vec::new());
    tokio::time::sleep(Duration::from_millis(50)).await;
    let after_removal = running.backend.attempts();

    tokio::time::sleep(POLL_INTERVAL * 3).await;
    assert_eq!(
        running.backend.attempts(),
        after_removal,
        "removing a headset stops its poll"
    );

    running.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_headset_that_comes_back_is_polled_again() {
    let running = Running::start("BACK");
    tokio::time::sleep(Duration::from_millis(100)).await;
    running.publish(Vec::new());
    tokio::time::sleep(Duration::from_millis(50)).await;
    let while_unwatched = running.backend.attempts();

    running.publish(vec![running.headset.clone()]);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        running.backend.attempts() > while_unwatched,
        "a republished headset is polled again"
    );

    running.stop().await;
}

#[tokio::test(start_paused = true)]
async fn the_manager_stops_when_the_orchestrator_is_gone() {
    let Running {
        headsets,
        stop,
        manager,
        ..
    } = Running::start("GONE");
    drop(headsets);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !manager.is_finished(),
        "the manager waits for its stop request"
    );
    let _ = stop.send(());
    let completion = tokio::time::timeout(Duration::from_secs(5), manager)
        .await
        .expect("the manager stops within 5 s of its stop request")
        .expect("the manager does not panic");
    assert!(matches!(completion, ManagerCompletion::Graceful));
}

#[tokio::test(start_paused = true)]
async fn a_press_is_reported_as_it_happens() {
    let (mut running, headset) = Running::start_with_headset("PRESS");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        running.reported(),
        Some(false),
        "the watch opens with a read"
    );
    assert_eq!(running.reported(), None);

    running.backend.set_muted(true);
    headset.send(press(true)).expect("the watch is listening");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        running.reported(),
        Some(true),
        "the press is reported long before the next read"
    );
    assert_eq!(running.backend.attempts(), 1, "a press needs no read");

    running.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_change_the_headset_did_not_announce_is_caught_by_the_next_read() {
    let (mut running, _headset) = Running::start_with_headset("MISSED");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(running.reported(), Some(false));

    running.backend.set_muted(true);
    tokio::time::sleep(POLL_INTERVAL).await;
    assert_eq!(running.reported(), Some(true));
    assert_eq!(
        running.backend.attempts(),
        2,
        "the read beside the open watch is a separate exchange"
    );

    running.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_reconnected_headset_is_read_again_at_once() {
    let (mut running, headset) = Running::start_with_headset("RECONNECT");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(running.reported(), Some(false));

    running.backend.set_muted(true);
    headset
        .send(reconnection())
        .expect("the watch is listening");
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(
        running.next_report(),
        Some(MicMuteReport::ConnectionChanged),
        "the headset's own announcement is passed on, for the reconnect reapply"
    );
    assert_eq!(
        running.reported(),
        Some(true),
        "a reconnection is read without waiting for the interval"
    );
    assert_eq!(
        running.backend.attempts(),
        2,
        "the spent watch is replaced by a new one"
    );

    running.stop().await;
}

/// The orchestrator numbers each connection of a headset. A new number is a
/// new headset to follow: the old task stops, so nothing it read can arrive
/// stamped as the new connection, and the new one reads at once.
#[tokio::test(start_paused = true)]
async fn a_new_connection_is_followed_afresh_under_its_own_number() {
    let (mut running, _headset) = Running::start_with_headset("RENUMBER");
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(running.reported(), Some(false));

    let next = WatchedHeadset {
        connection: running.headset.connection + 1,
        ..running.headset.clone()
    };
    running.headset = next.clone();
    running.backend.set_muted(true);
    running.publish(vec![next]);
    tokio::time::sleep(Duration::from_millis(100)).await;

    assert_eq!(
        running.reported(),
        Some(true),
        "the new connection is read at once, under its own number"
    );
    assert_eq!(running.reported(), None);

    running.stop().await;
}
