//! Scripted wired keyboard shared by transaction and inventory tests.
use super::*;
use openlogi_device::test_support::publish_scripted_channel;

// LightingJob serializes a route process-wide. The deliberate five-second
// timeout must not run inside another test's short hardware deadline.
pub(crate) static ROUTE_TEST: tokio::sync::RwLock<()> = tokio::sync::RwLock::const_new(());

pub(crate) fn route() -> DeviceRoute {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc35f,
    }
}

fn access() -> DeviceAccess {
    DeviceAccess {
        channel: Arc::new(std::sync::RwLock::new(None)),
        registry: ChannelRegistry::default(),
        receiver_access: ReceiverAccess::default(),
        device_io: openlogi_hid::device_io_channel().1,
        transport_turns: TransportTurns::default(),
    }
}

pub(crate) fn reply(r: &[u8]) -> Option<Vec<u8>> {
    if !matches!(r.first(), Some(0x10 | 0x11)) {
        return None;
    }
    let mut reply = vec![0; 20];
    reply[..r.len()].copy_from_slice(r);
    reply[0] = 0x11;
    match (r[2], r[3] >> 4) {
        (0, 1) => reply[4..7].copy_from_slice(&[4, 2, r[6]]),
        (0, 0) => {
            reply[4] = match &r[4..6] {
                [0, 3] => 6,
                [0x80, 0x71] => 8,
                [0x80, 0x81] => 7,
                [0x81, 1] => 9,
                [0x1b, 16] => 10,
                [0x1b, 8] => 12,
                _ => 0,
            }
        }
        (6, 0) => reply[5..9].copy_from_slice(&[1, 2, 3, 4]),
        // Every zone the per-key frame asks about is present.
        (7, 0) => reply[6..].fill(255),
        (8, 0) if r[4] == 255 && r[5] == 255 => reply[6] = 2,
        (8, 0) if r[5] == 255 => reply[8] = 1,
        (8, 0) => reply[7] = 1,
        (12, 0) => reply[4..9].copy_from_slice(&[2, 5, 128, 0, 40]),
        (10, 1) => {
            reply[4..].fill(0);
            for (i, cid) in (r[4] + 1..).take(8).enumerate() {
                if cid <= 91 {
                    reply[5 + i * 2] = cid;
                }
            }
        }
        _ => {}
    }
    Some(reply)
}

#[tokio::test]
async fn queued_lighting_never_retargets_a_new_publication() {
    let _route = ROUTE_TEST.read().await;
    let access = access();
    let (_old, old) = publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    let blocked = access.transport_turns.turn_for(&route()).lock_owned().await;
    let writer = AnalogWrites::default();
    let mut completion = analog(&writer, access.op(&route()));
    let job = access.op(&route()).lighting(&Lighting::default()).unwrap();
    let (_new, new) = publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    drop(blocked);
    let result = job.finish().await;
    completion.changed().await.unwrap_err();
    assert!(old.written_reports().is_empty());
    assert!(new.written_reports().is_empty());
    assert_eq!(result, Err(WriteError::DeviceNotFound));
}

fn analog(writer: &AnalogWrites, op: DeviceOp) -> tokio::sync::watch::Receiver<bool> {
    writer.write_analog_in_background(op, &AnalogSettings::default(), None);
    writer.sessions.lock().unwrap()[&route().to_string()]
        .confirmed
        .clone()
}

