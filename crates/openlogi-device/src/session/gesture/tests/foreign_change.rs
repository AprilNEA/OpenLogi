//! Capture recovery after a client changes reporting or a mouse silently resets.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use hidpp::feature::{CreatableFeature as _, thumbwheel::ThumbwheelFeature};
use hidpp::protocol::v20::ErrorType;
use openlogi_core::device::UnitId;
use openlogi_fixture::RequestMatch;

use super::release::{KEY_DIVERTED, KEY_HANDED_BACK, capture_keyboard};
use super::*;
use crate::channel::scripted::feature_error;
use crate::device_io_channel;
use crate::replay::{ReplayChannelHandle, ReplayWriteBarrier};
use crate::session::capture::FINISHED_IDLE_PROBES;

const REPROG_INDEX: u8 = 2;
const WIRELESS: u8 = 5;
const ORIGINAL_UNIT: UnitId = UnitId::new([1, 2, 3, 4]);
const REPLACEMENT_UNIT: UnitId = UnitId::new([9; 4]);
const GESTURE_CID: u16 = reprog_controls::GESTURE_BUTTON_CID;
const MIDDLE_CID: u16 = 0x0052;
/// The software id of every request on a scripted channel.
const OWN_SW_ID: u8 = 0x01;
/// A software id that no request on a scripted channel carries.
const FOREIGN_SW_ID: u8 = 0x0a;
const DIVERTED_RAW_XY: u8 = 0x11;

/// Each control's `getCidReporting` flags byte and remap.
type ReportingState = Arc<Mutex<Reporting>>;
type Reporting = BTreeMap<u16, (u8, [u8; 2])>;

/// `None` once used.
type OtherClient = Arc<Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>>;

#[derive(Default)]
struct Wheel {
    mode: u8,
    unit_id: UnitId,
    /// Every read of the unit ID answers with this error.
    unit_error: Option<ErrorType>,
    disrupt_after: Option<(RepairWrite, Disruption)>,
    button_errors: BTreeMap<(u16, u8), ErrorType>,
    /// The next read of the first control is answered with the second one's
    /// state, as a late reply to an abandoned read would be.
    misdirected_read: Option<(u16, u16)>,
    status_error: Option<ErrorType>,
    write_error: Option<ErrorType>,
    suspend_on_status: Option<crate::DeviceIoSignal>,
}

/// A setting that idle recovery writes.
#[derive(Debug, Clone, Copy, PartialEq)]
enum RepairWrite {
    Wheel,
    Button(u16),
}

/// What happens to the mouse right after it applies a write.
enum Disruption {
    /// The mouse silently resets again.
    Reset,
    /// The computer suspends device I/O.
    Suspend(crate::DeviceIoSignal),
    /// The receiver stops naming the mouse.
    HideUnit,
    /// The mouse starts to refuse unit ID reads.
    RefuseUnit,
    /// Another mouse, with native settings, takes the receiver slot.
    ReplaceMouse,
}

impl Wheel {
    fn applied(&mut self, write: RepairWrite, buttons: &mut Reporting) {
        if let Some((_, disruption)) = self.disrupt_after.take_if(|(after, _)| *after == write) {
            match disruption {
                Disruption::Reset => self.reset(buttons),
                Disruption::Suspend(signal) => assert!(signal.suspend()),
                Disruption::HideUnit => self.unit_id = UnitId::UNKNOWN,
                Disruption::RefuseUnit => self.unit_error = Some(ErrorType::Unsupported),
                Disruption::ReplaceMouse => {
                    self.unit_id = REPLACEMENT_UNIT;
                    self.reset(buttons);
                }
            }
        }
    }

    fn answer_unit_read(&self, request: &[u8], mut response: Vec<u8>) -> Vec<u8> {
        if let Some(error) = self.unit_error {
            return feature_error(request, error.into());
        }
        response[5..9].copy_from_slice(self.unit_id.as_bytes());
        response
    }

    /// Return the wheel and every button to native reporting.
    fn reset(&mut self, buttons: &mut Reporting) {
        self.mode = 0;
        for (flags, _) in buttons.values_mut() {
            *flags = 0;
        }
    }
}

fn native_controls() -> ReportingState {
    Arc::new(Mutex::new(BTreeMap::from([
        (GESTURE_CID, (0x00, [0, 0])),
        (MIDDLE_CID, (0x00, [0, 0])),
    ])))
}

/// When `other_client` holds a sender, the first write to the middle button
/// also plays another client: it hands the gesture button back, and that
/// client's response goes out through the sender.
fn mouse(
    state: ReportingState,
    other_client: OtherClient,
    wheel: Option<Arc<Mutex<Wheel>>>,
) -> (ScriptedRawHidChannel, ReplayChannelHandle) {
    wireless_mouse(state, other_client, Arc::default(), wheel)
}

fn wireless_mouse(
    state: ReportingState,
    other_client: OtherClient,
    lose_write: Arc<AtomicBool>,
    wheel: Option<Arc<Mutex<Wheel>>>,
) -> (ScriptedRawHidChannel, ReplayChannelHandle) {
    ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        // A feature id for the root lookup, a control id for reporting.
        let id = u16::from_be_bytes([request[4], request[5]]);
        let mut state = state.lock().unwrap();
        let command = (request[2], request[3] >> 4);
        if let (REPROG_INDEX, function) = command
            && let Some(wheel) = &wheel
            && let Some(error) = wheel.lock().unwrap().button_errors.remove(&(id, function))
        {
            return Some(feature_error(request, error.into()));
        }
        match command {
            (0, 1) => response[4] = 4,
            (0, 0) if id == reprog_controls::FEATURE_ID => response[4] = REPROG_INDEX,
            (0, 0) if id == 0x1d4b => response[4] = WIRELESS,
            (0, 0) if id == ThumbwheelFeature::ID && wheel.is_some() => response[4] = 3,
            (0, 0) if id == 0x0003 && wheel.is_some() => response[4] = 4,
            (4, 0) => {
                let wheel = wheel.as_ref().unwrap().lock().unwrap();
                return Some(wheel.answer_unit_read(request, response));
            }
            (0, 0) => {}
            (3, 0) => response[4..9].copy_from_slice(&[0, 20, 0, 120, 1]),
            (3, 1) => {
                let mut wheel = wheel.as_ref().unwrap().lock().unwrap();
                if let Some(error) = wheel.status_error.take() {
                    return Some(feature_error(request, error.into()));
                }
                if let Some(signal) = wheel.suspend_on_status.take() {
                    assert!(signal.suspend());
                }
                response[4] = wheel.mode;
            }
            (3, 2) => {
                let mut wheel = wheel.as_ref().unwrap().lock().unwrap();
                if let Some(error) = wheel.write_error.take() {
                    return Some(feature_error(request, error.into()));
                }
                wheel.mode = request[4];
                wheel.applied(RepairWrite::Wheel, &mut state);
                return Some(request.to_vec());
            }
            (REPROG_INDEX, 0) => response[4] = 2,
            (REPROG_INDEX, 1) => {
                // Both controls are divertable; only the gesture button
                // reports raw XY.
                let (cid, raw_xy) = if request[4] == 0 {
                    (GESTURE_CID, 0x01)
                } else {
                    (MIDDLE_CID, 0x00)
                };
                response[4..6].copy_from_slice(&cid.to_be_bytes());
                response[8] = 0x20;
                response[12] = raw_xy;
            }
            (REPROG_INDEX, 2) => {
                let misdirected = wheel.as_ref().and_then(|wheel| {
                    let mut wheel = wheel.lock().unwrap();
                    wheel.misdirected_read.take_if(|(asked, _)| *asked == id)
                });
                let id = misdirected.map_or(id, |(_, answered)| answered);
                let (flags, remap) = state[&id];
                response[4..6].copy_from_slice(&id.to_be_bytes());
                response[6] = flags;
                response[7..9].copy_from_slice(&remap);
            }
            (REPROG_INDEX, 3) => {
                if lose_write.swap(false, Ordering::SeqCst) {
                    return None;
                }
                let (flags, remap) = state.get_mut(&id).unwrap();
                let written = request[6];
                // Each valid bit sits one above the setting it guards.
                for setting in [0x01, 0x10] {
                    if written & (setting << 1) != 0 {
                        *flags = (*flags & !setting) | (written & setting);
                    }
                }
                // Remap `0` keeps the current remap.
                if request[7..9] != [0, 0] {
                    remap.copy_from_slice(&request[7..9]);
                }
                if let Some(wheel) = &wheel {
                    wheel
                        .lock()
                        .unwrap()
                        .applied(RepairWrite::Button(id), &mut state);
                }
                if id == MIDDLE_CID
                    && let Some(sender) = other_client.lock().unwrap().take()
                {
                    state.insert(GESTURE_CID, (0x00, [0, 0]));
                    sender
                        .send(undivert_response(FOREIGN_SW_ID, GESTURE_CID, [0, 0]))
                        .unwrap();
                }
                return Some(request.to_vec());
            }
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    })
}

