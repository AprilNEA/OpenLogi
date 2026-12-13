//! Tests for the sidetone reads and writes over `0x8300` and `0x0604`.

use std::assert_matches;
use std::sync::{Arc, Mutex};

use super::*;
use crate::channel::route::DeviceRoute;
use crate::channel::scripted::{ScriptedRawHidChannel, feature_error, scripted_channel};

/// The `0x8300` feature index on a G535.
const SIDETONE_INDEX: u8 = 0x04;
/// HID++ 2.0 `InvalidArgument`, the G535's answer to a level above 100.
const INVALID_ARGUMENT: u8 = 0x02;

/// A G535 as measured: it echoes each write, but a read just after one
/// still answers the level before it, and anything above 100 is refused.
struct Headset {
    /// What a read answers: the level before the newest write.
    reads: u8,
    /// The level the newest accepted write set.
    level: u8,
    /// Whether the table lists `0x8300` at all.
    has_sidetone: bool,
    /// Every level written, accepted or not.
    writes: Vec<u8>,
}

impl Headset {
    fn g535(level: u8) -> Self {
        Self {
            reads: level,
            level,
            has_sidetone: true,
            writes: Vec::new(),
        }
    }

    fn respond(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
            return None;
        }
        let function = request[3] >> 4;
        let mut payload = [0u8; 16];
        match (request[2], function) {
            (0x00, 0x01) => payload[0] = 4,
            (0x00, 0x00) => {
                if self.has_sidetone && u16::from_be_bytes([request[4], request[5]]) == 0x8300 {
                    payload[0] = SIDETONE_INDEX;
                }
            }
            (SIDETONE_INDEX, 0x00) => payload[0] = self.reads,
            (SIDETONE_INDEX, 0x01) => {
                let level = request[4];
                self.writes.push(level);
                if level > 100 {
                    return Some(feature_error(request, INVALID_ARGUMENT));
                }
                self.reads = self.level;
                self.level = level;
                payload[0] = level;
            }
            _ => return None,
        }
        let mut response = vec![0u8; 20];
        response[0] = 0x11;
        response[1..4].copy_from_slice(&request[1..4]);
        response[4..].copy_from_slice(&payload);
        Some(response)
    }
}

async fn headset_channel(headset: &Arc<Mutex<Headset>>) -> SharedChannel {
    let headset = Arc::clone(headset);
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        headset.lock().expect("headset lock").respond(request)
    });
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0x0ac4,
    };
    SharedChannel::new(scripted_channel(raw).await, route)
}

fn level(raw: u8) -> SidetoneLevel {
    SidetoneLevel::try_new(raw).expect("a level in range")
}

#[tokio::test]
async fn reads_the_level_the_headset_reports() {
    let headset = Arc::new(Mutex::new(Headset::g535(40)));
    let shared = headset_channel(&headset).await;

    assert_eq!(get_sidetone_on(&shared).await.unwrap(), level(40));
    assert!(
        headset.lock().unwrap().writes.is_empty(),
        "a read writes nothing"
    );
}

#[tokio::test]
async fn a_write_returns_the_echo_not_the_stale_read() {
    let headset = Arc::new(Mutex::new(Headset::g535(0)));
    let shared = headset_channel(&headset).await;

    assert_eq!(
        set_sidetone_on(&shared, level(30)).await.unwrap(),
        level(30)
    );
    assert_eq!(
        get_sidetone_on(&shared).await.unwrap(),
        level(0),
        "the scripted G535 still reads the old level, as the hardware does"
    );
    assert_eq!(headset.lock().unwrap().writes, [30]);
}

#[tokio::test]
async fn a_headset_without_the_feature_is_unsupported() {
    let headset = Arc::new(Mutex::new(Headset {
        has_sidetone: false,
        ..Headset::g535(0)
    }));
    let shared = headset_channel(&headset).await;

    assert_matches!(
        get_sidetone_on(&shared).await,
        Err(WriteError::FeatureUnsupported {
            feature_hex: 0x8300
        })
    );
}

/// The `0x0604` feature index on a scripted headset without `0x8300`.
const HEADSET_AUDIO_INDEX: u8 = 0x05;

