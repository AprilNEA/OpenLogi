use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use openlogi_core::color::Rgb;

use crate::channel::scripted::{ScriptedRawHidChannel, feature_error, scripted_channel};
use crate::write::lighting::rgb::RgbControlLease;
use crate::write::{
    HidppFeatureErrorKind, HidppOperation, LightingMethod, LightingWrite, WriteError,
    release_rgb_control,
};
use crate::{DeviceRoute, SharedChannel};
use hidpp::feature::rgb_effects::{EventsNotificationFlags, SwControlFlags};

fn write() -> LightingWrite {
    LightingWrite {
        method: LightingMethod::Auto,
        color: Rgb::new(0x17, 0x82, 0xc4),
    }
}

async fn device(
    respond: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> (SharedChannel, crate::replay::ReplayChannelHandle) {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(respond);
    let channel = scripted_channel(raw).await;
    (
        SharedChannel::new(
            channel,
            DeviceRoute::Unifying {
                receiver_uid: "rgb-test".into(),
                slot: 3,
            },
        ),
        handle,
    )
}

// Nonzero pre-existing control/event flags catch restoring zero, clearing
// unrelated bits on claim, or mistakenly treating the claim as the snapshot.
const PREVIOUS: [u8; 3] = [1, 0x82, 0x45];
const CLAIM: [u8; 3] = [1, 0x83, 0x45];

fn is_control(request: &[u8], payload: [u8; 3]) -> bool {
    request[2] == 8 && request[3] >> 4 == 5 && request[4..7] == payload
}

fn is_effect(request: &[u8]) -> bool {
    request[2] == 8 && request[3] >> 4 == 1
}

fn control_writes(reports: &[Vec<u8>]) -> Vec<&[u8]> {
    reports
        .iter()
        .filter(|r| r[2] == 8 && r[3] >> 4 == 5 && r[4] == 1)
        .map(|r| &r[4..7])
        .collect()
}

fn assert_no_fallback(reports: &[Vec<u8>]) {
    assert!(
        reports
            .iter()
            .all(|r| !(r[2] == 0 && r[3] >> 4 == 0 && r[4..6] == [0x80, 0x81])),
        "must not fall back after a claim"
    );
}

fn is_paint(request: &[u8]) -> bool {
    request[2] == 7 && request[3] >> 4 == 6
}

fn is_frame_end(request: &[u8]) -> bool {
    request[2] == 7 && request[3] >> 4 == 7
}

/// The unit ID [`response`] reports through `0x0003`.
const UNIT: [u8; 4] = [0xa1, 0xb2, 0xc3, 0xd4];
/// The unit ID of another device paired to the same receiver slot.
const OTHER_UNIT: [u8; 4] = [1, 2, 3, 4];

fn lease(control: u8, device: Option<[u8; 4]>) -> RgbControlLease {
    RgbControlLease {
        control: SwControlFlags::from_bits_retain(control),
        events: EventsNotificationFlags::from_bits_retain(PREVIOUS[2]),
        device,
    }
}

fn is_unit_id_read(request: &[u8]) -> bool {
    request[2] == 9 && request[3] >> 4 == 0
}

/// `respond`, but the device reports `unit` as its unit ID, or has no
/// `0x0003` at all with `None`.
fn unit(
    respond: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
    unit: Option<[u8; 4]>,
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| {
        let mut reply = respond(request)?;
        match unit {
            None if request[2] == 0 && request[3] >> 4 == 0 && request[4..6] == [0, 3] => {
                reply[4] = 0;
            }
            Some(unit) if is_unit_id_read(request) => reply[5..9].copy_from_slice(&unit),
            _ => {}
        }
        Some(reply)
    }
}

/// Cluster 1 offers no Static effect, so `0x8071` alone cannot colour the
/// device; with `empty`, the device reports no clusters at all.
fn partial(empty: bool) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| {
        let mut reply = response(request)?;
        if request[2] == 8 && request[3] >> 4 == 0 {
            if empty && request[4..6] == [0xff, 0xff] {
                reply[6] = 0;
            }
            if !empty && request[4..6] == [1, 0] {
                reply[6..8].copy_from_slice(&2u16.to_be_bytes());
            }
        }
        Some(reply)
    }
}

/// `respond`, but the device already reports cluster control as held.
fn held(
    respond: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| {
        let mut reply = respond(request)?;
        if request[2] == 8 && request[3] >> 4 == 5 && request[4] == 0 {
            reply[5] |= 1;
        }
        Some(reply)
    }
}

#[tokio::test]
async fn rgb_success_preflights_every_cluster_and_keeps_software_control() {
    let (shared, handle) = device(response).await;
    write().apply_on(&shared, || false, || true).await.unwrap();
    let reports = handle.written_reports();
    assert!(
        reports.iter().all(|r| r[1] == 3),
        "receiver slot is not the direct index"
    );
    assert_eq!(control_writes(&reports), [CLAIM.as_slice()]);
    let claim = reports.iter().position(|r| is_control(r, CLAIM)).unwrap();
    let last_info = reports
        .iter()
        .rposition(|r| r[2] == 8 && r[3] >> 4 == 0)
        .unwrap();
    assert!(
        last_info < claim,
        "all discovery precedes the first mutation"
    );
    let effects: Vec<_> = reports.iter().filter(|r| is_effect(r)).collect();
    assert_eq!(effects.len(), 2);
    for (report, (cluster, effect)) in effects.iter().zip([(0, 1), (1, 0)]) {
        assert_eq!(&report[4..9], &[cluster, effect, 0x17, 0x82, 0xc4]);
        assert_eq!(report[16], 1, "volatile, full-power effects only");
    }
    assert_no_fallback(&reports);
}