/// As the device sends it to every open handle, with diversion and raw XY
/// cleared.
fn undivert_response(sw_id: u8, cid: u16, remap: [u8; 2]) -> Vec<u8> {
    let mut report = vec![0; 20];
    report[..4].copy_from_slice(&[0x11, 0xff, REPROG_INDEX, 0x30 | sw_id]);
    report[4..6].copy_from_slice(&cid.to_be_bytes());
    report[6] = 0x22;
    report[7..9].copy_from_slice(&remap);
    report
}

fn requests(reports: &[Vec<u8>], function: u8, cid: u16) -> Vec<Vec<u8>> {
    reports
        .iter()
        .filter(|report| {
            report[2] == REPROG_INDEX
                && report[3] >> 4 == function
                && u16::from_be_bytes([report[4], report[5]]) == cid
        })
        .cloned()
        .collect()
}

/// The flags byte of each `setCidReporting` write to `cid`.
fn written_flags(reports: &[Vec<u8>], cid: u16) -> Vec<u8> {
    requests(reports, 3, cid).iter().map(|r| r[6]).collect()
}

pub(super) async fn written_until(
    handle: &ReplayChannelHandle,
    what: &str,
    done: impl Fn(&[Vec<u8>]) -> bool,
) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !done(&handle.written_reports()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("the session never wrote {what}"));
}

/// Shutdown and completion of either a keyboard or a gesture capture session.
pub(super) struct CaptureTask {
    pub(super) shutdown: oneshot::Sender<CaptureSessionStop>,
    pub(super) task: tokio::task::JoinHandle<Result<CaptureSessionOutcome, CaptureSessionFailure>>,
}

impl CaptureTask {
    pub(super) async fn stop(self) {
        self.shutdown.send(CaptureSessionStop::Shutdown).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(2), self.task)
            .await
            .expect("the session stops")
            .expect("the session task does not panic");
        assert!(matches!(outcome, Ok(CaptureSessionOutcome::Restored)));
    }
}

/// A gesture session with the gesture and middle buttons diverted.
struct Session {
    signal: crate::DeviceIoSignal,
    incoming: mpsc::UnboundedSender<Vec<u8>>,
    inputs: mpsc::UnboundedReceiver<CapturedInput>,
    finished_idle_probes: mpsc::UnboundedReceiver<()>,
    capture: CaptureTask,
}

impl Session {
    async fn start(raw: ScriptedRawHidChannel) -> Self {
        Self::start_on(raw, direct_route()).await
    }

    async fn start_on(raw: ScriptedRawHidChannel, route: DeviceRoute) -> Self {
        let incoming = raw.incoming_sender();
        let registry = publish(raw, &route).await;
        Self::start_published(registry, route, incoming)
    }

    fn start_published(
        registry: ChannelRegistry,
        route: DeviceRoute,
        incoming: mpsc::UnboundedSender<Vec<u8>>,
    ) -> Self {
        let (sink, inputs) = mpsc::unbounded_channel();
        let (shutdown, shutdown_rx) = oneshot::channel();
        let (signal, device_io) = device_io_channel();
        let (finished, finished_idle_probes) = mpsc::unbounded_channel();
        let task = tokio::spawn(FINISHED_IDLE_PROBES.scope(finished, async move {
            let spec = CaptureSpec {
                capture_thumbwheel: true,
                controls: vec![
                    captured(GESTURE_CID, ButtonId::GestureButton, CaptureRole::Source),
                    captured(MIDDLE_CID, ButtonId::MiddleClick, CaptureRole::Press),
                ],
                ..CaptureSpec::default()
            };
            let host = CaptureHost {
                sink,
                shutdown: shutdown_rx,
                channel_slot: Arc::new(RwLock::new(None)),
                registry: &registry,
                device_io,
            };
            run_capture_session(route, spec, host).await
        }));
        Self {
            signal,
            incoming,
            inputs,
            finished_idle_probes,
            capture: CaptureTask { shutdown, task },
        }
    }

    async fn stop(self) {
        self.capture.stop().await;
    }
}

#[tokio::test]
async fn another_clients_undivert_is_answered_and_this_channels_own_is_not() {
    let state = native_controls();
    let (raw, handle) = mouse(Arc::clone(&state), OtherClient::default(), None);
    let incoming = raw.incoming_sender();
    let session = Session::start(raw).await;

    // Arming has finished once the session looks up `0x1d4b`.
    written_until(&handle, "the wireless lookup", |reports| {
        reports
            .iter()
            .any(|report| report[2] == 0 && report[3] >> 4 == 0 && report[4..6] == [0x1d, 0x4b])
    })
    .await;
    let armed = handle.written_reports();
    assert_eq!(requests(&armed, 3, GESTURE_CID).len(), 1);
    assert_eq!(requests(&armed, 3, MIDDLE_CID).len(), 1);

    // The response to the middle button's write carries this channel's own
    // software id, so it may answer a request of this channel: the session must
    // leave it alone. The gesture button's carries another client's id.
    let remap = [0x00, 0x56];
    for (cid, remap) in [(GESTURE_CID, remap), (MIDDLE_CID, [0, 0])] {
        state.lock().unwrap().insert(cid, (0x00, remap));
    }
    incoming
        .send(undivert_response(OWN_SW_ID, MIDDLE_CID, [0, 0]))
        .unwrap();
    incoming
        .send(undivert_response(FOREIGN_SW_ID, GESTURE_CID, remap))
        .unwrap();

    written_until(&handle, "the gesture button's re-divert", |reports| {
        requests(reports, 3, GESTURE_CID).len() == 2
    })
    .await;
    let reports = handle.written_reports();
    let reads = requests(&reports, 2, GESTURE_CID);
    assert_eq!(
        reads.len(),
        2,
        "arming and the change each read the control once"
    );
    let redivert = &requests(&reports, 3, GESTURE_CID)[1];
    let [cid_hi, cid_lo] = GESTURE_CID.to_be_bytes();
    assert_eq!(
        redivert[4..9],
        [cid_hi, cid_lo, 0x33, 0, 0],
        "the re-divert restores diversion and raw XY, and writes no remap"
    );
    assert_eq!(
        state.lock().unwrap()[&GESTURE_CID],
        (DIVERTED_RAW_XY, remap),
        "the other client's remap survives the re-divert"
    );
    // The middle button's response was handled first, so any answer to it
    // would already be written.
    assert_eq!(
        requests(&reports, 2, MIDDLE_CID).len(),
        1,
        "only arming reads the middle button"
    );
    assert_eq!(
        requests(&reports, 3, MIDDLE_CID).len(),
        1,
        "only arming writes the middle button"
    );

    session.stop().await;
}