/// A headset with only `0x0604` at version 0: a read answers
/// `[mic_count, mic_id, level]`, and a write carries `[mic_id, level, 0]`
/// with no echo.
fn headset_audio_respond(level: &Mutex<u8>, request: &[u8]) -> Option<Vec<u8>> {
    if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
        return None;
    }
    let function = request[3] >> 4;
    let mut payload = [0u8; 16];
    match (request[2], function) {
        (0x00, 0x01) => payload[0] = 4,
        (0x00, 0x00) => {
            if u16::from_be_bytes([request[4], request[5]]) == 0x0604 {
                payload[0] = HEADSET_AUDIO_INDEX;
            }
        }
        (HEADSET_AUDIO_INDEX, 0x00) => {
            payload[0] = 1;
            payload[1] = 1;
            payload[2] = *level.lock().expect("level lock");
        }
        (HEADSET_AUDIO_INDEX, 0x01) => *level.lock().expect("level lock") = request[5],
        _ => return None,
    }
    let mut response = vec![0u8; 20];
    response[0] = 0x11;
    response[1..4].copy_from_slice(&request[1..4]);
    response[4..].copy_from_slice(&payload);
    Some(response)
}

#[tokio::test]
async fn a_headset_without_0x8300_uses_0x0604() {
    let stored = Arc::new(Mutex::new(40u8));
    let responder = Arc::clone(&stored);
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        headset_audio_respond(&responder, request)
    });
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0x0ac4,
    };
    let shared = SharedChannel::new(scripted_channel(raw).await, route);

    assert_eq!(get_sidetone_on(&shared).await.unwrap(), level(40));
    assert_eq!(
        set_sidetone_on(&shared, level(25)).await.unwrap(),
        level(25),
        "an acknowledged 0x0604 write confirms the requested level"
    );
    assert_eq!(*stored.lock().unwrap(), 25);
    assert_eq!(get_sidetone_on(&shared).await.unwrap(), level(25));
}

/// The G522's `0x0604` index and version, as its root reports them.
const G522_SIDETONE_INDEX: u8 = 0x0d;
const G522_SIDETONE_VERSION: u8 = 2;

/// A G522 as measured: `0x0604` at version 2 stores ten steps. A read answers
/// `[mic_count, mic_id, reserved, step]`; a write carries
/// `[mic_id, 0xff, step]` with no echo.
fn g522_respond(step: &Mutex<u8>, request: &[u8]) -> Option<Vec<u8>> {
    if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
        return None;
    }
    let function = request[3] >> 4;
    let mut payload = [0u8; 16];
    match (request[2], function) {
        (0x00, 0x01) => payload[..2].copy_from_slice(&[1, 1]),
        (0x00, 0x00) => {
            if u16::from_be_bytes([request[4], request[5]]) == 0x0604 {
                payload[0] = G522_SIDETONE_INDEX;
                payload[2] = G522_SIDETONE_VERSION;
            }
        }
        (G522_SIDETONE_INDEX, 0x00) => {
            payload[..4].copy_from_slice(&[1, 1, 0, *step.lock().expect("step lock")]);
        }
        (G522_SIDETONE_INDEX, 0x01) => {
            assert_eq!(request[4..6], [0x01, 0xff], "mic 1, reserved byte");
            *step.lock().expect("step lock") = request[6];
        }
        _ => return None,
    }
    let mut response = vec![0u8; 20];
    response[0] = 0x11;
    response[1..4].copy_from_slice(&request[1..4]);
    response[4..].copy_from_slice(&payload);
    Some(response)
}

#[tokio::test]
async fn a_g522_maps_its_ten_steps_onto_percent() {
    let stored = Arc::new(Mutex::new(9u8));
    let responder = Arc::clone(&stored);
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        g522_respond(&responder, request)
    });
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0x0b18,
    };
    let shared = SharedChannel::new(scripted_channel(raw.presenting_as(0x0b18)).await, route);

    assert_eq!(get_sidetone_on(&shared).await.unwrap(), level(100));
    assert_eq!(
        set_sidetone_on(&shared, level(50)).await.unwrap(),
        level(56),
        "50 % stores step 5, which is 56 %"
    );
    assert_eq!(*stored.lock().unwrap(), 5);
    assert_eq!(set_sidetone_on(&shared, level(0)).await.unwrap(), level(0));
    assert_eq!(*stored.lock().unwrap(), 0);
}

#[test]
fn percent_and_raw_levels_round_to_the_nearest_step() {
    assert_eq!(percent_to_raw(100, 9), 9);
    assert_eq!(percent_to_raw(5, 9), 0);
    assert_eq!(percent_to_raw(6, 9), 1);
    assert_eq!(raw_to_percent(9, 9), 100);
    assert_eq!(raw_to_percent(1, 9), 11);
    assert_eq!(percent_to_raw(42, 100), 42);
    assert_eq!(raw_to_percent(42, 100), 42);
}
