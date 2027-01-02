use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use openlogi_core::config::KeyModifiers;
use openlogi_core::device::DeviceKind;
use openlogi_core::hid::HostSlot;
use openlogi_flow::frame::{Envelope, FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::session::TrustedInitialState;
use openlogi_flow::transport::{
    FlowConnection, FlowEndpoint, MachineIdentity, NotificationEvent, PeerTrust, RpcEvent,
    message_envelope,
};
use openlogi_hid::{DeviceIoSignal, HostSwitchError, PrepareHostSwitchError, device_io_channel};
use openlogi_hook::{DesktopPoint, DisplayBounds, PointerProbe, Sighting, WarpError};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;

use super::{
    KeyboardHold, Negotiation, SendReport, Sent, Switch, acquire_and_prepare, negotiate,
    new_transfer_id, prepare_all,
};
use crate::flow::devices::LocalDevices;
use crate::flow::follow_up::{FollowUp, Validity};
use crate::flow::pointer::PointerThread;
use crate::flow::runtime::clipboard::ClipboardSync;
use crate::flow::runtime::hello;
use crate::flow::test_support::{
    KEYBOARD, MOUSE, config, configured, no_hardware, peer, record, unit_identity,
};

mod busy_receiver;

const WAIT: Duration = Duration::from_secs(5);

struct FakeSwitch {
    started: Arc<AtomicUsize>,
    delay: Duration,
}

impl Switch for FakeSwitch {
    async fn apply(self) -> Result<bool, HostSwitchError> {
        self.started.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(self.delay).await;
        Ok(true)
    }
}

/// A session with no display and one key.
struct Keyboard {
    control: Arc<AtomicBool>,
}

impl PointerProbe for Keyboard {
    fn displays(&mut self) -> Vec<DisplayBounds> {
        Vec::new()
    }

    fn observe(&mut self) -> Option<Sighting> {
        None
    }

    fn modifiers(&mut self) -> Option<KeyModifiers> {
        Some(KeyModifiers {
            control: self.control.load(Ordering::SeqCst),
            ..KeyModifiers::default()
        })
    }

    fn warp(&mut self, _to: DesktopPoint) -> Result<(), WarpError> {
        Err(WarpError::Unsupported)
    }
}

struct Pair {
    _endpoints: (FlowEndpoint, FlowEndpoint),
    sender: Arc<FlowConnection>,
    peer: FlowConnection,
}

async fn pair() -> Pair {
    let loopback = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let local = MachineIdentity::generate().expect("sender identity");
    let local_key = local.public_key();
    let remote = MachineIdentity::generate().expect("peer identity");
    let remote_key = remote.public_key();
    let sender = FlowEndpoint::bind(
        loopback,
        local,
        PeerTrust::pinned([remote_key]),
        hello(local_key, &[]),
    )
    .expect("bind the sender");
    let peer = FlowEndpoint::bind(
        loopback,
        remote,
        PeerTrust::pinned([local_key]),
        hello(remote_key, &[]),
    )
    .expect("bind the peer");
    let address = peer.local_addr().expect("peer address");
    let (outgoing, incoming) = tokio::time::timeout(WAIT, async {
        tokio::join!(sender.connect(address), peer.accept())
    })
    .await
    .expect("connect in time");
    Pair {
        sender: Arc::new(outgoing.expect("connect")),
        peer: incoming.expect("accept"),
        _endpoints: (sender, peer),
    }
}

struct Run {
    started: Arc<AtomicUsize>,
    /// Starts open.
    io: DeviceIoSignal,
    result: oneshot::Sender<proto::HandoffResult>,
    control: Arc<AtomicBool>,
    recalled: watch::Sender<bool>,
    _pointer: PointerThread,
    stop: watch::Sender<bool>,
    report: tokio::task::JoinHandle<Sent>,
}

fn start(pair: &Pair, transfer_id: u64, delay: Duration, stopped: bool) -> Run {
    start_following(pair, transfer_id, delay, stopped, None)
}

fn start_following(
    pair: &Pair,
    transfer_id: u64,
    delay: Duration,
    stopped: bool,
    follows: Option<Validity>,
) -> Run {
    let transfer = Transfer {
        id: transfer_id,
        devices: vec![mouse(), keyboard_identity()],
        delay,
        stopped,
        follows,
    };
    start_transfer(pair, transfer)
}

struct Transfer {
    id: u64,
    devices: Vec<proto::DeviceIdentity>,
    /// How long each write takes.
    delay: Duration,
    stopped: bool,
    follows: Option<Validity>,
}

fn start_transfer(pair: &Pair, transfer: Transfer) -> Run {
    let Transfer {
        id,
        devices,
        delay,
        stopped,
        follows,
    } = transfer;
    let started = Arc::new(AtomicUsize::new(0));
    let (result, result_rx) = oneshot::channel();
    let (stop, stop_rx) = watch::channel(stopped);
    let (recalled, recalled_rx) = watch::channel(false);
    let control = Arc::new(AtomicBool::new(false));
    let keys = Keyboard {
        control: Arc::clone(&control),
    };
    let pointer = PointerThread::spawn_with(
        |_| Some(Box::new(keys)),
        mpsc::channel(1).0,
        watch::channel(false).0,
    )
    .expect("spawn the pointer thread");
    let (io, device_io) = device_io_channel();
    let switch = || FakeSwitch {
        started: Arc::clone(&started),
        delay,
    };
    let mut entry = proto::EntryPoint {
        side: proto::Side::Left.into(),
        t: 0.25,
        ..Default::default()
    };
    entry.velocity.get_or_insert_default().x = -1.0;
    let negotiation = Negotiation {
        connection: Arc::clone(&pair.sender),
        transfer_id: crate::flow::handoff::TransferId::new(id).unwrap(),
        entry,
        switches: devices
            .into_iter()
            .map(|device| (device, switch()))
            .collect(),
        result: result_rx,
        follows,
        clipboard: ClipboardSync::default(),
        state: watch::channel(TrustedInitialState {
            peer_state: proto::PeerState {
                revision: 17,
                ..Default::default()
            },
            ..Default::default()
        })
        .1,
        keyboard: KeyboardHold {
            modifiers: pointer.modifier_keys(),
            recalled: recalled_rx,
        },
        stop: stop_rx,
        device_io,
    };
    Run {
        started,
        io,
        result,
        control,
        recalled,
        _pointer: pointer,
        stop,
        report: tokio::spawn(negotiate(negotiation, ())),
    }
}

fn mouse() -> proto::DeviceIdentity {
    proto::DeviceIdentity {
        category: proto::DeviceCategory::Mouse.into(),
        ..unit_identity(0x0a)
    }
}

fn keyboard_identity() -> proto::DeviceIdentity {
    proto::DeviceIdentity {
        category: proto::DeviceCategory::Keyboard.into(),
        ..unit_identity(0x0b)
    }
}

async fn answer(
    peer: &FlowConnection,
    answer: impl FnOnce(&proto::HandoffRequest) -> Envelope,
) -> proto::HandoffRequest {
    answer_after(peer, Duration::ZERO, answer).await
}

async fn answer_after(
    peer: &FlowConnection,
    delay: Duration,
    answer: impl FnOnce(&proto::HandoffRequest) -> Envelope,
) -> proto::HandoffRequest {
    let event = tokio::time::timeout(WAIT, peer.accept_rpc())
        .await
        .expect("a request arrives in time")
        .expect("the request is valid");
    let RpcEvent::Request(rpc) = event else {
        panic!("the transport rejected the request");
    };
    let request: proto::HandoffRequest = rpc
        .request()
        .decode(InboundRole::Request)
        .expect("decode the request");
    tokio::time::sleep(delay).await;
    rpc.respond(answer(&request)).await.expect("respond");
    request
}

fn accept(transfer_id: u64, arm_timeout_ms: u32) -> Envelope {
    let accept = proto::HandoffAccept {
        transfer_id,
        arm_timeout_ms,
        ..Default::default()
    };
    message_envelope(FrameKind::HandoffAccept, &accept).expect("encode the accept")
}

fn arrived(transfer_id: u64) -> proto::HandoffResult {
    proto::HandoffResult {
        transfer_id,
        outcome: proto::HandoffOutcome::Arrived.into(),
        ..Default::default()
    }
}

async fn sent(report: tokio::task::JoinHandle<Sent>) -> Sent {
    tokio::time::timeout(WAIT, report)
        .await
        .expect("the transfer ends in time")
        .expect("the transfer task does not panic")
}

async fn report(
    report: tokio::task::JoinHandle<Sent>,
    started: &AtomicUsize,
) -> (SendReport, usize) {
    let Sent { report, .. } = sent(report).await;
    (report, started.load(Ordering::SeqCst))
}

async fn next_cancel(peer: &FlowConnection) -> proto::HandoffCancel {
    let event = tokio::time::timeout(WAIT, peer.accept_notification())
        .await
        .expect("a cancel arrives in time")
        .expect("the connection stays open");
    let NotificationEvent::Notification(envelope) = event else {
        panic!("expected a notification, got {event:?}");
    };
    assert_eq!(envelope.kind, FrameKind::HandoffCancel);
    envelope
        .decode(InboundRole::Notification)
        .expect("decode the cancel")
}

#[tokio::test]
async fn an_accepted_transfer_writes_every_device_and_reports_the_result() {
    let pair = pair().await;
    let run = start(&pair, 7, Duration::ZERO, false);
    let request = answer(&pair.peer, |request| accept(request.transfer_id, 5_000)).await;
    assert_eq!(request.transfer_id, 7);
    assert_eq!(request.state_revision, Some(17));
    assert_eq!(request.devices, vec![mouse(), keyboard_identity()]);
    let entry = request.entry.as_option().expect("the request has an entry");
    assert_eq!(entry.side, proto::Side::Left);
    assert!(request.sent_at_ms > 0);
    run.result.send(arrived(7)).expect("the sender waits");

    let (report, started) = report(run.report, &run.started).await;
    assert_eq!(report, SendReport::Finished(arrived(7)));
    assert_eq!(started, 2);
}

/// With `require_modifier` on, Control is down at every crossing. A keyboard
/// that took it along could never tell this computer that it came up.
#[tokio::test]
async fn a_keyboard_leaves_once_its_modifiers_are_up_and_the_mouse_at_once() {
    let pair = pair().await;
    let run = start(&pair, 17, Duration::ZERO, false);
    run.control.store(true, Ordering::SeqCst);
    answer(&pair.peer, |request| accept(request.transfer_id, 5_000)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(run.started.load(Ordering::SeqCst), 1, "only the mouse left");

    run.control.store(false, Ordering::SeqCst);
    run.result.send(arrived(17)).expect("the sender waits");
    let ended = report(run.report, &run.started).await;
    assert_eq!(ended, (SendReport::Finished(arrived(17)), 2));
}

#[tokio::test]
async fn a_modifier_that_stays_down_does_not_keep_the_keyboard() {
    let pair = pair().await;
    // Writes may start for 500 ms after the request.
    let run = start(&pair, 18, Duration::ZERO, false);
    run.control.store(true, Ordering::SeqCst);
    answer(&pair.peer, |request| accept(request.transfer_id, 1_000)).await;
    run.result.send(arrived(18)).expect("the sender waits");

    let ended = report(run.report, &run.started).await;
    assert_eq!(ended, (SendReport::Finished(arrived(18)), 2));
}

/// A keyboard and a numpad wait for the same key, and the first write is slow.
#[tokio::test]
async fn a_slow_write_after_the_wait_leaves_time_for_the_next_device() {
    let pair = pair().await;
    let numpad = proto::DeviceIdentity {
        category: proto::DeviceCategory::Keyboard.into(),
        ..unit_identity(0x0c)
    };
    let transfer = Transfer {
        id: 20,
        devices: vec![keyboard_identity(), numpad],
        delay: Duration::from_millis(150),
        stopped: false,
        follows: None,
    };
    let run = start_transfer(&pair, transfer);
    run.control.store(true, Ordering::SeqCst);
    answer(&pair.peer, |request| accept(request.transfer_id, 3_000)).await;
    run.result.send(arrived(20)).expect("the sender waits");

    let ended = report(run.report, &run.started).await;
    assert_eq!(ended, (SendReport::Finished(arrived(20)), 2));
}

#[tokio::test]
async fn a_waiting_keyboard_stays_when_the_mouse_comes_back() {
    let pair = pair().await;
    let run = start(&pair, 19, Duration::ZERO, false);
    run.control.store(true, Ordering::SeqCst);
    answer(&pair.peer, |request| accept(request.transfer_id, 5_000)).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    run.recalled.send_replace(true);
    run.control.store(false, Ordering::SeqCst);
    run.result.send(arrived(19)).expect("the sender waits");

    let ended = report(run.report, &run.started).await;
    assert_eq!(ended, (SendReport::Finished(arrived(19)), 1));
}

#[tokio::test]
async fn a_rejected_transfer_writes_nothing() {
    let pair = pair().await;
    let run = start(&pair, 8, Duration::ZERO, false);
    answer(&pair.peer, |request| {
        let reject = proto::HandoffReject {
            transfer_id: request.transfer_id,
            reason: proto::HandoffRejectReason::AlreadyPending.into(),
            ..Default::default()
        };
        message_envelope(FrameKind::HandoffReject, &reject).expect("encode the reject")
    })
    .await;

    let (report, started) = report(run.report, &run.started).await;
    assert_eq!(
        report,
        SendReport::Rejected(proto::HandoffRejectReason::AlreadyPending)
    );
    assert_eq!(started, 0);
}

#[tokio::test]
async fn no_write_starts_after_the_write_window() {
    let pair = pair().await;
    // The first write takes 300 ms; writes may start for 200 ms after the
    // request.
    let run = start(&pair, 9, Duration::from_millis(300), false);
    answer(&pair.peer, |request| accept(request.transfer_id, 400)).await;
    run.result.send(arrived(9)).expect("the sender waits");

    let Sent { report, missed } = sent(run.report).await;
    assert_eq!(report, SendReport::Finished(arrived(9)));
    assert_eq!(run.started.load(Ordering::SeqCst), 1);
    assert_eq!(missed, [keyboard_identity()], "it can still follow");
}

#[tokio::test]
async fn a_slow_accept_leaves_no_time_to_write() {
    let pair = pair().await;
    // The peer's 400 ms window may open when the request arrives, so its
    // accept 300 ms later is past the 200 ms in which a write may start.
    let run = start(&pair, 13, Duration::ZERO, false);
    answer_after(&pair.peer, Duration::from_millis(300), |request| {
        accept(request.transfer_id, 400)
    })
    .await;

    let cancel = next_cancel(&pair.peer).await;
    assert_eq!(cancel.transfer_id, 13);
    let Sent { report, missed } = sent(run.report).await;
    assert!(matches!(report, SendReport::Cancelled(_)), "{report:?}");
    assert_eq!(run.started.load(Ordering::SeqCst), 0);
    assert!(
        missed.is_empty(),
        "a slow peer is not asked again and again"
    );
}

#[tokio::test]
async fn an_accept_for_another_transfer_cancels_without_writing() {
    let pair = pair().await;
    let run = start(&pair, 10, Duration::ZERO, false);
    answer(&pair.peer, |_| accept(99, 5_000)).await;

    let cancel = next_cancel(&pair.peer).await;
    assert_eq!(cancel.transfer_id, 10);
    assert_eq!(cancel.reason, proto::HandoffCancelReason::SwitchFailed);
    let (report, started) = report(run.report, &run.started).await;
    assert_eq!(
        report,
        SendReport::Cancelled(proto::HandoffCancelReason::SwitchFailed)
    );
    assert_eq!(started, 0);
}

#[tokio::test]
async fn stopping_before_the_writes_cancels_with_shutdown() {
    let pair = pair().await;
    let run = start(&pair, 11, Duration::ZERO, true);
    answer(&pair.peer, |request| accept(request.transfer_id, 5_000)).await;

    let cancel = next_cancel(&pair.peer).await;
    assert_eq!(cancel.reason, proto::HandoffCancelReason::Shutdown);
    let (report, started) = report(run.report, &run.started).await;
    assert_eq!(
        report,
        SendReport::Cancelled(proto::HandoffCancelReason::Shutdown)
    );
    assert_eq!(started, 0);
}

/// The mouse can come back while the request of a keyboard that follows it waits
/// for its answer. No write starts then, and none does without a request when
/// the mouse came back earlier.
#[tokio::test]
async fn devices_that_need_not_follow_any_more_are_not_written() {
    let pair = pair().await;
    let plan = || {
        let entry = proto::EntryPoint::default();
        let sender = pair.peer.peer_key();
        FollowUp::new(sender, entry, &[], std::iter::empty(), Instant::now())
    };

    let waiting = plan();
    let follows = Some(waiting.validity());
    let run = start_following(&pair, 15, Duration::ZERO, false, follows);
    answer(&pair.peer, |request| {
        drop(waiting);
        accept(request.transfer_id, 5_000)
    })
    .await;
    let superseded = proto::HandoffCancelReason::Superseded;
    assert_eq!(next_cancel(&pair.peer).await.reason, superseded);
    let ended = report(run.report, &run.started).await;
    assert_eq!(ended, (SendReport::Cancelled(superseded), 0));

    let follows = Some(plan().validity());
    let run = start_following(&pair, 16, Duration::ZERO, false, follows);
    let (report, started) = report(run.report, &run.started).await;
    assert_eq!(report, SendReport::Withdrawn);
    assert_eq!(started, 0);
}

/// Sleep or a user switch can suspend device I/O while the request waits for
/// its answer. No write may start then, and the peer is told to disarm.
#[tokio::test]
async fn device_io_suspended_before_the_writes_cancels_without_writing() {
    let pair = pair().await;
    let run = start(&pair, 14, Duration::ZERO, false);
    assert!(run.io.suspend(), "the gate starts open");
    answer(&pair.peer, |request| accept(request.transfer_id, 5_000)).await;

    let cancel = next_cancel(&pair.peer).await;
    assert_eq!(cancel.transfer_id, 14);
    assert_eq!(cancel.reason, proto::HandoffCancelReason::SwitchFailed);
    let (report, started) = report(run.report, &run.started).await;
    assert_eq!(
        report,
        SendReport::Cancelled(proto::HandoffCancelReason::SwitchFailed)
    );
    assert_eq!(started, 0);
}

#[tokio::test]
async fn stopping_while_waiting_for_the_result_ends_the_transfer() {
    let pair = pair().await;
    let run = start(&pair, 12, Duration::ZERO, false);
    answer(&pair.peer, |request| accept(request.transfer_id, 5_000)).await;
    // Let the writes finish, then stop instead of answering.
    tokio::time::sleep(Duration::from_millis(50)).await;
    run.stop.send_replace(true);

    let (report, started) = report(run.report, &run.started).await;
    assert_eq!(report, SendReport::NoResult);
    assert_eq!(started, 2);
}

#[tokio::test]
async fn the_hardware_phase_needs_open_device_io_and_a_prepared_device() {
    let config = config(vec![configured(MOUSE, Some(1))]);
    let devices = LocalDevices::join(&config, &[record(MOUSE, DeviceKind::Mouse, 0x0a, true)])
        .outgoing(&peer());
    assert_eq!(devices.len(), 1);
    let (signal, hardware) = no_hardware();

    let unprepared = acquire_and_prepare(&hardware, &devices).await.err();
    assert_eq!(
        unprepared,
        Some(SendReport::NotStarted("a device could not be prepared"))
    );

    assert!(signal.suspend());
    let suspended = acquire_and_prepare(&hardware, &devices).await.err();
    assert_eq!(
        suspended,
        Some(SendReport::NotStarted("device I/O is suspended"))
    );
}

#[tokio::test]
async fn one_device_that_cannot_switch_keeps_every_device_here() {
    let config = config(vec![
        configured(MOUSE, Some(1)),
        configured(KEYBOARD, Some(1)),
    ]);
    let records = [
        record(MOUSE, DeviceKind::Mouse, 0x0a, true),
        record(KEYBOARD, DeviceKind::Keyboard, 0x0b, true),
    ];
    let devices = LocalDevices::join(&config, &records).outgoing(&peer());
    assert_eq!(devices.len(), 2);
    let started = Arc::new(AtomicUsize::new(0));
    let switch = || FakeSwitch {
        started: Arc::clone(&started),
        delay: Duration::ZERO,
    };

    // Both read-only preparations must be in flight before either returns.
    // The resulting writes are still ordered mouse first, then keyboard.
    let barrier = tokio::sync::Barrier::new(2);
    let parallel = tokio::time::timeout(
        WAIT,
        prepare_all(&devices, |_| async {
            barrier.wait().await;
            Ok(Some(switch()))
        }),
    )
    .await
    .expect("the second preparation must start before the first one returns")
    .expect("both devices prepare");
    assert_eq!(parallel[0].0, devices[0].identity);
    assert_eq!(parallel[1].0, devices[1].identity);
    assert_eq!(started.load(Ordering::SeqCst), 0);

    let split = prepare_all(&devices, |device| {
        let prepared = if device.identity == devices[0].identity {
            Ok(Some(switch()))
        } else {
            Err(PrepareHostSwitchError::CannotSwitch(
                HostSwitchError::HostSlotEmpty {
                    host: HostSlot::new(1).unwrap(),
                },
            ))
        };
        std::future::ready(prepared)
    })
    .await
    .err();
    assert_eq!(
        split,
        Some(SendReport::NotStarted("a device could not be prepared"))
    );

    // A device already on the peer's slot needs no write.
    let moved = prepare_all(&devices, |device| {
        let prepared = (device.identity == devices[0].identity).then(switch);
        std::future::ready(Ok(prepared))
    })
    .await
    .expect("the mouse still needs its switch");
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].0, devices[0].identity);
}