#[tokio::test]
async fn a_change_while_arming_continues_is_answered_once_capture_runs() {
    // Another client hands the gesture button back right after the session
    // armed it, while the session still arms the middle button. Its only
    // report of the change arrives before capture runs.
    let state = native_controls();
    let other_client = OtherClient::default();
    let (raw, handle) = mouse(Arc::clone(&state), Arc::clone(&other_client), None);
    *other_client.lock().unwrap() = Some(raw.incoming_sender());
    let session = Session::start(raw).await;

    written_until(&handle, "the gesture button's re-divert", |reports| {
        requests(reports, 3, GESTURE_CID).len() == 2
    })
    .await;
    assert!(
        other_client.lock().unwrap().is_none(),
        "the other client's change happened while arming"
    );
    let reports = handle.written_reports();
    assert_eq!(
        requests(&reports, 2, GESTURE_CID).len(),
        2,
        "arming and the change each read the control once"
    );
    assert_eq!(state.lock().unwrap()[&GESTURE_CID].0, DIVERTED_RAW_XY);

    session.stop().await;
}

/// The reply to the first write after the wake is lost.
async fn missed_wake_write() -> (Session, ChannelRegistry, ReplayChannelHandle) {
    let (session, registry, handle, native) = wake_write_in_progress().await;
    native.release();
    (session, registry, handle)
}

/// A Bolt mouse power cycles without the receiver going away. The host has
/// accepted the first write after the wake and has not finished it.
async fn wake_write_in_progress() -> (
    Session,
    ChannelRegistry,
    ReplayChannelHandle,
    ReplayWriteBarrier,
) {
    let lose_write = Arc::new(AtomicBool::new(false));
    let state = native_controls();
    let (raw, handle) = wireless_mouse(
        Arc::clone(&state),
        OtherClient::default(),
        Arc::clone(&lose_write),
        None,
    );
    let incoming = raw.incoming_sender();
    let route = DeviceRoute::Bolt {
        receiver_uid: "receiver".into(),
        slot: 2,
    };
    let registry = publish(raw, &route).await;
    let session = Session::start_published(registry.clone(), route, incoming.clone());
    wait_until_armed(&handle).await;
    // The monitor answers a foreign change only after it has subscribed
    // to wake reports. Wait for its read before sending the broadcast.
    let mut echo = undivert_response(FOREIGN_SW_ID, GESTURE_CID, [0, 0]);
    echo[1] = 2;
    incoming.send(echo).unwrap();
    written_until(&handle, "the monitor's read", |reports| {
        requests(reports, 2, GESTURE_CID).len() == 2
    })
    .await;
    for (flags, _) in state.lock().unwrap().values_mut() {
        *flags = 0;
    }
    lose_write.store(true, Ordering::SeqCst);
    let mut broadcast = vec![0; 20];
    broadcast[..7].copy_from_slice(&[0x11, 2, WIRELESS, 0, 1, 1, 1]);
    let [cid_hi, cid_lo] = GESTURE_CID.to_be_bytes();
    let mut divert = [0; 20];
    divert[..7].copy_from_slice(&[0x11, 2, REPROG_INDEX, 0x30, cid_hi, cid_lo, 0x33]);
    let native = handle.hold_next_write_completion(RequestMatch::Hidpp20, &divert);
    incoming.send(broadcast).unwrap();
    tokio::time::timeout(Duration::from_secs(5), native.write_accepted())
        .await
        .expect("the wake diverts the gesture button again");
    (session, registry, handle, native)
}

#[tokio::test]
async fn bolt_wake_stops_writing_when_inventory_withdraws_the_route() {
    let (session, registry, handle) = missed_wake_write().await;
    registry.remove_node(&NodeId::from("mouse-node".to_owned()));
    let outcome = tokio::time::timeout(Duration::from_secs(1), session.capture.task)
        .await
        .expect("stop without waiting for a timeout for each control")
        .unwrap()
        .unwrap();
    assert!(matches!(outcome, CaptureSessionOutcome::RestorePending(_)));
    assert_eq!(requests(&handle.written_reports(), 3, MIDDLE_CID).len(), 1);
}

/// The write would otherwise land after the restore that goes through the
/// route's next channel, and leave the button diverted with no listener.
#[tokio::test]
async fn a_withdrawn_wake_waits_for_the_write_the_host_accepted() {
    let (mut session, registry, handle, native) = wake_write_in_progress().await;
    registry.remove_node(&NodeId::from("mouse-node".to_owned()));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), &mut session.capture.task)
            .await
            .is_err(),
        "the session must not finish before its native write"
    );
    native.release();
    let outcome = tokio::time::timeout(Duration::from_secs(1), session.capture.task)
        .await
        .expect("no reply is awaited on a withdrawn channel")
        .unwrap()
        .unwrap();
    assert!(matches!(outcome, CaptureSessionOutcome::RestorePending(_)));
    assert_eq!(requests(&handle.written_reports(), 3, MIDDLE_CID).len(), 1);
}

#[tokio::test]
async fn bolt_wake_cannot_leave_a_partly_armed_session_running() {
    let (session, registry, handle) = missed_wake_write().await;
    let outcome = tokio::time::timeout(Duration::from_secs(7), session.capture.task)
        .await
        .expect("the manager must get a chance to arm the whole session again")
        .unwrap()
        .unwrap();
    assert!(matches!(outcome, CaptureSessionOutcome::Restored));
    tokio::time::timeout(Duration::from_secs(1), registry.failed_wake_reported())
        .await
        .expect("the native wheel and other volatile settings need another pass");
    let route = DeviceRoute::Bolt {
        receiver_uid: "receiver".into(),
        slot: 2,
    };
    let successor = Session::start_published(registry, route, session.incoming);
    written_until(&handle, "both successor diversions", |reports| {
        [GESTURE_CID, MIDDLE_CID].into_iter().all(|cid| {
            requests(reports, 3, cid)
                .last()
                .is_some_and(|write| write[6] & 1 != 0)
        })
    })
    .await;
    successor.stop().await;
}

#[tokio::test]
async fn idle_probe_recovers_a_silent_reset_on_a_responsive_mouse() {
    let (mut session, handle, state, wheel) = create_test_context().await;
    assert_eq!(wheel.lock().unwrap().mode, 1);
    assert_eq!(state.lock().unwrap()[&GESTURE_CID].0, DIVERTED_RAW_XY);

    // The mouse still replies, but lost its volatile settings without a broadcast.
    wheel.lock().unwrap().mode = 0;
    let remap = [0, 0x56];
    state.lock().unwrap().insert(GESTURE_CID, (0, remap));
    run_idle_probe(&mut session, &handle).await;

    assert_eq!(wheel.lock().unwrap().mode, 1);
    assert_eq!(
        state.lock().unwrap()[&GESTURE_CID],
        (DIVERTED_RAW_XY, remap)
    );
    let reports = handle.written_reports();
    assert_eq!(requests(&reports, 3, GESTURE_CID).len(), 2);
    assert_eq!(requests(&reports, 3, MIDDLE_CID).len(), 1);
    session.stop().await;
    assert_eq!(wheel.lock().unwrap().mode, 0);
}

