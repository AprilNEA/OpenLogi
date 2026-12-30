use std::time::Duration;

use openlogi_core::binding::{ActionRingIcon, GridKey};
use openlogi_device_registry::keypad::{MX_CREATIVE_KEYPAD_GRID, PanelPoint};

use super::super::retry::{MAX_RETRY_DELAY, RETRY_DELAY};
use super::*;

const DISPLAY: KeyDisplay = KeyDisplay {
    key_size: 118,
    origin: PanelPoint { x: 23, y: 6 },
    pitch: 158,
    grid: MX_CREATIVE_KEYPAD_GRID,
};

const WAIT: Duration = Duration::from_secs(5);

fn keypad(product_id: u16) -> DeviceRoute {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id,
    }
}

fn spec(route: DeviceRoute, generation: u64, copy_on: &[GridKey]) -> KeyDisplaySpec {
    KeyDisplaySpec {
        route,
        display: DISPLAY,
        generation,
        config_revision: 0,
        faces: GridKey::ALL
            .into_iter()
            .map(|key| {
                let face = if copy_on.contains(&key) {
                    KeyFace::Icon(ActionRingIcon::Copy)
                } else {
                    KeyFace::Blank
                };
                (key, face)
            })
            .collect(),
    }
}

fn keys(paints: &[Paint]) -> Vec<GridKey> {
    paints.iter().map(|paint| paint.key).collect()
}

fn custom_spec(config_revision: u64) -> KeyDisplaySpec {
    let mut spec = spec(keypad(0xc354), 0, &[]);
    spec.config_revision = config_revision;
    spec.faces.insert(
        GridKey::Middle,
        KeyFace::Custom {
            path: "images/keypad/shared.png".into(),
            fallback: ActionRingIcon::Copy,
        },
    );
    spec
}

/// A write of `spec`'s first key — the one a failing keypad fails on.
fn first_key(spec: &KeyDisplaySpec) -> Paint<'_> {
    let (key, face) = spec.faces.first_key_value().unwrap();
    Paint {
        spec,
        key: *key,
        face: face.clone(),
    }
}

fn record_all(painted: &mut Painted, paints: &[Paint]) {
    for paint in paints {
        painted.record(paint);
    }
}

#[test]
fn a_new_panel_is_painted_in_full() {
    let mut painted = Painted::default();
    let specs = [spec(keypad(0xc354), 0, &[GridKey::Middle])];
    let plan = painted.plan(&specs, Instant::now());

    assert_eq!(keys(&plan), GridKey::ALL);
    let middle = plan
        .iter()
        .find(|paint| paint.key == GridKey::Middle)
        .unwrap();
    assert_eq!(middle.face, KeyFace::Icon(ActionRingIcon::Copy));
}

#[test]
fn only_keys_whose_face_changed_are_repainted() {
    let mut painted = Painted::default();
    let specs = [spec(keypad(0xc354), 0, &[GridKey::Middle])];
    let first = painted.plan(&specs, Instant::now());
    record_all(&mut painted, &first);

    assert!(painted.plan(&specs, Instant::now()).is_empty());
    let rebound = [spec(keypad(0xc354), 0, &[GridKey::TopLeft])];
    assert_eq!(
        keys(&painted.plan(&rebound, Instant::now())),
        [GridKey::TopLeft, GridKey::Middle]
    );
}

#[test]
fn a_config_revision_repaints_a_custom_face_at_the_same_path() {
    let mut painted = Painted::default();
    let before = [custom_spec(0)];
    let stale = painted.plan(&before, Instant::now());
    record_all(&mut painted, &stale);
    assert!(painted.plan(&before, Instant::now()).is_empty());

    let after = [custom_spec(1)];
    let current = painted.plan(&after, Instant::now());
    assert_eq!(keys(&current), [GridKey::Middle]);
    record_all(&mut painted, &current);
    assert!(painted.plan(&after, Instant::now()).is_empty());

    let stale = stale
        .iter()
        .find(|paint| paint.key == GridKey::Middle)
        .unwrap();
    painted.record(stale);
    assert!(painted.plan(&after, Instant::now()).is_empty());
}

