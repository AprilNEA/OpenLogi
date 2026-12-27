//! The main wheel's `0x2121` divert: the mode arming writes, what a refusal
//! leaves behind, the movement reports it forwards, and the restore that
//! hands the wheel back.

use hidpp::channel::HidppChannel;
use hidpp::nibble::U4;
use openlogi_core::config::{ScrollResolution, WheelMode};

use super::foreign_change::{Session, written_until};
use super::*;
use crate::replay::ReplayChannelHandle;

/// Feature index [`wheel_device`] answers for `0x2121`.
const HIRES: u8 = 3;
/// `getWheelCapabilities` flag: the wheel can invert natively.
const HAS_INVERT: u8 = 0x08;
/// `getWheelCapabilities` flag: the wheel has a ratchet it can switch.
const HAS_SWITCH: u8 = 0x04;
/// Ratchet switch states, as `getRatchetSwitchState` and its event carry them.
const FREE_SPIN: u8 = 0;
const RATCHET: u8 = 1;
/// In place of a state: the wheel refuses to say.
const REFUSED: u8 = 0xff;
/// In place of a state: the answer is lost.
const LOST: u8 = 0xfe;
/// Mode byte 0 bits.
const DIVERTED: u8 = 0x01;
const HIGH_RES: u8 = 0x02;
const INVERTED: u8 = 0x04;
/// Firmware-owned mode bytes (priority, rate) every write must carry back.
const PRIORITY: u8 = 0x05;
const RATE: u8 = 0x07;

/// How the scripted wheel answers its `0x2121` requests.
#[derive(Clone, Copy)]
enum SetReply {
    /// Apply the requested mode and echo it.
    Apply,
    /// Apply it without the high-resolution bit and echo what it kept.
    DropHighRes,
    /// Apply a divert, but answer a hand-back to native by echoing the wheel
    /// still diverted.
    IgnoreHandBack,
    /// Answer every write with `InvalidArgument`, changing nothing.
    Refuse,
    /// Answer every request, the capability read included, with
    /// `InvalidArgument`.
    RefuseReads,
    /// Fail every `setWheelMode` at the transport, before the wheel sees it.
    FailWrites,
}

/// Whether `report` is a `setWheelMode` request.
fn is_mode_write(report: &[u8]) -> bool {
    report[2] == HIRES && report[3] >> 4 == 2
}

/// Answer `request` with the HID++ 2.0 `InvalidArgument` error.
fn invalid_argument(request: &[u8], response: &mut [u8]) {
    response[2] = 0xff;
    response[3] = request[2];
    response[4] = request[3];
    response[5] = 0x02;
}

/// A mouse whose only capturable feature is a `0x2121` wheel with multiplier
/// 8, `flags` capabilities and mode byte 0 starting at `mode`, whose ratchet is in
/// the state `ratchet` holds. The returned cell is the wheel's live mode.
fn wheel_device(
    flags: u8,
    mode: u8,
    reply: SetReply,
    ratchet: Arc<Mutex<u8>>,
) -> (
    ScriptedRawHidChannel,
    ReplayChannelHandle,
    Arc<Mutex<[u8; 3]>>,
) {
    let state = Arc::new(Mutex::new([mode, PRIORITY, RATE]));
    let wheel = Arc::clone(&state);
    let responder = move |request: &[u8]| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        let mut mode = wheel.lock().unwrap();
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) => {
                if u16::from_be_bytes([request[4], request[5]]) == 0x2121 {
                    response[4] = HIRES;
                }
            }
            (HIRES, _) if matches!(reply, SetReply::RefuseReads) => {
                invalid_argument(request, &mut response);
            }
            (HIRES, 0) => {
                response[4] = 8;
                response[5] = flags;
            }
            (HIRES, 1) => response[4..7].copy_from_slice(&*mode),
            (HIRES, 2) => match reply {
                SetReply::IgnoreHandBack if request[4] & DIVERTED == 0 => {
                    response[4..7].copy_from_slice(&*mode);
                }
                SetReply::Apply | SetReply::IgnoreHandBack => {
                    mode.copy_from_slice(&request[4..7]);
                    response[4..7].copy_from_slice(&*mode);
                }
                SetReply::DropHighRes => {
                    mode.copy_from_slice(&request[4..7]);
                    mode[0] &= !HIGH_RES;
                    response[4..7].copy_from_slice(&*mode);
                }
                SetReply::Refuse | SetReply::RefuseReads => {
                    invalid_argument(request, &mut response);
                }
                SetReply::FailWrites => unreachable!("a failed write never reaches the wheel"),
            },
            (HIRES, 3) if flags & HAS_SWITCH != 0 => match *ratchet.lock().unwrap() {
                REFUSED => invalid_argument(request, &mut response),
                LOST => return None,
                state => response[4] = state,
            },
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    };
    let (raw, handle) = if matches!(reply, SetReply::FailWrites) {
        ScriptedRawHidChannel::with_failing_writes(responder, is_mode_write)
    } else {
        ScriptedRawHidChannel::with_dynamic_responder(responder)
    };
    (raw, handle, state)
}