#[tokio::test]
async fn an_idle_probe_lasts_until_a_delayed_reply_lets_the_next_repair_finish() {
    let (mut session, handle, state, wheel) = create_test_context().await;
    let gesture_write = requests(&handle.written_reports(), 3, GESTURE_CID).remove(0);
    let held = handle.hold_next_response(openlogi_fixture::RequestMatch::Hidpp20, &gesture_write);
    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;

    let mut probe = Box::pin(run_idle_probe(&mut session, &handle));
    // The probe itself moves this clock past the idle interval.
    let returned_early = tokio::time::timeout(Duration::from_secs(21 + 2), async {
        tokio::select! {
            biased;
            () = &mut probe => true,
            () = held.request_written() => {
                tokio::time::timeout(Duration::from_millis(100), &mut probe).await.is_ok()
            }
        }
    })
    .await
    .expect("the gesture button's repair is written");
    let lost_during_delay = lost_controls(&state, &wheel);
    held.release();

    assert!(
        !returned_early,
        "the helper returned while the gesture button's repair waited for its reply"
    );
    assert_eq!(lost_during_delay, [RepairWrite::Button(MIDDLE_CID)]);
    tokio::time::timeout(Duration::from_secs(2), probe)
        .await
        .expect("the reply lets the probe finish");
    assert_captured(&state, &wheel);
    session.stop().await;
}

#[tokio::test]
async fn idle_probe_recovers_buttons_lost_before_the_wheel_reads_native() {
    let (mut session, handle, state, wheel) = create_test_context().await;

    // An MX Master 4 read native on every button while its wheel still read
    // diverted. The wheel read native only at the next check.
    lose_buttons(&state);
    run_idle_probe(&mut session, &handle).await;
    wheel.lock().unwrap().mode = 0;
    run_idle_probe(&mut session, &handle).await;

    assert_captured(&state, &wheel);
    session.stop().await;
}

#[tokio::test]
async fn idle_probe_recovers_from_a_second_reset_after_any_repair_write() {
    for write in [
        RepairWrite::Wheel,
        RepairWrite::Button(GESTURE_CID),
        RepairWrite::Button(MIDDLE_CID),
    ] {
        let (mut session, handle, state, wheel) = create_test_context().await;
        lose_buttons(&state);
        wheel.lock().unwrap().mode = 0;
        wheel.lock().unwrap().disrupt_after = Some((write, Disruption::Reset));

        run_idle_probe(&mut session, &handle).await;
        assert!(wheel.lock().unwrap().disrupt_after.is_none());
        run_idle_probe(&mut session, &handle).await;

        assert_eq!(lost_controls(&state, &wheel), [], "reset after {write:?}");
        session.stop().await;
    }
}

#[tokio::test]
async fn idle_probe_recovers_buttons_when_repair_was_blocked_after_the_wheel_write() {
    for suspend in [true, false] {
        let (mut session, handle, state, wheel) = create_test_context_on(bolt_route()).await;
        let before = handle.written_reports().len();
        lose_buttons(&state);
        wheel.lock().unwrap().mode = 0;
        let disruption = if suspend {
            Disruption::Suspend(session.signal.clone())
        } else {
            Disruption::HideUnit
        };
        wheel.lock().unwrap().disrupt_after = Some((RepairWrite::Wheel, disruption));

        run_idle_probe(&mut session, &handle).await;
        assert_last_repair(&handle.written_reports()[before..], RepairWrite::Wheel);
        if suspend {
            assert!(session.signal.resume());
        } else {
            wheel.lock().unwrap().unit_id = ORIGINAL_UNIT;
        }
        run_idle_probe(&mut session, &handle).await;

        assert_eq!(lost_controls(&state, &wheel), [], "suspend: {suspend}");
        session.stop().await;
    }
}

#[tokio::test]
async fn idle_probe_leaves_a_healthy_mouse_alone() {
    let (mut session, handle, _, _) = create_test_context().await;
    let before = handle.written_reports().len();

    run_idle_probe(&mut session, &handle).await;

    session.stop().await;
    let reports = handle.written_reports();
    assert_eq!(
        reports.len() - before,
        4,
        "one probe and three restore writes"
    );
    assert_eq!(requests(&reports, 3, MIDDLE_CID).len(), 2);
    assert_eq!(
        requests(&reports, 3, GESTURE_CID).len(),
        2,
        "arm and restore only"
    );
    assert_eq!(
        reports
            .iter()
            .filter(|r| r[2] == 3 && r[3] >> 4 == 2)
            .count(),
        2
    );
}

#[tokio::test]
async fn idle_probe_does_not_infer_a_reset_from_an_unknown_mode() {
    let (mut session, handle, _, wheel) = create_test_context().await;
    wheel.lock().unwrap().mode = 0xff;

    let before = handle.written_reports().len();
    run_idle_probe(&mut session, &handle).await;

    assert_eq!(wheel.lock().unwrap().mode, 0xff);
    session.stop().await;
    let reports = handle.written_reports();
    assert!(
        !reports[before..]
            .iter()
            .any(|r| r[2] == 0 && r[3] >> 4 == 1),
        "a status response already proves delivery"
    );
    assert_eq!(
        reports
            .iter()
            .filter(|r| r[2] == 3 && r[3] >> 4 == 2)
            .count(),
        2,
        "arm and restore only"
    );
}

#[tokio::test]
async fn wheel_repair_preserves_the_release_of_a_held_button() {
    let (mut session, handle, _, wheel) = create_test_context().await;
    while let Ok(input) = session.inputs.try_recv() {
        assert!(matches!(input, CapturedInput::ButtonDiverted(_)));
    }
    let mut report = vec![0; 20];
    report[..4].copy_from_slice(&[0x11, 0xff, REPROG_INDEX, 0]);
    report[4..6].copy_from_slice(&MIDDLE_CID.to_be_bytes());
    session.incoming.send(report.clone()).unwrap();
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), session.inputs.recv())
            .await
            .unwrap(),
        Some(CapturedInput::ButtonDown(ButtonId::MiddleClick))
    );

    wheel.lock().unwrap().mode = 0;
    run_idle_probe(&mut session, &handle).await;
    assert_eq!(wheel.lock().unwrap().mode, 1);
    report[4..6].fill(0);
    session.incoming.send(report).unwrap();

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), session.inputs.recv())
            .await
            .expect("the held button must still release"),
        Some(CapturedInput::ButtonUp(ButtonId::MiddleClick))
    );
    session.stop().await;
}

#[tokio::test]
async fn idle_probe_retries_failed_button_reads_and_writes_after_the_wheel_recovers() {
    for function in [2, 3] {
        let (mut session, handle, state, wheel) = create_test_context().await;
        wheel.lock().unwrap().mode = 0;
        wheel
            .lock()
            .unwrap()
            .button_errors
            .insert((GESTURE_CID, function), ErrorType::Busy);
        state.lock().unwrap().insert(GESTURE_CID, (0, [0, 0]));

        run_idle_probe(&mut session, &handle).await;
        assert_eq!(wheel.lock().unwrap().mode, 1);
        assert_eq!(state.lock().unwrap()[&GESTURE_CID].0, 0);
        run_idle_probe(&mut session, &handle).await;

        assert_eq!(state.lock().unwrap()[&GESTURE_CID].0, DIVERTED_RAW_XY);
        assert_eq!(requests(&handle.written_reports(), 3, MIDDLE_CID).len(), 1);
        session.stop().await;
    }
}

#[tokio::test]
async fn idle_probe_retries_only_the_button_whose_read_got_another_buttons_reply() {
    let (mut session, handle, state, wheel) = create_test_context().await;
    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;
    wheel.lock().unwrap().misdirected_read = Some((GESTURE_CID, MIDDLE_CID));

    run_idle_probe(&mut session, &handle).await;
    assert!(wheel.lock().unwrap().misdirected_read.is_none());
    assert_eq!(
        lost_controls(&state, &wheel),
        [RepairWrite::Button(GESTURE_CID)]
    );
    let before = handle.written_reports().len();
    run_idle_probe(&mut session, &handle).await;

    assert_captured(&state, &wheel);
    let reports = handle.written_reports()[before..].to_vec();
    assert_eq!(requests(&reports, 2, GESTURE_CID).len(), 1);
    assert_eq!(repair_count(&reports), 1, "only the gesture button's");
    assert!(requests(&reports, 2, MIDDLE_CID).is_empty());
    session.stop().await;
}

