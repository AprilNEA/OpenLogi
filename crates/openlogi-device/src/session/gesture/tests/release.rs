//! Arming releases the `0x1b04` diversions no session owns: the write behind
//! it, `release_change`, and the arm-time pass over a scripted mouse's table.

use std::collections::BTreeMap;
use std::time::Duration;

use openlogi_fixture::RequestMatch;
use tokio::sync::watch;

use super::foreign_change::{Session, written_until};
use super::*;
use crate::channel::scripted::{
    ScriptedControl, is_reporting_read_for, reporting_writes, scripted_mouse,
};
use crate::replay::ReplayChannelHandle;
use crate::session::capture_restore::{CaptureSessionFailure, release_change};
use crate::{KeyboardWanted, run_keyboard_capture_session};

const DIVERTABLE: u16 = reprog_controls::CidFlags::DIVERTABLE.bits();
const RAW_XY: u16 = reprog_controls::CidFlags::RAW_XY.bits();
const FORCE_RAW_XY: u16 = reprog_controls::CidFlags::FORCE_RAW_XY.bits();

/// The Bluetooth Signature M650, whose Back/Forward the Linux kernel diverts.
const M650_ROUTE: DeviceRoute = DeviceRoute::Direct {
    vendor_id: 0x046d,
    product_id: 0xb02a,
};

fn control(cid: u16, flags: u16) -> reprog_controls::CtrlIdInfo {
    reprog_controls::CtrlIdInfo {
        cid,
        task_id: 0,
        flags,
    }
}

/// The volatile bits only: `diverted`, `raw_xy`, `force_raw_xy`, nothing else
/// set, no remap.
fn volatile(diverted: bool, raw_xy: bool, force_raw_xy: bool) -> reprog_controls::CidReporting {
    reprog_controls::CidReporting {
        cid: reprog_controls::ControlId(reprog_controls::GESTURE_BUTTON_CID),
        diverted,
        persistently_diverted: false,
        force_raw_xy,
        raw_xy,
        remap: None,
        analytics_key_events: false,
        raw_wheel: false,
    }
}

/// Every stale state a dead process can leave (diverted with or without
/// raw-XY, raw-XY alone) lands on native with both valid bits set; the write
/// is skipped only when the control is already there.
#[test]
fn release_clears_whatever_diversion_it_finds() {
    let gesture = control(reprog_controls::GESTURE_BUTTON_CID, DIVERTABLE | RAW_XY);

    for (found, why) in [
        (volatile(true, true, false), "raw-XY diverted"),
        (volatile(true, false, false), "plainly diverted"),
        (volatile(false, true, false), "raw-XY without divert"),
    ] {
        let change = release_change(&TEST_ROUTE, gesture, found)
            .unwrap_or_else(|| panic!("{why} must be written back to native"));
        assert_eq!(change.diverted, Some(false), "{why}");
        assert_eq!(change.raw_xy, Some(false), "{why}");
        assert_eq!(change.force_raw_xy, None, "{why}: force raw-XY was clear");
    }
    assert_eq!(
        release_change(&TEST_ROUTE, gesture, volatile(false, false, false)),
        None,
        "a native control needs no write"
    );
}

/// `forceRawXY` is the bit that takes the *pointer* with it, and nothing in
/// OpenLogi ever sets it — so a set bit is released on its own, with no other
/// diversion present. But only where the control advertises the capability:
/// firmware without it must never see the valid bit, so there the bit is
/// ignored and an otherwise-native control stays unwritten.
#[test]
fn release_clears_force_raw_xy_only_where_the_control_advertises_it() {
    let found = volatile(false, false, true);

    let with = control(
        reprog_controls::control_ids::VIRTUAL_GESTURE_BUTTON.0,
        DIVERTABLE | RAW_XY | FORCE_RAW_XY,
    );
    let change =
        release_change(&TEST_ROUTE, with, found).expect("a stray force raw-XY must be cleared");
    assert_eq!(change.force_raw_xy, Some(false));
    assert_eq!((change.diverted, change.raw_xy), (Some(false), Some(false)));

    let without = control(reprog_controls::GESTURE_BUTTON_CID, DIVERTABLE | RAW_XY);
    assert_eq!(
        release_change(&TEST_ROUTE, without, found),
        None,
        "no capability: the bit is not ours to write"
    );
}