/// Every `setWheelMode` request's three mode bytes.
fn mode_writes(handle: &ReplayChannelHandle) -> Vec<[u8; 3]> {
    handle
        .written_reports()
        .into_iter()
        .filter(|report| is_mode_write(report))
        .map(|report| [report[4], report[5], report[6]])
        .collect()
}

fn spec(resolution: Option<ScrollResolution>, inverted: Option<bool>) -> CaptureSpec {
    CaptureSpec {
        divert_main_wheel: Some(MainWheelDivert {
            resolution,
            inverted,
            high_resolution: false,
            track_ratchet: false,
        }),
        ..CaptureSpec::default()
    }
}

struct Armed {
    result: Result<(), CaptureError>,
    controls: ArmedControls,
    channel: Arc<HidppChannel>,
    handle: ReplayChannelHandle,
    mode: Arc<Mutex<[u8; 3]>>,
    ratchet: Arc<Mutex<u8>>,
}

async fn arm(flags: u8, mode: u8, reply: SetReply, spec: &CaptureSpec) -> Armed {
    let ratchet = Arc::new(Mutex::new(RATCHET));
    let (raw, handle, mode) = wheel_device(flags, mode, reply, Arc::clone(&ratchet));
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), 0xff).await.unwrap();
    let mut armed = ArmedControls::default();
    let result = arm_controls_into(&device, &channel, 0xff, &TEST_ROUTE, spec, &mut armed).await;
    Armed {
        result,
        controls: armed,
        channel,
        handle,
        mode,
        ratchet,
    }
}

#[tokio::test]
async fn arming_diverts_the_wheel_in_the_configured_mode() {
    let armed = arm(
        HAS_INVERT,
        0,
        SetReply::Apply,
        &spec(Some(ScrollResolution::High), Some(true)),
    )
    .await;
    armed.result.unwrap();
    // Firmware-owned priority and rate go back as they were read.
    assert_eq!(
        mode_writes(&armed.handle),
        [[DIVERTED | HIGH_RES | INVERTED, PRIORITY, RATE]]
    );
    let wheel = armed
        .controls
        .main_wheel
        .as_ref()
        .expect("the wheel is armed");
    assert_eq!(wheel.per_notch.get(), 8);
}

/// Unset fields keep the wheel's own values, and a wheel that cannot invert
/// natively keeps its flag whatever the configuration says.
#[tokio::test]
async fn arming_keeps_what_the_configuration_or_the_wheel_leaves_alone() {
    let armed = arm(0, HIGH_RES, SetReply::Apply, &spec(None, Some(true))).await;
    armed.result.unwrap();
    assert_eq!(
        mode_writes(&armed.handle),
        [[DIVERTED | HIGH_RES, PRIORITY, RATE]]
    );
}

#[tokio::test]
async fn a_wheel_already_diverted_in_that_mode_is_not_written_but_still_owned() {
    let armed = arm(
        0,
        DIVERTED | HIGH_RES,
        SetReply::Apply,
        &spec(Some(ScrollResolution::High), None),
    )
    .await;
    armed.result.unwrap();
    assert_eq!(mode_writes(&armed.handle), Vec::<[u8; 3]>::new());
    assert!(armed.controls.main_wheel.is_some());
}