#[tokio::test]
async fn idle_probe_still_finds_a_reset_after_a_malformed_wheel_status() {
    let (mut session, handle, state, wheel) = create_test_context().await;
    wheel.lock().unwrap().mode = 0xff;
    run_idle_probe(&mut session, &handle).await;

    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;
    run_idle_probe(&mut session, &handle).await;

    assert_captured(&state, &wheel);
    session.stop().await;
}

#[tokio::test]
async fn a_foreign_change_does_not_retry_an_unsupported_repair() {
    let (mut session, handle, state, wheel) = create_test_context().await;
    state.lock().unwrap().insert(GESTURE_CID, (0, [0, 0]));
    {
        let mut wheel = wheel.lock().unwrap();
        wheel.mode = 0;
        wheel
            .button_errors
            .insert((GESTURE_CID, 3), ErrorType::Unsupported);
    }
    run_idle_probe(&mut session, &handle).await;
    assert_eq!(wheel.lock().unwrap().mode, 1);
    let before = handle.written_reports().len();

    for cid in [GESTURE_CID, MIDDLE_CID] {
        session
            .incoming
            .send(undivert_response(FOREIGN_SW_ID, cid, [0, 0]))
            .unwrap();
    }
    written_until(&handle, "the following middle button read", |reports| {
        !requests(&reports[before..], 2, MIDDLE_CID).is_empty()
    })
    .await;

    let reports = handle.written_reports();
    assert!(requests(&reports[before..], 2, GESTURE_CID).is_empty());
    assert!(requests(&reports[before..], 3, GESTURE_CID).is_empty());
    session.stop().await;
}

#[tokio::test]
async fn idle_probe_retries_only_the_busy_button_after_a_definitive_error() {
    for error in [
        ErrorType::InvalidArgument,
        ErrorType::LogitechInternal,
        ErrorType::Unsupported,
        ErrorType::InvalidFeatureIndex,
        ErrorType::InvalidFunctionId,
        ErrorType::OutOfRange,
    ] {
        for function in [2, 3] {
            let (mut session, handle, state, wheel) = create_test_context().await;
            lose_buttons(&state);
            {
                let mut wheel = wheel.lock().unwrap();
                wheel.mode = 0;
                wheel.button_errors.insert((GESTURE_CID, function), error);
                wheel.button_errors.insert((MIDDLE_CID, 3), ErrorType::Busy);
            }
            run_idle_probe(&mut session, &handle).await;
            assert_eq!(wheel.lock().unwrap().mode, 1);
            assert!(wheel.lock().unwrap().button_errors.is_empty());
            let before = handle.written_reports().len();

            run_idle_probe(&mut session, &handle).await;
            assert_eq!(state.lock().unwrap()[&MIDDLE_CID].0 & 1, 1);
            // Another silent reset must still repair the supported button.
            state.lock().unwrap().insert(MIDDLE_CID, (0, [0, 0]));
            wheel.lock().unwrap().mode = 0;
            run_idle_probe(&mut session, &handle).await;
            assert_eq!(wheel.lock().unwrap().mode, 1);

            let reports = handle.written_reports();
            for op in [2, 3] {
                assert!(
                    requests(&reports[before..], op, GESTURE_CID).is_empty(),
                    "{error:?} from function {function} triggered another call to {op}"
                );
            }
            assert_eq!(requests(&reports[before..], 3, MIDDLE_CID).len(), 2);
            assert_eq!(state.lock().unwrap()[&MIDDLE_CID].0 & 1, 1);
            session.stop().await;
        }
    }
}

#[tokio::test]
async fn unsupported_wheel_status_at_arming_keeps_capture_and_uses_root_pings() {
    let (raw, handle, _, wheel) = create_mouse();
    wheel.lock().unwrap().status_error = Some(ErrorType::Unsupported);
    let mut session = Session::start_on(raw, direct_route()).await;
    wait_until_armed(&handle).await;
    assert_eq!(wheel.lock().unwrap().mode, 1);

    assert_idle_ping(&mut session, &handle).await;
    session.stop().await;
    assert_eq!(wheel.lock().unwrap().mode, 0);
}

#[tokio::test]
async fn a_malformed_wheel_status_at_arming_still_lets_the_idle_probe_find_a_reset() {
    let (raw, handle, state, wheel) = create_mouse();
    wheel.lock().unwrap().mode = 0xff;
    let mut session = Session::start_on(raw, direct_route()).await;
    wait_until_armed(&handle).await;
    assert_captured(&state, &wheel);

    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;
    run_idle_probe(&mut session, &handle).await;

    assert_captured(&state, &wheel);
    session.stop().await;
}

#[tokio::test]
async fn idle_probe_stops_reading_a_refused_status_but_retries_a_busy_read() {
    let (mut session, handle, _, wheel) = create_test_context().await;
    for error in [ErrorType::Busy, ErrorType::InvalidFunctionId] {
        wheel.lock().unwrap().status_error = Some(error);
        run_idle_probe(&mut session, &handle).await;
        assert!(wheel.lock().unwrap().status_error.is_none());
    }

    assert_idle_ping(&mut session, &handle).await;
    session.stop().await;
}

#[tokio::test]
async fn unsupported_wheel_repair_stops_writes_but_keeps_pending_button_retries() {
    let (mut session, handle, state, wheel) = create_test_context().await;
    state.lock().unwrap().insert(MIDDLE_CID, (0, [0, 0]));
    {
        let mut wheel = wheel.lock().unwrap();
        wheel.mode = 0;
        wheel.write_error = Some(ErrorType::InvalidArgument);
        wheel.button_errors.insert((MIDDLE_CID, 3), ErrorType::Busy);
    }
    run_idle_probe(&mut session, &handle).await;
    assert!(wheel.lock().unwrap().write_error.is_none());
    assert_eq!(state.lock().unwrap()[&MIDDLE_CID].0 & 1, 0);
    let before = handle.written_reports().len();

    run_idle_probe(&mut session, &handle).await;
    assert_eq!(state.lock().unwrap()[&MIDDLE_CID].0 & 1, 1);
    assert_idle_ping(&mut session, &handle).await;
    session.stop().await;
    assert!(
        !handle.written_reports()[before..]
            .iter()
            .any(|r| { r[2] == 3 && r[3] >> 4 == 2 && r[4] == 1 }),
        "only the restore may write to the wheel"
    );
}

async fn assert_idle_ping(session: &mut Session, handle: &ReplayChannelHandle) {
    let before = handle.written_reports().len();
    run_idle_probe(session, handle).await;
    let reports = handle.written_reports();
    let probe = &reports[before];
    assert_eq!((probe[2], probe[3] >> 4), (0, 1), "expected a root ping");
}

#[tokio::test]
async fn idle_probe_retries_a_refused_wheel_write() {
    let (mut session, handle, state, wheel) = create_test_context().await;
    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;
    wheel.lock().unwrap().write_error = Some(ErrorType::Busy);

    run_idle_probe(&mut session, &handle).await;
    assert_eq!(wheel.lock().unwrap().mode, 0);
    run_idle_probe(&mut session, &handle).await;

    assert_captured(&state, &wheel);
    session.stop().await;
}