#[test]
fn an_unacknowledged_key_stays_pending() {
    let mut painted = Painted::default();
    let specs = [spec(keypad(0xc354), 0, &[])];
    let first = painted.plan(&specs, Instant::now());
    // Only the first key's write was acknowledged.
    painted.record(&first[0]);

    assert_eq!(
        keys(&painted.plan(&specs, Instant::now())),
        GridKey::ALL[1..]
    );
}

#[test]
fn a_moved_generation_repaints_the_whole_panel() {
    let mut painted = Painted::default();
    let specs = [spec(keypad(0xc354), 4, &[GridKey::Middle])];
    let first = painted.plan(&specs, Instant::now());
    record_all(&mut painted, &first);

    let after_reconnect = [spec(keypad(0xc354), 5, &[GridKey::Middle])];
    assert_eq!(
        keys(&painted.plan(&after_reconnect, Instant::now())),
        GridKey::ALL
    );
}

#[test]
fn a_panel_that_left_and_returned_is_repainted_in_full() {
    let mut painted = Painted::default();
    let specs = [spec(keypad(0xc354), 0, &[])];
    let first = painted.plan(&specs, Instant::now());
    record_all(&mut painted, &first);

    assert!(painted.plan(&[], Instant::now()).is_empty());
    assert_eq!(keys(&painted.plan(&specs, Instant::now())), GridKey::ALL);
}

#[test]
fn an_acknowledgement_from_before_a_reset_is_not_trusted() {
    let mut painted = Painted::default();
    let before = [spec(keypad(0xc354), 1, &[])];
    let stale = painted.plan(&before, Instant::now());
    // The panel reset (generation 2) while generation 1's writes were out.
    let after = [spec(keypad(0xc354), 2, &[])];
    let current = painted.plan(&after, Instant::now());
    painted.record(&current[0]);
    record_all(&mut painted, &stale);

    assert_eq!(
        keys(&painted.plan(&after, Instant::now())),
        GridKey::ALL[1..]
    );
}

#[test]
fn panels_are_tracked_independently() {
    let mut painted = Painted::default();
    let both = [
        spec(keypad(0xc354), 0, &[]),
        spec(keypad(0xc355), 0, &[GridKey::BottomRight]),
    ];
    let first = painted.plan(&both, Instant::now());
    assert_eq!(first.len(), 18);
    record_all(&mut painted, &first);

    let rebound = [
        spec(keypad(0xc354), 0, &[GridKey::TopRight]),
        spec(keypad(0xc355), 0, &[GridKey::BottomRight]),
    ];
    let changed = painted.plan(&rebound, Instant::now());
    assert_eq!(changed.len(), 1);
    assert_eq!(changed[0].spec.route, keypad(0xc354));
    assert_eq!(changed[0].key, GridKey::TopRight);
}

#[tokio::test]
async fn identical_faces_render_once() {
    let mut tiles = Tiles::default();
    let face = KeyFace::Icon(ActionRingIcon::Copy);
    let first = tiles.get(face.clone(), 118, 0).await.unwrap();
    let second = tiles.get(face, 118, 0).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(!Arc::ptr_eq(
        &first,
        &tiles.get(KeyFace::Blank, 118, 0).await.unwrap()
    ));
}