#[tokio::test]
async fn different_unit_on_same_channel_rejects_both_writers_before_mutation() {
    let _route = ROUTE_TEST.read().await;
    let access = access();
    let (_shared, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    let op = || access.op(&route()).confirming(Some([9; 4]));
    let writer = AnalogWrites::default();
    let mut completion = analog(&writer, op());
    assert_eq!(
        op().lighting(&Lighting::default()).unwrap().finish().await,
        Err(WriteError::DeviceNotFound)
    );
    completion.changed().await.unwrap_err();
    let reports = handle.written_reports();
    assert_eq!(reports.iter().filter(|r| r[2] == 6).count(), 2);
    assert!(reports.iter().all(|r| matches!(r[2], 0 | 6)));
}

#[tokio::test]
async fn retirement_invalidates_a_queued_claim_even_on_the_same_channel() {
    let _route = ROUTE_TEST.read().await;
    let access = access();
    let (_shared, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    let blocked = access.transport_turns.turn_for(&route()).lock_owned().await;
    let job = access.op(&route()).lighting(&Lighting::default()).unwrap();
    access.transport_turns.retire_lighting(&route());
    drop(blocked);
    assert_eq!(
        job.finish().await,
        Err(WriteError::WriteSuperseded {
            operation: HidppOperation::Lighting
        })
    );
    assert!(handle.written_reports().is_empty());
}

#[tokio::test]
async fn retired_intent_at_caller_deadline_is_not_a_transport_timeout() {
    let _route = ROUTE_TEST.read().await;
    let access = access();
    let (_shared, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    let blocked = access.transport_turns.turn_for(&route()).lock_owned().await;
    let job = access.op(&route()).lighting(&Lighting::default()).unwrap();
    access.transport_turns.retire_lighting(&route());
    tokio::time::pause();
    assert_eq!(
        job.wait().await,
        Err(WriteError::WriteSuperseded {
            operation: HidppOperation::Lighting
        })
    );
    drop(blocked);
    assert!(handle.written_reports().is_empty());
}

fn release(access: &DeviceAccess) -> openlogi_hid::lighting::LightingJob {
    let session = &access.transport_turns.rgb;
    access
        .op(&route())
        .release_rgb_control(RgbRelease::Unmanaged {
            intent: session.stop_repaints(&route()),
            _admission: session.admit().unwrap(),
        })
        .unwrap()
}

async fn claim(access: &DeviceAccess) {
    access
        .op(&route())
        .lighting(&Lighting::default())
        .unwrap()
        .finish()
        .await
        .unwrap();
}

fn modes(reports: &[Vec<u8>]) -> Vec<u8> {
    reports
        .iter()
        .filter(|r| r[2] == 9 && r[3] >> 4 == 6)
        .map(|r| r[4])
        .collect()
}

#[tokio::test]
async fn failed_first_frame_and_failed_rollback_leave_a_recoverable_claim() {
    use openlogi_device::test_support::feature_error;
    use std::sync::atomic::{AtomicBool, Ordering};
    let _route = ROUTE_TEST.read().await;
    let access = access();
    let fail = AtomicBool::new(true);
    let (_shared, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), move |r| {
            match (r[2], r[3] >> 4, r[4]) {
                (8, 1, 1) => Some(feature_error(r, 2)),
                (9, 6, 0) if fail.swap(false, Ordering::SeqCst) => Some(feature_error(r, 2)),
                _ => reply(r),
            }
        })
        .await;
    access
        .op(&route())
        .lighting(&Lighting::default())
        .unwrap()
        .finish()
        .await
        .unwrap_err();
    release_session_rgb_control(&access).await;
    assert_eq!(modes(&handle.written_reports()), [5, 0, 0]);
}

#[tokio::test]
async fn failed_release_retries_and_exhaustion_preserves_the_claim_for_shutdown() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    for failures in [1, 3] {
        let _route = ROUTE_TEST.read().await;
        let access = access();
        let lookups = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&lookups);
        let (_shared, handle) =
            publish_scripted_channel(&access.registry, "keyboard", route(), move |r| {
                let mut answer = reply(r)?;
                if r[2] == 0
                    && r[3] >> 4 == 0
                    && r[4..6] == [0x81, 1]
                    && (1..=failures).contains(&seen.fetch_add(1, Ordering::SeqCst))
                {
                    answer[4] = 0;
                }
                Some(answer)
            })
            .await;
        claim(&access).await;
        let result = release(&access).finish().await;
        if failures == 1 {
            result.unwrap();
            assert_eq!(modes(&handle.written_reports()), [5, 0]);
        } else {
            result.unwrap_err();
            assert_eq!(lookups.load(Ordering::SeqCst), 4);
            assert_eq!(modes(&handle.written_reports()), [5]);
        }
        release_session_rgb_control(&access).await;
        assert_eq!(modes(&handle.written_reports()), [5, 0]);
    }
}