#[tokio::test]
async fn suspension_during_the_probe_defers_repair_until_resume() {
    let (mut session, handle, _, wheel) = create_test_context().await;
    wheel.lock().unwrap().mode = 0;
    wheel.lock().unwrap().suspend_on_status = Some(session.signal.clone());
    let before = handle.written_reports().len();

    run_idle_probe(&mut session, &handle).await;
    assert!(wheel.lock().unwrap().suspend_on_status.is_none());
    assert_eq!(wheel.lock().unwrap().mode, 0);
    advance_to_probe(&mut session, &handle).await;
    assert!(session.signal.resume());
    run_idle_probe(&mut session, &handle).await;

    assert_eq!(wheel.lock().unwrap().mode, 1);
    // The first request after the suspended read must be a fresh status
    // check. A repair based on the old response would precede that check.
    let reports = handle.written_reports();
    assert_eq!(reports[before + 1][2..4], reports[before][2..4]);
    session.stop().await;
}

#[tokio::test]
async fn receiver_identity_timeout_retries_before_diverting_and_can_recover() {
    let route = bolt_route();
    let (raw, handle, state, wheel) = create_mouse();
    let incoming = raw.incoming_sender();
    let registry = publish(raw, &route).await;
    let held = handle.hold_next_response(
        openlogi_fixture::RequestMatch::Hidpp20,
        &[0x10, 1, 4, 0, 0, 0, 0],
    );
    let first = Session::start_published(registry.clone(), route.clone(), incoming.clone());
    tokio::time::timeout(Duration::from_secs(2), held.request_written())
        .await
        .expect("the first unit ID request reached the receiver");

    let deadline = hidpp::channel::SEND_RESPONSE_TIMEOUT + Duration::from_secs(2);
    let failure = tokio::time::timeout(deadline, first.capture.task)
        .await
        .expect("a timeout must end arming so the supervisor can retry")
        .unwrap()
        .err()
        .expect("arming must fail");
    assert!(failure.into_parts().1.is_none());
    assert!(
        !handle
            .written_reports()
            .iter()
            .any(|r| matches!((r[2], r[3] >> 4), (REPROG_INDEX, 3) | (3, 2)))
    );

    held.release();
    let mut session = Session::start_published(registry, route, incoming);
    wait_until_armed(&handle).await;
    wheel.lock().unwrap().mode = 0;
    state.lock().unwrap().insert(GESTURE_CID, (0, [0, 0]));
    run_idle_probe(&mut session, &handle).await;
    assert_captured(&state, &wheel);
    session.stop().await;
}

#[tokio::test]
async fn zero_receiver_unit_allows_capture_but_never_adopts_a_later_identity() {
    let (raw, handle, state, wheel) = create_mouse();
    wheel.lock().unwrap().unit_id = UnitId::UNKNOWN;
    let mut session = Session::start_on(raw, bolt_route()).await;
    wait_until_armed(&handle).await;
    assert_eq!(wheel.lock().unwrap().mode, 1);
    let before = handle.written_reports().len();

    {
        let mut wheel = wheel.lock().unwrap();
        wheel.unit_id = ORIGINAL_UNIT;
        wheel.mode = 0;
    }
    state.lock().unwrap().insert(GESTURE_CID, (0, [0, 0]));
    run_idle_probe(&mut session, &handle).await;
    session.stop().await;

    assert_eq!(repair_count(&handle.written_reports()[before..]), 0);
}

#[tokio::test]
async fn a_refused_bolt_identity_at_arming_keeps_capture_without_idle_repair() {
    assert_capture_without_idle_repair(bolt_route(), ErrorType::InvalidArgument).await;
}

#[tokio::test]
async fn a_refused_unifying_identity_at_arming_keeps_capture_without_idle_repair() {
    let route = DeviceRoute::Unifying {
        receiver_uid: "receiver".into(),
        slot: 1,
    };
    assert_capture_without_idle_repair(route, ErrorType::Unsupported).await;
}

async fn assert_capture_without_idle_repair(route: DeviceRoute, refusal: ErrorType) {
    let (raw, handle, state, wheel) = create_mouse();
    wheel.lock().unwrap().unit_error = Some(refusal);
    let mut session = Session::start_on(raw, route).await;
    wait_until_armed(&handle).await;
    assert_captured(&state, &wheel);

    assert_no_idle_repair_after_a_reset(&mut session, &handle, &state, &wheel).await;

    session.stop().await;
    assert_eq!(identity_reads(&handle.written_reports()), 1);
}

#[tokio::test]
async fn a_refused_identity_before_the_wheel_repair_ends_idle_repair_for_the_session() {
    let (mut session, handle, state, wheel) = create_test_context_on(bolt_route()).await;
    let before = handle.written_reports().len();
    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;
    wheel.lock().unwrap().unit_error = Some(ErrorType::InvalidArgument);

    run_idle_probe(&mut session, &handle).await;

    let reports = handle.written_reports()[before..].to_vec();
    assert_eq!(identity_reads(&reports), 1);
    assert_eq!(repair_count(&reports), 0);
    assert_no_idle_repair_after_a_reset(&mut session, &handle, &state, &wheel).await;
    session.stop().await;
}

#[tokio::test]
async fn a_refused_identity_before_a_button_repair_ends_idle_repair_for_the_session() {
    let (mut session, handle, state, wheel) = create_test_context_on(bolt_route()).await;
    let before = handle.written_reports().len();
    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;
    wheel.lock().unwrap().disrupt_after = Some((RepairWrite::Wheel, Disruption::RefuseUnit));

    run_idle_probe(&mut session, &handle).await;

    let reports = handle.written_reports()[before..].to_vec();
    assert_eq!(identity_reads(&reports), 2, "the wheel and one button");
    assert_eq!(repair_count(&reports), 1);
    assert_last_repair(&reports, RepairWrite::Wheel);
    assert_no_idle_repair_after_a_reset(&mut session, &handle, &state, &wheel).await;
    session.stop().await;
}

/// The unit ID reads normally again, so only the session's own memory of the
/// refusal can hold back a repair.
async fn assert_no_idle_repair_after_a_reset(
    session: &mut Session,
    handle: &ReplayChannelHandle,
    state: &ReportingState,
    wheel: &Mutex<Wheel>,
) {
    wheel.lock().unwrap().unit_error = None;
    lose_buttons(state);
    wheel.lock().unwrap().mode = 0;
    for _ in 0..2 {
        let before = handle.written_reports().len();
        run_idle_probe(session, handle).await;
        let requests: Vec<_> = handle.written_reports()[before..]
            .iter()
            .map(|r| (r[2], r[3] >> 4))
            .collect();
        assert_eq!(requests, [(0, 1)], "only a root ping");
    }
}

#[tokio::test]
async fn idle_repair_retries_a_busy_receiver_identity() {
    let (mut session, handle, state, wheel) = create_test_context_on(bolt_route()).await;
    let before = handle.written_reports().len();
    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;
    wheel.lock().unwrap().unit_error = Some(ErrorType::Busy);

    run_idle_probe(&mut session, &handle).await;
    assert_eq!(repair_count(&handle.written_reports()[before..]), 0);
    wheel.lock().unwrap().unit_error = None;
    run_idle_probe(&mut session, &handle).await;

    assert_captured(&state, &wheel);
    session.stop().await;
}

#[tokio::test]
async fn idle_repair_checks_the_receiver_unit_before_each_write() {
    for (unit_id, expected_repairs) in [
        (ORIGINAL_UNIT, 3),
        (REPLACEMENT_UNIT, 0),
        (UnitId::UNKNOWN, 0),
    ] {
        let (mut session, handle, state, wheel) = create_test_context_on(bolt_route()).await;
        let before = handle.written_reports().len();
        lose_buttons(&state);
        wheel.lock().unwrap().mode = 0;
        wheel.lock().unwrap().unit_id = unit_id;

        run_idle_probe(&mut session, &handle).await;
        session.stop().await;

        let reports = &handle.written_reports()[before..];
        assert_eq!(repair_count(reports), expected_repairs, "unit {unit_id:?}");
        for pair in reports.windows(2).filter(|pair| is_repair(&pair[1])) {
            assert_eq!(
                (pair[0][2], pair[0][3] >> 4),
                (4, 0),
                "each repair follows its own unit ID read"
            );
        }
    }
}