#[tokio::test]
async fn custom_images_load_and_invalidate_with_the_config_revision() {
    use std::fs;

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("key.jpg");
    fs::write(
        &path,
        render_tile(&KeyFace::Icon(ActionRingIcon::Paste), 118)
            .unwrap()
            .as_bytes(),
    )
    .expect("write initial image");
    let mut tiles = Tiles::default();
    tiles.custom.set_root(dir.path().to_path_buf());
    let face = KeyFace::Custom {
        path: "key.jpg".into(),
        fallback: ActionRingIcon::Copy,
    };

    let loaded = tokio::time::timeout(WAIT, tiles.get(face.clone(), 118, 0))
        .await
        .expect("initial custom image load timed out")
        .unwrap();
    assert_ne!(
        loaded.as_bytes(),
        render_tile(&KeyFace::Icon(ActionRingIcon::Copy), 118)
            .unwrap()
            .as_bytes()
    );
    let cached = tokio::time::timeout(WAIT, tiles.get(face.clone(), 118, 0))
        .await
        .expect("cached custom image load timed out")
        .unwrap();
    assert!(Arc::ptr_eq(&loaded, &cached));

    fs::write(
        &path,
        render_tile(&KeyFace::Icon(ActionRingIcon::Copy), 118)
            .unwrap()
            .as_bytes(),
    )
    .expect("replace image");
    let reloaded = tokio::time::timeout(WAIT, tiles.get(face, 118, 1))
        .await
        .expect("custom image reload timed out")
        .unwrap();
    assert!(!Arc::ptr_eq(&loaded, &reloaded));
    assert_ne!(loaded.as_bytes(), reloaded.as_bytes());

    let fallback = tokio::time::timeout(
        WAIT,
        tiles.get(
            KeyFace::Custom {
                path: "missing.jpg".into(),
                fallback: ActionRingIcon::Copy,
            },
            118,
            1,
        ),
    )
    .await
    .expect("missing custom image fallback timed out")
    .unwrap();
    assert_eq!(
        fallback.as_bytes(),
        render_tile(&KeyFace::Icon(ActionRingIcon::Copy), 118)
            .unwrap()
            .as_bytes()
    );
}

#[tokio::test]
async fn superseded_tiles_stop_at_the_transport_turn_and_between_writes() {
    use crate::receiver_access::{ExclusiveAccessReason, ReceiverAccess};
    use openlogi_hid::{CaptureChannelSlot, ChannelRegistry};

    let route = keypad(0xc354);
    let initial = Arc::new(vec![spec(route.clone(), 0, &[])]);
    let (tx, mut specs) = watch::channel(Arc::clone(&initial));
    let (_gate, device_io) = openlogi_hid::device_io_channel();
    let access = DeviceAccess {
        channel: CaptureChannelSlot::default(),
        registry: ChannelRegistry::default(),
        receiver_access: ReceiverAccess::default(),
        device_io,
        transport_turns: crate::hardware::TransportTurns::default(),
    };
    let (_channel, handle) = openlogi_device::test_support::publish_scripted_channel(
        &access.registry,
        "keypad",
        route.clone(),
        {
            let tx = tx.clone();
            move |report| {
                if report[0] != 0x14 {
                    return None;
                }
                // Disable the panel while its first real tile is in flight.
                tx.send_replace(Arc::new(Vec::new()));
                Some(vec![0x13, 0xff, 0x02, 0x2b, 0xc1, 0, 1])
            }
        },
    )
    .await;
    let writes = || {
        handle
            .written_reports()
            .iter()
            .filter(|r| r[0] == 0x14)
            .count()
    };

    let mut painted = Painted::default();
    let mut tiles = Tiles::default();
    let held = access
        .receiver_access
        .acquire_exclusive(ExclusiveAccessReason::Pairing)
        .await;
    {
        let pending = painted.plan(&initial, Instant::now());
        let mut queued = std::pin::pin!(paint_all(
            &pending,
            &mut painted,
            &mut tiles,
            &access,
            &specs
        ));
        assert!(futures_lite::future::poll_once(&mut queued).await.is_none());
        tx.send_replace(Arc::new(vec![spec(route, 1, &[GridKey::Middle])]));
        drop(held);
        tokio::time::timeout(WAIT, queued).await.unwrap();
    }
    assert_eq!(
        writes(),
        0,
        "an obsolete tile reached the replacement panel"
    );
    assert_eq!(painted.next_retry(), None);

    let latest = Arc::clone(&specs.borrow_and_update());
    let pending = painted.plan(&latest, Instant::now());
    assert_eq!(pending.len(), GridKey::ALL.len());
    tokio::time::timeout(
        WAIT,
        paint_all(&pending, &mut painted, &mut tiles, &access, &specs),
    )
    .await
    .unwrap();
    assert_eq!(writes(), 1, "no further keys may be painted after disable");
    assert_eq!(painted.next_retry(), None);
    assert_eq!(
        painted.plan(&latest, Instant::now()).len(),
        GridKey::ALL.len() - 1
    );
}

