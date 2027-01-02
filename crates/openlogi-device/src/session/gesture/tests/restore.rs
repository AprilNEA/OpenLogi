use hidpp::protocol::v20::FeatureIndex;

use super::session::{device_with_features, feature_calls};
use super::*;
use crate::session::capture_restore::OwedControls;

/// A control that was *already* diverted when the session armed it — an agent
/// killed mid-session, or another Logitech app — must not be handed that state
/// back. Replaying it leaves the button diverted with no listener: no OS event
/// and no HID++ consumer, dead until the device sleeps.
#[test]
fn restore_clears_a_diversion_it_found_already_set() {
    let change = undivert_change(reporting(true, None));

    assert_eq!(change.diverted, Some(false));
    assert_eq!(change.raw_xy, Some(false));
}

/// Arming only ever writes `diverted` / `raw_xy` and re-asserts `remap`, so
/// restoring must leave every other bit alone rather than writing back a
/// snapshot that may itself be this session's leftovers.
#[test]
fn restore_returns_the_remap_target_and_touches_nothing_else() {
    let remap = reprog_controls::ControlId(0x0053);

    let change = undivert_change(reporting(false, Some(remap)));

    assert_eq!(change.remap, Some(remap));
    assert_eq!(change.persistently_diverted, None);
    assert_eq!(change.force_raw_xy, None);
    assert_eq!(change.analytics_key_events, None);
    assert_eq!(change.raw_wheel, None);
}

#[test]
fn wake_rearm_restores_diversion_mode_and_remap_target() {
    let remap = reprog_controls::ControlId(0x0053);

    let change = divert_change(reporting(false, Some(remap)), PointerDivert::RawXy);

    assert_eq!(change.diverted, Some(true));
    assert_eq!(change.raw_xy, Some(true));
    assert_eq!(change.remap, Some(remap));
}

#[test]
fn plain_diversion_clears_raw_xy() {
    let remap = reprog_controls::ControlId(0x0053);

    let change = divert_change(reporting(false, Some(remap)), PointerDivert::Plain);

    assert_eq!(change.diverted, Some(true));
    assert_eq!(change.raw_xy, Some(false));
    assert_eq!(change.remap, Some(remap));
}

#[test]
fn keyboard_diversion_leaves_raw_xy_unset() {
    let remap = reprog_controls::ControlId(0x0053);

    let change = divert_keyboard_key(reporting(false, Some(remap)));

    assert_eq!(change.diverted, Some(true));
    assert_eq!(change.raw_xy, None);
    assert_eq!(change.remap, Some(remap));
}

#[test]
fn keyboard_restore_leaves_raw_xy_unset() {
    let remap = reprog_controls::ControlId(0x0053);

    let change = undivert_keyboard_key(reporting(false, Some(remap)));

    assert_eq!(change.diverted, Some(false));
    assert_eq!(change.raw_xy, None);
    assert_eq!(change.remap, Some(remap));
}

#[test]
fn raw_wheel_diversion_sets_raw_wheel_and_clears_raw_xy() {
    let remap = reprog_controls::ControlId(0x0053);
    let change = divert_change(reporting(false, Some(remap)), PointerDivert::RawWheel);
    assert_eq!(change.diverted, Some(true));
    assert_eq!(change.raw_xy, Some(false));
    assert_eq!(change.raw_wheel, Some(true));
    assert_eq!(change.remap, Some(remap));
}

/// A control without `RAW_WHEEL` has no raw-wheel state to write.
#[test]
fn plain_and_raw_xy_diversion_leave_raw_wheel_unset() {
    for divert in [PointerDivert::Plain, PointerDivert::RawXy] {
        assert_eq!(
            divert_change(reporting(false, None), divert).raw_wheel,
            None
        );
        let armed = ArmedReporting::pointer(
            crate::reprog_controls::ControlId(0x0053),
            reporting(true, None),
            divert,
        );
        assert_eq!(
            armed.undivert_change(&TEST_ROUTE).raw_wheel,
            None,
            "{divert:?}"
        );
    }
}

/// Replaying raw wheel reported on before arming would leave the wheel unable
/// to scroll.
#[test]
fn a_raw_wheel_control_hands_the_wheel_back_on_restore() {
    let remap = reprog_controls::ControlId(0x0053);
    let armed = ArmedReporting::pointer(
        crate::reprog_controls::ControlId(0x0053),
        reporting(true, Some(remap)),
        PointerDivert::RawWheel,
    );
    let restore = armed.undivert_change(&TEST_ROUTE);
    assert_eq!(restore.diverted, Some(false));
    assert_eq!(restore.raw_xy, Some(false));
    assert_eq!(restore.raw_wheel, Some(false));
    assert_eq!(restore.remap, Some(remap));
    assert_eq!(armed.divert_change().raw_wheel, Some(true));
}

