//! Arm-time release of stale diversions on controls this session leaves native.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use hidpp::device::Device;

use super::arm::unowned_divertable_cids;
use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, feature_error, scripted_channel};
use crate::replay::ReplayChannelHandle;
use crate::reprog_controls::{self, CidFlags};

const MIDDLE_CID: u16 = 0x0052;
const GESTURE_CID: u16 = reprog_controls::GESTURE_BUTTON_CID;
const REPROG_INDEX: u8 = 2;

fn divertable(cid: u16) -> reprog_controls::CtrlIdInfo {
    reprog_controls::CtrlIdInfo {
        cid,
        task_id: 0,
        flags: CidFlags::DIVERTABLE.bits() | CidFlags::RAW_XY.bits(),
    }
}

type ReportingState = Arc<Mutex<BTreeMap<u16, (u8, [u8; 2])>>>;

fn mouse_with_state(state: ReportingState) -> (ScriptedRawHidChannel, ReplayChannelHandle) {
    ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        let id = u16::from_be_bytes([request[4], request[5]]);
        let mut state = state.lock().unwrap();
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) if id == reprog_controls::FEATURE_ID => response[4] = REPROG_INDEX,
            (0 | REPROG_INDEX, 0) => response[4] = 2,
            (REPROG_INDEX, 1) => {
                let (cid, raw_xy) = if request[4] == 0 {
                    (MIDDLE_CID, 0x01)
                } else {
                    (GESTURE_CID, 0x00)
                };
                response[4..6].copy_from_slice(&cid.to_be_bytes());
                response[8] = 0x20;
                response[12] = raw_xy;
            }
            (REPROG_INDEX, 2) => {
                let (flags, remap) = state.get(&id).copied().unwrap_or((0x00, [0, 0]));
                response[4..6].copy_from_slice(&id.to_be_bytes());
                response[6] = flags;
                response[7..9].copy_from_slice(&remap);
            }
            (REPROG_INDEX, 3) => {
                let (flags, remap) = state.get_mut(&id).unwrap();
                let written = request[6];
                for setting in [0x01, 0x10] {
                    if written & (setting << 1) != 0 {
                        *flags = (*flags & !setting) | (written & setting);
                    }
                }
                if request[7..9] != [0, 0] {
                    remap.copy_from_slice(&request[7..9]);
                }
                return Some(request.to_vec());
            }
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    })
}

fn middle_reads(reports: &[Vec<u8>]) -> usize {
    reports
        .iter()
        .filter(|report| {
            report[2] == REPROG_INDEX
                && report[3] >> 4 == 2
                && u16::from_be_bytes([report[4], report[5]]) == MIDDLE_CID
        })
        .count()
}

fn release_writes(reports: &[Vec<u8>]) -> Vec<&[u8]> {
    reports
        .iter()
        .filter(|report| {
            report[2] == REPROG_INDEX
                && report[3] >> 4 == 3
                && u16::from_be_bytes([report[4], report[5]]) == MIDDLE_CID
        })
        .map(Vec::as_slice)
        .collect()
}

#[test]
fn unowned_openlogi_managed_cids_are_candidates() {
    let controls = [divertable(0x0052), divertable(0x0053)];
    let owned = BTreeSet::from([0x0053]);

    assert_eq!(
        unowned_divertable_cids(&controls, &owned),
        vec![0x0052],
        "a managed control this session does not own is a release candidate"
    );
}

#[test]
fn foreign_managed_cids_stay_out_of_scope() {
    let controls = [divertable(0x00ff), divertable(0x0052)];
    let owned = BTreeSet::new();

    assert_eq!(
        unowned_divertable_cids(&controls, &owned),
        vec![0x0052],
        "only OpenLogi-managed CIDs are candidates for release"
    );
}

#[test]
fn non_divertable_controls_are_not_candidates() {
    let controls = [reprog_controls::CtrlIdInfo {
        cid: 0x0052,
        task_id: 0,
        flags: CidFlags::REPROGRAMMABLE.bits(),
    }];

    assert!(
        unowned_divertable_cids(&controls, &BTreeSet::new()).is_empty(),
        "a control the device will not divert is never a release candidate"
    );
}