#[tokio::test]
async fn idle_repair_writes_nothing_after_another_mouse_takes_the_slot() {
    for write in [
        RepairWrite::Wheel,
        RepairWrite::Button(GESTURE_CID),
        RepairWrite::Button(MIDDLE_CID),
    ] {
        let (mut session, handle, state, wheel) = create_test_context_on(bolt_route()).await;
        let before = handle.written_reports().len();
        lose_buttons(&state);
        wheel.lock().unwrap().mode = 0;
        wheel.lock().unwrap().disrupt_after = Some((write, Disruption::ReplaceMouse));

        run_idle_probe(&mut session, &handle).await;
        run_idle_probe(&mut session, &handle).await;
        session.stop().await;

        assert_eq!(wheel.lock().unwrap().unit_id, REPLACEMENT_UNIT);
        assert_last_repair(&handle.written_reports()[before..], write);
    }
}

#[tokio::test]
async fn shutdown_cancels_the_idle_wheel_read() {
    assert_shutdown_cancels_recovery_read(3, 1).await;
}

#[tokio::test]
async fn shutdown_cancels_the_button_reporting_read() {
    assert_shutdown_cancels_recovery_read(REPROG_INDEX, 2).await;
}

#[tokio::test]
async fn shutdown_cancels_the_receiver_identity_read_before_repair() {
    assert_shutdown_cancels_recovery_read(4, 0).await;
}

async fn assert_shutdown_cancels_recovery_read(feature: u8, function: u8) {
    let (mut session, handle, state, wheel) = create_test_context_on(bolt_route()).await;
    let armed = handle.written_reports();
    let request = armed
        .iter()
        .find(|r| (r[2], r[3] >> 4) == (feature, function))
        .expect("arming reads the same setting as idle recovery");
    let held = handle.hold_next_response(openlogi_fixture::RequestMatch::Hidpp20, request);
    wheel.lock().unwrap().mode = 0;
    state
        .lock()
        .unwrap()
        .values_mut()
        .for_each(|(flags, _)| *flags = 0);

    advance_to_probe(&mut session, &handle).await;
    tokio::time::timeout(Duration::from_secs(2), held.request_written())
        .await
        .expect("idle recovery requested the setting");
    let before = handle.written_reports().len();
    let outcome = super::stop::stop_promptly(session.capture).await;

    assert!(matches!(outcome, Ok(CaptureSessionOutcome::Restored)));
    assert_eq!(repair_count(&handle.written_reports()[before..]), 0);
}

#[tokio::test]
async fn shutdown_waits_for_the_wheel_repair_write() {
    assert_shutdown_waits_for_repair(3).await;
}

#[tokio::test]
async fn shutdown_waits_for_the_button_repair_write() {
    assert_shutdown_waits_for_repair(REPROG_INDEX).await;
}

async fn assert_shutdown_waits_for_repair(feature: u8) {
    let (mut session, handle, state, wheel) = create_test_context().await;
    let armed = handle.written_reports();
    let request = armed
        .iter()
        .find(|r| r[2] == feature && matches!((r[2], r[3] >> 4), (3, 2) | (REPROG_INDEX, 3)))
        .unwrap();
    let held = handle.hold_next_write_completion(openlogi_fixture::RequestMatch::Hidpp20, request);
    wheel.lock().unwrap().mode = 0;
    state.lock().unwrap().insert(GESTURE_CID, (0, [0, 0]));
    advance_to_probe(&mut session, &handle).await;
    tokio::time::timeout(Duration::from_secs(2), held.write_accepted())
        .await
        .expect("repair reached transport");
    let before = handle.written_reports();

    session
        .capture
        .shutdown
        .send(CaptureSessionStop::Shutdown)
        .unwrap();
    // The channel uses a wall clock for the response timeout, independent of Tokio time.
    let deadline = hidpp::channel::SEND_RESPONSE_TIMEOUT + Duration::from_secs(1);
    let result = tokio::time::timeout(deadline, &mut session.capture.task).await;
    let during = handle.written_reports();
    held.release();

    assert!(
        result.is_err(),
        "session ended before the repair write completed"
    );
    assert_eq!(during, before, "cleanup must wait for the pending write");
    let outcome = tokio::time::timeout(Duration::from_secs(2), session.capture.task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(matches!(outcome, CaptureSessionOutcome::Restored));
    assert_eq!(
        repair_count(&handle.written_reports()[before.len()..]),
        0,
        "shutdown skips the remaining repairs"
    );
    assert_eq!(wheel.lock().unwrap().mode, 0);
    assert_eq!(state.lock().unwrap()[&GESTURE_CID].0, 0);
}

/// A repair that lands after the hand-back would leave the key dead.
#[tokio::test]
async fn a_keyboard_stop_waits_for_the_repair_write() {
    let state = native_controls();
    let (raw, handle) = mouse(Arc::clone(&state), OtherClient::default(), None);
    let incoming = raw.incoming_sender();
    let registry = publish(raw, &TEST_ROUTE).await;
    let mut keyboard = capture_keyboard(&registry, Some(MIDDLE_CID));
    wait_until_armed(&handle).await;
    let divert = requests(&handle.written_reports(), 3, MIDDLE_CID).remove(0);
    let native = handle.hold_next_write_completion(RequestMatch::Hidpp20, &divert);
    state.lock().unwrap().insert(MIDDLE_CID, (0, [0, 0]));
    incoming
        .send(undivert_response(FOREIGN_SW_ID, MIDDLE_CID, [0, 0]))
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), native.write_accepted())
        .await
        .expect("the repair reached the host");

    keyboard
        .shutdown
        .send(CaptureSessionStop::Shutdown)
        .unwrap();
    // The channel uses a wall clock for the response timeout, independent of Tokio time.
    let deadline = hidpp::channel::SEND_RESPONSE_TIMEOUT + Duration::from_secs(1);
    let early = tokio::time::timeout(deadline, &mut keyboard.task).await;
    let during = written_flags(&handle.written_reports(), MIDDLE_CID);
    native.release();

    assert!(early.is_err(), "the session ended before its repair write");
    assert_eq!(during, [KEY_DIVERTED, KEY_DIVERTED]);
    let outcome = tokio::time::timeout(Duration::from_secs(2), keyboard.task)
        .await
        .expect("the session ends once the write is done")
        .unwrap();
    assert!(matches!(outcome, Ok(CaptureSessionOutcome::Restored)));
    assert_eq!(
        written_flags(&handle.written_reports(), MIDDLE_CID),
        [KEY_DIVERTED, KEY_DIVERTED, KEY_HANDED_BACK]
    );
    assert_eq!(state.lock().unwrap()[&MIDDLE_CID].0, 0);
}

#[tokio::test]
async fn a_withdrawn_repair_waits_for_its_write_but_not_for_the_reply() {
    for setting in [(3, 2), (REPROG_INDEX, 3)] {
        let (mut session, registry, handle, request) = mouse_to_repair(setting).await;
        let native = handle.hold_next_write_completion(RequestMatch::Hidpp20, &request);
        let _lost_reply = handle.hold_next_response(RequestMatch::Hidpp20, &request);
        advance_to_probe(&mut session, &handle).await;
        tokio::time::timeout(Duration::from_secs(2), native.write_accepted())
            .await
            .expect("the repair reached the host");
        let before = handle.written_reports().len();

        registry.remove_node(&NodeId::from("mouse-node".to_owned()));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut session.capture.task)
                .await
                .is_err(),
            "the session must not finish before its native write to {setting:?}"
        );
        native.release();

        assert_ends_withdrawn(session, setting).await;
        assert_eq!(handle.written_reports().len(), before);
    }
}

