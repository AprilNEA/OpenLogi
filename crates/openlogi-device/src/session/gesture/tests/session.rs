//! The capture session lifecycle: arming, restore through a replacement channel, rollback, and teardown order.

use super::*;
use crate::channel::registry::PublicationState;
use crate::channel::scripted::{
    ScriptedControl, feature_error, reporting_writes as control_writes,
    scripted_mouse as control_mouse,
};
use crate::session::capture_restore::{
    CaptureRestorePlan, GKeysRestore, HiResWheelRestore, ThumbwheelRestore,
};
use hidpp::channel::HidppChannel;
use hidpp::feature::CreatableFeature as _;
use hidpp::protocol::v20::FeatureIndex;
use openlogi_core::hid::ProfileIndex;
use std::sync::Mutex;

#[tokio::test]
async fn capture_roles_keep_the_firmware_write_order() {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(control_mouse(
        [0x0052, 0x0056, 0x00c4, 0x0053, 0x00c3]
            .map(|cid| ScriptedControl {
                cid,
                task_id: 0,
                flags: 0x0920,
                reporting: 0,
            })
            .to_vec(),
        None,
    ));
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let spec = CaptureSpec {
        controls: vec![
            captured(0x0052, ButtonId::MiddleClick, CaptureRole::WheelHold),
            captured(0x0056, ButtonId::Forward, CaptureRole::Press),
            captured(0x0053, ButtonId::Back, CaptureRole::Gesture),
            captured(0x00c3, ButtonId::GestureButton, CaptureRole::Source),
        ],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &spec, &mut armed)
        .await
        .unwrap();
    assert_eq!(
        control_writes(&handle),
        [
            (0x00c3, 0x33),
            (0x0053, 0x33),
            (0x00c4, 0x23),
            (0x0056, 0x23),
            (0x0052, 0x23)
        ]
    );
}

#[tokio::test]
async fn alternate_gesture_control_arming_respects_mode_and_capabilities() {
    for cid in [0x00d0u16, 0x00c3, 0x00d7] {
        for flags in [0x0120u16, 0x0020, 0x0100, 0] {
            for gestures in [false, true] {
                let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(control_mouse(
                    vec![ScriptedControl {
                        cid,
                        task_id: 0,
                        flags,
                        reporting: 0,
                    }],
                    None,
                ));
                let channel = scripted_channel(raw).await;
                let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
                    .await
                    .unwrap();
                let sources: Vec<_> = GESTURE_SOURCE_BUTTONS
                    .into_iter()
                    .filter(|(_, button)| *button == ButtonId::GestureButton)
                    .collect();
                let spec = if gestures {
                    CaptureSpec {
                        controls: sources
                            .iter()
                            .map(|&(cid, button)| captured(cid, button, CaptureRole::Source))
                            .collect(),
                        ..CaptureSpec::default()
                    }
                } else {
                    CaptureSpec {
                        controls: sources
                            .into_iter()
                            .map(|(cid, button)| captured(cid, button, CaptureRole::Press))
                            .collect(),
                        ..CaptureSpec::default()
                    }
                };
                let mut armed = ArmedControls::default();
                arm_controls_into(&device, &channel, 0xff, &spec, &mut armed)
                    .await
                    .unwrap();
                let expected = cid != 0x00d7 && flags & 0x0020 != 0;
                let raw_xy = gestures && flags & 0x0100 != 0;
                assert_eq!(
                    control_writes(&handle),
                    if expected {
                        vec![(cid, if raw_xy { 0x33 } else { 0x23 })]
                    } else {
                        vec![]
                    },
                    "CID {cid:04x}, flags {flags:04x}, gestures {gestures}"
                );
                assert_eq!(
                    armed.controls,
                    if expected {
                        vec![captured(
                            cid,
                            ButtonId::GestureButton,
                            if gestures {
                                CaptureRole::Source
                            } else {
                                CaptureRole::Press
                            },
                        )]
                    } else {
                        vec![]
                    }
                );
            }
        }
    }
}

#[tokio::test]
async fn dpi_gesture_arming_never_overwrites_raw_xy_with_plain_diversion() {
    for cid in [0x00c4u16, 0x00ed, 0x00fd] {
        for (gestures, raw_xy, expected_flags) in [
            (true, true, vec![0x33]),
            (true, false, vec![]),
            (false, true, vec![0x23]),
            (false, false, vec![0x23]),
        ] {
            let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(control_mouse(
                vec![ScriptedControl {
                    cid,
                    task_id: 0,
                    flags: 0x20 | (u16::from(raw_xy) << 8),
                    reporting: 0,
                }],
                None,
            ));
            let channel = scripted_channel(raw).await;
            let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
                .await
                .unwrap();
            let spec = CaptureSpec {
                controls: if gestures {
                    vec![captured(cid, ButtonId::DpiToggle, CaptureRole::Gesture)]
                } else {
                    vec![]
                },
                ..CaptureSpec::default()
            };
            let mut armed = ArmedControls::default();
            arm_controls_into(&device, &channel, 0xff, &spec, &mut armed)
                .await
                .unwrap();
            let writes: Vec<_> = control_writes(&handle)
                .into_iter()
                .map(|(written_cid, flags)| {
                    assert_eq!(written_cid, cid);
                    flags
                })
                .collect();
            assert_eq!(
                writes, expected_flags,
                "CID {cid:04x}, gestures {gestures}, raw XY {raw_xy}"
            );
            assert_eq!(
                armed.controls,
                if !gestures || raw_xy {
                    vec![captured(
                        cid,
                        ButtonId::DpiToggle,
                        if gestures {
                            CaptureRole::Gesture
                        } else {
                            CaptureRole::Dpi
                        },
                    )]
                } else {
                    vec![]
                }
            );
        }
    }
}

/// The M720 Triathlon's thumb button reports
/// [`reprog_controls::MULTIPLATFORM_GESTURE_BUTTON_CID`] rather than the MX
/// gesture CID, so arming must find it in the device's own control table.
#[tokio::test]
async fn m720_gesture_button_arms_from_its_reported_control_table() {
    let cid = reprog_controls::MULTIPLATFORM_GESTURE_BUTTON_CID;
    for (gestures, raw_xy, expected_flags) in [
        (true, true, vec![0x33]),
        (true, false, vec![0x23]),
        (false, true, vec![0x23]),
        (false, false, vec![0x23]),
    ] {
        let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(control_mouse(
            vec![ScriptedControl {
                cid,
                // The M720's `getCidInfo` task for this control.
                task_id: 0x00ad,
                flags: 0x20 | (u16::from(raw_xy) << 8),
                reporting: 0,
            }],
            None,
        ));
        let channel = scripted_channel(raw).await;
        let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
            .await
            .unwrap();
        let spec = if gestures {
            CaptureSpec {
                controls: vec![captured(cid, ButtonId::GestureButton, CaptureRole::Source)],
                ..CaptureSpec::default()
            }
        } else {
            CaptureSpec {
                controls: vec![captured(cid, ButtonId::GestureButton, CaptureRole::Press)],
                ..CaptureSpec::default()
            }
        };
        let mut armed = ArmedControls::default();
        arm_controls_into(&device, &channel, 0xff, &spec, &mut armed)
            .await
            .unwrap();
        let writes: Vec<_> = control_writes(&handle)
            .into_iter()
            .map(|(written_cid, flags)| {
                assert_eq!(written_cid, cid);
                flags
            })
            .collect();
        assert_eq!(
            writes, expected_flags,
            "gestures {gestures}, raw XY {raw_xy}"
        );
        assert_eq!(
            armed.controls,
            vec![captured(
                cid,
                ButtonId::GestureButton,
                if gestures {
                    CaptureRole::Source
                } else {
                    CaptureRole::Press
                }
            )]
        );
    }
}