#[tokio::test]
async fn superseded_release_cannot_undo_a_new_configuration() {
    let _route = ROUTE_TEST.read().await;
    let access = access();
    let (_shared, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    claim(&access).await;
    let read = handle.hold_next_response(
        openlogi_fixture::RequestMatch::Hidpp20,
        &[0x10, 0xff, 6, 0, 0, 0, 0],
    );
    let older = release(&access);
    tokio::time::timeout(Duration::from_secs(2), read.request_written())
        .await
        .unwrap();
    let new = access.op(&route()).lighting(&Lighting::default()).unwrap();
    read.release();
    older.finish().await.unwrap();
    new.finish().await.unwrap();
    assert_eq!(modes(&handle.written_reports()), [5, 5]);
    release_session_rgb_control(&access).await;
    assert_eq!(modes(&handle.written_reports()), [5, 5, 0]);
}

const FIRST_BLOCK: [u8; 20] = [
    0x11, 255, 9, 0x30, 0, 91, 0, 20, 1, 20, 2, 20, 3, 20, 4, 20, 5, 20, 6, 20,
];

#[tokio::test]
async fn shutdown_drains_the_active_tag_before_starting_the_release_budget() {
    let _route = ROUTE_TEST.read().await;
    let access = access();
    let (_shared, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    claim(&access).await;
    let block =
        handle.hold_next_write_completion(openlogi_fixture::RequestMatch::Hidpp20, &FIRST_BLOCK);
    let writer = AnalogWrites::default();
    let mut completion = analog(&writer, access.op(&route()));
    tokio::time::timeout(Duration::from_secs(2), block.write_accepted())
        .await
        .unwrap();
    tokio::time::pause();
    let mut shutdown = std::pin::pin!(release_session_rgb_control(&access));
    assert!(
        futures_lite::future::poll_once(&mut shutdown)
            .await
            .is_none()
    );
    tokio::time::advance(RGB_SETTLE_BUDGET + RGB_RELEASE_BUDGET + Duration::from_secs(1)).await;
    assert!(
        futures_lite::future::poll_once(&mut shutdown)
            .await
            .is_none()
    );
    tokio::time::resume();
    assert_eq!(modes(&handle.written_reports()), [5]);
    block.release();
    shutdown.await;
    completion.changed().await.unwrap_err();
    let reports = handle.written_reports();
    assert_eq!(modes(&reports), [5, 0]);
    assert_eq!(
        reports
            .iter()
            .filter(|r| r[2] == 9 && r[3] >> 4 == 3)
            .count(),
        12
    );
    assert_eq!(
        reports
            .iter()
            .filter(|r| r[2] == 9 && r[3] >> 4 == 9)
            .count(),
        1
    );
    assert_eq!(reports[reports.len() - 2][4..7], [1, 0, 0]);
}

#[tokio::test]
async fn one_lost_block_ack_across_two_confirmations_restarts_only_the_upload() {
    let _route = ROUTE_TEST.write().await;
    let access = access();
    let (_shared, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    let lost = handle.hold_next_response(openlogi_fixture::RequestMatch::Hidpp20, &FIRST_BLOCK);
    let writer = AnalogWrites::default();
    let op = || access.op(&route()).confirming(Some([1, 2, 3, 4]));
    let mut completion = analog(&writer, op());
    tokio::time::timeout(Duration::from_secs(2), lost.request_written())
        .await
        .unwrap();
    let lighting = |brightness| {
        op().lighting(&Lighting {
            brightness,
            ..Lighting::default()
        })
        .unwrap()
    };
    let first = lighting(20);
    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    let _ = analog(&writer, op());
    let second = lighting(40);
    tokio::time::advance(Duration::from_secs(2)).await;
    let _ = analog(&writer, op());
    let latest = lighting(80);
    tokio::time::resume();
    assert_eq!(writer.requested(&route()), 1);
    for job in [first, second] {
        assert_eq!(
            job.finish().await,
            Err(WriteError::WriteSuperseded {
                operation: HidppOperation::Lighting
            })
        );
    }
    latest.finish().await.unwrap();
    completion.changed().await.unwrap();
    assert!(*completion.borrow());
    let reports = handle.written_reports();
    let functions = reports
        .iter()
        .filter(|r| r[2] == 9 && r[3] >> 4 != 6)
        .map(|r| r[3] >> 4)
        .collect::<Vec<_>>();
    assert_eq!(&functions[..4], [2, 3, 2, 3]);
    assert_eq!(
        functions
            .into_iter()
            .filter(|&f| f != 3)
            .collect::<Vec<_>>(),
        [2, 2, 9, 2, 9, 2, 9, 2, 9]
    );
    assert_eq!(modes(&reports), [5]);
    assert!(
        reports
            .iter()
            .any(|r| r[2] == 8 && r[3] >> 4 == 1 && r[6..9] == [204; 3])
    );
    assert_eq!(
        reports
            .iter()
            .filter(|r| r[2] == 12 && r[3] >> 4 == 5)
            .count(),
        1
    );
    release_session_rgb_control(&access).await;
}

#[tokio::test]
async fn exhausted_generation_stays_bounded_until_settings_change() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let access = access();
    let attempts = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&attempts);
    let (_shared, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), move |r| {
            let mut answer = reply(r)?;
            if r[2] == 0
                && r[3] >> 4 == 0
                && r[4..6] == [0x81, 1]
                && seen.fetch_add(1, Ordering::SeqCst) < 3
            {
                answer[4] = 0;
            }
            Some(answer)
        })
        .await;
    let writer = AnalogWrites::default();
    let mut completion = analog(&writer, access.op(&route()));
    completion.changed().await.unwrap_err();
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
    let _ = analog(&writer, access.op(&route()));
    assert_eq!(writer.requested(&route()), 1);
    writer.write_analog_in_background(
        access.op(&route()),
        &AnalogSettings {
            rapid_trigger: true,
            ..AnalogSettings::default()
        },
        None,
    );
    let mut next = writer.sessions.lock().unwrap()[&route().to_string()]
        .confirmed
        .clone();
    next.changed().await.unwrap();
    assert!(*next.borrow());
    assert_eq!(attempts.load(Ordering::SeqCst), 4);
    assert!(
        handle
            .written_reports()
            .iter()
            .any(|r| r[2] == 12 && r[3] >> 4 == 2 && r[4] == 1)
    );
}

