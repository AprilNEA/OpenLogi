//! Arming hands back a thumb wheel that it does not divert and that an earlier
//! session left diverted.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hidpp::feature::CreatableFeature as _;
use hidpp::feature::gestures2::{Gestures2Feature, THUMBWHEEL_GESTURE_ID};
use hidpp::feature::thumbwheel::ThumbwheelFeature;
use openlogi_fixture::RequestMatch;

use super::*;
use crate::replay::ReplayWriteBarrier;

const THUMB: u8 = 0x31;
const GESTURES: u8 = 0x32;
const DIVERTED: u8 = 0x01;
const INVERTED: u8 = 0x01;
/// The HID++ 2.0 error `InvalidArgument`.
const INVALID_ARGUMENT: u8 = 0x02;

/// The feature the mouse exposes its thumb wheel through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WheelFeature {
    Thumbwheel,
    Gesture46,
}

/// As last written. Gesture 46 has no sign.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Reporting {
    mode: u8,
    sign: u8,
}

const NATIVE: Reporting = Reporting { mode: 0, sign: 0 };
const LEFT_DIVERTED: Reporting = Reporting {
    mode: DIVERTED,
    sign: INVERTED,
};

#[derive(Clone, Copy)]
enum StatusRead {
    Answered,
    Refused,
    Silent,
}

struct Mouse {
    feature: WheelFeature,
    wheel: Reporting,
    status_read: StatusRead,
    writes: usize,
}

impl Mouse {
    fn new(feature: WheelFeature, wheel: Reporting) -> Self {
        Self {
            feature,
            wheel,
            status_read: StatusRead::Answered,
            writes: 0,
        }
    }

    fn answer(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) => {
                let id = u16::from_be_bytes([request[4], request[5]]);
                response[4] = match self.feature {
                    WheelFeature::Thumbwheel if id == ThumbwheelFeature::ID => THUMB,
                    WheelFeature::Gesture46 if id == Gestures2Feature::ID => GESTURES,
                    _ => 0,
                };
            }
            // 20 native and 120 diverted steps per revolution.
            (THUMB, 0) => response[4..9].copy_from_slice(&[0, 20, 0, 120, 1]),
            (THUMB, 1) | (GESTURES, 3) => match self.status_read {
                StatusRead::Answered => {
                    response[4..6].copy_from_slice(&[self.wheel.mode, self.wheel.sign]);
                }
                StatusRead::Refused => {
                    response[2..6].copy_from_slice(&[
                        0xff,
                        request[2],
                        request[3],
                        INVALID_ARGUMENT,
                    ]);
                }
                StatusRead::Silent => return None,
            },
            (THUMB, 2) => {
                self.wheel = Reporting {
                    mode: request[4],
                    sign: request[5],
                };
                self.writes += 1;
            }
            // Entry 0 is gesture 46, enabled and divertable.
            (GESTURES, 0) => response[4..6].copy_from_slice(&[0x83, THUMBWHEEL_GESTURE_ID]),
            (GESTURES, 4) => {
                self.wheel = Reporting {
                    mode: request[7],
                    sign: 0,
                };
                self.writes += 1;
            }
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    }
}

/// Arms `spec` the way a session does. Returns the wheel then, and the number of
/// writes it took.
async fn arm(mouse: Mouse, spec: CaptureSpec) -> (Reporting, usize) {
    let mouse = Arc::new(Mutex::new(mouse));
    let device = Arc::clone(&mouse);
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        device.lock().unwrap().answer(request)
    });
    tokio::time::timeout(
        hidpp::channel::SEND_RESPONSE_TIMEOUT + Duration::from_secs(2),
        async {
            let shared = SharedChannel::new(scripted_channel(raw).await, TEST_ROUTE);
            let (_stop, mut shutdown) = oneshot::channel();
            arm_controls(&shared, &spec, &ChannelRegistry::default(), &mut shutdown)
                .await
                .unwrap_or_else(|failure| panic!("arming failed: {failure:?}"));
        },
    )
    .await
    .expect("a wheel that does not answer may cost arming one timeout");
    let mouse = mouse.lock().unwrap();
    (mouse.wheel, mouse.writes)
}

fn releasing() -> CaptureSpec {
    CaptureSpec {
        release_leaks: true,
        ..CaptureSpec::default()
    }
}

/// A published mouse whose thumb wheel was left diverted. The host accepts the
/// write that releases it and holds its completion.
pub(super) async fn stalled_release(
    feature: WheelFeature,
) -> (ChannelRegistry, ReplayWriteBarrier) {
    let mouse = Mutex::new(Mouse::new(feature, LEFT_DIVERTED));
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        mouse.lock().unwrap().answer(request)
    });
    let native = match feature {
        WheelFeature::Thumbwheel => handle
            .hold_next_write_completion(RequestMatch::Hidpp20, &[0x10, 0xff, THUMB, 0x20, 0, 0, 0]),
        WheelFeature::Gesture46 => {
            let mut release = [0; 20];
            release[..8].copy_from_slice(&[0x11, 0xff, GESTURES, 0x40, 0, 1, 1, 0]);
            handle.hold_next_write_completion(RequestMatch::Hidpp20, &release)
        }
    };
    let registry = ChannelRegistry::default();
    registry.replace_node(
        NodeId::from("mouse-node".to_owned()),
        [TEST_ROUTE],
        scripted_channel(raw).await,
    );
    (registry, native)
}

/// The mouse slept through an update while an app that binds its thumb wheel was
/// in front, and wakes up in one that does not.
#[tokio::test]
async fn arming_hands_back_a_thumb_wheel_it_does_not_divert() {
    for feature in [WheelFeature::Thumbwheel, WheelFeature::Gesture46] {
        assert_eq!(
            arm(Mouse::new(feature, LEFT_DIVERTED), releasing()).await,
            (NATIVE, 1),
            "{feature:?}"
        );
    }
}

#[tokio::test]
async fn arming_does_not_write_a_native_thumb_wheel() {
    let inverted = Reporting {
        mode: 0,
        sign: INVERTED,
    };
    for feature in [WheelFeature::Thumbwheel, WheelFeature::Gesture46] {
        assert_eq!(
            arm(Mouse::new(feature, inverted), releasing()).await,
            (inverted, 0),
            "{feature:?}"
        );
    }
}

#[tokio::test]
async fn arming_leaves_the_thumb_wheel_it_diverts_to_the_session() {
    let spec = CaptureSpec {
        capture_thumbwheel: true,
        ..releasing()
    };
    let (wheel, writes) = arm(Mouse::new(WheelFeature::Thumbwheel, LEFT_DIVERTED), spec).await;
    assert_eq!((wheel.mode, writes), (DIVERTED, 1), "only the divert");
}

/// The silent wheel waits one request timeout out for real.
#[tokio::test]
async fn a_thumb_wheel_that_does_not_tell_its_reporting_is_left_alone() {
    for status_read in [StatusRead::Refused, StatusRead::Silent] {
        let mouse = Mouse {
            status_read,
            ..Mouse::new(WheelFeature::Thumbwheel, LEFT_DIVERTED)
        };
        assert_eq!(arm(mouse, releasing()).await, (LEFT_DIVERTED, 0));
    }
}