/// A diverted wheel that differs only in its native inversion is written:
/// the inversion is one of the fields the divert sets.
#[tokio::test]
async fn a_wheel_diverted_with_another_inversion_is_written() {
    let armed = arm(
        HAS_INVERT,
        DIVERTED,
        SetReply::Apply,
        &spec(None, Some(true)),
    )
    .await;
    armed.result.unwrap();
    assert_eq!(
        mode_writes(&armed.handle),
        [[DIVERTED | INVERTED, PRIORITY, RATE]]
    );
}

#[tokio::test]
async fn without_a_requested_divert_the_wheel_is_not_touched() {
    let armed = arm(0, 0, SetReply::Apply, &CaptureSpec::default()).await;
    armed.result.unwrap();
    assert!(armed.controls.main_wheel.is_none());
    assert!(
        armed
            .handle
            .written_reports()
            .iter()
            .all(|report| report[2] != HIRES),
        "the wheel is neither read nor written"
    );
}

/// A wheel that refuses the divert keeps scrolling natively, and the session
/// arms without it rather than failing every other capture.
#[tokio::test]
async fn a_refused_divert_leaves_the_wheel_native_and_unowned() {
    let armed = arm(
        0,
        0,
        SetReply::Refuse,
        &spec(Some(ScrollResolution::High), None),
    )
    .await;
    armed.result.unwrap();
    assert!(armed.controls.main_wheel.is_none());
    // The refused request, and no hand-back: the wheel never left native.
    assert_eq!(
        mode_writes(&armed.handle),
        [[DIVERTED | HIGH_RES, PRIORITY, RATE]]
    );
    assert_eq!(*armed.mode.lock().unwrap(), [0, PRIORITY, RATE]);
}

/// An echo showing another mode means the wheel did something else: it is
/// handed back to native before arming goes on without it.
#[tokio::test]
async fn a_divert_echoing_another_mode_is_handed_back() {
    let armed = arm(
        0,
        0,
        SetReply::DropHighRes,
        &spec(Some(ScrollResolution::High), None),
    )
    .await;
    armed.result.unwrap();
    assert!(armed.controls.main_wheel.is_none());
    assert_eq!(
        mode_writes(&armed.handle),
        [[DIVERTED | HIGH_RES, PRIORITY, RATE], [0, PRIORITY, RATE]]
    );
    assert_eq!(*armed.mode.lock().unwrap(), [0, PRIORITY, RATE]);
}

/// A wheel left diverted that refuses both the new mode and the hand-back
/// fails arming, still owned so the rollback keeps trying to restore it.
#[tokio::test]
async fn a_wheel_refusing_the_hand_back_fails_arming_still_owned() {
    let armed = arm(
        0,
        DIVERTED,
        SetReply::Refuse,
        &spec(Some(ScrollResolution::High), None),
    )
    .await;
    assert!(armed.result.is_err());
    assert!(armed.controls.main_wheel.is_some());
}

/// A wheel whose capabilities cannot be read is left native, unowned, and
/// the session arms without it.
#[tokio::test]
async fn a_wheel_that_refuses_its_capability_read_is_left_alone() {
    let armed = arm(
        0,
        0,
        SetReply::RefuseReads,
        &spec(Some(ScrollResolution::High), None),
    )
    .await;
    armed.result.unwrap();
    assert!(armed.controls.main_wheel.is_none());
    assert_eq!(mode_writes(&armed.handle), Vec::<[u8; 3]>::new());
}

/// A transport failure cannot tell whether the wheel took the divert, so
/// arming fails with the wheel still owned, for the rollback to hand back.
#[tokio::test]
async fn a_transport_failure_while_diverting_fails_arming_still_owned() {
    let armed = arm(
        0,
        0,
        SetReply::FailWrites,
        &spec(Some(ScrollResolution::High), None),
    )
    .await;
    assert!(armed.result.is_err());
    assert!(armed.controls.main_wheel.is_some());
}

fn wheel_event(function: u8, payload_head: &[u8]) -> v20::Message {
    let mut payload = [0; 16];
    payload[..payload_head.len()].copy_from_slice(payload_head);
    v20::Message::Long(
        v20::MessageHeader {
            device_index: 0xff,
            feature_index: HIRES,
            function_id: U4::from_lo(function),
            software_id: U4::from_lo(0),
        },
        payload,
    )
}

