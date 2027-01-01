//! Arming hands back a wheel that it does not divert and that an earlier
//! session left diverted.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use hidpp::feature::CreatableFeature as _;
use hidpp::feature::gestures2::{Gestures2Feature, THUMBWHEEL_GESTURE_ID};
use hidpp::feature::hires_wheel::HiResWheelFeature;
use hidpp::feature::thumbwheel::ThumbwheelFeature;

use super::*;

const THUMB: u8 = 0x31;
const GESTURES: u8 = 0x32;
const MAIN: u8 = 0x33;

const DIVERTED: u8 = 0x01;
const HIGH_RES: u8 = 0x02;

/// What the mouse's wheels report through, as last written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Wheels {
    /// `0x2150` mode and sign.
    thumb: [u8; 2],
    /// `0x2121` mode.
    main: u8,
}

const NATIVE: Wheels = Wheels {
    thumb: [0, 0],
    main: 0,
};
const LEFT_DIVERTED: Wheels = Wheels {
    thumb: [DIVERTED, 1],
    main: DIVERTED | HIGH_RES,
};

struct Mouse {
    wheels: Wheels,
    writes: usize,
    /// Its thumb wheel is gesture 46 of `0x6501`, not `0x2150`.
    gesture46: bool,
    silent: bool,
}

impl Mouse {
    fn answer(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(&request[..4]);
        response[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) => {
                response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                    ThumbwheelFeature::ID if !self.gesture46 => THUMB,
                    Gestures2Feature::ID if self.gesture46 => GESTURES,
                    HiResWheelFeature::ID => MAIN,
                    _ => 0,
                };
            }
            _ if self.silent => return None,
            (THUMB, 0) => response[4..9].copy_from_slice(&[0, 20, 0, 120, 1]),
            (THUMB, 1) => response[4..6].copy_from_slice(&self.wheels.thumb),
            (THUMB, 2) => {
                self.wheels.thumb.copy_from_slice(&request[4..6]);
                self.writes += 1;
            }
            // Entry 0 is gesture 46, enabled and divertable.
            (GESTURES, 0) => response[4..6].copy_from_slice(&[0x83, THUMBWHEEL_GESTURE_ID]),
            (GESTURES, 3) => response[4] = self.wheels.thumb[0],
            (GESTURES, 4) => {
                self.wheels.thumb = [request[7], 0];
                self.writes += 1;
                return Some(request.to_vec());
            }
            (MAIN, 0) => response[4] = 8,
            (MAIN, 1) => response[4] = self.wheels.main,
            (MAIN, 2) => {
                self.wheels.main = request[4];
                self.writes += 1;
                response[4..7].copy_from_slice(&request[4..7]);
            }
            _ => panic!("unexpected capture request: {request:02x?}"),
        }
        Some(response)
    }
}

/// Arms `spec` the way a session does. Returns the wheels then, and the number
/// of writes it took.
async fn arm(mouse: Mouse, spec: CaptureSpec) -> (Wheels, usize) {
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
    (mouse.wheels, mouse.writes)
}

fn mouse(wheels: Wheels, gesture46: bool) -> Mouse {
    Mouse {
        wheels,
        writes: 0,
        gesture46,
        silent: false,
    }
}

fn releasing() -> CaptureSpec {
    CaptureSpec {
        release_leaks: true,
        ..CaptureSpec::default()
    }
}

/// The mouse slept through an update while an app that uses its wheels was in
/// front, and wakes up in one that does not.
#[tokio::test]
async fn arming_hands_back_the_wheels_it_does_not_divert() {
    for gesture46 in [false, true] {
        assert_eq!(
            arm(mouse(LEFT_DIVERTED, gesture46), releasing()).await,
            (NATIVE, 2),
            "gesture46: {gesture46}"
        );
    }
}

#[tokio::test]
async fn arming_does_not_write_a_native_wheel() {
    let inverted = Wheels {
        thumb: [0, 1],
        main: HIGH_RES,
    };
    assert_eq!(
        arm(mouse(inverted, false), releasing()).await,
        (inverted, 0)
    );
}

#[tokio::test]
async fn arming_releases_only_the_wheel_it_does_not_divert() {
    let thumbwheel = CaptureSpec {
        capture_thumbwheel: true,
        ..releasing()
    };
    let (wheels, _) = arm(mouse(LEFT_DIVERTED, false), thumbwheel).await;
    assert_eq!((wheels.thumb[0], wheels.main), (DIVERTED, 0));

    let main = CaptureSpec {
        divert_main_wheel: Some(MainWheelDivert::default()),
        ..releasing()
    };
    let (wheels, _) = arm(mouse(LEFT_DIVERTED, false), main).await;
    assert_eq!((wheels.thumb[0], wheels.main & DIVERTED), (0, DIVERTED));
}

/// Waits one request timeout out for real.
#[tokio::test]
async fn a_silent_wheel_ends_the_release_at_the_first_timeout() {
    let silent = Mouse {
        silent: true,
        ..mouse(LEFT_DIVERTED, false)
    };
    assert_eq!(arm(silent, releasing()).await, (LEFT_DIVERTED, 0));
}