#[tokio::test]
async fn rgb_per_key_paints_under_a_compensated_claim_with_a_static_base() {
    for (method, empty) in [
        (LightingMethod::Auto, false),
        (LightingMethod::Auto, true),
        (LightingMethod::PerKeyV2, false),
    ] {
        let (shared, handle) = device(partial(empty)).await;
        let lease = LightingWrite { method, ..write() }
            .apply_on(&shared, || false, || true)
            .await
            .unwrap();
        assert_eq!(lease, Some(self::lease(PREVIOUS[1], Some(UNIT))));
        let reports = handle.written_reports();
        assert_eq!(control_writes(&reports), [CLAIM.as_slice()]);
        let claim = reports.iter().position(|r| is_control(r, CLAIM)).unwrap();
        let last_read = reports
            .iter()
            .rposition(|r| r[3] >> 4 == 0 && matches!(r[2], 7 | 8))
            .unwrap();
        assert!(
            last_read < claim,
            "zone and cluster discovery precede the claim"
        );

        // The Static base goes only on the cluster that offers it.
        let effects: Vec<_> = reports.iter().filter(|r| is_effect(r)).collect();
        let expected: &[[u8; 5]] = if empty {
            &[]
        } else {
            &[[0, 1, 0x17, 0x82, 0xc4]]
        };
        assert_eq!(
            effects.iter().map(|r| &r[4..9]).collect::<Vec<_>>(),
            expected.iter().map(<[u8; 5]>::as_slice).collect::<Vec<_>>()
        );

        // A fresh claim replays the first frame once.
        let paints: Vec<_> = reports.iter().filter(|r| is_paint(r)).collect();
        assert_eq!(paints.len(), 2);
        assert!(paints.iter().all(|r| r[4..9] == [0x17, 0x82, 0xc4, 1, 4]));
        let frame_ends: Vec<_> = reports.iter().filter(|r| is_frame_end(r)).collect();
        assert_eq!(frame_ends.len(), 2);
        assert!(
            frame_ends.iter().all(|r| r[4..7] == [0, 0, 0]),
            "0x8081 frameEnd uses persistence 0 for RAM only"
        );
        let first_paint = reports.iter().position(|r| is_paint(r)).unwrap();
        assert!(claim < first_paint, "per-key frames follow the claim");
    }
}

#[tokio::test]
async fn rgb_per_key_under_held_control_paints_once() {
    let (shared, handle) = device(held(partial(false))).await;
    let lease = write().apply_on(&shared, || false, || true).await.unwrap();
    assert_eq!(lease, Some(self::lease(CLAIM[1], Some(UNIT))));
    let reports = handle.written_reports();
    assert_eq!(control_writes(&reports), [CLAIM.as_slice()]);
    assert_eq!(reports.iter().filter(|r| is_paint(r)).count(), 1);
    assert_eq!(reports.iter().filter(|r| is_frame_end(r)).count(), 1);
}

#[tokio::test]
async fn rgb_per_key_failure_restores_the_snapshot() {
    let respond = partial(false);
    let (shared, handle) = device(move |request| {
        if is_paint(request) {
            return Some(feature_error(request, 9));
        }
        respond(request)
    })
    .await;
    let error = write()
        .apply_on(&shared, || false, || true)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            WriteError::HidppFeature {
                feature_hex: 0x8081,
                ..
            }
        ),
        "{error:?}"
    );
    let reports = handle.written_reports();
    assert_eq!(
        control_writes(&reports),
        [CLAIM.as_slice(), PREVIOUS.as_slice()]
    );
    assert!(
        reports
            .iter()
            .all(|r| !(r[2] == 0 && r[4..6] == [0x80, 0x80])),
        "a failure after the claim must not fall back to 0x8080"
    );
}

#[tokio::test]
async fn rgb_per_key_without_an_effect_engine_never_claims() {
    let (shared, handle) = device(|request| {
        let mut reply = response(request)?;
        if request[2] == 0 && request[3] >> 4 == 0 && request[4..6] == [0x80, 0x71] {
            reply[4] = 0;
        }
        Some(reply)
    })
    .await;
    let lease = write().apply_on(&shared, || false, || true).await.unwrap();
    assert_eq!(lease, None);
    let reports = handle.written_reports();
    assert!(
        reports.iter().all(|r| r[2] != 8),
        "no 0x8071 request at all"
    );
    assert_eq!(reports.iter().filter(|r| is_paint(r)).count(), 1);
}

#[tokio::test]
async fn per_key_paint_past_the_deadline_keeps_the_next_lighting_job_waiting() {
    use std::time::Duration;

    use openlogi_fixture::RequestMatch;

    let (shared, handle) = device(|request| {
        let mut reply = response(request)?;
        if request[2] == 0 && request[3] >> 4 == 0 && request[4..6] == [0x80, 0x71] {
            reply[4] = 0;
        }
        Some(reply)
    })
    .await;
    let mut paint = [0; 20];
    paint[..9].copy_from_slice(&[0x11, 3, 7, 0x60, 0x17, 0x82, 0xc4, 1, 4]);
    let held = handle.hold_next_write_completion(RequestMatch::Hidpp20, &paint);

    // The worker's lighting lock: the next colour change waits for it.
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    let guard = Arc::clone(&lock).lock_owned().await;
    let local = tokio::task::LocalSet::new();
    let job = local.spawn_local(async move {
        let result = write().apply_on(&shared, || false, || true).await;
        drop(guard);
        result
    });
    local
        .run_until(async {
            tokio::time::timeout(Duration::from_secs(2), held.write_accepted())
                .await
                .expect("the zone write reaches the transport");

            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(6)).await;
            for _ in 0..10 {
                tokio::task::yield_now().await;
            }
            assert!(
                !job.is_finished(),
                "the lighting job must outlive its deadline while its zone write is native"
            );
            assert!(
                lock.try_lock().is_err(),
                "the next lighting job overtook an unfinished zone write"
            );

            held.release();
            tokio::time::resume();
            let error = tokio::time::timeout(Duration::from_secs(2), job)
                .await
                .expect("the job ends once its native write finishes")
                .expect("the job does not panic")
                .unwrap_err();
            assert_eq!(
                error,
                WriteError::RequestTimedOut {
                    operation: HidppOperation::Lighting
                }
            );
            assert!(lock.try_lock().is_ok(), "the lighting lock is free again");
        })
        .await;
    let reports = handle.written_reports();
    assert_eq!(reports.iter().filter(|r| is_paint(r)).count(), 1);
    assert!(
        !reports.iter().any(|r| is_frame_end(r)),
        "the deadline stops the frame before its next request"
    );
}