/// `0x2121` movement: `high_res` resolution, one period, `vertical` and
/// `horizontal` deltas.
fn movement(high_res: bool, vertical: i16, horizontal: i16) -> v20::Message {
    let [v_high, v_low] = vertical.to_be_bytes();
    let [h_high, h_low] = horizontal.to_be_bytes();
    let head = (u8::from(high_res) << 4) | 1;
    wheel_event(0, &[head, v_high, v_low, h_high, h_low])
}

/// Through the session's handler: a high-resolution report counts the
/// wheel's multiplier per notch, a low-resolution one a single unit. A
/// report that turns nothing vertically, and a ratchet switch, are dropped.
#[tokio::test]
async fn movement_reports_reach_the_dispatcher_as_main_wheel_input() {
    let armed = arm(0, 0, SetReply::Apply, &spec(None, None)).await;
    armed.result.unwrap();
    let capture = GestureCapture::new(armed.controls);
    let (sink, mut inputs) = mpsc::unbounded_channel();
    let handler = capture.report_handler(0xff, sink);
    handler(&movement(true, 16, 0));
    handler(&movement(false, -1, 0));
    handler(&movement(true, 0, 3));
    handler(&wheel_event(1, &[1]));
    let per_notch = |units| NonZeroU8::new(units).expect("non-zero");
    let moved = std::iter::from_fn(|| inputs.try_recv().ok()).map(|input| match input {
        CapturedInput::MainWheel {
            delta,
            per_notch,
            mode,
            at: _,
        } => (delta, per_notch, mode),
        other => panic!("unexpected input: {other:?}"),
    });
    assert_eq!(
        moved.collect::<Vec<_>>(),
        [
            (16, per_notch(8), WheelMode::Ratchet),
            (-1, per_notch(1), WheelMode::Ratchet),
        ]
    );
}

async fn restore_outcome(armed: Armed) -> (CaptureSessionOutcome, ReplayChannelHandle) {
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb034,
    };
    let registry = ChannelRegistry::default();
    registry.replace_node(
        NodeId::from("mouse-node".to_owned()),
        [route.clone()],
        armed.channel.clone(),
    );
    let shared = SharedChannel::new(armed.channel, route);
    let pending = armed
        .controls
        .into_pending(&shared)
        .expect("a diverted main wheel must be owed a restore");
    let outcome = pending.allow_current_channel().retry(&registry).await;
    (outcome, armed.handle)
}

async fn restore(armed: Armed) -> ReplayChannelHandle {
    let (outcome, handle) = restore_outcome(armed).await;
    assert!(matches!(outcome, CaptureSessionOutcome::Restored));
    handle
}

/// The restore flips only the target, so the resolution and inversion
/// arming wrote stay for native scrolling.
#[tokio::test]
async fn restore_hands_the_wheel_back_with_only_the_target_changed() {
    let armed = arm(
        HAS_INVERT,
        0,
        SetReply::Apply,
        &spec(Some(ScrollResolution::High), Some(true)),
    )
    .await;
    armed.result.as_ref().unwrap();
    let handle = restore(armed).await;
    assert_eq!(
        mode_writes(&handle),
        [
            [DIVERTED | HIGH_RES | INVERTED, PRIORITY, RATE],
            [HIGH_RES | INVERTED, PRIORITY, RATE],
        ]
    );
}

#[tokio::test]
async fn restore_of_a_wheel_already_native_writes_nothing() {
    let armed = arm(0, 0, SetReply::Apply, &spec(None, None)).await;
    armed.result.as_ref().unwrap();
    // The device lost the divert, as a power cycle does.
    *armed.mode.lock().unwrap() = [0, PRIORITY, RATE];
    let handle = restore(armed).await;
    assert_eq!(mode_writes(&handle), [[DIVERTED, PRIORITY, RATE]]);
}