/// Linux 7.3+ diverts the Bluetooth Signature M650's Back itself (#2163): its
/// diversion is no leak, but raw XY that a dead process left on top of it is,
/// and clearing that must not hand Back to its broken native reports. On any
/// other host the same bits are all a leak.
#[test]
fn release_keeps_only_the_kernels_own_diversion() {
    let back = control(0x0053, DIVERTABLE | RAW_XY);
    let on_linux = cfg!(target_os = "linux");

    let plain = release_change(&M650_ROUTE, back, volatile(true, false, false));
    assert_eq!(plain.is_none(), on_linux);

    let change = release_change(&M650_ROUTE, back, volatile(true, true, false))
        .expect("raw XY is never the kernel's");
    assert_eq!(change.raw_xy, Some(false));
    assert_eq!(change.diverted, (!on_linux).then_some(false));
}

/// Release owns the volatile diversion bits and nothing more. The remap is
/// not written back: the value read may be older than another client's change.
#[test]
fn release_does_not_write_the_remap_or_the_other_bits() {
    let remap = reprog_controls::ControlId(0x0053);
    let gesture = control(reprog_controls::GESTURE_BUTTON_CID, DIVERTABLE | RAW_XY);

    let change = release_change(&TEST_ROUTE, gesture, reporting(true, Some(remap)))
        .expect("diverted must be released");

    assert_eq!(change.remap, None);
    assert_eq!(change.persistently_diverted, None);
    assert_eq!(change.analytics_key_events, None);
    assert_eq!(change.raw_wheel, None);
    assert_eq!(
        change.force_raw_xy, None,
        "the noisy snapshot has the bit set but the control lacks the capability"
    );
}

const GESTURE_BUTTON: ScriptedControl = ScriptedControl {
    cid: reprog_controls::GESTURE_BUTTON_CID,
    task_id: 0,
    flags: DIVERTABLE | RAW_XY,
    reporting: 0x00,
};
/// Back, left raw-XY diverted by a process that never tore down.
const STALE_BACK: ScriptedControl = ScriptedControl {
    cid: 0x0053,
    task_id: 0,
    flags: DIVERTABLE,
    reporting: 0x11,
};
/// The virtual gesture control, diverted with raw-XY *and* force raw-XY —
/// the state that takes the pointer with it.
const STALE_VIRTUAL: ScriptedControl = ScriptedControl {
    cid: reprog_controls::control_ids::VIRTUAL_GESTURE_BUTTON.0,
    task_id: reprog_controls::task_ids::VIRTUAL_GESTURE_BUTTON.0,
    flags: DIVERTABLE | RAW_XY | FORCE_RAW_XY,
    reporting: 0x51,
};
/// A host key, diverted — the host-switch session's to restore, not ours.
const HOST_KEY: ScriptedControl = ScriptedControl {
    cid: reprog_controls::control_ids::HOST_SWITCH_CHANNEL_1.0,
    task_id: reprog_controls::task_ids::HOST_SWITCH_CHANNEL_1.0,
    flags: DIVERTABLE,
    reporting: 0x01,
};
const NATIVE_MIDDLE: ScriptedControl = ScriptedControl {
    cid: 0x0052,
    task_id: 0,
    flags: DIVERTABLE,
    reporting: 0x00,
};

/// Arm `spec` on a scripted mouse at `route` whose `0x1b04` lists `controls`,
/// through the same entry point a session uses.
async fn arm_scripted(
    controls: Vec<ScriptedControl>,
    reject: Option<u16>,
    route: DeviceRoute,
    spec: &CaptureSpec,
) -> (
    Result<ArmedControls, CaptureSessionFailure>,
    ReplayChannelHandle,
) {
    let (raw, handle) =
        ScriptedRawHidChannel::with_dynamic_responder(scripted_mouse(controls, reject));
    let armed = tokio::time::timeout(Duration::from_secs(2), async {
        let shared = SharedChannel::new(scripted_channel(raw).await, route);
        let (_stop, mut shutdown) = oneshot::channel();
        arm_controls(&shared, spec, &ChannelRegistry::default(), &mut shutdown).await
    })
    .await
    .expect("arming a scripted mouse must not hang");
    (armed, handle)
}