#[tokio::test]
async fn a_withdrawn_idle_recovery_does_not_wait_for_a_read() {
    for setting in [(3, 1), (4, 0), (REPROG_INDEX, 2)] {
        let (mut session, registry, handle, request) = mouse_to_repair(setting).await;
        let read = handle.hold_next_response(RequestMatch::Hidpp20, &request);
        advance_to_probe(&mut session, &handle).await;
        tokio::time::timeout(Duration::from_secs(2), read.request_written())
            .await
            .expect("idle recovery requested the setting");
        let before = handle.written_reports().len();

        registry.remove_node(&NodeId::from("mouse-node".to_owned()));

        assert_ends_withdrawn(session, setting).await;
        assert_eq!(handle.written_reports().len(), before);
    }
}

/// A receiver mouse that lost every captured setting, and the request that
/// arming sent for `setting` (a feature index and a function).
async fn mouse_to_repair(
    setting: (u8, u8),
) -> (Session, ChannelRegistry, ReplayChannelHandle, Vec<u8>) {
    let (raw, handle, state, wheel) = create_mouse();
    let incoming = raw.incoming_sender();
    let registry = publish(raw, &bolt_route()).await;
    let session = Session::start_published(registry.clone(), bolt_route(), incoming);
    wait_until_armed(&handle).await;
    let request = handle
        .written_reports()
        .into_iter()
        .find(|r| (r[2], r[3] >> 4) == setting)
        .expect("arming sends the same request as idle recovery");
    lose_buttons(&state);
    wheel.lock().unwrap().mode = 0;
    (session, registry, handle, request)
}

async fn assert_ends_withdrawn(session: Session, setting: (u8, u8)) {
    let outcome = tokio::time::timeout(Duration::from_secs(1), session.capture.task)
        .await
        .unwrap_or_else(|_| panic!("awaited a reply to {setting:?} on a withdrawn channel"))
        .unwrap()
        .unwrap();
    assert!(matches!(outcome, CaptureSessionOutcome::RestorePending(_)));
}

fn identity_reads(reports: &[Vec<u8>]) -> usize {
    reports
        .iter()
        .filter(|r| (r[2], r[3] >> 4) == (4, 0))
        .count()
}

fn repair_count(reports: &[Vec<u8>]) -> usize {
    reports.iter().filter(|r| is_repair(r)).count()
}

fn is_repair(report: &[u8]) -> bool {
    match (report[2], report[3] >> 4) {
        (REPROG_INDEX, 3) => report[6] & 1 != 0,
        (3, 2) => report[4] == 1,
        _ => false,
    }
}

fn assert_last_repair(reports: &[Vec<u8>], expected: RepairWrite) {
    let last = reports.iter().rfind(|r| is_repair(r)).map(|r| {
        if r[2] == 3 {
            RepairWrite::Wheel
        } else {
            RepairWrite::Button(u16::from_be_bytes([r[4], r[5]]))
        }
    });
    assert_eq!(last, Some(expected));
}

fn lose_buttons(state: &ReportingState) {
    for (flags, _) in state.lock().unwrap().values_mut() {
        *flags = 0;
    }
}

fn assert_captured(state: &ReportingState, wheel: &Mutex<Wheel>) {
    assert_eq!(lost_controls(state, wheel), []);
}

/// The captured controls that the mouse does not report over HID++.
fn lost_controls(state: &ReportingState, wheel: &Mutex<Wheel>) -> Vec<RepairWrite> {
    let state = state.lock().unwrap();
    [
        (RepairWrite::Wheel, wheel.lock().unwrap().mode == 1),
        (
            RepairWrite::Button(GESTURE_CID),
            state[&GESTURE_CID].0 == DIVERTED_RAW_XY,
        ),
        (
            RepairWrite::Button(MIDDLE_CID),
            state[&MIDDLE_CID].0 == 0x01,
        ),
    ]
    .into_iter()
    .filter_map(|(control, captured)| (!captured).then_some(control))
    .collect()
}

fn bolt_route() -> DeviceRoute {
    DeviceRoute::Bolt {
        receiver_uid: "receiver".into(),
        slot: 1,
    }
}

fn direct_route() -> DeviceRoute {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb35b,
    }
}

async fn create_test_context() -> (
    Session,
    ReplayChannelHandle,
    ReportingState,
    Arc<Mutex<Wheel>>,
) {
    create_test_context_on(direct_route()).await
}

async fn create_test_context_on(
    route: DeviceRoute,
) -> (
    Session,
    ReplayChannelHandle,
    ReportingState,
    Arc<Mutex<Wheel>>,
) {
    let (raw, handle, state, wheel) = create_mouse();
    let session = Session::start_on(raw, route).await;
    wait_until_armed(&handle).await;
    (session, handle, state, wheel)
}

fn create_mouse() -> (
    ScriptedRawHidChannel,
    ReplayChannelHandle,
    ReportingState,
    Arc<Mutex<Wheel>>,
) {
    let state = native_controls();
    let wheel = Arc::new(Mutex::new(Wheel {
        unit_id: ORIGINAL_UNIT,
        ..Wheel::default()
    }));
    let (raw, handle) = mouse(
        Arc::clone(&state),
        OtherClient::default(),
        Some(Arc::clone(&wheel)),
    );
    (raw, handle, state, wheel)
}

async fn publish(raw: ScriptedRawHidChannel, route: &DeviceRoute) -> ChannelRegistry {
    let registry = ChannelRegistry::default();
    registry.replace_node(
        NodeId::from("mouse-node".to_owned()),
        [route.clone()],
        scripted_channel(raw).await,
    );
    registry
}

async fn wait_until_armed(handle: &ReplayChannelHandle) {
    written_until(handle, "the wireless lookup", |reports| {
        reports
            .iter()
            .any(|r| r[2] == 0 && r[3] >> 4 == 0 && r[4..6] == [0x1d, 0x4b])
    })
    .await;
}

/// Move the idle timer past its deadline. Real time runs on afterwards, because
/// the HID channel has its own thread.
async fn advance_to_probe(session: &mut Session, handle: &ReplayChannelHandle) {
    receive_every_earlier_report(session, handle).await;
    tokio::time::pause();
    // Every report moves the idle deadline. Paused time moves only when no task
    // can run, so the monitor has seen all the reports when this ends.
    tokio::time::sleep(Duration::from_millis(1)).await;
    tokio::time::advance(Duration::from_secs(21)).await;
    tokio::time::resume();
}

/// The channel hands over a reply before it records the reply as activity. It
/// handles reports in order, so a roll arrives here only after both steps are
/// done for every earlier report.
async fn receive_every_earlier_report(session: &mut Session, handle: &ReplayChannelHandle) {
    let mut roll = vec![0; 20];
    roll[..6].copy_from_slice(&[0x11, handle.written_reports()[0][1], 3, 0, 0, 1]);
    session.incoming.send(roll).unwrap();
    loop {
        let input = tokio::time::timeout(Duration::from_secs(2), session.inputs.recv())
            .await
            .expect("the channel still delivers input");
        match input {
            Some(CapturedInput::Scroll { .. }) => break,
            Some(CapturedInput::ButtonDiverted(_)) => {}
            other => panic!("unexpected input before an idle probe: {other:?}"),
        }
    }
}

/// Run one idle probe and every request that follows from it.
async fn run_idle_probe(session: &mut Session, handle: &ReplayChannelHandle) {
    assert_eq!(
        session.finished_idle_probes.try_recv(),
        Err(mpsc::error::TryRecvError::Empty),
        "the session runs, and no earlier probe is left to mistake for this one"
    );
    advance_to_probe(session, handle).await;
    tokio::time::timeout(Duration::from_secs(2), session.finished_idle_probes.recv())
        .await
        .expect("the monitor finishes the idle probe")
        .expect("the session outlives the idle probe");
}