#[tokio::test]
async fn rgb_per_key_retirement_stops_the_frame_between_requests() {
    for engine in [true, false] {
        let current = Arc::new(AtomicBool::new(true));
        let retire = Arc::clone(&current);
        let respond = partial(false);
        let (shared, handle) = device(move |request| {
            if is_paint(request) {
                retire.store(false, Ordering::Release);
            }
            let mut reply = respond(request)?;
            if !engine && request[2] == 0 && request[3] >> 4 == 0 && request[4..6] == [0x80, 0x71] {
                reply[4] = 0;
            }
            Some(reply)
        })
        .await;
        let error = write()
            .apply_on(&shared, || false, || current.load(Ordering::Acquire))
            .await
            .unwrap_err();
        assert_eq!(error, WriteError::DeviceNotFound);
        let reports = handle.written_reports();
        assert_eq!(reports.iter().filter(|r| is_paint(r)).count(), 1);
        assert!(
            !reports.iter().any(|r| is_frame_end(r)),
            "no request after retirement, engine={engine}"
        );
        let claims: &[&[u8]] = if engine { &[&CLAIM] } else { &[] };
        assert_eq!(
            control_writes(&reports),
            claims,
            "no cleanup through a retired channel"
        );
    }
}

#[tokio::test]
async fn rgb_partial_engine_without_per_key_falls_back_before_claiming() {
    let respond = partial(false);
    let (shared, handle) = device(move |request| {
        let mut reply = respond(request)?;
        if request[2] == 0 && request[3] >> 4 == 0 && request[4..6] == [0x80, 0x81] {
            reply[4] = 0;
        }
        Some(reply)
    })
    .await;
    let error = write()
        .apply_on(&shared, || false, || true)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        WriteError::FeatureUnsupported {
            feature_hex: 0x8080
        }
    );
    let reports = handle.written_reports();
    assert!(control_writes(&reports).is_empty());
    assert!(reports.iter().all(|r| !is_effect(r)));
}

#[tokio::test]
async fn rgb_release_clears_only_cluster_control_and_keeps_the_events() {
    for already_held in [false, true] {
        let (shared, handle) = if already_held {
            device(held(response)).await
        } else {
            device(response).await
        };
        let lease = write()
            .apply_on(&shared, || false, || true)
            .await
            .unwrap()
            .unwrap();
        // Every write identifies the device, held control or not.
        let previous = if already_held { CLAIM[1] } else { PREVIOUS[1] };
        assert_eq!(lease, self::lease(previous, Some(UNIT)));

        release_rgb_control(&shared, lease, || true).await.unwrap();
        let reports = handle.written_reports();
        assert_eq!(
            control_writes(&reports),
            [CLAIM.as_slice(), PREVIOUS.as_slice()],
            "a lease taken over a stale claim still hands the clusters back"
        );
    }
}

#[tokio::test]
async fn rgb_release_never_writes_through_a_retired_channel() {
    let (shared, handle) = device(response).await;
    let lease = write()
        .apply_on(&shared, || false, || true)
        .await
        .unwrap()
        .unwrap();
    let error = release_rgb_control(&shared, lease, || false)
        .await
        .unwrap_err();
    assert_eq!(error, WriteError::DeviceNotFound);
    assert_eq!(
        control_writes(&handle.written_reports()),
        [CLAIM.as_slice()]
    );
}

#[tokio::test]
async fn rgb_cancellation_after_claim_or_last_effect_restores_the_snapshot() {
    for after_claim in [true, false] {
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = Arc::clone(&cancel);
        let (shared, handle) = device(move |request| {
            if (after_claim && is_control(request, CLAIM))
                || (!after_claim && is_effect(request) && request[4] == 1)
            {
                trigger.store(true, Ordering::Release);
            }
            response(request)
        })
        .await;
        let error = write()
            .apply_on(&shared, || cancel.load(Ordering::Acquire), || true)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            WriteError::WriteSuperseded {
                operation: HidppOperation::Lighting
            }
        );
        let reports = handle.written_reports();
        assert_eq!(
            control_writes(&reports),
            [CLAIM.as_slice(), PREVIOUS.as_slice()]
        );
        assert_no_fallback(&reports);
    }
}

#[tokio::test]
async fn rgb_lost_claim_reply_still_requires_rollback() {
    let (shared, handle) = device(|request| {
        if is_control(request, CLAIM) {
            None
        } else {
            response(request)
        }
    })
    .await;
    let error = write()
        .apply_on(&shared, || false, || true)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        WriteError::RequestTimedOut {
            operation: HidppOperation::Lighting
        }
    );
    let reports = handle.written_reports();
    assert_eq!(
        control_writes(&reports),
        [CLAIM.as_slice(), PREVIOUS.as_slice()]
    );
    assert!(reports.iter().all(|r| !is_effect(r)));
    assert_no_fallback(&reports);
}