fn gesture_spec() -> CaptureSpec {
    CaptureSpec {
        divert_gesture_sources: vec![reprog_controls::GESTURE_BUTTON_CID],
        release_leaks: true,
        ..CaptureSpec::default()
    }
}

/// Arming releases every divertable control it finds diverted and the spec
/// does not want — including the stale force-raw-XY diversion on a virtual
/// control nothing in OpenLogi models — then diverts the spec's control, and
/// leaves a host key to the host-switch session. Already-native controls cost
/// no write, and only the spec's control is the session's to restore.
#[tokio::test]
async fn arming_releases_the_rest_of_the_table_then_diverts_the_spec() {
    let (armed, handle) = arm_scripted(
        vec![
            GESTURE_BUTTON,
            STALE_BACK,
            STALE_VIRTUAL,
            HOST_KEY,
            NATIVE_MIDDLE,
        ],
        None,
        TEST_ROUTE,
        &gesture_spec(),
    )
    .await;

    let armed = armed.unwrap_or_else(|failure| panic!("arming failed: {failure:?}"));
    assert_eq!(
        armed.gesture_cids,
        vec![reprog_controls::GESTURE_BUTTON_CID]
    );
    assert!(armed.button_cids.is_empty() && armed.dpi_cids.is_empty());
    let (_, reporting) = armed
        .armed_reporting()
        .expect("the gesture source was armed");
    assert_eq!(
        reporting.len(),
        1,
        "only the spec's control is the session's to restore"
    );
    assert_eq!(
        reporting_writes(&handle),
        vec![
            // divert=0 dvalid, rawXY=0 rvalid
            (STALE_BACK.cid, 0x22),
            // … plus forceRawXY=0 fvalid, since this control advertises it
            (STALE_VIRTUAL.cid, 0xa2),
            // divert=1 dvalid, rawXY=1 rvalid
            (reprog_controls::GESTURE_BUTTON_CID, 0x33),
        ]
    );
}

/// A spec control a dead process left diverted — here with force raw-XY on
/// top — is written once, to the spec's state with the force bit cleared in
/// the same write, and the found state is recorded as what restore replaces.
#[tokio::test]
async fn arming_rewrites_a_spec_control_found_diverted_and_clears_its_force_raw_xy() {
    let leaked = ScriptedControl {
        flags: DIVERTABLE | RAW_XY | FORCE_RAW_XY,
        reporting: 0x51,
        ..GESTURE_BUTTON
    };

    let (armed, handle) = arm_scripted(
        vec![leaked, NATIVE_MIDDLE],
        None,
        TEST_ROUTE,
        &gesture_spec(),
    )
    .await;

    let armed = armed.unwrap_or_else(|failure| panic!("arming failed: {failure:?}"));
    let (_, reporting) = armed
        .armed_reporting()
        .expect("the gesture source was armed");
    assert_eq!(reporting.len(), 1);
    assert!(reporting[0].original.diverted && reporting[0].original.force_raw_xy);
    assert_eq!(
        reporting_writes(&handle),
        // divert=1 dvalid, rawXY=1 rvalid, forceRawXY=0 fvalid
        vec![(reprog_controls::GESTURE_BUTTON_CID, 0xb3)]
    );
}

/// On a device another session also diverts controls of — a keyboard and its
/// bound keys — a diverted control may be that session's, so arming touches
/// nothing but its own.
#[tokio::test]
async fn arming_leaves_the_rest_of_a_shared_table_as_found() {
    let spec = CaptureSpec {
        release_leaks: false,
        ..gesture_spec()
    };

    let (armed, handle) =
        arm_scripted(vec![GESTURE_BUTTON, STALE_BACK], None, TEST_ROUTE, &spec).await;

    armed.unwrap_or_else(|failure| panic!("arming failed: {failure:?}"));
    assert_eq!(
        reporting_writes(&handle),
        vec![(reprog_controls::GESTURE_BUTTON_CID, 0x33)]
    );
}