/// A keyboard the peer is said to hold goes along when it answers here. When
/// it does not, it is away, and that must not keep the mouse here. One that
/// answers but cannot switch is here, so the mouse stays with it.
#[tokio::test]
async fn a_claimed_device_goes_along_only_when_it_answers() {
    let config = config(vec![
        configured(MOUSE, Some(1)),
        configured(KEYBOARD, Some(1)),
    ]);
    let records = [
        record(MOUSE, DeviceKind::Mouse, 0x0a, true),
        record(KEYBOARD, DeviceKind::Keyboard, 0x0b, true),
    ];
    let mut devices = LocalDevices::join(&config, &records).outgoing(&peer());
    assert!(devices.iter().all(|device| !device.claimed));
    devices[1].claimed = true;
    let names = |switches: Vec<(proto::DeviceIdentity, ())>| -> Vec<String> {
        switches
            .into_iter()
            .map(|(device, ())| device.name)
            .collect()
    };

    let answered = prepare_all(&devices, |_| std::future::ready(Ok(Some(()))))
        .await
        .expect("both devices answer");
    assert_eq!(names(answered), [MOUSE, KEYBOARD]);

    let away = prepare_all(&devices, |device| {
        std::future::ready(if device.claimed {
            Err(PrepareHostSwitchError::NoAnswer(
                HostSwitchError::TargetNotFound,
            ))
        } else {
            Ok(Some(()))
        })
    })
    .await
    .expect("the mouse still moves");
    assert_eq!(names(away), [MOUSE]);

    let refused = prepare_all(&devices, |device| {
        std::future::ready(if device.claimed {
            Err(PrepareHostSwitchError::CannotSwitch(
                HostSwitchError::Hidpp("busy".to_owned()),
            ))
        } else {
            Ok(Some(()))
        })
    })
    .await
    .err();
    assert_eq!(
        refused,
        Some(SendReport::NotStarted("a device could not be prepared"))
    );
}

#[test]
fn transfer_ids_are_distinct_and_never_zero() {
    let ids: std::collections::HashSet<u64> = (0..1_000).map(|_| new_transfer_id().get()).collect();
    assert_eq!(ids.len(), 1_000);
    assert!(!ids.contains(&0));
}