/// The first-generation MX Master's gesture button is divertable but reports
/// no raw XY (`mse, reprogrammable, divertable`). Left native in gesture
/// mode, its firmware ran its own action in place of the configured click
/// (#1311, #2167).
#[tokio::test]
async fn a_gesture_source_without_raw_xy_still_delivers_its_click() {
    let cid = reprog_controls::GESTURE_BUTTON_CID;
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(control_mouse(
        vec![ScriptedControl {
            cid,
            task_id: 0,
            // mse | reprogrammable | divertable; no raw-XY bit.
            flags: 0x31,
            reporting: 0,
        }],
        None,
    ));
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let spec = CaptureSpec {
        controls: vec![captured(cid, ButtonId::GestureButton, CaptureRole::Source)],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &spec, &mut armed)
        .await
        .unwrap();
    assert_eq!(
        control_writes(&handle),
        vec![(cid, 0x23)],
        "plain divert, raw XY off"
    );
    assert_eq!(
        armed.controls,
        vec![captured(cid, ButtonId::GestureButton, CaptureRole::Source)]
    );

    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut acc = CaptureAccum::default();
    for event in [
        RawControlEvent::DivertedButtons([cid, 0, 0, 0].map(reprog_controls::ControlId)),
        RawControlEvent::DivertedButtons([reprog_controls::ControlId(0); 4]),
    ] {
        acc.on_event(event, &armed.controls, &tx);
    }
    assert_eq!(
        rx.try_recv(),
        Ok(CapturedInput::ButtonDown(ButtonId::GestureButton))
    );
    assert_eq!(
        rx.try_recv(),
        Ok(CapturedInput::Gesture(
            ButtonId::GestureButton,
            GestureDirection::Click
        ))
    );
    assert_eq!(
        rx.try_recv(),
        Ok(CapturedInput::ButtonUp(ButtonId::GestureButton))
    );
    assert!(rx.try_recv().is_err(), "one press is one click");
}

/// A Forward the device cannot divert still reaches the OS, so the OS hook must
/// keep handling it (#2158).
#[tokio::test]
async fn diverted_buttons_are_what_arming_wrote_not_what_was_requested() {
    const BACK_CID: u16 = 0x0053;
    const FORWARD_CID: u16 = 0x0056;
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(control_mouse(
        vec![
            ScriptedControl {
                cid: BACK_CID,
                task_id: 0,
                flags: 0x20,
                reporting: 0,
            },
            ScriptedControl {
                cid: FORWARD_CID,
                task_id: 0,
                flags: 0,
                reporting: 0,
            },
        ],
        None,
    ));
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let spec = CaptureSpec {
        controls: vec![
            captured(BACK_CID, ButtonId::Back, CaptureRole::Press),
            captured(FORWARD_CID, ButtonId::Forward, CaptureRole::Press),
        ],
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &spec, &mut armed)
        .await
        .unwrap();
    assert_eq!(
        armed.diverted_buttons(),
        std::collections::BTreeSet::from([ButtonId::Back])
    );
}

#[test]
fn diverted_buttons_cover_every_button_diversion_once() {
    let mut armed = ArmedControls::default();
    armed
        .controls
        .push(captured(0x0053, ButtonId::Back, CaptureRole::Press));
    armed
        .controls
        .push(captured(0x0056, ButtonId::Forward, CaptureRole::WheelHold));
    // A second Back CID on the same mouse is still one button.
    armed
        .controls
        .push(captured(0x00ba, ButtonId::Back, CaptureRole::Gesture));
    // DPI/ModeShift plain diversion is not a button the OS ever sees.
    armed
        .controls
        .push(captured(0x00c4, ButtonId::DpiToggle, CaptureRole::Dpi));
    assert_eq!(
        armed.diverted_buttons(),
        std::collections::BTreeSet::from([ButtonId::Back, ButtonId::Forward])
    );
}

#[tokio::test]
async fn pending_restore_waits_for_a_replacement_then_undiverts_through_it() {
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb35b,
    };
    let (retired_raw, retired_handle) = ScriptedRawHidChannel::with_responder(|_| None);
    let retired_channel = scripted_channel(retired_raw).await;
    let retired = SharedChannel::new(retired_channel.clone(), route.clone());
    let registry = ChannelRegistry::default();
    let node = NodeId::from("mouse-node".to_owned());
    registry.replace_node(node.clone(), [route.clone()], retired_channel);
    let pending = PendingCaptureRestore::new(
        &retired,
        CaptureRestorePlan {
            reprog: ReprogRestore::new(
                FeatureIndex::new(0x22),
                vec![ArmedReporting::pointer(
                    reprog_controls::ControlId(reprog_controls::GESTURE_BUTTON_CID),
                    reporting(false, None),
                    PointerDivert::RawXy,
                )],
            ),
            ..Default::default()
        },
    )
    .expect("one diverted control should require restoration");

    let pending = match pending.retry(&registry).await {
        CaptureSessionOutcome::RestorePending(pending) => pending,
        CaptureSessionOutcome::Restored => {
            panic!("the retired transport must never restore underneath a replacement")
        }
    };
    assert!(retired_handle.written_reports().is_empty());

    let (replacement_raw, replacement_handle) =
        ScriptedRawHidChannel::with_responder(|request| Some(request.to_vec()));
    let replacement = scripted_channel(replacement_raw).await;
    registry.replace_node(node, [route.clone()], replacement);

    assert!(matches!(
        pending.retry(&registry).await,
        CaptureSessionOutcome::Restored
    ));
    let reports = replacement_handle.written_reports();
    assert_eq!(reports.len(), 1);
    let restore = &reports[0];
    assert_eq!(restore[2], 0x22, "restore must address ReprogControlsV4");
    assert_eq!(restore[3] >> 4, 3, "restore must call setCidReporting");
    assert_eq!(
        &restore[4..7],
        &[0x00, 0xc3, 0x22],
        "restore must clear diversion and raw-XY using their valid bits"
    );
}

/// #2674: a retired channel that leaves its route and is published again is
/// a new publication, not the transport it was retired as.
#[tokio::test]
async fn pending_restore_lands_on_a_withdrawn_channel_published_again() {
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb35b,
    };
    let (raw, handle) = ScriptedRawHidChannel::with_responder(|request| Some(request.to_vec()));
    let wait = std::time::Duration::from_secs(2);
    let channel = tokio::time::timeout(wait, scripted_channel(raw))
        .await
        .expect("the scripted channel opens");
    let registry = ChannelRegistry::default();
    let node = NodeId::from("mouse-node".to_owned());
    registry.replace_node(node.clone(), [route.clone()], channel.clone());
    let pending = diverted_gesture(&route, &channel);

    registry.remove_node(&node);
    let withdrawn = tokio::time::timeout(wait, pending.retry(&registry))
        .await
        .expect("a retry on an empty route returns at once");
    let CaptureSessionOutcome::RestorePending(pending) = withdrawn else {
        panic!("nothing publishes the route");
    };
    registry.replace_node(node, [route.clone()], channel);

    let republished = tokio::time::timeout(wait, pending.retry(&registry))
        .await
        .expect("the restore on the republished channel finishes");
    assert!(matches!(republished, CaptureSessionOutcome::Restored));
    assert_eq!(handle.written_reports().len(), 1);
}

fn diverted_gesture(
    route: &DeviceRoute,
    channel: &std::sync::Arc<hidpp::channel::HidppChannel>,
) -> PendingCaptureRestore {
    let retired = SharedChannel::new(std::sync::Arc::clone(channel), route.clone());
    PendingCaptureRestore::new(
        &retired,
        CaptureRestorePlan {
            reprog: ReprogRestore::new(
                FeatureIndex::new(0x22),
                vec![ArmedReporting::pointer(
                    reprog_controls::ControlId(reprog_controls::GESTURE_BUTTON_CID),
                    reporting(false, None),
                    PointerDivert::RawXy,
                )],
            ),
            ..Default::default()
        },
    )
    .expect("one diverted control should require restoration")
}

/// Two transports of `0x046d` mice, for a handoff between them.
const USB_ROUTE: DeviceRoute = DeviceRoute::Direct {
    vendor_id: 0x046d,
    product_id: 0xc08a,
};
const BLUETOOTH_ROUTE: DeviceRoute = DeviceRoute::Direct {
    vendor_id: 0x046d,
    product_id: 0xb020,
};

/// A device whose root lists `features` as `(feature ID, index)`. Any other
/// index refuses its calls, as firmware does for a write that was meant for
/// another feature.
fn device_with_features(
    features: &'static [(u16, u8)],
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| {
        let index = request[2];
        if index == 0 {
            let id = u16::from_be_bytes([request[4], request[5]]);
            let mut response = request.to_vec();
            response[4..].fill(0);
            response[4] = features
                .iter()
                .find(|(listed, _)| *listed == id)
                .map_or(0, |(_, index)| *index);
            return Some(response);
        }
        if features.iter().any(|(_, listed)| *listed == index) {
            return Some(request.to_vec());
        }
        Some(feature_error(request, 0x07))
    }
}