/// Linux 7.3+ diverts the Bluetooth Signature M650's Back itself and listens
/// to it (#2163), so that diversion is the kernel's, not a leak to release;
/// elsewhere the same bytes are a leak like any other.
#[tokio::test]
async fn arming_keeps_the_kernels_m650_back_diversion() {
    let kernel_back = ScriptedControl {
        reporting: 0x01,
        ..STALE_BACK
    };

    let (armed, handle) = arm_scripted(
        vec![GESTURE_BUTTON, kernel_back],
        None,
        M650_ROUTE,
        &gesture_spec(),
    )
    .await;

    armed.unwrap_or_else(|failure| panic!("arming failed: {failure:?}"));
    let mut expected = vec![(reprog_controls::GESTURE_BUTTON_CID, 0x33)];
    if !cfg!(target_os = "linux") {
        expected.insert(0, (STALE_BACK.cid, 0x22));
    }
    assert_eq!(reporting_writes(&handle), expected);
}

/// Release is best effort: a control the session does not capture must not
/// be able to cost it the controls it does. A rejected native write on the
/// stale Back is logged, the leak after it is still released, and arming
/// completes with the gesture armed.
#[tokio::test]
async fn a_rejected_release_does_not_cost_the_session_its_own_controls() {
    let (armed, handle) = arm_scripted(
        vec![STALE_BACK, GESTURE_BUTTON, STALE_VIRTUAL],
        Some(STALE_BACK.cid),
        TEST_ROUTE,
        &gesture_spec(),
    )
    .await;

    let armed = armed.unwrap_or_else(|failure| panic!("arming failed: {failure:?}"));
    assert_eq!(
        armed.gesture_cids,
        vec![reprog_controls::GESTURE_BUTTON_CID]
    );
    assert_eq!(
        reporting_writes(&handle),
        vec![
            (STALE_BACK.cid, 0x22),
            (STALE_VIRTUAL.cid, 0xa2),
            (reprog_controls::GESTURE_BUTTON_CID, 0x33),
        ],
        "both releases were attempted, then the spec's control was armed"
    );
}

/// A session that is still arming has no listener for diverted input and hears
/// no stop. So a device that goes silent on the controls it does not capture
/// may cost it one request timeout, not one per control, and nothing may be
/// diverted yet while it waits. This waits that timeout out for real.
#[tokio::test]
async fn a_silent_device_ends_the_release_before_anything_is_diverted() {
    let mouse = scripted_mouse(
        vec![GESTURE_BUTTON, STALE_BACK, STALE_VIRTUAL, NATIVE_MIDDLE],
        None,
    );
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let silent = [STALE_BACK, STALE_VIRTUAL, NATIVE_MIDDLE]
            .iter()
            .any(|control| is_reporting_read_for(request, control.cid));
        if silent { None } else { mouse(request) }
    });

    let armed = tokio::time::timeout(
        hidpp::channel::SEND_RESPONSE_TIMEOUT + Duration::from_secs(2),
        async {
            let shared = SharedChannel::new(scripted_channel(raw).await, TEST_ROUTE);
            let (_stop, mut shutdown) = oneshot::channel();
            arm_controls(
                &shared,
                &gesture_spec(),
                &ChannelRegistry::default(),
                &mut shutdown,
            )
            .await
        },
    )
    .await
    .expect("the release must stop at the first timeout");

    let armed = armed.unwrap_or_else(|failure| panic!("arming failed: {failure:?}"));
    assert_eq!(
        armed.gesture_cids,
        vec![reprog_controls::GESTURE_BUTTON_CID]
    );
    assert_eq!(
        reporting_writes(&handle),
        vec![(reprog_controls::GESTURE_BUTTON_CID, 0x33)]
    );
    let requests = handle.written_reports();
    let unanswered = requests
        .iter()
        .position(|request| is_reporting_read_for(request, STALE_BACK.cid))
        .expect("the release reads Back");
    let divert = requests
        .iter()
        .position(|request| request[2] == 0x22 && request[3] >> 4 == 3)
        .expect("the gesture source is diverted");
    assert!(
        unanswered < divert,
        "a press during the wait would reach no listener"
    );
}

/// The inverse must still hold: a rejected write on a control the spec *does*
/// want fails arming, so the caller rolls back rather than running half-armed.
#[tokio::test]
async fn a_rejected_spec_divert_still_fails_arming() {
    let (armed, _) = arm_scripted(
        vec![GESTURE_BUTTON],
        Some(reprog_controls::GESTURE_BUTTON_CID),
        TEST_ROUTE,
        &gesture_spec(),
    )
    .await;

    assert!(
        armed.is_err(),
        "a spec divert that fails is fatal to arming"
    );
}