#[test]
fn a_keypad_that_keeps_failing_is_reported_once_until_it_recovers() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let pad = spec(keypad(0xc354), 0, &[]);

    assert!(painted.failed(&first_key(&pad), now));
    assert!(!painted.failed(&first_key(&pad), now));
    // Another keypad's first failure is its own.
    assert!(painted.failed(&first_key(&spec(keypad(0xc355), 0, &[])), now));

    let specs = [pad.clone()];
    let plan = painted.plan(&specs, now + MAX_RETRY_DELAY);
    record_all(&mut painted, &plan);
    assert!(painted.failed(&first_key(&pad), now));
}

#[test]
fn a_keypad_that_leaves_and_returns_is_reported_afresh() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let pad = spec(keypad(0xc354), 0, &[]);
    assert!(painted.failed(&first_key(&pad), now));

    painted.plan(std::slice::from_ref(&pad), now);
    assert!(!painted.failed(&first_key(&pad), now));

    painted.plan(&[], now);
    assert!(painted.failed(&first_key(&pad), now));
}

#[test]
fn nothing_failing_needs_no_retry() {
    assert_eq!(Painted::default().next_retry(), None);
}

#[test]
fn a_keypad_that_keeps_failing_is_retried_less_often_up_to_the_cap() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let pad = spec(keypad(0xc354), 0, &[]);

    painted.failed(&first_key(&pad), now);
    assert_eq!(painted.next_retry(), Some(now + RETRY_DELAY));
    painted.failed(&first_key(&pad), now);
    assert_eq!(painted.next_retry(), Some(now + RETRY_DELAY * 2));
    for _ in 0..100 {
        painted.failed(&first_key(&pad), now);
    }
    assert_eq!(painted.next_retry(), Some(now + MAX_RETRY_DELAY));
}

#[test]
fn repainting_an_earlier_key_does_not_reset_the_failed_keys_backoff() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let original = [spec(keypad(0xc354), 0, &[])];
    let initial = painted.plan(&original, now);
    painted.record(&initial[0]);
    assert!(painted.failed(&initial[1], now));

    // A rebind during backoff puts an already acknowledged key back in the queue.
    let changed = [spec(keypad(0xc354), 0, &[initial[0].key])];
    let due = now + RETRY_DELAY;
    let retry = painted.plan(&changed, due);
    let (failed, others) = retry.split_last().unwrap();
    assert_eq!(failed.key, initial[1].key);
    assert!(keys(others).contains(&initial[0].key));
    record_all(&mut painted, others);
    assert!(!painted.failed(failed, due));
    assert_eq!(painted.next_retry(), Some(due + RETRY_DELAY * 2));
}

#[test]
fn two_refused_keys_cannot_starve_the_rest_of_the_panel() {
    let mut painted = Painted::default();
    let specs = [spec(keypad(0xc354), 0, &[])];
    let mut now = Instant::now();
    for refused in [GridKey::TopLeft, GridKey::Middle, GridKey::TopLeft] {
        let pending = painted.plan(&specs, now);
        let index = pending
            .iter()
            .position(|paint| matches!(paint.key, GridKey::TopLeft | GridKey::Middle))
            .unwrap();
        assert_eq!(pending[index].key, refused);
        record_all(&mut painted, &pending[..index]);
        painted.failed(&pending[index], now);
        let due = painted.next_retry().unwrap();
        assert!(due > now);
        assert!(painted.plan(&specs, now).is_empty());
        now = due;
    }
    let retry = painted.plan(&specs, now);
    assert_eq!(keys(&retry), [GridKey::Middle, GridKey::TopLeft]);
    record_all(&mut painted, &retry);
    assert_eq!(painted.next_retry(), None);
    assert!(painted.plan(&specs, now).is_empty());
}