#[tokio::test]
async fn rgb_write_failure_restores_and_cleanup_failure_is_not_hidden() {
    for restore_fails in [false, true] {
        let (shared, handle) = device(move |request| {
            if is_effect(request) {
                return Some(feature_error(request, 9));
            }
            if restore_fails && is_control(request, PREVIOUS) {
                return Some(feature_error(request, 8));
            }
            response(request)
        })
        .await;
        let error = write()
            .apply_on(&shared, || false, || true)
            .await
            .unwrap_err();
        assert_eq!(
            error,
            WriteError::HidppFeature {
                operation: HidppOperation::Lighting,
                feature_hex: 0x8071,
                kind: if restore_fails {
                    HidppFeatureErrorKind::Busy
                } else {
                    HidppFeatureErrorKind::Unsupported
                },
            }
        );
        let reports = handle.written_reports();
        assert_eq!(
            control_writes(&reports),
            [CLAIM.as_slice(), PREVIOUS.as_slice()]
        );
        assert_no_fallback(&reports);
    }
}

#[tokio::test]
async fn rgb_retirement_stops_further_writes_including_stale_cleanup() {
    let current = Arc::new(AtomicBool::new(true));
    let retire = Arc::clone(&current);
    let (shared, handle) = device(move |request| {
        if is_effect(request) {
            retire.store(false, Ordering::Release);
        }
        response(request)
    })
    .await;
    let error = write()
        .apply_on(&shared, || false, || current.load(Ordering::Acquire))
        .await
        .unwrap_err();
    assert_eq!(error, WriteError::DeviceNotFound);
    let reports = handle.written_reports();
    assert_eq!(control_writes(&reports), [CLAIM.as_slice()]);
    assert_eq!(reports.iter().filter(|r| is_effect(r)).count(), 1);
    assert_no_fallback(&reports);
}

fn response(request: &[u8]) -> Option<Vec<u8>> {
    let mut reply = vec![0; 20];
    reply[..4].copy_from_slice(&request[..4]);
    reply[0] = 0x11;
    match (request[2], request[3] >> 4) {
        (0, 1) => reply[4] = 4,
        (0, 0) => {
            reply[4] = match &request[4..6] {
                [0x80, 0x71] => 8,
                [0x80, 0x81] => 7,
                [0x00, 0x03] => 9,
                _ => 0,
            }
        }
        (9, 0) => {
            reply[4] = 1;
            reply[5..9].copy_from_slice(&UNIT);
        }
        (8, 0) => {
            reply[4..7].copy_from_slice(&request[4..7]);
            match (request[4], request[5]) {
                (0xff, 0xff) => reply[6] = 2,
                (0, 0xff) => reply[8] = 2,
                (1, 0xff) => reply[8] = 1,
                (cluster @ (0 | 1), effect) => {
                    let id: u16 = if (cluster, effect) == (0, 1) || (cluster, effect) == (1, 0) {
                        1
                    } else {
                        2
                    };
                    reply[6..8].copy_from_slice(&id.to_be_bytes());
                }
                _ => return None,
            }
        }
        (8, 5) => {
            if request[4] == 0 {
                reply[4..7].copy_from_slice(&[0, 0x82, 0x45]);
            } else {
                reply[4..7].copy_from_slice(&request[4..7]);
            }
        }
        // setRgbClusterEffect returns no payload (v4 spec, p. 18).
        (8, 1) => {}
        (7, 0) => {
            if request[5] == 0 {
                reply[6] = 0b0001_0010;
            }
        }
        (7, 6 | 7) => reply[4..].copy_from_slice(&request[4..]),
        _ => return None,
    }
    Some(reply)
}

#[tokio::test]
async fn rgb_release_leaves_another_device_on_the_route_alone() {
    // Since the claim, another device was paired to the receiver slot behind
    // the same connection: one with another unit ID, one with an ID where the
    // claimed device had none, and one with none where it had UNIT.
    for (claimed, answering) in [
        (Some(UNIT), Some(OTHER_UNIT)),
        (None, Some(UNIT)),
        (Some(UNIT), None),
    ] {
        let (shared, handle) = device(unit(response, answering)).await;
        let error = release_rgb_control(&shared, lease(PREVIOUS[1], claimed), || true)
            .await
            .unwrap_err();

        assert_eq!(error, WriteError::DeviceNotFound);
        assert!(
            control_writes(&handle.written_reports()).is_empty(),
            "control is never handed back on a device the lease did not claim"
        );
    }
}

#[tokio::test]
async fn rgb_held_writes_identify_the_device_they_reached() {
    // A device paired into the slot since the session's first claim, and
    // already under software control: the write must not pass for a
    // continuation of the departed device's claim.
    let (shared, handle) = device(held(unit(response, Some(OTHER_UNIT)))).await;
    let lease = write()
        .apply_on(&shared, || false, || true)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(lease, self::lease(CLAIM[1], Some(OTHER_UNIT)));
    assert_eq!(
        handle
            .written_reports()
            .iter()
            .filter(|r| is_unit_id_read(r))
            .count(),
        1
    );
    assert!(!lease.continues(&self::lease(PREVIOUS[1], Some(UNIT))));
    assert!(lease.continues(&self::lease(PREVIOUS[1], Some(OTHER_UNIT))));

    // Its own lease hands it back.
    release_rgb_control(&shared, lease, || true).await.unwrap();
    assert_eq!(
        control_writes(&handle.written_reports()),
        [CLAIM.as_slice(), PREVIOUS.as_slice()]
    );
}

#[tokio::test]
async fn rgb_without_device_information_claims_and_releases_unchecked() {
    let (shared, handle) = device(unit(response, None)).await;
    let lease = write()
        .apply_on(&shared, || false, || true)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease, self::lease(PREVIOUS[1], None));
    // Nor does it pass for a continuation of a device that had a unit ID.
    assert!(!lease.continues(&self::lease(PREVIOUS[1], Some(UNIT))));

    release_rgb_control(&shared, lease, || true).await.unwrap();
    assert_eq!(
        control_writes(&handle.written_reports()),
        [CLAIM.as_slice(), PREVIOUS.as_slice()]
    );
}