/// The feature index of every call the device received, without the lookups
/// through its root.
fn feature_calls(handle: &crate::replay::ReplayChannelHandle) -> Vec<u8> {
    handle
        .written_reports()
        .iter()
        .map(|report| report[2])
        .filter(|index| *index != 0)
        .collect()
}

/// #2952: a mouse lists its features at other indexes over Bluetooth than
/// over USB, so a restore armed on one must not write through the indexes of
/// the other.
#[tokio::test]
async fn pending_restore_finds_its_features_again_on_another_transport() {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let (usb_raw, usb) = ScriptedRawHidChannel::with_responder(|_| None);
        let retired = SharedChannel::new(scripted_channel(usb_raw).await, USB_ROUTE);
        let (gaming, _mouse) = scripted_mouse(MODE_ONBOARD, &FOUND, Fault::None).await;
        let host_mode = arm(&gaming, &three_slot_host_spec()).await;
        let pending = PendingCaptureRestore::new(
            &retired,
            CaptureRestorePlan {
                reprog: ReprogRestore::new(
                    FeatureIndex::new(0x08),
                    vec![ArmedReporting::pointer(
                        reprog_controls::ControlId(0x0056),
                        reporting(false, None),
                        PointerDivert::RawXy,
                    )],
                ),
                thumb: Some(ThumbwheelRestore::new(FeatureIndex::new(0x09), None)),
                main_wheel: Some(HiResWheelRestore::new(FeatureIndex::new(0x0b), None)),
                host: host_mode.onboard.as_ref().unwrap().restore(),
                g_keys: Some(GKeysRestore::new(FeatureIndex::new(0x0c))),
                ..Default::default()
            },
        )
        .expect("the session diverted controls");

        let (bluetooth_raw, bluetooth) =
            ScriptedRawHidChannel::with_dynamic_responder(device_with_features(&[
                (0x1b04, 0x0a),
                (0x2150, 0x0b),
                (0x2121, 0x0c),
                (0x8010, 0x0d),
                (0x8100, 0x0e),
                (0x8110, 0x0f),
            ]));
        let registry = ChannelRegistry::default();
        registry.replace_node(
            NodeId::from("bluetooth-node".to_owned()),
            [BLUETOOTH_ROUTE],
            scripted_channel(bluetooth_raw).await,
        );

        assert!(matches!(
            pending.retry_via(BLUETOOTH_ROUTE, &registry).await,
            CaptureSessionOutcome::Restored
        ));
        assert!(usb.written_reports().is_empty());
        let mut written = feature_calls(&bluetooth);
        written.sort_unstable();
        written.dedup();
        assert_eq!(written, [0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f]);
    })
    .await
    .expect("the restore must finish on the new transport");
}

/// A transport that does not list a feature holds nothing of it to restore,
/// so the debt must not block the successor session.
#[tokio::test]
async fn pending_restore_skips_a_feature_the_new_transport_lacks() {
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let (usb_raw, _usb) = ScriptedRawHidChannel::with_responder(|_| None);
        let pending = diverted_gesture(&USB_ROUTE, &scripted_channel(usb_raw).await);
        let (bluetooth_raw, bluetooth) =
            ScriptedRawHidChannel::with_dynamic_responder(device_with_features(&[]));
        let registry = ChannelRegistry::default();
        registry.replace_node(
            NodeId::from("bluetooth-node".to_owned()),
            [BLUETOOTH_ROUTE],
            scripted_channel(bluetooth_raw).await,
        );

        assert!(matches!(
            pending.retry_via(BLUETOOTH_ROUTE, &registry).await,
            CaptureSessionOutcome::Restored
        ));
        assert!(feature_calls(&bluetooth).is_empty());
    })
    .await
    .expect("the restore must finish without the missing feature");
}

/// A failed lookup says nothing about the device or its feature, so the
/// restore stays owed and nothing is written through an unconfirmed index.
#[tokio::test]
async fn pending_restore_stays_owed_when_a_lookup_fails() {
    for failing in [0x0003, 0x1b04] {
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let (usb_raw, _usb) = ScriptedRawHidChannel::with_responder(|_| None);
            let pending = diverted_gesture(&USB_ROUTE, &scripted_channel(usb_raw).await);
            let device = device_with_features(&[(0x1b04, 0x0a)]);
            let (bluetooth_raw, bluetooth) =
                ScriptedRawHidChannel::with_dynamic_responder(move |request| {
                    if request[2] == 0 && u16::from_be_bytes([request[4], request[5]]) == failing {
                        return Some(feature_error(request, 0x08));
                    }
                    device(request)
                });
            let registry = ChannelRegistry::default();
            registry.replace_node(
                NodeId::from("bluetooth-node".to_owned()),
                [BLUETOOTH_ROUTE],
                scripted_channel(bluetooth_raw).await,
            );

            assert!(matches!(
                pending.retry_via(BLUETOOTH_ROUTE, &registry).await,
                CaptureSessionOutcome::RestorePending(_)
            ));
            assert!(feature_calls(&bluetooth).is_empty());
        })
        .await
        .expect("the restore must end when its lookup fails");
    }
}

/// Another device can take the elected receiver slot before inventory sees it.
/// It lists the same features, so only its unit ID tells it apart.
#[tokio::test]
async fn pending_restore_leaves_another_device_on_the_elected_route_alone() {
    const UNIT_INDEX: u8 = 0x02;
    const OWN: [u8; 4] = [0x12, 0x34, 0x56, 0x78];
    const OTHER: [u8; 4] = [0x9a, 0xbc, 0xde, 0xf0];
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let slot = DeviceRoute::Bolt {
            receiver_uid: "receiver-a".into(),
            slot: 2,
        };
        let (usb_raw, _usb) = ScriptedRawHidChannel::with_responder(|_| None);
        let retired = SharedChannel::new(scripted_channel(usb_raw).await, USB_ROUTE);
        let pending = PendingCaptureRestore::new(
            &retired,
            CaptureRestorePlan {
                reprog: ReprogRestore::new(
                    FeatureIndex::new(0x08),
                    vec![ArmedReporting::pointer(
                        reprog_controls::ControlId(reprog_controls::GESTURE_BUTTON_CID),
                        reporting(false, None),
                        PointerDivert::RawXy,
                    )],
                ),
                unit: Some(OWN.into()),
                ..Default::default()
            },
        )
        .expect("the session diverted a control");

        let paired = Arc::new(Mutex::new(OTHER));
        let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder({
            let paired = Arc::clone(&paired);
            let features = device_with_features(&[(0x0003, UNIT_INDEX), (0x1b04, 0x0a)]);
            move |request| {
                if request[2] != UNIT_INDEX {
                    return features(request);
                }
                let mut response = vec![0u8; 20];
                response[0] = 0x11;
                response[1..4].copy_from_slice(&request[1..4]);
                response[5..9].copy_from_slice(&*paired.lock().unwrap());
                Some(response)
            }
        });
        let registry = ChannelRegistry::default();
        registry.replace_node(
            NodeId::from("receiver-node".to_owned()),
            [slot.clone()],
            scripted_channel(raw).await,
        );

        let CaptureSessionOutcome::RestorePending(pending) =
            pending.retry_via(slot, &registry).await
        else {
            panic!("the device that owes the restore is not on the route");
        };
        assert!(!feature_calls(&handle).contains(&0x0a));

        *paired.lock().unwrap() = OWN;
        assert!(matches!(
            pending.retry(&registry).await,
            CaptureSessionOutcome::Restored
        ));
        assert!(feature_calls(&handle).contains(&0x0a));
    })
    .await
    .expect("both retries must finish");
}