#[tokio::test]
async fn arming_clears_a_stale_diversion_left_on_a_native_gesture_button() {
    let state = Arc::new(Mutex::new(BTreeMap::from([
        (MIDDLE_CID, (0x11, [0x00, 0x56])),
        (GESTURE_CID, (0x00, [0, 0])),
    ])));
    let (raw, handle) = mouse_with_state(Arc::clone(&state));
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), 0xff).await.unwrap();
    let spec = CaptureSpec {
        divert_gesture_sources: vec![GESTURE_CID],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &test_route(), &spec, &mut armed)
        .await
        .unwrap();

    let reports = handle.written_reports();
    let releases = release_writes(&reports);
    assert_eq!(
        releases.len(),
        1,
        "arming must clear the stale middle diversion"
    );
    let release = releases[0];
    assert_eq!(release[6], 0x22, "clear diversion and raw XY");
    assert_eq!(&release[7..9], &[0, 0], "release must not overwrite remap");
    assert_eq!(
        state.lock().unwrap()[&MIDDLE_CID],
        (0x00, [0x00, 0x56]),
        "another client's remap survives the release"
    );
}

#[tokio::test]
async fn arming_leaves_a_persistent_diversion_alone() {
    let state = Arc::new(Mutex::new(BTreeMap::from([
        (MIDDLE_CID, (0x15, [0, 0])),
        (GESTURE_CID, (0x00, [0, 0])),
    ])));
    let (raw, handle) = mouse_with_state(Arc::clone(&state));
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), 0xff).await.unwrap();
    let spec = CaptureSpec {
        divert_gesture_sources: vec![GESTURE_CID],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &test_route(), &spec, &mut armed)
        .await
        .unwrap();

    let reports = handle.written_reports();
    assert!(
        release_writes(&reports).is_empty(),
        "persistent diversions may belong to another client"
    );
}

#[tokio::test]
async fn definitive_release_errors_are_not_retried() {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        let id = u16::from_be_bytes([request[4], request[5]]);
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) if id == reprog_controls::FEATURE_ID => response[4] = REPROG_INDEX,
            (0 | REPROG_INDEX, 0) => response[4] = 2,
            (REPROG_INDEX, 1) => {
                let (cid, raw_xy) = if request[4] == 0 {
                    (MIDDLE_CID, 0x01)
                } else {
                    (GESTURE_CID, 0x00)
                };
                response[4..6].copy_from_slice(&cid.to_be_bytes());
                response[8] = 0x20;
                response[12] = raw_xy;
            }
            (REPROG_INDEX, 2) => {
                response[4..6].copy_from_slice(&id.to_be_bytes());
                response[6] = u8::from(id == MIDDLE_CID);
                response[7..9].copy_from_slice(&[0, 0]);
            }
            (REPROG_INDEX, 3) if id == MIDDLE_CID => {
                return Some(feature_error(request, 0x02));
            }
            (REPROG_INDEX, 3) => return Some(request.to_vec()),
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    });
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), 0xff).await.unwrap();
    let spec = CaptureSpec {
        divert_gesture_sources: vec![GESTURE_CID],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &test_route(), &spec, &mut armed)
        .await
        .unwrap();

    let reports = handle.written_reports();
    assert_eq!(
        middle_reads(&reports),
        1,
        "release should read the stale diversion once"
    );
    assert_eq!(
        release_writes(&reports).len(),
        1,
        "release should attempt one clear write"
    );
    assert_eq!(
        reports
            .iter()
            .filter(|report| {
                report[2] == REPROG_INDEX
                    && report[3] >> 4 == 3
                    && u16::from_be_bytes([report[4], report[5]]) == MIDDLE_CID
            })
            .count(),
        1,
        "a definitive HID++ refusal must not be retried"
    );
}