#[tokio::test]
async fn rgb_unreadable_unit_id_fails_before_claiming() {
    for already_held in [false, true] {
        let unreadable = |request: &[u8]| {
            if is_unit_id_read(request) {
                return Some(feature_error(request, 0x05));
            }
            response(request)
        };
        let (shared, handle) = if already_held {
            device(held(unreadable)).await
        } else {
            device(unreadable).await
        };
        let error = write()
            .apply_on(&shared, || false, || true)
            .await
            .unwrap_err();

        assert!(
            matches!(
                error,
                WriteError::HidppFeature {
                    operation: HidppOperation::Lighting,
                    feature_hex: 0x0003,
                    ..
                }
            ),
            "unexpected error: {error:?}"
        );
        let reports = handle.written_reports();
        assert!(control_writes(&reports).is_empty(), "nothing was claimed");
        assert!(reports.iter().all(|r| !is_effect(r)));
    }
}

/// A generic multi-cluster `0x8071` device (e.g. G915 / G815) with NO `0x8101`
/// profile-management feature.
///
/// `locations` sets each cluster's `locationEffect` (`getInfo` cluster mode).
/// `cluster_effects` sets the `effectID` table for each cluster index.
/// `multicluster_effects` sets the `effectID` table for `0xFF`.
fn generic_rgb_responder(
    locations: Vec<u16>,
    cluster_effects: Vec<Vec<u16>>,
    multicluster_effects: Vec<u16>,
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| {
        let mut reply = vec![0; 20];
        reply[..4].copy_from_slice(&request[..4]);
        reply[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 1) => reply[4] = 4,
            (0, 0) => {
                reply[4] = match &request[4..6] {
                    [0x80, 0x71] => 8,
                    [0x00, 0x03] => 9,
                    _ => 0,
                };
            }
            (9, 0) => {
                reply[4] = 1;
                reply[5..9].copy_from_slice(&UNIT);
            }
            (8, 0) if request[6] == 1 => {
                // Onboard stored effect slot 0 metadata.
                if request[7] == 0 {
                    match request[8] {
                        2 => reply[9..].copy_from_slice(b"0123456789A"),
                        3 => reply[9..14].copy_from_slice(b"BCDEF"),
                        4 => reply[9..].copy_from_slice(b"Generic Slo"),
                        5 => reply[9..10].copy_from_slice(b"t"),
                        6 => {}
                        _ => return Some(feature_error(request, 2)),
                    }
                } else {
                    return Some(feature_error(request, 2));
                }
            }
            (8, 0) => {
                reply[4..7].copy_from_slice(&request[4..7]);
                match (request[4], request[5]) {
                    (0xff, 0xff) => {
                        reply[6] = u8::try_from(cluster_effects.len()).unwrap();
                        reply[11] = u8::try_from(multicluster_effects.len()).unwrap();
                    }
                    (0xff, effect) => {
                        let id = *multicluster_effects.get(usize::from(effect))?;
                        reply[6..8].copy_from_slice(&id.to_be_bytes());
                    }
                    (cluster, 0xff) => {
                        let c = usize::from(cluster);
                        let loc = *locations.get(c)?;
                        let effects = cluster_effects.get(c)?;
                        reply[6..8].copy_from_slice(&loc.to_be_bytes());
                        reply[8] = u8::try_from(effects.len()).unwrap();
                    }
                    (cluster, effect) => {
                        let id = *cluster_effects
                            .get(usize::from(cluster))?
                            .get(usize::from(effect))?;
                        reply[6..8].copy_from_slice(&id.to_be_bytes());
                    }
                }
            }
            (8, 5) => {
                if request[4] == 0 {
                    reply[4..7].copy_from_slice(&[0, 0x82, 0x45]);
                } else {
                    reply[4..7].copy_from_slice(&request[4..7]);
                }
            }
            (8, 1) => {}
            _ => return Some(feature_error(request, 7)),
        }
        Some(reply)
    }
}

/// A `0x8070`-only keyboard (like classic G512 `046d:c33c` or PRO `046d:c339`).
fn color_led_only_responder(request: &[u8]) -> Vec<u8> {
    let mut reply = vec![0; 20];
    reply[..4].copy_from_slice(&request[..4]);
    reply[0] = 0x11;
    match (request[2], request[3] >> 4) {
        (0, 1) => reply[4] = 4,
        (0, 0) => {
            reply[4] = match &request[4..6] {
                [0x80, 0x70] => 13,
                [0x80, 0x80] => 12,
                _ => 0,
            };
        }
        // 0x8070 getInfo -> 1 zone.
        (13, 0) => reply[4] = 1,
        // 0x8070 getZoneInfo(0) -> location 1 (primary), 2 effects.
        (13, 1) => {
            reply[4] = 0;
            reply[5..7].copy_from_slice(&1u16.to_be_bytes());
            reply[7] = 2;
        }
        // 0x8070 getZoneEffectInfo(0, effect) -> effect 1 is FixedColor (1).
        (13, 2) => {
            reply[4] = request[4];
            reply[5] = request[5];
            let id = u16::from(request[5] == 1);
            reply[6..8].copy_from_slice(&id.to_be_bytes());
        }
        // 0x8070 setZoneEffect -> ok.
        (13, 3) => {}
        _ => return feature_error(request, 7),
    }
    reply
}