/// Two function-row keys that a process which never tore down left diverted.
const STALE_MUTE: ScriptedControl = ScriptedControl {
    cid: 0x00e7,
    task_id: 0,
    flags: DIVERTABLE,
    reporting: 0x01,
};
const STALE_VOLUME_DOWN: ScriptedControl = ScriptedControl {
    cid: 0x00e8,
    ..STALE_MUTE
};
/// divert=0 dvalid, rawXY=0 rvalid: a leak release.
const RELEASED: u8 = 0x22;
/// divert=1 dvalid: a keyboard session's divert.
const KEY_DIVERTED: u8 = 0x03;
/// divert=0 dvalid: a keyboard session's hand-back.
const KEY_HANDED_BACK: u8 = 0x02;

/// A keyboard with both stale keys, published on [`TEST_ROUTE`].
async fn stale_keyboard() -> (ChannelRegistry, ReplayChannelHandle) {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(scripted_mouse(
        vec![STALE_MUTE, STALE_VOLUME_DOWN],
        None,
    ));
    let registry = ChannelRegistry::default();
    registry.replace_node(
        NodeId::from("keyboard-node".to_owned()),
        [TEST_ROUTE],
        scripted_channel(raw).await,
    );
    (registry, handle)
}

/// Run the capture session that a keyboard on [`TEST_ROUTE`] gets: the keyboard
/// session when it binds `bound`, else the gesture session that releases leaks.
fn capture_keyboard(registry: &ChannelRegistry, bound: Option<u16>) -> Session {
    let (shutdown, shutdown_rx) = oneshot::channel();
    let registry = registry.clone();
    let task = tokio::spawn(async move {
        let (sink, _inputs) = mpsc::unbounded_channel();
        let (_signal, device_io) = crate::device_io_channel();
        let host = CaptureHost {
            sink,
            shutdown: shutdown_rx,
            channel_slot: CaptureChannelSlot::default(),
            registry: &registry,
            device_io,
        };
        if let Some(cid) = bound {
            let (_wanted, wanted) = watch::channel(KeyboardWanted {
                controls: BTreeMap::from([(cid, ButtonId::control(cid))]),
                ..KeyboardWanted::default()
            });
            run_keyboard_capture_session(TEST_ROUTE, wanted, host).await
        } else {
            let spec = CaptureSpec {
                release_leaks: true,
                ..CaptureSpec::default()
            };
            run_capture_session(TEST_ROUTE, spec, host).await
        }
    });
    Session { shutdown, task }
}

/// Wait until `sessions` capture sessions have armed on the keyboard. Each
/// looks up the wake feature once it has.
async fn wait_until_armed(handle: &ReplayChannelHandle, sessions: usize) {
    written_until(handle, "the wake feature lookup", |reports| {
        reports
            .iter()
            .filter(|report| report[2..4] == [0, 0x01] && report[4..6] == [0x1d, 0x4b])
            .count()
            == sessions
    })
    .await;
}

/// A keyboard that binds no key gets its leaks released while capture arms.
/// The first binding can start the keyboard session in the middle of that. It
/// then diverts its key after the release, which would otherwise clear the
/// new diversion as one more leak and leave the binding dead.
#[tokio::test]
async fn a_key_bound_during_the_release_is_diverted_after_it() {
    let (registry, handle) = stale_keyboard().await;
    let [cid_high, cid_low] = STALE_MUTE.cid.to_be_bytes();
    let release = handle.hold_next_response(
        RequestMatch::Hidpp20,
        &[0x10, 0xff, 0x22, 0x20, cid_high, cid_low, 0x00],
    );

    let gesture = capture_keyboard(&registry, None);
    tokio::time::timeout(Duration::from_secs(2), release.request_written())
        .await
        .expect("the release reads the first key");
    let keyboard = capture_keyboard(&registry, Some(STALE_VOLUME_DOWN.cid));
    // Long enough for a session that does not wait to divert its key.
    tokio::time::sleep(Duration::from_millis(100)).await;
    release.release();

    written_until(&handle, "the bound key's divert", |_| {
        reporting_writes(&handle).len() == 3
    })
    .await;
    assert_eq!(
        reporting_writes(&handle),
        vec![
            (STALE_MUTE.cid, RELEASED),
            (STALE_VOLUME_DOWN.cid, RELEASED),
            (STALE_VOLUME_DOWN.cid, KEY_DIVERTED),
        ]
    );
    gesture.stop().await;
    keyboard.stop().await;
}