#[tokio::test]
async fn transient_diversion_read_retries_then_clears_stale_diversion() {
    let state = Arc::new(Mutex::new(BTreeMap::from([
        (MIDDLE_CID, (0x11, [0x00, 0x56])),
        (GESTURE_CID, (0x00, [0, 0])),
    ])));
    let middle_reads = Arc::new(AtomicUsize::new(0));
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder({
        let state = Arc::clone(&state);
        let middle_reads = Arc::clone(&middle_reads);
        move |request| {
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(&request[..4]);
            response[0] = 0x11;
            let id = u16::from_be_bytes([request[4], request[5]]);
            let mut state = state.lock().unwrap();
            match (request[2], request[3] >> 4) {
                (0, 1) => response[4] = 4,
                (0, 0) if id == reprog_controls::FEATURE_ID => response[4] = REPROG_INDEX,
                (0 | REPROG_INDEX, 0) => response[4] = 2,
                (REPROG_INDEX, 1) => {
                    let (cid, raw_xy) = if request[4] == 0 {
                        (MIDDLE_CID, 0x01)
                    } else {
                        (GESTURE_CID, 0x00)
                    };
                    response[4..6].copy_from_slice(&cid.to_be_bytes());
                    response[8] = 0x20;
                    response[12] = raw_xy;
                }
                (REPROG_INDEX, 2) if id == MIDDLE_CID => {
                    let count = middle_reads.fetch_add(1, Ordering::SeqCst);
                    if count < 2 {
                        return Some(feature_error(request, 0x08));
                    }
                    let (flags, remap) = state.get(&id).copied().unwrap_or((0x11, [0, 0]));
                    response[4..6].copy_from_slice(&id.to_be_bytes());
                    response[6] = flags;
                    response[7..9].copy_from_slice(&remap);
                }
                (REPROG_INDEX, 2) => {
                    let (flags, remap) = state.get(&id).copied().unwrap_or((0x00, [0, 0]));
                    response[4..6].copy_from_slice(&id.to_be_bytes());
                    response[6] = flags;
                    response[7..9].copy_from_slice(&remap);
                }
                (REPROG_INDEX, 3) => {
                    let (flags, remap) = state.get_mut(&id).unwrap();
                    let written = request[6];
                    for setting in [0x01, 0x10] {
                        if written & (setting << 1) != 0 {
                            *flags = (*flags & !setting) | (written & setting);
                        }
                    }
                    if request[7..9] != [0, 0] {
                        remap.copy_from_slice(&request[7..9]);
                    }
                    return Some(request.to_vec());
                }
                _ => panic!("unexpected capture request: {request:02x?}"),
            }
            Some(response)
        }
    });
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), 0xff).await.unwrap();
    let spec = CaptureSpec {
        divert_gesture_sources: vec![GESTURE_CID],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &test_route(), &spec, &mut armed)
        .await
        .expect("a transient read must be retried until reconciliation succeeds");

    assert!(
        middle_reads.load(Ordering::SeqCst) >= 3,
        "reconciliation must retry transient diversion reads"
    );
    assert_eq!(
        release_writes(&handle.written_reports()).len(),
        1,
        "arming must clear the stale middle diversion after the read succeeds"
    );
}

#[tokio::test]
async fn transient_diversion_read_exhaustion_fails_arming() {
    let middle_reads = Arc::new(AtomicUsize::new(0));
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder({
        let middle_reads = Arc::clone(&middle_reads);
        move |request| {
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(&request[..4]);
            response[0] = 0x11;
            let id = u16::from_be_bytes([request[4], request[5]]);
            match (request[2], request[3] >> 4) {
                (0, 1) => response[4] = 4,
                (0, 0) if id == reprog_controls::FEATURE_ID => response[4] = REPROG_INDEX,
                (0 | REPROG_INDEX, 0) => response[4] = 2,
                (REPROG_INDEX, 1) => {
                    let (cid, raw_xy) = if request[4] == 0 {
                        (MIDDLE_CID, 0x01)
                    } else {
                        (GESTURE_CID, 0x00)
                    };
                    response[4..6].copy_from_slice(&cid.to_be_bytes());
                    response[8] = 0x20;
                    response[12] = raw_xy;
                }
                (REPROG_INDEX, 2) if id == MIDDLE_CID => {
                    middle_reads.fetch_add(1, Ordering::SeqCst);
                    return Some(feature_error(request, 0x08));
                }
                (REPROG_INDEX, 2) => {
                    response[4..6].copy_from_slice(&id.to_be_bytes());
                }
                (REPROG_INDEX, 3) => return Some(request.to_vec()),
                _ => panic!("unexpected capture request: {request:02x?}"),
            }
            Some(response)
        }
    });
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), 0xff).await.unwrap();
    let spec = CaptureSpec {
        divert_gesture_sources: vec![GESTURE_CID],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    let result = arm_controls_into(&device, &channel, 0xff, &test_route(), &spec, &mut armed).await;

    assert!(
        matches!(result, Err(CaptureError::Hidpp(_))),
        "failed reconciliation must fail arming so the capture session retries"
    );
    assert_eq!(
        middle_reads.load(Ordering::SeqCst),
        3,
        "reconciliation must exhaust transient read retries before giving up"
    );
    assert!(
        release_writes(&handle.written_reports()).is_empty(),
        "a failed read must not attempt to clear the diversion"
    );
}