#[tokio::test]
async fn generic_0x8071_effects_work_without_g512_product_id_or_host_mode() {
    use openlogi_core::config::{
        Lighting,
        lighting::{EffectSlot, LightingEffect, WaveDirection},
    };
    use std::num::NonZeroU16;

    // Wired G815 route (046d:c33f) — NOT a G512 X 75, and has NO 0x8101.
    let g815_route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc33f,
    };
    assert!(!g815_route.is_g512_x_75());

    let make_channel = async || {
        let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(generic_rgb_responder(
            vec![1, 2],
            vec![vec![0, 1, 0x0a, 0x15, 0x16], vec![1, 0, 0x0a, 0x15]],
            vec![0x0c],
        ));
        (
            SharedChannel::new(scripted_channel(raw).await, g815_route.clone()),
            handle,
        )
    };

    // Cycle is advertised on both clusters (with different indices: 3 on cluster 0, 3 on cluster 1).
    let (shared, handle) = make_channel().await;
    let lighting = Lighting {
        brightness: 80,
        effect: LightingEffect::Cycle {
            period_ms: NonZeroU16::new(3000).unwrap(),
            saturated: true,
        },
        ..Lighting::default()
    };
    let lease = crate::write::apply_lighting_on(&shared, &lighting, || false, || true)
        .await
        .unwrap()
        .expect("0x8071 effect returns a lease");
    let reports = handle.written_reports();
    assert_eq!(control_writes(&reports), [CLAIM.as_slice()]);
    let effects: Vec<_> = reports.iter().filter(|r| is_effect(r)).collect();
    assert_eq!(effects.len(), 2);
    assert_eq!(
        &effects[0][4..17],
        &[0, 3, 0, 255, 0, 0, 0, 0, 11, 184, 80, 0, 1]
    );
    assert_eq!(
        &effects[1][4..17],
        &[1, 3, 0, 255, 0, 0, 0, 0, 11, 184, 80, 0, 1]
    );
    // Clean release clears only ALL_CLUSTERS and preserves events.
    release_rgb_control(&shared, lease, || true).await.unwrap();
    assert_eq!(
        control_writes(&handle.written_reports()),
        [CLAIM.as_slice(), PREVIOUS.as_slice()]
    );

    // Synced Wave: cluster 0 (keys) advertises Wave (index 4); cluster 1 (logo)
    // does not, so cluster 1 falls back to its Fixed effect (index 0).
    let (shared, handle) = make_channel().await;
    let lighting = Lighting {
        color: Rgb::new(0x10, 0x20, 0x30),
        effect: LightingEffect::Wave {
            period_ms: NonZeroU16::new(4000).unwrap(),
            saturated: true,
            direction: WaveDirection::Horizontal,
        },
        ..Lighting::default()
    };
    crate::write::apply_lighting_on(&shared, &lighting, || false, || true)
        .await
        .unwrap();
    let reports = handle.written_reports();
    let effects: Vec<_> = reports.iter().filter(|r| is_effect(r)).collect();
    assert_eq!(effects.len(), 2);
    assert_eq!(
        &effects[0][4..17],
        &[0, 4, 0, 255, 0, 0, 0, 0, 15, 160, 100, 1, 1]
    );
    assert_eq!(
        &effects[1][4..17],
        &[1, 0, 0x10, 0x20, 0x30, 2, 0, 0, 0, 0, 0, 0, 1]
    );

    // OnDevice stored effect goes to ALL_CLUSTERS (0xFF).
    let (shared, handle) = make_channel().await;
    let lighting = Lighting {
        effect: LightingEffect::OnDevice(EffectSlot::try_new(0).unwrap()),
        ..Lighting::default()
    };
    crate::write::apply_lighting_on(&shared, &lighting, || false, || true)
        .await
        .unwrap();
    let reports = handle.written_reports();
    let effects: Vec<_> = reports.iter().filter(|r| is_effect(r)).collect();
    assert_eq!(effects.len(), 1);
    assert_eq!(
        &effects[0][4..17],
        &[0xff, 0, 0, 0, 0, 0, 0, 0, 0x20, 0x64, 0, 0, 1]
    );
}

#[tokio::test]
async fn generic_0x8071_rejects_unadvertised_effect_and_device_specific_fields_before_claiming() {
    use openlogi_core::config::{
        Lighting,
        lighting::{LightingEffect, LightingZone, PowerSaving},
    };

    let g915_route = DeviceRoute::Unifying {
        receiver_uid: "g915-test".into(),
        slot: 1,
    };

    // Single-cluster keyboard advertising only Fixed (1) and Breathing (0x0a).
    let make_channel =
        async || {
            let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(
                generic_rgb_responder(vec![1], vec![vec![1, 0x0a]], vec![]),
            );
            (
                SharedChannel::new(scripted_channel(raw).await, g915_route.clone()),
                handle,
            )
        };

    // Unadvertised Ripple fails before claiming software control.
    let (shared, handle) = make_channel().await;
    let ripple = Lighting {
        effect: LightingEffect::Ripple {
            rate_ms: None,
            saturation: 255,
        },
        ..Lighting::default()
    };
    assert!(matches!(
        crate::write::apply_lighting_on(&shared, &ripple, || false, || true).await,
        Err(WriteError::LightUnsupported { .. })
    ));
    assert!(control_writes(&handle.written_reports()).is_empty());

    // Split secondary zone on a single-cluster device fails before claiming.
    let (shared, handle) = make_channel().await;
    let split = Lighting {
        bar: Some(LightingZone::default()),
        ..Lighting::default()
    };
    assert!(matches!(
        crate::write::apply_lighting_on(&shared, &split, || false, || true).await,
        Err(WriteError::LightUnsupported { .. })
    ));
    assert!(control_writes(&handle.written_reports()).is_empty());

    // G512-specific fields (keys, game_mode_keys, enabled power_saving) fail
    // on non-G512 routes without touching hardware.
    for unsupported in [
        {
            let mut l = Lighting::default();
            l.keys.insert("W".parse().unwrap(), Rgb::new(255, 0, 0));
            l
        },
        Lighting {
            game_mode_keys: Some(["3".parse().unwrap()].into()),
            ..Lighting::default()
        },
        Lighting {
            power_saving: Some(PowerSaving {
                idle_seconds: 60,
                off_seconds: 120,
            }),
            ..Lighting::default()
        },
    ] {
        let (shared, handle) = make_channel().await;
        assert!(matches!(
            crate::write::apply_lighting_on(&shared, &unsupported, || false, || true).await,
            Err(WriteError::LightUnsupported { .. })
        ));
        assert!(
            handle.written_reports().is_empty(),
            "device-specific fields must fail before any HID++ traffic"
        );
    }
}