/// While a keyboard session runs, a gesture session that was asked to release
/// leaks arms without doing so: it neither clears the bound key nor waits for
/// the keyboard session to end. Once that session has handed its key back, the
/// next one to arm releases the leaks again.
#[tokio::test]
async fn a_running_keyboard_session_keeps_its_key_from_the_release() {
    let (registry, handle) = stale_keyboard().await;
    let keyboard = capture_keyboard(&registry, Some(STALE_VOLUME_DOWN.cid));
    written_until(&handle, "the bound key's divert", |_| {
        reporting_writes(&handle).len() == 1
    })
    .await;

    let gesture = capture_keyboard(&registry, None);
    wait_until_armed(&handle, 2).await;
    gesture.stop().await;
    assert_eq!(
        reporting_writes(&handle),
        vec![(STALE_VOLUME_DOWN.cid, KEY_DIVERTED)]
    );

    keyboard.stop().await;
    let gesture = capture_keyboard(&registry, None);
    wait_until_armed(&handle, 3).await;
    gesture.stop().await;
    assert_eq!(
        reporting_writes(&handle)[1..],
        [
            (STALE_VOLUME_DOWN.cid, KEY_HANDED_BACK),
            (STALE_MUTE.cid, RELEASED),
            (STALE_VOLUME_DOWN.cid, RELEASED),
        ]
    );
}

/// Arming first reads the device, and an answer can be lost for good, as while
/// the link comes up. A stop does not wait for it: nothing is diverted yet.
#[tokio::test]
async fn a_stop_does_not_wait_for_an_answer_that_arming_reads() {
    for bound in [None, Some(STALE_VOLUME_DOWN.cid)] {
        let (registry, handle) = stale_keyboard().await;
        let count = handle.hold_next_response(
            RequestMatch::Hidpp20,
            &[0x10, 0xff, 0x22, 0x00, 0x00, 0x00, 0x00],
        );
        let session = capture_keyboard(&registry, bound);
        tokio::time::timeout(Duration::from_secs(2), count.request_written())
            .await
            .expect("arming reads the control count");

        session.shutdown.send(CaptureSessionStop::Shutdown).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(1), session.task)
            .await
            .expect("the session ends without the answer")
            .expect("the session task does not panic");
        let Err(failure) = outcome else {
            panic!("the session never armed");
        };
        assert!(failure.into_parts().1.is_none(), "it owes no restore");
        assert_eq!(reporting_writes(&handle), vec![]);
    }
}

/// A stop does wait for a release that is already on its way. Otherwise a
/// keyboard session that takes over could divert the key, and the release could
/// land after that and leave the new binding dead.
#[tokio::test]
async fn a_stop_waits_for_a_release_on_its_way() {
    let (registry, handle) = stale_keyboard().await;
    let [cid_high, cid_low] = STALE_MUTE.cid.to_be_bytes();
    let mut write = [0; 20];
    write[..7].copy_from_slice(&[0x11, 0xff, 0x22, 0x30, cid_high, cid_low, RELEASED]);
    let release = handle.hold_next_response(RequestMatch::Hidpp20, &write);

    let mut gesture = capture_keyboard(&registry, None);
    tokio::time::timeout(Duration::from_secs(2), release.request_written())
        .await
        .expect("arming releases the first key");
    gesture.shutdown.send(CaptureSessionStop::Shutdown).unwrap();
    let keyboard = capture_keyboard(&registry, Some(STALE_MUTE.cid));
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut gesture.task)
            .await
            .is_err(),
        "the release has not landed yet"
    );
    release.release();

    let outcome = tokio::time::timeout(Duration::from_secs(1), gesture.task)
        .await
        .expect("the session stops once the release has landed")
        .expect("the session task does not panic");
    assert!(outcome.is_err(), "the session never armed");
    written_until(&handle, "the bound key's divert", |_| {
        reporting_writes(&handle).len() == 2
    })
    .await;
    assert_eq!(
        reporting_writes(&handle),
        vec![(STALE_MUTE.cid, RELEASED), (STALE_MUTE.cid, KEY_DIVERTED)],
        "the stop still ends the release of the other key"
    );
    keyboard.stop().await;
}