#[tokio::test]
async fn pending_restore_follows_receiver_and_direct_transport_handoffs() {
    let bolt = DeviceRoute::Bolt {
        receiver_uid: "receiver-a".into(),
        slot: 4,
    };
    let other_bolt = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    let direct = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb042,
    };
    for (retired_route, successor_route) in [
        (bolt.clone(), other_bolt),
        (bolt.clone(), direct.clone()),
        (direct, bolt),
    ] {
        let (retired_raw, retired_handle) = ScriptedRawHidChannel::with_responder(|_| None);
        let retired_channel = scripted_channel(retired_raw).await;
        let pending = diverted_gesture(&retired_route, &retired_channel);
        let registry = ChannelRegistry::default();
        registry.replace_node(
            NodeId::from("receiver-a-node".to_owned()),
            [retired_route],
            retired_channel,
        );
        let (successor_raw, successor_handle) =
            ScriptedRawHidChannel::with_dynamic_responder(device_with_features(&[(0x1b04, 0x22)]));
        registry.replace_node(
            NodeId::from("receiver-b-node".to_owned()),
            [successor_route.clone()],
            scripted_channel(successor_raw).await,
        );

        assert!(matches!(
            restore_after_stop(
                CaptureStop::Handoff(successor_route),
                Some(pending),
                &registry,
            )
            .await,
            CaptureSessionOutcome::Restored
        ));
        assert!(
            retired_handle.written_reports().is_empty(),
            "handoff must not time out against the receiver the device left"
        );
        assert_eq!(
            feature_calls(&successor_handle),
            [0x22],
            "native reporting must be restored before capture arms on the successor route"
        );
    }
}

#[tokio::test]
async fn pending_restore_remembers_a_successor_route_that_appears_later() {
    let retired_route = DeviceRoute::Bolt {
        receiver_uid: "receiver-a".into(),
        slot: 4,
    };
    let successor_route = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    let (retired_raw, _) = ScriptedRawHidChannel::with_responder(|_| None);
    let retired_channel = scripted_channel(retired_raw).await;
    let pending = diverted_gesture(&retired_route, &retired_channel);
    let registry = ChannelRegistry::default();

    let pending = match pending.retry_via(successor_route.clone(), &registry).await {
        CaptureSessionOutcome::RestorePending(pending) => pending,
        CaptureSessionOutcome::Restored => {
            panic!("handoff must remain pending until the successor route is published")
        }
    };
    let (successor_raw, successor_handle) =
        ScriptedRawHidChannel::with_dynamic_responder(device_with_features(&[(0x1b04, 0x22)]));
    registry.replace_node(
        NodeId::from("receiver-b-node".to_owned()),
        [successor_route],
        scripted_channel(successor_raw).await,
    );

    assert!(matches!(
        pending.retry(&registry).await,
        CaptureSessionOutcome::Restored
    ));
    assert_eq!(
        feature_calls(&successor_handle),
        [0x22],
        "later retries must keep following the elected successor route"
    );
}

#[tokio::test]
async fn pending_handoff_can_follow_the_mouse_back_to_its_original_route() {
    let retired_route = DeviceRoute::Bolt {
        receiver_uid: "receiver-a".into(),
        slot: 4,
    };
    let absent_successor_route = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    let (retired_raw, retired_handle) =
        ScriptedRawHidChannel::with_responder(|request| Some(request.to_vec()));
    let retired_channel = scripted_channel(retired_raw).await;
    let pending = diverted_gesture(&retired_route, &retired_channel);
    let registry = ChannelRegistry::default();
    registry.replace_node(
        NodeId::from("receiver-a-node".to_owned()),
        [retired_route.clone()],
        retired_channel,
    );

    let pending = match pending.retry_via(absent_successor_route, &registry).await {
        CaptureSessionOutcome::RestorePending(pending) => pending,
        CaptureSessionOutcome::Restored => {
            panic!("handoff must remain pending while the elected route is absent")
        }
    };
    assert!(matches!(
        pending.retry_via(retired_route, &registry).await,
        CaptureSessionOutcome::Restored
    ));
    assert_eq!(
        retired_handle.written_reports().len(),
        1,
        "a rapid route switch back must restore through the latest live route"
    );
}

#[tokio::test]
async fn pending_handoff_replaces_a_stale_route_with_the_latest_publication() {
    let origin = DeviceRoute::Bolt {
        receiver_uid: "receiver-a".into(),
        slot: 4,
    };
    let stale = DeviceRoute::Bolt {
        receiver_uid: "receiver-b".into(),
        slot: 2,
    };
    let latest = DeviceRoute::Bolt {
        receiver_uid: "receiver-c".into(),
        slot: 1,
    };
    let (origin_raw, origin_handle) = ScriptedRawHidChannel::with_responder(|_| None);
    let origin_channel = scripted_channel(origin_raw).await;
    let pending = diverted_gesture(&origin, &origin_channel);
    let registry = ChannelRegistry::default();

    let pending = match pending.retry_via(stale, &registry).await {
        CaptureSessionOutcome::RestorePending(pending) => pending,
        CaptureSessionOutcome::Restored => panic!("the intermediate route is not published"),
    };
    let (latest_raw, latest_handle) =
        ScriptedRawHidChannel::with_dynamic_responder(device_with_features(&[(0x1b04, 0x22)]));
    registry.replace_node(
        NodeId::from("receiver-c-node".to_owned()),
        [latest.clone()],
        scripted_channel(latest_raw).await,
    );

    assert!(matches!(
        pending.retry_via(latest, &registry).await,
        CaptureSessionOutcome::Restored
    ));
    assert!(origin_handle.written_reports().is_empty());
    assert_eq!(
        feature_calls(&latest_handle),
        [0x22],
        "a later publication must replace the route stored by the first handoff"
    );
}

#[tokio::test]
async fn restore_retries_when_inventory_changes_during_an_awaited_write() {
    replace_mid_restore(true).await;
    replace_mid_restore(false).await;
}

async fn replace_mid_restore(replies: bool) {
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb35b,
    };
    let registry = ChannelRegistry::default();
    let node = NodeId::from("mouse-node".to_owned());
    let (retired_raw, _) = ScriptedRawHidChannel::with_responder(|_| None);
    let retired_channel = scripted_channel(retired_raw).await;
    let retired = SharedChannel::new(retired_channel, route.clone());
    let pending = PendingCaptureRestore::new(
        &retired,
        CaptureRestorePlan {
            reprog: ReprogRestore::new(
                FeatureIndex::new(0x22),
                vec![ArmedReporting::pointer(
                    reprog_controls::ControlId(reprog_controls::GESTURE_BUTTON_CID),
                    reporting(false, None),
                    PointerDivert::RawXy,
                )],
            ),
            ..Default::default()
        },
    )
    .expect("one diverted control should require restoration");

    let (winner_raw, winner_handle) =
        ScriptedRawHidChannel::with_responder(|request| Some(request.to_vec()));
    let winner = scripted_channel(winner_raw).await;
    let replacement_registry = registry.clone();
    let replacement_node = node.clone();
    let replacement_route = route.clone();
    let replacement_winner = winner.clone();
    let (superseded_raw, superseded_handle) =
        ScriptedRawHidChannel::with_dynamic_responder(move |request| {
            replacement_registry.replace_node(
                replacement_node.clone(),
                [replacement_route.clone()],
                replacement_winner.clone(),
            );
            replies.then(|| request.to_vec())
        });
    let superseded = scripted_channel(superseded_raw).await;
    registry.replace_node(node, [route], superseded);

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(1), pending.retry(&registry))
        .await
        .expect("a withdrawn route must not hold up its replacement");
    let pending = match outcome {
        CaptureSessionOutcome::RestorePending(pending) => pending,
        CaptureSessionOutcome::Restored => {
            panic!("a write to a publication replaced during await is not final")
        }
    };
    assert_eq!(superseded_handle.written_reports().len(), 1);
    assert!(matches!(
        pending.retry(&registry).await,
        CaptureSessionOutcome::Restored
    ));
    assert_eq!(winner_handle.written_reports().len(), 1);
}

#[tokio::test]
async fn failed_setup_rollback_returns_its_restore_capability() {
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb35b,
    };
    let (raw, handle) =
        ScriptedRawHidChannel::with_failing_writes(|request| Some(request.to_vec()), |_| true);
    let channel = scripted_channel(raw).await;
    let registry = ChannelRegistry::default();
    registry.replace_node(
        NodeId::from("mouse-node".to_owned()),
        [route.clone()],
        channel.clone(),
    );
    let shared = SharedChannel::new(channel, route.clone());
    let pending = PendingCaptureRestore::new(
        &shared,
        CaptureRestorePlan {
            reprog: ReprogRestore::new(
                FeatureIndex::new(0x22),
                vec![ArmedReporting::pointer(
                    reprog_controls::ControlId(reprog_controls::GESTURE_BUTTON_CID),
                    reporting(false, None),
                    PointerDivert::RawXy,
                )],
            ),
            ..Default::default()
        },
    );

    let failure = rollback_start(
        CaptureError::Hidpp("diversion failed".into()),
        pending,
        &registry,
    )
    .await;
    let (_, pending) = failure.into_parts();

    assert!(
        !handle.written_reports().is_empty(),
        "rollback must attempt the compensating write on the current publication"
    );
    assert!(
        pending.is_some(),
        "a failed compensating write must not discard firmware ownership"
    );
}