#[test]
fn a_missing_tile_reschedules_only_an_existing_write_retry() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let specs = [spec(keypad(0xc354), 0, &[])];
    let first = first_key(&specs[0]);

    assert!(!painted.missing_tile(&first, now));
    assert_eq!(painted.next_retry(), None);

    painted.failed(&first, now);
    let due = now + RETRY_DELAY;
    let retry = painted.plan(&specs, due);
    assert!(painted.missing_tile(retry.last().unwrap(), due));
    assert_eq!(painted.next_retry(), Some(due + RETRY_DELAY * 2));
    assert!(painted.plan(&specs, due).is_empty());
}

#[test]
fn a_failing_keypad_is_not_painted_before_its_deadline() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let specs = [spec(keypad(0xc354), 0, &[])];
    painted.failed(&first_key(&specs[0]), now);

    assert!(painted.plan(&specs, now).is_empty());
    // A respec (an app switch, a rebind) does not bring the retry forward.
    let rebound = [spec(keypad(0xc354), 0, &[GridKey::Middle])];
    assert!(painted.plan(&rebound, now).is_empty());

    let mut ready = keys(&painted.plan(&rebound, now + RETRY_DELAY));
    ready.sort_unstable();
    assert_eq!(ready, GridKey::ALL);
}

#[test]
fn each_failing_keypad_waits_out_its_own_deadline() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let specs = [spec(keypad(0xc354), 0, &[]), spec(keypad(0xc355), 0, &[])];
    for _ in 0..4 {
        painted.failed(&first_key(&specs[0]), now);
    }
    painted.failed(&first_key(&specs[1]), now);

    // The fresh failure is due first, and is retried alone: the long-failing
    // keypad keeps its own, later deadline.
    let due = now + RETRY_DELAY;
    assert_eq!(painted.next_retry(), Some(due));
    let plan = painted.plan(&specs, due);
    assert!(plan.iter().all(|paint| paint.spec.route == keypad(0xc355)));
    assert_eq!(plan.len(), GridKey::ALL.len());
}

#[test]
fn a_reconnect_retries_a_failing_keypad_at_once() {
    let mut painted = Painted::default();
    let now = Instant::now();
    for _ in 0..4 {
        painted.failed(&first_key(&spec(keypad(0xc354), 0, &[])), now);
    }

    let after_reconnect = [spec(keypad(0xc354), 1, &[])];
    assert_eq!(keys(&painted.plan(&after_reconnect, now)), GridKey::ALL);
    assert_eq!(painted.next_retry(), None);
}

#[test]
fn only_acknowledging_the_failed_key_ends_the_retries() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let specs = [spec(keypad(0xc354), 0, &[])];
    painted.failed(&first_key(&specs[0]), now);

    let plan = painted.plan(&specs, now + RETRY_DELAY);
    let (failed, others) = plan.split_last().unwrap();
    record_all(&mut painted, others);
    assert!(painted.next_retry().is_some());
    painted.record(failed);
    assert_eq!(painted.next_retry(), None);
}

#[test]
fn a_key_whose_write_failed_is_repainted_even_when_its_old_face_returns() {
    let mut painted = Painted::default();
    let now = Instant::now();
    let copy = [spec(keypad(0xc354), 0, &[GridKey::Middle])];
    let plan = painted.plan(&copy, now);
    record_all(&mut painted, &plan);

    // A rebind whose write fails — perhaps only its acknowledgement was
    // lost, so the key may show the new face — then a return to the old one.
    let blank = [spec(keypad(0xc354), 0, &[])];
    let plan = painted.plan(&blank, now);
    assert_eq!(keys(&plan), [GridKey::Middle]);
    painted.failed(&plan[0], now);

    assert!(painted.plan(&copy, now).is_empty());
    assert_eq!(painted.next_retry(), Some(now + RETRY_DELAY));
    let retry = painted.plan(&copy, now + RETRY_DELAY);
    assert_eq!(keys(&retry), [GridKey::Middle]);
    assert_eq!(retry[0].face, KeyFace::Icon(ActionRingIcon::Copy));
    painted.record(&retry[0]);

    assert!(painted.plan(&copy, now + RETRY_DELAY).is_empty());
    assert_eq!(painted.next_retry(), None);
}