/// A hand-back the wheel does not echo as native is not a restore: it stays
/// owed, so the session keeps retrying it.
#[tokio::test]
async fn a_hand_back_the_wheel_does_not_take_stays_owed() {
    let armed = arm(0, 0, SetReply::IgnoreHandBack, &spec(None, None)).await;
    armed.result.as_ref().unwrap();
    let mode = Arc::clone(&armed.mode);
    let (outcome, handle) = restore_outcome(armed).await;
    assert!(matches!(outcome, CaptureSessionOutcome::RestorePending(_)));
    assert_eq!(
        mode_writes(&handle),
        [[DIVERTED, PRIORITY, RATE], [0, PRIORITY, RATE]]
    );
    assert_eq!(*mode.lock().unwrap(), [DIVERTED, PRIORITY, RATE]);
}

/// The wheel starts diverted but refuses the write after a power cycle.
#[tokio::test]
async fn a_failed_main_wheel_wake_write_ends_capture() {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let armed = arm(0, DIVERTED, SetReply::Refuse, &spec(None, None)).await;
        armed.result.as_ref().unwrap();
        *armed.mode.lock().unwrap() = [0, PRIORITY, RATE];
        assert!(!armed.controls.rearm().await);
        assert_eq!(mode_writes(&armed.handle), [[DIVERTED, PRIORITY, RATE]]);
    })
    .await
    .expect("timed out checking capture after a refused main wheel wake write");
}

/// A wake re-arm diverts again a wheel that came back native.
#[tokio::test]
async fn rearm_after_wake_diverts_the_wheel_again() {
    let armed = arm(
        0,
        0,
        SetReply::Apply,
        &spec(Some(ScrollResolution::High), None),
    )
    .await;
    armed.result.as_ref().unwrap();
    *armed.mode.lock().unwrap() = [0, PRIORITY, RATE];
    assert!(armed.controls.rearm().await);
    assert_eq!(
        mode_writes(&armed.handle),
        [
            [DIVERTED | HIGH_RES, PRIORITY, RATE],
            [DIVERTED | HIGH_RES, PRIORITY, RATE],
        ]
    );
    assert_eq!(
        *armed.mode.lock().unwrap(),
        [DIVERTED | HIGH_RES, PRIORITY, RATE]
    );
}

/// Diverted for smoothing, the wheel reports fractions of a notch; handed
/// back, it gets its native resolution again, so the OS never sees
/// high-resolution reports it would read as whole notches.
#[tokio::test]
async fn a_high_resolution_divert_restores_the_native_resolution() {
    let mut spec = spec(None, None);
    if let Some(divert) = spec.divert_main_wheel.as_mut() {
        divert.high_resolution = true;
    }
    let armed = arm(0, 0, SetReply::Apply, &spec).await;
    armed.result.as_ref().unwrap();
    let wheel = armed.controls.main_wheel.as_ref().expect("armed");
    assert_eq!(wheel.per_notch.get(), 8);
    let handle = restore(armed).await;
    assert_eq!(
        mode_writes(&handle),
        [[DIVERTED | HIGH_RES, PRIORITY, RATE], [0, PRIORITY, RATE]]
    );
}

/// A wheel an earlier agent left diverted in high resolution is handed back
/// in low resolution: its leftover resolution is not its native one.
#[tokio::test]
async fn a_wheel_left_diverted_in_high_resolution_is_handed_back_low() {
    let mut spec = spec(None, None);
    if let Some(divert) = spec.divert_main_wheel.as_mut() {
        divert.high_resolution = true;
    }
    let armed = arm(0, DIVERTED | HIGH_RES, SetReply::Apply, &spec).await;
    armed.result.as_ref().unwrap();
    let handle = restore(armed).await;
    // Arming finds the wheel already in its mode and writes nothing.
    assert_eq!(mode_writes(&handle), [[0, PRIORITY, RATE]]);
}

/// A configured native resolution wins over the device's own on hand-back.
#[tokio::test]
async fn a_high_resolution_divert_hands_back_the_configured_resolution() {
    let mut spec = spec(Some(ScrollResolution::Low), None);
    if let Some(divert) = spec.divert_main_wheel.as_mut() {
        divert.high_resolution = true;
    }
    let armed = arm(0, HIGH_RES, SetReply::Apply, &spec).await;
    armed.result.as_ref().unwrap();
    let handle = restore(armed).await;
    assert_eq!(
        mode_writes(&handle),
        [[DIVERTED | HIGH_RES, PRIORITY, RATE], [0, PRIORITY, RATE]]
    );
}