#[tokio::test]
async fn a_persistently_busy_release_fails_arming_after_retries() {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        let id = u16::from_be_bytes([request[4], request[5]]);
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) if id == reprog_controls::FEATURE_ID => response[4] = REPROG_INDEX,
            (0 | REPROG_INDEX, 0) => response[4] = 2,
            (REPROG_INDEX, 1) => {
                let (cid, raw_xy) = if request[4] == 0 {
                    (MIDDLE_CID, 0x01)
                } else {
                    (GESTURE_CID, 0x00)
                };
                response[4..6].copy_from_slice(&cid.to_be_bytes());
                response[8] = 0x20;
                response[12] = raw_xy;
            }
            (REPROG_INDEX, 2) => {
                response[4..6].copy_from_slice(&id.to_be_bytes());
                response[6] = u8::from(id == MIDDLE_CID);
            }
            (REPROG_INDEX, 3) if id == MIDDLE_CID => {
                return Some(feature_error(request, 0x08));
            }
            (REPROG_INDEX, 3) => return Some(request.to_vec()),
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    });
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), 0xff).await.unwrap();
    let spec = CaptureSpec {
        divert_gesture_sources: vec![GESTURE_CID],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    let result = arm_controls_into(&device, &channel, 0xff, &test_route(), &spec, &mut armed).await;

    assert!(
        matches!(result, Err(CaptureError::Hidpp(_))),
        "an unreleased stale diversion must fail arming so the session retries"
    );
    assert_eq!(
        release_writes(&handle.written_reports()).len(),
        3,
        "a transient refusal is retried before arming gives up"
    );
}

#[tokio::test]
async fn arming_leaves_the_kernels_m650_side_button_diversion() {
    let back = reprog_controls::BACK_CIDS[0];
    let state = Arc::new(Mutex::new(BTreeMap::from([
        (back, (0x01, [0, 0])),
        (GESTURE_CID, (0x00, [0, 0])),
    ])));
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        let id = u16::from_be_bytes([request[4], request[5]]);
        let mut state = state.lock().unwrap();
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) if id == reprog_controls::FEATURE_ID => response[4] = REPROG_INDEX,
            (0 | REPROG_INDEX, 0) => response[4] = 2,
            (REPROG_INDEX, 1) => {
                let cid = if request[4] == 0 { back } else { GESTURE_CID };
                response[4..6].copy_from_slice(&cid.to_be_bytes());
                response[8] = 0x20;
            }
            (REPROG_INDEX, 2) => {
                let (flags, remap) = state.get(&id).copied().unwrap_or((0x00, [0, 0]));
                response[4..6].copy_from_slice(&id.to_be_bytes());
                response[6] = flags;
                response[7..9].copy_from_slice(&remap);
            }
            (REPROG_INDEX, 3) => {
                let (flags, _) = state.get_mut(&id).unwrap();
                let written = request[6];
                if written & 0x02 != 0 {
                    *flags = (*flags & !0x01) | (written & 0x01);
                }
                return Some(request.to_vec());
            }
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    });
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), 0xff).await.unwrap();
    let spec = CaptureSpec {
        divert_gesture_sources: vec![GESTURE_CID],
        ..CaptureSpec::default()
    };
    let m650 = crate::DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb02a,
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &m650, &spec, &mut armed)
        .await
        .unwrap();

    let back_writes = handle
        .written_reports()
        .iter()
        .filter(|report| {
            report[2] == REPROG_INDEX
                && report[3] >> 4 == 3
                && u16::from_be_bytes([report[4], report[5]]) == back
        })
        .count();
    assert_eq!(
        back_writes,
        usize::from(!cfg!(target_os = "linux")),
        "the kernel's M650 Back diversion is only released off Linux"
    );
}