#[tokio::test]
async fn only_a_scan_on_the_current_keyboard_clears_a_lighting_refusal() {
    use openlogi_core::config::lighting::LightingEffect;
    use openlogi_device::inventory::events::{SwitchScan, SwitchScanUpdate};

    let _route = ROUTE_TEST.read().await;
    let access = access();
    let (old, _) = publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    let (current, handle) =
        publish_scripted_channel(&access.registry, "keyboard", route(), reply).await;
    let settings = Lighting {
        effect: LightingEffect::Ripple {
            rate_ms: None,
            saturation: 255,
        },
        ..Lighting::default()
    };
    let submit = || access.op(&route()).lighting(&settings);
    let refused = submit().unwrap().finish().await.unwrap_err();
    assert!(matches!(refused, WriteError::LightUnsupported { .. }));
    let reports = handle.written_reports().len();
    let writer = Arc::new(AnalogWrites::default());
    let scan = |channel| {
        writer.after_scan(
            access.op(&route()),
            None,
            &SwitchScanUpdate::scripted(channel, SwitchScan::Finished),
        );
    };
    scan(&old);
    assert_eq!(submit().err(), Some(refused.clone()));
    assert_eq!(handle.written_reports().len(), reports);
    scan(&current);
    assert_eq!(submit().unwrap().finish().await, Err(refused));
    assert!(handle.written_reports().len() > reports);
    assert!(modes(&handle.written_reports()).is_empty());
}