#[tokio::test]
async fn an_offline_receiver_slot_restores_on_return_to_the_same_usb_channel() {
    let route = DeviceRoute::Bolt {
        receiver_uid: "receiver-a".into(),
        slot: 2,
    };
    let sibling = DeviceRoute::Bolt {
        receiver_uid: "receiver-a".into(),
        slot: 3,
    };
    let (raw, handle) =
        ScriptedRawHidChannel::with_dynamic_responder(|request| Some(request.to_vec()));
    let channel = scripted_channel(raw).await;
    let registry = ChannelRegistry::default();
    let node = NodeId::from("receiver-node".to_owned());
    registry.replace_node(
        node.clone(),
        [route.clone(), sibling.clone()],
        channel.clone(),
    );
    let shared = SharedChannel::new(channel.clone(), route.clone());
    let pending = PendingCaptureRestore::new(
        &shared,
        CaptureRestorePlan {
            reprog: ReprogRestore::new(
                FeatureIndex::new(0x22),
                vec![ArmedReporting::pointer(
                    reprog_controls::ControlId(reprog_controls::GESTURE_BUTTON_CID),
                    reporting(false, None),
                    PointerDivert::RawXy,
                )],
            ),
            ..Default::default()
        },
    );
    registry.replace_node(node.clone(), [sibling.clone()], channel.clone());
    let before = handle.written_reports().len();
    let pending = match restore_after_stop(
        stop_for_current_publication(&registry, &shared),
        pending,
        &registry,
    )
    .await
    {
        CaptureSessionOutcome::RestorePending(pending) => pending,
        CaptureSessionOutcome::Restored => {
            panic!("the inactive slot still owes native restoration")
        }
    };
    assert_eq!(
        handle.written_reports().len(),
        before,
        "no restoration writes on an inactive slot"
    );
    registry.replace_node(node.clone(), [], channel.clone());
    assert_eq!(
        registry.publication(&shared),
        PublicationState::SlotOffline,
        "an all-offline receiver still owns its USB channel"
    );
    let pending = match pending.retry(&registry).await {
        CaptureSessionOutcome::RestorePending(pending) => pending,
        CaptureSessionOutcome::Restored => panic!("an offline slot cannot finish its restore"),
    };
    assert_eq!(handle.written_reports().len(), before);
    registry.replace_node(node, [route, sibling], channel);
    assert!(
        matches!(
            pending.retry(&registry).await,
            CaptureSessionOutcome::Restored
        ),
        "the receiver never unplugged; returning to its original USB channel must release the old debt"
    );
    assert_eq!(handle.written_reports().len(), before + 1);
}

#[tokio::test]
async fn capture_listener_outlives_native_reporting_restore() {
    struct DropProbe(Arc<std::sync::atomic::AtomicBool>);

    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (restored_tx, restored_rx) = oneshot::channel();
    let task = tokio::spawn(drop_listener_after(
        DropProbe(Arc::clone(&dropped)),
        async move {
            let _ = restored_rx.await;
        },
    ));

    tokio::task::yield_now().await;
    assert!(
        !dropped.load(std::sync::atomic::Ordering::Relaxed),
        "the listener must remain installed while native reporting is still diverted"
    );

    restored_tx.send(()).expect("restore signal should be open");
    task.await.expect("listener-retirement task should finish");
    assert!(
        dropped.load(std::sync::atomic::Ordering::Relaxed),
        "the listener may be removed after native reporting is restored"
    );
}

#[tokio::test(start_paused = true)]
async fn channel_change_takes_teardown_precedence_over_ready_shutdown() {
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb35b,
    };
    let registry = ChannelRegistry::default();
    let node = NodeId::from("mouse-node".to_owned());
    let (retired_raw, _) = ScriptedRawHidChannel::with_responder(|_| None);
    let retired_channel = scripted_channel(retired_raw).await;
    registry.replace_node(node.clone(), [route.clone()], retired_channel);
    let retired = registry
        .lookup(&route)
        .expect("the capture publication should be current");

    let (replacement_raw, _) = ScriptedRawHidChannel::with_responder(|_| None);
    let replacement = scripted_channel(replacement_raw).await;
    registry.replace_node(node, [route], replacement);

    // These are the two monitor branches that can become ready together. The
    // explicit shutdown branch re-checks the publication, so both preserve the
    // typed replacement teardown rather than restoring through `retired`.
    assert!(matches!(
        stop_for_current_publication(&registry, &retired),
        CaptureStop::ChannelChanged
    ));
    assert!(matches!(
        wait_for_channel_change(&registry, &retired).await,
        CaptureStop::ChannelChanged
    ));
}

/// Inventory retires a reported channel on its next pass, so the restore waits
/// for the replacement instead of timing out against the silent channel
/// (#2020).
#[tokio::test]
async fn a_dead_channel_stop_reports_the_channel_and_restores_on_the_replacement() {
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb35b,
    };
    let registry = ChannelRegistry::default();
    let node = NodeId::from("mouse-node".to_owned());
    let (raw, handle) = ScriptedRawHidChannel::with_responder(|_| None);
    let channel = scripted_channel(raw).await;
    let pending = diverted_gesture(&route, &channel);
    registry.replace_node(node.clone(), [route.clone()], channel);
    let dead = registry
        .lookup(&route)
        .expect("the capture publication should be current");

    let stop = stop_for_dead_channel(&registry, &dead);
    assert!(
        matches!(stop, CaptureStop::ChannelChanged),
        "an accepted report hands the restore to the replacement"
    );
    assert!(registry.take_dead_reports().contains(dead.channel()));
    let pending = match restore_after_stop(stop, Some(pending), &registry).await {
        CaptureSessionOutcome::RestorePending(pending) => pending,
        CaptureSessionOutcome::Restored => panic!("the restore is owed to the replacement"),
    };
    assert!(
        handle.written_reports().is_empty(),
        "no restore write goes to the reported channel"
    );

    let (replacement_raw, replacement_handle) =
        ScriptedRawHidChannel::with_responder(|request| Some(request.to_vec()));
    registry.replace_node(node, [route], scripted_channel(replacement_raw).await);
    assert!(matches!(
        pending.retry(&registry).await,
        CaptureSessionOutcome::Restored
    ));
    assert_eq!(replacement_handle.written_reports().len(), 1);
}

/// A receiver's channel carries every paired slot, so its report is ignored.
#[tokio::test]
async fn a_dead_receiver_slot_stop_restores_through_the_receiver() {
    let route = DeviceRoute::Bolt {
        receiver_uid: "receiver-a".into(),
        slot: 1,
    };
    let registry = ChannelRegistry::default();
    let (raw, _) = ScriptedRawHidChannel::with_responder(|_| None);
    registry.replace_node(
        NodeId::from("receiver-node".to_owned()),
        [route.clone()],
        scripted_channel(raw).await,
    );
    let slot = registry
        .lookup(&route)
        .expect("the capture publication should be current");

    assert!(matches!(
        stop_for_dead_channel(&registry, &slot),
        CaptureStop::Shutdown
    ));
    assert!(registry.take_dead_reports().is_empty());
}

pub(super) fn thumbwheel_device(
    status: [u8; 2],
) -> (ScriptedRawHidChannel, crate::replay::ReplayChannelHandle) {
    ScriptedRawHidChannel::with_dynamic_responder(thumbwheel_responder(status, true))
}

fn thumbwheel_responder(
    status: [u8; 2],
    answers_info: bool,
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) => {
                if u16::from_be_bytes([request[4], request[5]])
                    == hidpp::feature::thumbwheel::ThumbwheelFeature::ID
                {
                    response[4] = 3;
                }
            }
            (3, 0) if !answers_info => return Some(feature_error(request, 0x02)),
            // getThumbwheelInfo: native 20, diverted 120, default_dir 1.
            (3, 0) => response[4..9].copy_from_slice(&[0, 20, 0, 120, 1]),
            (3, 1) => response[4..6].copy_from_slice(&status),
            (3, 2) => return Some(request.to_vec()),
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    }
}

