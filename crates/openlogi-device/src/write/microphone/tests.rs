//! Tests for the `0x0601` microphone reads, the mute LED write and the
//! `0x0611` gain.

use std::sync::{Arc, Mutex};

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, feature_error, scripted_channel};

/// The `0x0601` index on a G522.
const MIC_MUTE_INDEX: u8 = 0x15;
/// The `0x0611` index on a G522.
const MIC_GAIN_INDEX: u8 = 0x1b;
/// The error a G522 answers function 0 with while the microphone is detached.
const UNAVAILABLE: u8 = 0x0a;

/// A G522's microphone as measured.
struct Headset {
    /// `None` while the microphone is detached.
    live: Option<bool>,
    mute_led: bool,
    gain: i8,
    gain_writes: u32,
}

impl Headset {
    fn respond(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
            return None;
        }
        let mut payload = [0u8; 16];
        match (request[2], request[3] >> 4) {
            (0x00, 0x01) => payload[..2].copy_from_slice(&[1, 1]),
            (0x00, 0x00) => match u16::from_be_bytes([request[4], request[5]]) {
                0x0601 => {
                    payload[0] = MIC_MUTE_INDEX;
                    payload[2] = 2;
                }
                0x0611 => payload[0] = MIC_GAIN_INDEX,
                _ => {}
            },
            (MIC_MUTE_INDEX, 0x00) => match self.live {
                Some(live) => payload[0] = u8::from(live),
                None => return Some(feature_error(request, UNAVAILABLE)),
            },
            (MIC_MUTE_INDEX, 0x02) => self.mute_led = request[4] == 1,
            (MIC_MUTE_INDEX, 0x03) => payload[0] = u8::from(self.mute_led),
            // Measured: -12 to 15 dB.
            (MIC_GAIN_INDEX, 0x00) => payload[..2].copy_from_slice(&[0xf4, 0x0f]),
            (MIC_GAIN_INDEX, 0x01) => payload[0] = self.gain.to_be_bytes()[0],
            (MIC_GAIN_INDEX, 0x02) => {
                self.gain_writes += 1;
                self.gain = i8::from_be_bytes([request[4]]);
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
        product_id: 0x0b18,
    };
    SharedChannel::new(scripted_channel(raw).await, route)
}

fn status(state: MicrophoneState, mute_led: bool) -> MicrophoneStatus {
    MicrophoneStatus { state, mute_led }
}

#[tokio::test]
async fn reads_live_muted_and_detached() {
    let headset = Arc::new(Mutex::new(Headset {
        live: Some(true),
        mute_led: true,
        gain: 8,
        gain_writes: 0,
    }));
    let shared = headset_channel(&headset).await;

    assert_eq!(
        get_microphone_on(&shared).await.unwrap(),
        status(MicrophoneState::Live, true)
    );
    headset.lock().unwrap().live = Some(false);
    assert_eq!(
        get_microphone_on(&shared).await.unwrap(),
        status(MicrophoneState::Muted, true)
    );
    headset.lock().unwrap().live = None;
    assert_eq!(
        get_microphone_on(&shared).await.unwrap(),
        status(MicrophoneState::Detached, true)
    );
}

#[tokio::test]
async fn a_mute_led_write_answers_with_the_led_read_back() {
    let headset = Arc::new(Mutex::new(Headset {
        live: Some(true),
        mute_led: true,
        gain: 8,
        gain_writes: 0,
    }));
    let shared = headset_channel(&headset).await;

    assert_eq!(
        set_mute_led_on(&shared, false).await.unwrap(),
        status(MicrophoneState::Live, false)
    );
    assert!(!headset.lock().unwrap().mute_led);
}

fn gain(gain: i8) -> MicGain {
    MicGain {
        gain,
        min: -12,
        max: 15,
    }
}

#[tokio::test]
async fn a_gain_write_answers_with_the_gain_read_back() {
    let headset = Arc::new(Mutex::new(Headset {
        live: Some(true),
        mute_led: true,
        gain: 8,
        gain_writes: 0,
    }));
    let shared = headset_channel(&headset).await;

    assert_eq!(get_mic_gain_on(&shared).await.unwrap(), gain(8));
    assert_eq!(set_mic_gain_on(&shared, -3).await.unwrap(), gain(-3));
    assert_eq!(headset.lock().unwrap().gain, -3);
}

/// A G522 leaves a gain outside its range unanswered, so it is refused
/// before anything is written.
#[tokio::test]
async fn a_gain_outside_the_range_is_refused_unwritten() {
    let headset = Arc::new(Mutex::new(Headset {
        live: Some(true),
        mute_led: true,
        gain: 8,
        gain_writes: 0,
    }));
    let shared = headset_channel(&headset).await;

    for refused in [16, -13] {
        assert!(matches!(
            set_mic_gain_on(&shared, refused).await,
            Err(WriteError::HidppFeature {
                operation: HidppOperation::WriteMicGain,
                kind: HidppFeatureErrorKind::OutOfRange,
                ..
            })
        ));
    }
    assert_eq!(headset.lock().unwrap().gain_writes, 0);
}