#[tokio::test]
async fn cluster_roles_follow_fn0_location_when_primary_is_not_cluster_zero() {
    use openlogi_core::config::{
        Lighting,
        lighting::{LightingEffect, LightingZone},
    };
    use std::num::NonZeroU16;

    // Cluster 0 has location=2 (logo/secondary), cluster 1 has location=1 (primary keys).
    let make_channel =
        async || {
            let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(
                generic_rgb_responder(vec![2, 1], vec![vec![1, 0x15], vec![1, 0x17, 0x0a]], vec![]),
            );
            let route = DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xc33f,
            };
            (
                SharedChannel::new(scripted_channel(raw).await, route),
                handle,
            )
        };

    // Synced Ripple: cluster 1 (primary) gets Ripple (index 1); cluster 0 (secondary) gets Fixed (index 0).
    let (shared, handle) = make_channel().await;
    let ripple = Lighting {
        color: Rgb::new(10, 20, 30),
        effect: LightingEffect::Ripple {
            rate_ms: None,
            saturation: 200,
        },
        ..Lighting::default()
    };
    crate::write::apply_lighting_on(&shared, &ripple, || false, || true)
        .await
        .unwrap();
    let reports = handle.written_reports();
    let effects: Vec<_> = reports.iter().filter(|r| is_effect(r)).collect();
    assert_eq!(effects.len(), 2);
    assert_eq!(&effects[0][4..6], &[0, 0], "secondary cluster 0 gets Fixed");
    assert_eq!(&effects[1][4..6], &[1, 1], "primary cluster 1 gets Ripple");

    // Split bar=Cycle, primary=Breathing: secondary cluster 0 gets Cycle (index 1),
    // primary cluster 1 gets Breathing (index 2).
    let (shared, handle) = make_channel().await;
    let split = Lighting {
        color: Rgb::new(10, 20, 30),
        effect: LightingEffect::Breathing {
            period_ms: NonZeroU16::new(2000).unwrap(),
        },
        bar: Some(LightingZone {
            color: None,
            effect: LightingEffect::Cycle {
                period_ms: NonZeroU16::new(3000).unwrap(),
                saturated: true,
            },
        }),
        ..Lighting::default()
    };
    crate::write::apply_lighting_on(&shared, &split, || false, || true)
        .await
        .unwrap();
    let reports = handle.written_reports();
    let effects: Vec<_> = reports.iter().filter(|r| is_effect(r)).collect();
    assert_eq!(effects.len(), 2);
    assert_eq!(&effects[0][4..6], &[0, 1], "secondary cluster 0 gets Cycle");
    assert_eq!(
        &effects[1][4..6],
        &[1, 2],
        "primary cluster 1 gets Breathing"
    );
}

#[tokio::test]
async fn default_fixed_color_path_stays_byte_identical_for_0x8071_keyboards() {
    use openlogi_core::config::Lighting;

    // 0x8071 keyboards (G915 receiver slot, G815 wired): apply_lighting_on
    // with plain solid colour must emit byte-identical reports to LightingWrite.
    for route in [
        DeviceRoute::Unifying {
            receiver_uid: "4F4C5201".into(),
            slot: 1,
        },
        DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc33f,
        },
    ] {
        for lighting in [
            Lighting {
                enabled: true,
                color: Rgb::new(0x17, 0x82, 0xc4),
                brightness: 100,
                ..Lighting::default()
            },
            Lighting {
                enabled: false,
                color: Rgb::new(0x17, 0x82, 0xc4),
                brightness: 50,
                ..Lighting::default()
            },
        ] {
            let color = if lighting.enabled {
                lighting.color.at_brightness(lighting.brightness)
            } else {
                Rgb::new(0, 0, 0)
            };
            let (raw_a, handle_a) = ScriptedRawHidChannel::with_dynamic_responder(response);
            let shared_a = SharedChannel::new(scripted_channel(raw_a).await, route.clone());
            LightingWrite {
                method: LightingMethod::Auto,
                color,
            }
            .apply_on(&shared_a, || false, || true)
            .await
            .unwrap();

            let (raw_b, handle_b) = ScriptedRawHidChannel::with_dynamic_responder(response);
            let shared_b = SharedChannel::new(scripted_channel(raw_b).await, route.clone());
            crate::write::apply_lighting_on(&shared_b, &lighting, || false, || true)
                .await
                .unwrap();

            assert_eq!(
                handle_b.written_reports(),
                handle_a.written_reports(),
                "default fixed path must be byte-identical for {route}"
            );
        }
    }
}

#[tokio::test]
async fn default_fixed_color_path_stays_byte_identical_for_0x8070_keyboards() {
    use openlogi_core::config::{Lighting, lighting::LightingEffect};
    use std::num::NonZeroU16;

    // 0x8070-only keyboards (classic G512 c33c, PRO c339): default solid
    // colour is byte-identical over 0x8070, and picking an 0x8071 effect
    // fails with FeatureUnsupported(0x8071) without mutating the device.
    for product_id in [0xc33c, 0xc339] {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id,
        };
        let solid = Lighting {
            color: Rgb::new(0x10, 0x20, 0x30),
            ..Lighting::default()
        };
        let (raw_a, handle_a) =
            ScriptedRawHidChannel::with_dynamic_responder(|r| Some(color_led_only_responder(r)));
        let shared_a = SharedChannel::new(scripted_channel(raw_a).await, route.clone());
        LightingWrite {
            method: LightingMethod::Auto,
            color: solid.color,
        }
        .apply_on(&shared_a, || false, || true)
        .await
        .unwrap();

        let (raw_b, handle_b) =
            ScriptedRawHidChannel::with_dynamic_responder(|r| Some(color_led_only_responder(r)));
        let shared_b = SharedChannel::new(scripted_channel(raw_b).await, route.clone());
        crate::write::apply_lighting_on(&shared_b, &solid, || false, || true)
            .await
            .unwrap();
        assert_eq!(
            handle_b.written_reports(),
            handle_a.written_reports(),
            "0x8070 fixed path must stay byte-identical for pid {product_id:#06x}"
        );

        let (raw_c, handle_c) =
            ScriptedRawHidChannel::with_dynamic_responder(|r| Some(color_led_only_responder(r)));
        let shared_c = SharedChannel::new(scripted_channel(raw_c).await, route);
        let breathing = Lighting {
            effect: LightingEffect::Breathing {
                period_ms: NonZeroU16::new(2000).unwrap(),
            },
            ..Lighting::default()
        };
        assert_eq!(
            crate::write::apply_lighting_on(&shared_c, &breathing, || false, || true).await,
            Err(WriteError::FeatureUnsupported {
                feature_hex: 0x8071
            })
        );
        assert!(
            handle_c.written_reports().iter().all(|r| r[2] == 0),
            "only root feature resolution ran"
        );
    }
}