/// Linux 7.3+ diverts the Bluetooth M650's Back/Forward itself and listens to
/// them (#2163).
#[test]
fn restore_keeps_the_kernels_m650_side_button_diversion() {
    let m650 = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb02a,
    };
    let other = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb034,
    };
    let restore = |cid, diverted, route: &DeviceRoute| {
        ArmedReporting::pointer(
            crate::reprog_controls::ControlId(cid),
            reporting(diverted, None),
            PointerDivert::Plain,
        )
        .undivert_change(route)
    };

    for cid in [0x0053, 0x0056] {
        let kept = restore(cid, true, &m650);
        assert_eq!(kept.diverted, Some(cfg!(target_os = "linux")), "{cid:#06x}");
        assert_eq!(kept.raw_xy, Some(cfg!(target_os = "linux")), "{cid:#06x}");
        assert_eq!(kept.raw_wheel, None, "{cid:#06x}");
        assert_eq!(restore(cid, false, &m650).diverted, Some(false));
        assert_eq!(restore(cid, true, &other).diverted, Some(false));
    }
    assert_eq!(restore(0x00c3, true, &m650).diverted, Some(false));
}

#[tokio::test]
async fn a_withdrawn_restore_drains_its_native_write_before_retargeting() {
    use futures_lite::future::poll_once;
    use openlogi_fixture::RequestMatch;

    let registry = ChannelRegistry::default();
    let route = TEST_ROUTE;
    let next = DeviceRoute::Bolt {
        receiver_uid: "next".into(),
        slot: 2,
    };
    let node = NodeId::from("mouse".to_owned());
    let (raw, wire) = ScriptedRawHidChannel::with_responder(|_| None);
    let channel = scripted_channel(raw).await;
    registry.replace_node(node.clone(), [route.clone()], channel.clone());
    let shared = SharedChannel::new(channel, route.clone());
    let pending = PendingCaptureRestore::new(
        &shared,
        OwedControls {
            reprog: ReprogRestore::new(
                FeatureIndex::new(0x22),
                vec![
                    ArmedReporting::pointer(
                        ControlId(reprog_controls::GESTURE_BUTTON_CID),
                        reporting(false, None),
                        PointerDivert::RawXy,
                    ),
                    ArmedReporting::pointer(
                        ControlId(0x0053),
                        reporting(false, None),
                        PointerDivert::Plain,
                    ),
                ],
            ),
            ..OwedControls::default()
        },
    )
    .unwrap()
    .allow_current_channel();
    let mut request = [0; 20];
    request[..7].copy_from_slice(&[0x11, 0xff, 0x22, 0x30, 0, 0xc3, 0x22]);
    let native = wire.hold_next_write_completion(RequestMatch::Hidpp20, &request);
    let (next_raw, next_wire) =
        ScriptedRawHidChannel::with_dynamic_responder(device_with_features(&[(0x1b04, 0x22)]));
    registry.replace_node(
        NodeId::from("next".to_owned()),
        [next.clone()],
        scripted_channel(next_raw).await,
    );
    let mut retry = Box::pin(pending.retry(&registry));
    assert!(poll_once(&mut retry).await.is_none());
    poll_once(native.write_accepted())
        .await
        .expect("the native write is in progress");
    tokio::time::sleep(
        hidpp::channel::SEND_RESPONSE_TIMEOUT + std::time::Duration::from_millis(50),
    )
    .await;
    assert!(
        poll_once(&mut retry).await.is_none(),
        "a response deadline cannot finish an accepted native write"
    );
    registry.remove_node(&node);
    assert!(
        poll_once(&mut retry).await.is_none(),
        "withdrawal cannot complete an accepted native write"
    );
    assert!(next_wire.written_reports().is_empty());
    native.release();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), retry)
        .await
        .expect("withdrawal ends the response wait once the native write finishes");
    let CaptureSessionOutcome::RestorePending(pending) = outcome else {
        panic!("a withdrawn publication still owes restoration");
    };
    assert_eq!(
        wire.written_reports().len(),
        1,
        "no further write uses the retired channel"
    );
    assert!(matches!(
        pending.retry_via(next, &registry).await,
        CaptureSessionOutcome::Restored
    ));
    assert_eq!(feature_calls(&next_wire), [0x22, 0x22]);
}

#[tokio::test]
async fn ordinary_reporting_writes_keep_their_response_deadline() {
    use openlogi_fixture::RequestMatch;

    let (raw, wire) = ScriptedRawHidChannel::with_responder(|r| Some(r.to_vec()));
    let controls = ReprogControlsV4::new(
        scripted_channel(raw).await,
        DeviceIndex::DIRECT,
        FeatureIndex::new(0x22),
    );
    let mut request = [0; 20];
    request[..7].copy_from_slice(&[0x11, 0xff, 0x22, 0x30, 0, 0xc3, 0x22]);
    let native = wire.hold_next_write_completion(RequestMatch::Hidpp20, &request);
    let result = tokio::time::timeout(
        hidpp::channel::SEND_RESPONSE_TIMEOUT + std::time::Duration::from_secs(1),
        controls.set_cid_reporting(
            ControlId(reprog_controls::GESTURE_BUTTON_CID),
            undivert_change(reporting(false, None)),
        ),
    )
    .await;
    native.release();
    let error = result
        .expect("ordinary callers must not inherit gesture write-through")
        .unwrap_err();
    assert!(matches!(
        error,
        hidpp::protocol::v20::Hidpp20Error::Channel(hidpp::channel::ChannelError::Timeout)
    ));
}