/// How long any step of these tests may take, well past the ratchet read's own
/// budget.
const STEP: std::time::Duration = std::time::Duration::from_secs(2);

/// What `step` answers, unless it hangs.
async fn within<T>(what: &str, step: impl Future<Output = T>) -> T {
    tokio::time::timeout(STEP, step)
        .await
        .unwrap_or_else(|_| panic!("{what} took longer than {STEP:?}"))
}

fn tracking_spec() -> CaptureSpec {
    let mut spec = spec(None, None);
    if let Some(divert) = spec.divert_main_wheel.as_mut() {
        divert.track_ratchet = true;
    }
    spec
}

/// The capture of a wheel armed with [`MainWheelDivert::track_ratchet`], and
/// the ratchet state the wheel answers with.
async fn tracking(flags: u8) -> (GestureCapture, Arc<Mutex<u8>>, ReplayChannelHandle) {
    let spec = tracking_spec();
    let armed = within("arming", arm(flags, 0, SetReply::Apply, &spec)).await;
    armed.result.unwrap();
    (
        GestureCapture::new(armed.controls),
        armed.ratchet,
        armed.handle,
    )
}

/// The mode a movement report is captured in now.
fn mode_now(capture: &GestureCapture) -> WheelMode {
    let (sink, mut inputs) = mpsc::unbounded_channel();
    capture.report_handler(0xff, sink)(&movement(true, 1, 0));
    match inputs.try_recv() {
        Ok(CapturedInput::MainWheel { mode, .. }) => mode,
        other => panic!("unexpected input: {other:?}"),
    }
}

/// Whether the session has something to change right now.
async fn asks_to_retarget(capture: &GestureCapture) -> bool {
    futures_lite::future::poll_once(capture.retarget_requested())
        .await
        .is_some()
}

fn ratchet_reads(reports: &[Vec<u8>]) -> usize {
    reports
        .iter()
        .filter(|report| report[2] == HIRES && report[3] >> 4 == 3)
        .count()
}

/// Every movement carries the state the wheel last announced.
#[tokio::test]
async fn movement_carries_the_ratchet_state_the_wheel_announced() {
    let (capture, ..) = tracking(HAS_SWITCH).await;
    let (sink, _inputs) = mpsc::unbounded_channel();
    let handler = capture.report_handler(0xff, sink);
    assert_eq!(mode_now(&capture), WheelMode::Ratchet);
    handler(&wheel_event(1, &[FREE_SPIN]));
    assert_eq!(mode_now(&capture), WheelMode::Free);
    handler(&wheel_event(1, &[RATCHET]));
    assert_eq!(mode_now(&capture), WheelMode::Ratchet);
}

/// The wheel announces only changes, so one already spinning freely is read
/// once the session listens, and again after a power cycle.
#[tokio::test]
async fn a_tracked_ratchet_is_read_once_listening_and_after_waking() {
    let (mut capture, ratchet, _) = tracking(HAS_SWITCH).await;
    *ratchet.lock().unwrap() = FREE_SPIN;
    assert!(asks_to_retarget(&capture).await);
    within("the first read", capture.retarget()).await.unwrap();
    assert_eq!(mode_now(&capture), WheelMode::Free);
    assert!(!asks_to_retarget(&capture).await, "read once");
    *ratchet.lock().unwrap() = RATCHET;
    assert!(within("re-arming", capture.rearm()).await);
    assert_eq!(mode_now(&capture), WheelMode::Ratchet);
}

/// A refused read costs the wheel's state, never the session's other controls.
#[tokio::test]
async fn a_refused_ratchet_read_keeps_the_session_and_the_announced_state() {
    let (mut capture, ratchet, _) = tracking(HAS_SWITCH).await;
    *ratchet.lock().unwrap() = REFUSED;
    let (sink, _inputs) = mpsc::unbounded_channel();
    capture.report_handler(0xff, sink)(&wheel_event(1, &[FREE_SPIN]));
    within("the first read", capture.retarget()).await.unwrap();
    assert!(!asks_to_retarget(&capture).await, "not asked again");
    assert!(within("re-arming", capture.rearm()).await);
    assert_eq!(mode_now(&capture), WheelMode::Free);
}