#[tokio::test]
async fn generic_stored_effects_reads_slots_on_any_0x8071_device() {
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(generic_rgb_responder(
        vec![1],
        vec![vec![1]],
        vec![0x0c],
    ));
    let channel = scripted_channel(raw).await;
    let mut dev = super::device(&channel, 1).await.unwrap();
    let feature = super::open_feature::<hidpp::feature::rgb_effects::RgbEffectsFeature>(&mut dev)
        .await
        .unwrap();
    assert_eq!(
        super::effects::slots(&feature).await.unwrap(),
        [super::StoredEffect {
            slot: 0,
            uuid: *b"0123456789ABCDEF",
            name: "Generic Slot".into(),
        }]
    );
}

/// Wired G815 (046d:c33f) fn0 capture. The logo precedes the primary keys.
async fn g815(extra_keys: &[u16]) -> (SharedChannel, crate::replay::ReplayChannelHandle) {
    let mut keys = vec![0, 1, 0x0a, 3, 4, 0x0b, 0x0c];
    keys.extend_from_slice(extra_keys);
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(generic_rgb_responder(
        vec![2, 1],
        vec![vec![0, 1, 3, 0x0a], keys],
        vec![],
    ));
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc33f,
    };
    (
        SharedChannel::new(scripted_channel(raw).await, route),
        handle,
    )
}

#[tokio::test]
async fn g815_resolves_legacy_effects_and_prefers_new_ids_per_cluster() {
    use openlogi_core::config::{
        Lighting,
        lighting::{LightingEffect, RippleRate, WaveDirection},
    };
    let period_ms = std::num::NonZeroU16::new(3000).unwrap();
    let cycle = LightingEffect::Cycle {
        period_ms,
        saturated: true,
    };
    let wave = LightingEffect::Wave {
        period_ms,
        saturated: true,
        direction: WaveDirection::Horizontal,
    };
    let ripple = LightingEffect::Ripple {
        rate_ms: Some(RippleRate::try_new(42).unwrap()),
        saturation: 200,
    };
    // Index and ten parameters. Legacy IDs come first in both tables.
    for (effect, legacy_index, legacy, modern_index, modern) in [
        (
            wave,
            4,
            [0, 0, 0, 0, 0x0b, 0xb8, 0x64, 1, 1, 1],
            8,
            [0, 255, 0, 0, 0, 0, 11, 184, 100, 1],
        ),
        (
            cycle,
            3,
            [0, 0, 0, 0, 0, 11, 184, 100, 0, 0],
            7,
            [0, 255, 0, 0, 0, 0, 11, 184, 100, 0],
        ),
        (
            ripple,
            5,
            [10, 20, 30, 0, 0, 42, 0, 0, 0, 0],
            9,
            [10, 20, 30, 200, 1, 0, 0, 42, 0, 0],
        ),
    ] {
        for (extra, index, params) in [
            (&[][..], legacy_index, legacy),
            (&[0x15, 0x16, 0x17][..], modern_index, modern),
        ] {
            let (shared, handle) = g815(extra).await;
            let lighting = Lighting {
                color: Rgb::new(10, 20, 30),
                brightness: 100,
                effect,
                ..Lighting::default()
            };
            crate::write::apply_lighting_on(&shared, &lighting, || false, || true)
                .await
                .unwrap();
            let reports = handle.written_reports();
            let effects: Vec<_> = reports.iter().filter(|r| is_effect(r)).collect();
            assert_eq!(effects.len(), 2);
            if effect == cycle {
                // Even when the keys have 0x15, the logo only has 0x03.
                assert_eq!(
                    &effects[0][4..16],
                    &[0, 2, 0, 0, 0, 0, 0, 11, 184, 100, 0, 0]
                );
            } else {
                assert_eq!(&effects[0][4..6], &[0, 1]);
            }
            assert_eq!(&effects[1][4..6], &[1, index]);
            assert_eq!(&effects[1][6..16], &params);
            // Legacy wave only travels with persistence 0 (G815 probe);
            // everything else stays volatile.
            let persistence = u8::from(!(effect == wave && index == legacy_index));
            assert_eq!(effects[1][16], persistence);
        }
    }
}

#[tokio::test]
async fn g815_refuses_signature_before_claiming_control() {
    use openlogi_core::config::{
        Lighting,
        lighting::{LightingEffect, Signature},
    };
    let (shared, handle) = g815(&[]).await;
    let lighting = Lighting {
        effect: LightingEffect::Signature {
            preset: Signature::Pulsar,
            color1: None,
            color2: None,
            period_ms: std::num::NonZeroU16::new(3000).unwrap(),
        },
        ..Lighting::default()
    };
    assert!(matches!(
        crate::write::apply_lighting_on(&shared, &lighting, || false, || true).await,
        Err(WriteError::LightUnsupported { .. })
    ));
    assert!(control_writes(&handle.written_reports()).is_empty());
}