fn reporting_writes(handle: &crate::replay::ReplayChannelHandle) -> Vec<[u8; 2]> {
    handle
        .written_reports()
        .into_iter()
        .filter(|report| report[2] == 3 && report[3] >> 4 == 2)
        .map(|report| [report[4], report[5]])
        .collect()
}

fn thumbwheel_spec() -> CaptureSpec {
    CaptureSpec {
        capture_thumbwheel: true,
        ..CaptureSpec::default()
    }
}

#[tokio::test]
async fn a_failed_thumbwheel_wake_write_ends_capture() {
    use std::sync::atomic::{AtomicBool, Ordering};
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        let responder = thumbwheel_responder([0, 0], true);
        let diverted = AtomicBool::new(false);
        let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
            if request[2] == 3 && request[3] >> 4 == 2 && diverted.swap(true, Ordering::SeqCst) {
                return Some(feature_error(request, 0x02));
            }
            responder(request)
        });
        let channel = scripted_channel(raw).await;
        let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
            .await
            .unwrap();
        let mut armed = ArmedControls::default();
        arm_controls_into(&device, &channel, 0xff, &thumbwheel_spec(), &mut armed)
            .await
            .unwrap();
        std::assert_matches!(armed.rearm(std::future::pending()).await, Err(_));
        assert_eq!(reporting_writes(&handle).len(), 2);
    })
    .await
    .expect("timed out checking capture after a refused thumb wheel wake write");
}

async fn arm_then_restore_thumbwheel(status: [u8; 2]) -> Vec<[u8; 2]> {
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb034,
    };
    let (raw, handle) = thumbwheel_device(status);
    let channel = scripted_channel(raw).await;
    let registry = ChannelRegistry::default();
    registry.replace_node(
        NodeId::from("mouse-node".to_owned()),
        [route.clone()],
        channel.clone(),
    );
    let shared = SharedChannel::new(channel.clone(), route);
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &thumbwheel_spec(), &mut armed)
        .await
        .unwrap();
    let pending = armed
        .into_pending(&shared)
        .expect("a diverted thumb wheel must be owed a restore");
    assert!(matches!(
        pending.allow_current_channel().retry(&registry).await,
        CaptureSessionOutcome::Restored
    ));
    reporting_writes(&handle)
}

#[tokio::test]
async fn thumbwheel_restore_keeps_the_native_inversion_found_before_capture() {
    // Native + inverted before capture: divert (default_dir 1 → no sign flip),
    // then hand back native reporting with the user's inversion intact.
    assert_eq!(
        arm_then_restore_thumbwheel([0x00, 0x01]).await,
        vec![[0x01, 0x00], [0x00, 0x01]]
    );
    assert_eq!(
        arm_then_restore_thumbwheel([0x00, 0x00]).await,
        vec![[0x01, 0x00], [0x00, 0x00]]
    );
    assert_eq!(
        arm_then_restore_thumbwheel([0x02, 0x01]).await,
        vec![[0x01, 0x00], [0x00, 0x00]],
        "an unreadable mode restores native reporting with the default sign"
    );
}

#[tokio::test]
async fn thumbwheel_found_diverted_is_handed_back_diverted() {
    // Diverted before capture, e.g. by another HID++ client: teardown returns
    // that mode and that sign rather than switching the wheel to native.
    assert_eq!(
        arm_then_restore_thumbwheel([0x01, 0x01]).await,
        vec![[0x01, 0x00], [0x01, 0x01]]
    );
    assert_eq!(
        arm_then_restore_thumbwheel([0x01, 0x00]).await,
        vec![[0x01, 0x00], [0x01, 0x00]]
    );
}

/// Without `getThumbwheelInfo` the wheel's diverted reports have no known sign
/// or scale.
#[tokio::test]
async fn a_thumbwheel_refusing_its_info_read_is_left_native() {
    let (raw, handle) =
        ScriptedRawHidChannel::with_dynamic_responder(thumbwheel_responder([0x00, 0x00], false));
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &thumbwheel_spec(), &mut armed)
        .await
        .unwrap();
    assert!(armed.thumb.is_none(), "the wheel must not be owned");
    assert_eq!(reporting_writes(&handle), Vec::<[u8; 2]>::new());
}

fn is_thumbwheel_info_read(report: &[u8]) -> bool {
    report[2] == 3 && report[3] >> 4 == 0
}

/// The session retries instead of diverting the wheel blind.
#[tokio::test]
async fn a_transport_failure_reading_thumbwheel_info_fails_arming_before_any_divert() {
    let (raw, handle) = ScriptedRawHidChannel::with_failing_writes(
        thumbwheel_responder([0x00, 0x00], true),
        is_thumbwheel_info_read,
    );
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &thumbwheel_spec(), &mut armed)
        .await
        .unwrap_err();
    assert!(armed.thumb.is_none(), "the wheel must not be owned");
    assert_eq!(reporting_writes(&handle), Vec::<[u8; 2]>::new());
}

/// A wake that mutes the captured buttons but cannot start the spy leaves them
/// dead.
#[tokio::test]
async fn host_rearm_reports_a_spy_that_did_not_start() {
    const ONBOARD: u8 = 9;
    const SPY: u8 = 10;
    const START_SPY: u8 = 1;
    let spy_fails = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder({
        let spy_fails = Arc::clone(&spy_fails);
        move |request| {
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(&request[..4]);
            response[0] = 0x11;
            match (request[2], request[3] >> 4) {
                (0, 1) => response[4] = 4,
                (0, 0) => {
                    response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                        0x8100 => ONBOARD,
                        0x8110 => SPY,
                        _ => 0,
                    };
                }
                (SPY, START_SPY) if spy_fails.load(std::sync::atomic::Ordering::Relaxed) => {
                    response[2] = 0xff;
                    response[3] = SPY;
                    response[4] = request[3];
                    response[5] = 2;
                }
                (ONBOARD | SPY, _) => {}
                _ => panic!("unexpected capture request: {request:02x?}"),
            }
            Some(response)
        }
    });
    let channel = scripted_channel(raw).await;
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let spec = CaptureSpec {
        onboard: Some(OnboardTarget::Host(HostMode {
            slots: vec![(ButtonId::G9, SlotRoute::Captured)],
            report_rate: None,
        })),
        ..CaptureSpec::default()
    };
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &spec, &mut armed)
        .await
        .unwrap();

    armed
        .rearm(std::future::pending())
        .await
        .expect("rearm succeeds");
    spy_fails.store(true, std::sync::atomic::Ordering::Relaxed);
    std::assert_matches!(armed.rearm(std::future::pending()).await, Err(_));
}

/// The agent then writes the saved DPI that leaving onboard mode may have
/// replaced.
#[tokio::test]
async fn a_host_mode_session_reports_entering_host_mode() {
    const ONBOARD: u8 = 9;
    const SPY: u8 = 10;
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) => {
                response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                    0x8100 => ONBOARD,
                    0x8110 => SPY,
                    _ => 0,
                };
            }
            (ONBOARD | SPY, _) => {}
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    });
    let channel = scripted_channel(raw).await;
    let (sink, mut inputs) = mpsc::unbounded_channel();
    let (shutdown, shutdown_rx) = oneshot::channel();
    let session = tokio::spawn(async move {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc539,
        };
        let registry = ChannelRegistry::default();
        registry.replace_node(
            NodeId::from("mouse-node".to_owned()),
            [route.clone()],
            channel,
        );
        let (_signal, device_io) = crate::device_io_channel();
        let spec = CaptureSpec {
            onboard: Some(OnboardTarget::Host(HostMode {
                slots: vec![(ButtonId::G9, SlotRoute::Captured)],
                report_rate: None,
            })),
            ..CaptureSpec::default()
        };
        let host = CaptureHost {
            sink,
            shutdown: shutdown_rx,
            channel_slot: Arc::new(std::sync::RwLock::new(None)),
            registry: &registry,
            device_io,
        };
        run_capture_session(route, spec, host).await
    });

    let input = tokio::time::timeout(std::time::Duration::from_secs(2), inputs.recv())
        .await
        .expect("the session reports in time")
        .expect("the session is running");
    assert_eq!(input, CapturedInput::HostModeEntered);
    shutdown.send(CaptureSessionStop::Shutdown).unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), session)
        .await
        .expect("the session stops")
        .expect("the session task does not panic");
    assert!(matches!(outcome, Ok(CaptureSessionOutcome::Restored)));
}