/// Nor does an answer lost on a weak link, which says nothing about the
/// controls the wake has just diverted again.
#[tokio::test]
async fn a_lost_ratchet_answer_keeps_the_session_and_the_announced_state() {
    let (capture, ratchet, _) = tracking(HAS_SWITCH).await;
    *ratchet.lock().unwrap() = LOST;
    let (sink, _inputs) = mpsc::unbounded_channel();
    capture.report_handler(0xff, sink)(&wheel_event(1, &[FREE_SPIN]));
    assert!(within("re-arming", capture.rearm()).await);
    assert_eq!(mode_now(&capture), WheelMode::Free);
}

/// The read is optional, so a session that is told to stop, or whose channel is
/// replaced, does not wait out a lost answer before it hands its controls back.
#[tokio::test]
async fn a_withheld_ratchet_answer_does_not_hold_up_the_end_of_the_session() {
    for replaced in [false, true] {
        let ratchet = Arc::new(Mutex::new(LOST));
        let (raw, handle, _) = wheel_device(HAS_SWITCH, 0, SetReply::Apply, ratchet);
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb034,
        };
        let node = NodeId::from("mouse-node".to_owned());
        let registry = ChannelRegistry::default();
        registry.replace_node(node.clone(), [route.clone()], scripted_channel(raw).await);
        let session = Session::capturing(tracking_spec(), route, registry.clone());
        written_until(&handle, "the ratchet read", |reports| {
            ratchet_reads(reports) == 1
        })
        .await;
        if replaced {
            registry.remove_node(&node);
            let outcome = within("noticing the replacement", session.task).await;
            assert!(matches!(
                outcome.unwrap(),
                Ok(CaptureSessionOutcome::RestorePending(_))
            ));
        } else {
            session.stop().await;
        }
    }
}

/// A wheel without a switch refuses the read, and an untracked one has no use
/// for it.
#[tokio::test]
async fn a_ratchet_is_read_only_when_tracked_and_switchable() {
    let (capture, _, handle) = tracking(0).await;
    assert!(!asks_to_retarget(&capture).await);
    assert!(within("re-arming", capture.rearm()).await);
    assert_eq!(ratchet_reads(&handle.written_reports()), 0);

    let untracked = spec(None, None);
    let armed = within("arming", arm(HAS_SWITCH, 0, SetReply::Apply, &untracked)).await;
    armed.result.unwrap();
    let capture = GestureCapture::new(armed.controls);
    assert!(!asks_to_retarget(&capture).await);
    assert!(within("re-arming", capture.rearm()).await);
    assert_eq!(ratchet_reads(&armed.handle.written_reports()), 0);
}

/// A switch announced while a read is in flight is newer than its answer.
#[test]
fn a_ratchet_read_does_not_undo_a_switch_announced_meanwhile() {
    let mode = crate::session::gesture::main_wheel::LiveWheelMode::default();
    let asked = mode.announced();
    mode.announce(WheelMode::Free);
    mode.settle(asked, WheelMode::Ratchet);
    assert_eq!(mode.get(), WheelMode::Free);
    mode.settle(mode.announced(), WheelMode::Ratchet);
    assert_eq!(mode.get(), WheelMode::Ratchet);
}

#[test]
fn both_ratchet_states_have_a_mode() {
    use hidpp::feature::hires_wheel::WheelRatchetState;
    let mode = |state| crate::session::gesture::main_wheel::ratchet_mode(state).unwrap();
    assert_eq!(mode(WheelRatchetState::Ratchet), WheelMode::Ratchet);
    assert_eq!(mode(WheelRatchetState::Freespin), WheelMode::Free);
}

/// Only a wheel still waiting for its first read has one to finish.
#[test]
fn an_initial_ratchet_read_finishes_once_and_only_when_tracked() {
    use crate::session::gesture::main_wheel::RatchetTracking::{
        AnnouncementsOnly, NeedsInitialRead, Tracking,
    };
    assert_eq!(NeedsInitialRead.after_initial_read(), Tracking);
    assert_eq!(Tracking.after_initial_read(), Tracking);
    assert_eq!(AnnouncementsOnly.after_initial_read(), AnnouncementsOnly);
}