/// `(feature index, function, first payload bytes)`.
type SeenRequest = (u8, u8, Vec<u8>);

const ONBOARD: u8 = 9;
const SPY: u8 = 10;
const MODE_ONBOARD: u8 = 1;
const MODE_HOST: u8 = 2;
const GET_MAPPING_SEEN: (u8, u8) = (SPY, 3);
const SET_MAPPING_SEEN: (u8, u8) = (SPY, 4);
const SET_MODE_SEEN: (u8, u8) = (ONBOARD, 1);
const SET_PROFILE_SEEN: (u8, u8) = (ONBOARD, 3);

#[derive(Clone, Copy, PartialEq)]
enum Fault {
    None,
    SetMapping,
    ButtonCount,
    GetMapping,
    GetMode,
}

/// Like the G502 X, it keeps its mapping across mode changes and refuses a
/// mapping write outside host mode.
struct ScriptedMouse {
    mode: u8,
    mapping: Vec<u8>,
    fault: Fault,
    seen: Vec<SeenRequest>,
}

impl ScriptedMouse {
    fn answer(&mut self, request: &[u8]) -> Vec<u8> {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        let function = request[3] >> 4;
        let call = (request[2], function);
        if call == SET_MAPPING_SEEN {
            let slots = self.mapping.len();
            self.seen
                .push((SPY, function, request[4..4 + slots].to_vec()));
            if self.fault == Fault::SetMapping || self.mode != MODE_HOST {
                return feature_error(request, 2);
            }
            self.mapping.copy_from_slice(&request[4..4 + slots]);
            return response;
        }
        if call == GET_MAPPING_SEEN {
            self.seen.push((SPY, function, Vec::new()));
        }
        if call == SET_MODE_SEEN || call == SET_PROFILE_SEEN {
            self.seen.push((ONBOARD, function, request[4..7].to_vec()));
        }
        match call {
            (0, 1) => response[4] = 4,
            (0, 0) => {
                response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                    0x8100 => ONBOARD,
                    0x8110 => SPY,
                    _ => 0,
                };
            }
            (ONBOARD, 2) if self.fault == Fault::GetMode => return feature_error(request, 2),
            (ONBOARD, 2) => response[4] = self.mode,
            SET_MODE_SEEN => self.mode = request[4],
            (SPY, 0) if self.fault == Fault::ButtonCount => return feature_error(request, 2),
            (SPY, 0) => response[4] = u8::try_from(self.mapping.len()).unwrap(),
            GET_MAPPING_SEEN if self.fault == Fault::GetMapping => {
                return feature_error(request, 2);
            }
            GET_MAPPING_SEEN => response[4..4 + self.mapping.len()].copy_from_slice(&self.mapping),
            (ONBOARD | SPY, _) => {}
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        response
    }

    fn take_seen(&mut self) -> Vec<((u8, u8), Vec<u8>)> {
        self.seen
            .drain(..)
            .map(|(feature, function, payload)| ((feature, function), payload))
            .collect()
    }
}

async fn scripted_mouse(
    mode: u8,
    mapping: &[u8],
    fault: Fault,
) -> (Arc<HidppChannel>, Arc<Mutex<ScriptedMouse>>) {
    let mouse = Arc::new(Mutex::new(ScriptedMouse {
        mode,
        mapping: mapping.to_vec(),
        fault,
        seen: Vec::new(),
    }));
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder({
        let mouse = Arc::clone(&mouse);
        move |request| Some(mouse.lock().unwrap().answer(request))
    });
    (scripted_channel(raw).await, mouse)
}

fn three_slot_host_spec() -> CaptureSpec {
    CaptureSpec {
        onboard: Some(OnboardTarget::Host(HostMode {
            slots: vec![
                (ButtonId::LeftClick, SlotRoute::Native),
                (ButtonId::Back, SlotRoute::Captured),
                (ButtonId::G9, SlotRoute::Captured),
            ],
            report_rate: None,
        })),
        ..CaptureSpec::default()
    }
}

fn profile_spec() -> CaptureSpec {
    CaptureSpec {
        onboard: Some(OnboardTarget::Profile(ProfileIndex::new(1).unwrap())),
        ..CaptureSpec::default()
    }
}

async fn arm(channel: &Arc<HidppChannel>, spec: &CaptureSpec) -> ArmedControls {
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, channel, 0xff, spec, &mut armed)
        .await
        .unwrap();
    armed
}

/// The G903's shipped table (#2178): an identity write would switch on slots
/// the mouse had off. It is longer than the three slots the host spec names,
/// so the whole table has to come from the mouse.
const FOUND: [u8; 5] = [1, 2, 3, 0, 0];

/// A table neither that spec's slots nor an identity write can produce, for
/// the tests where `FOUND` could be mistaken for one.
const SPARSE: [u8; 5] = [1, 0, 3, 0, 5];

#[tokio::test]
async fn leaving_host_mode_writes_back_the_mapping_it_found() {
    let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &FOUND, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    assert_eq!(
        mouse.lock().unwrap().take_seen(),
        [
            (GET_MAPPING_SEEN, vec![]),
            (SET_MODE_SEEN, vec![MODE_HOST, 0, 0]),
            (SET_MAPPING_SEEN, vec![1, 0, 0, 0, 0]),
        ]
    );

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);

    let mut mouse = mouse.lock().unwrap();
    assert_eq!(
        mouse.take_seen(),
        [
            (SET_MAPPING_SEEN, FOUND.to_vec()),
            (SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0]),
        ]
    );
    assert_eq!(mouse.mapping, FOUND);
}

/// A mouse already in host mode holds our leftovers or another program's table,
/// which is not its mapping. The restore still completes, or it would stay owed
/// forever.
#[tokio::test]
async fn arming_from_host_mode_reads_no_mapping_and_exit_writes_none() {
    let (channel, mouse) = scripted_mouse(MODE_HOST, &[1, 0, 0, 0, 5], Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    assert!(
        mouse
            .lock()
            .unwrap()
            .take_seen()
            .iter()
            .all(|(call, _)| *call != GET_MAPPING_SEEN)
    );

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);

    assert_eq!(
        mouse.lock().unwrap().take_seen(),
        [(SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0])]
    );
}

/// A wake that left host mode on finds this session's own table.
#[tokio::test]
async fn rearm_in_host_mode_keeps_the_original_baseline() {
    let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &SPARSE, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    mouse.lock().unwrap().take_seen();

    armed
        .rearm(std::future::pending())
        .await
        .expect("rearm succeeds");
    assert!(
        mouse
            .lock()
            .unwrap()
            .take_seen()
            .iter()
            .all(|(call, _)| *call != GET_MAPPING_SEEN)
    );

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);
    assert_eq!(mouse.lock().unwrap().mapping, SPARSE);
}

/// A mouse that power-cycled is onboard again, and the table it woke with is
/// the truth now.
#[tokio::test]
async fn rearm_after_a_power_cycle_takes_the_fresh_mapping() {
    let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &FOUND, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    {
        let mut mouse = mouse.lock().unwrap();
        mouse.mode = MODE_ONBOARD;
        mouse.mapping = vec![1, 2, 0, 0, 7];
    }

    armed
        .rearm(std::future::pending())
        .await
        .expect("rearm succeeds");

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);
    assert_eq!(mouse.lock().unwrap().mapping, [1, 2, 0, 0, 7]);
}

/// The mouse keeps host mode's table after returning onboard, so finding the
/// mouse onboard proves no power cycle. Adopting that table would write the
/// muted slots back on every later exit.
#[tokio::test]
async fn rearm_finding_our_own_table_onboard_keeps_the_original_baseline() {
    let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &SPARSE, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    mouse.lock().unwrap().mode = MODE_ONBOARD;

    armed
        .rearm(std::future::pending())
        .await
        .expect("rearm succeeds");

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);
    assert_eq!(mouse.lock().unwrap().mapping, SPARSE);
}

/// The first session has nothing better to believe, and its own table is
/// still no baseline: a stale mouse stays stale instead of getting worse.
#[tokio::test]
async fn first_arm_finding_our_own_table_onboard_holds_no_baseline() {
    let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &[1, 0, 0, 0, 0], Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    mouse.lock().unwrap().take_seen();

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);

    assert_eq!(
        mouse.lock().unwrap().take_seen(),
        [(SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0])]
    );
}

#[tokio::test]
async fn a_failed_reread_after_a_power_cycle_keeps_the_held_baseline() {
    let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &SPARSE, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    {
        let mut mouse = mouse.lock().unwrap();
        mouse.mode = MODE_ONBOARD;
        mouse.mapping = vec![1, 2, 0, 0, 7];
        mouse.fault = Fault::GetMapping;
    }

    armed
        .rearm(std::future::pending())
        .await
        .expect("rearm succeeds");

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);
    assert_eq!(mouse.lock().unwrap().mapping, SPARSE);
}

/// The order of the two sessions themselves belongs to the agent's manager.
#[tokio::test]
async fn a_profile_after_a_restored_host_session_finds_the_mouse_onboard() {
    let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &SPARSE, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    mouse.lock().unwrap().take_seen();

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);
    arm(&channel, &profile_spec()).await;

    assert_eq!(
        mouse.lock().unwrap().take_seen(),
        [
            (SET_MAPPING_SEEN, SPARSE.to_vec()),
            (SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0]),
            (SET_PROFILE_SEEN, vec![0, 1, 0]),
        ]
    );
}

/// A mapping that cannot be read costs the restore, never the session.
#[tokio::test]
async fn a_failed_baseline_read_still_arms() {
    for fault in [Fault::ButtonCount, Fault::GetMapping, Fault::GetMode] {
        let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &FOUND, fault).await;
        let armed = arm(&channel, &three_slot_host_spec()).await;
        assert_eq!(mouse.lock().unwrap().mode, MODE_HOST);
        assert_eq!(mouse.lock().unwrap().mapping, [1, 0, 0, 0, 0]);
        mouse.lock().unwrap().take_seen();

        let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
        assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);

        assert_eq!(
            mouse.lock().unwrap().take_seen(),
            [(SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0])]
        );
    }
}

/// Arming that fails after muting the mouse rolls back with the mapping it
/// read, so the baseline has to be held before the first write.
#[tokio::test]
async fn a_failed_host_mapping_write_keeps_the_baseline_for_rollback() {
    let (channel, _) = scripted_mouse(MODE_ONBOARD, &SPARSE, Fault::SetMapping).await;
    let device = Device::new(channel.clone(), DeviceIndex::DIRECT)
        .await
        .unwrap();
    let mut armed = ArmedControls::default();
    arm_controls_into(&device, &channel, 0xff, &three_slot_host_spec(), &mut armed)
        .await
        .unwrap_err();
    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();

    let (reachable, mouse) = scripted_mouse(MODE_HOST, &[0; 5], Fault::None).await;
    assert!(restore.restore_on(&reachable, DeviceIndex::DIRECT).await);
    assert_eq!(mouse.lock().unwrap().mapping, SPARSE);
}

/// The retry finds the mouse onboard and writes nothing, so that mapping stays
/// stale until a power cycle.
#[tokio::test]
async fn a_failed_mapping_restore_still_leaves_host_mode() {
    let (channel, _) = scripted_mouse(MODE_ONBOARD, &SPARSE, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();

    let (failing, mouse) = scripted_mouse(MODE_HOST, &[0; 5], Fault::SetMapping).await;
    assert!(!restore.restore_on(&failing, DeviceIndex::DIRECT).await);
    assert_eq!(
        mouse.lock().unwrap().take_seen(),
        [
            (SET_MAPPING_SEEN, SPARSE.to_vec()),
            (SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0]),
        ]
    );

    assert!(restore.restore_on(&failing, DeviceIndex::DIRECT).await);
    assert!(mouse.lock().unwrap().take_seen().is_empty());
}

/// A session's own restore finishes before its successor arms, so a profile
/// target that finds host mode has no mapping to put back.
#[tokio::test]
async fn a_profile_target_finding_host_mode_writes_no_mapping() {
    let (channel, mouse) = scripted_mouse(MODE_HOST, &[1, 0, 0], Fault::None).await;
    arm(&channel, &profile_spec()).await;

    assert_eq!(
        mouse.lock().unwrap().take_seen(),
        [
            (SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0]),
            (SET_PROFILE_SEEN, vec![0, 1, 0]),
        ]
    );
}

/// Host mode that never took leaves the mouse onboard, where the mapping write
/// errors: the restore must complete instead of staying owed.
#[tokio::test]
async fn restoring_an_onboard_mouse_writes_no_mapping_and_succeeds() {
    let (channel, _) = scripted_mouse(MODE_ONBOARD, &FOUND, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();

    let (onboard, mouse) = scripted_mouse(MODE_ONBOARD, &FOUND, Fault::None).await;
    assert!(restore.restore_on(&onboard, DeviceIndex::DIRECT).await);
    assert!(mouse.lock().unwrap().take_seen().is_empty());
}

/// A mode read that fails says nothing about the mode.
#[tokio::test]
async fn a_failed_mode_read_still_restores_the_mapping_and_the_mode() {
    let (channel, _) = scripted_mouse(MODE_ONBOARD, &SPARSE, Fault::None).await;
    let armed = arm(&channel, &three_slot_host_spec()).await;
    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();

    let (unreadable, mouse) = scripted_mouse(MODE_HOST, &[0; 5], Fault::GetMode).await;
    assert!(restore.restore_on(&unreadable, DeviceIndex::DIRECT).await);

    assert_eq!(
        mouse.lock().unwrap().take_seen(),
        [
            (SET_MAPPING_SEEN, SPARSE.to_vec()),
            (SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0]),
        ]
    );
}

/// An empty mapping pads to sixteen zeros and would mute every slot.
#[tokio::test]
async fn zero_slots_write_no_mapping() {
    let (channel, mouse) = scripted_mouse(MODE_ONBOARD, &[], Fault::None).await;
    let spec = CaptureSpec {
        onboard: Some(OnboardTarget::Host(HostMode {
            slots: Vec::new(),
            report_rate: None,
        })),
        ..CaptureSpec::default()
    };
    let armed = arm(&channel, &spec).await;
    mouse.lock().unwrap().take_seen();

    let restore = armed.onboard.as_ref().unwrap().restore().unwrap();
    assert!(restore.restore_on(&channel, DeviceIndex::DIRECT).await);
    assert_eq!(
        mouse.lock().unwrap().take_seen(),
        [(SET_MODE_SEEN, vec![MODE_ONBOARD, 0, 0])]
    );
}

/// A mouse whose layout nobody has dumped still enters host mode, so the host
/// can set its DPI.
#[tokio::test]
async fn host_mode_without_a_layout_skips_the_spy() {
    const ONBOARD: u8 = 9;
    const SET_MODE: u8 = 1;
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) => {
                response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                    0x8100 => ONBOARD,
                    _ => 0,
                };
            }
            (ONBOARD, _) => {}
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    });
    let channel = scripted_channel(raw).await;
    let (sink, mut inputs) = mpsc::unbounded_channel();
    let (shutdown, shutdown_rx) = oneshot::channel();
    let session = tokio::spawn(async move {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc539,
        };
        let registry = ChannelRegistry::default();
        registry.replace_node(
            NodeId::from("mouse-node".to_owned()),
            [route.clone()],
            channel,
        );
        let (_signal, device_io) = crate::device_io_channel();
        let spec = CaptureSpec {
            onboard: Some(OnboardTarget::Host(HostMode {
                slots: Vec::new(),
                report_rate: None,
            })),
            ..CaptureSpec::default()
        };
        let host = CaptureHost {
            sink,
            shutdown: shutdown_rx,
            channel_slot: Arc::new(std::sync::RwLock::new(None)),
            registry: &registry,
            device_io,
        };
        run_capture_session(route, spec, host).await
    });

    let input = tokio::time::timeout(std::time::Duration::from_secs(2), inputs.recv())
        .await
        .expect("the session reports in time")
        .expect("the session is running");
    assert_eq!(input, CapturedInput::HostModeEntered);
    shutdown.send(CaptureSessionStop::Shutdown).unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(2), session)
        .await
        .expect("the session stops")
        .expect("the session task does not panic");
    assert!(matches!(outcome, Ok(CaptureSessionOutcome::Restored)));
    let modes: Vec<u8> = handle
        .written_reports()
        .into_iter()
        .filter(|report| report[2] == ONBOARD && report[3] >> 4 == SET_MODE)
        .map(|report| report[4])
        .collect();
    assert_eq!(modes, [2, 1], "host mode on arming, onboard mode on stop");
}
