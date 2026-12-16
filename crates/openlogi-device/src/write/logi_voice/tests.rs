//! Tests for the `0x0900` LOGI VOICE read and write.

use std::sync::{Arc, Mutex};

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

/// The `0x0900` index on a G522.
const VOICE_INDEX: u8 = 0x06;

struct Headset {
    /// The raw state byte function 0 answers.
    state: u8,
    /// Whether the headset takes a write without ever answering it.
    silent_write: bool,
}

impl Headset {
    fn respond(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
            return None;
        }
        let mut payload = [0u8; 16];
        match (request[2], request[3] >> 4) {
            (0x00, 0x01) => payload[..2].copy_from_slice(&[1, 1]),
            (0x00, 0x00) => {
                if u16::from_be_bytes([request[4], request[5]]) == 0x0900 {
                    payload[0] = VOICE_INDEX;
                }
            }
            (VOICE_INDEX, 0x00) => payload[0] = self.state,
            (VOICE_INDEX, 0x01) if self.silent_write => {
                self.state = request[4];
                return None;
            }
            (VOICE_INDEX, 0x01) => self.state = request[4],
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

#[tokio::test]
async fn a_write_answers_with_the_state_read_back() {
    let headset = Arc::new(Mutex::new(Headset {
        state: 1,
        silent_write: false,
    }));
    let shared = headset_channel(&headset).await;

    assert!(get_logi_voice_on(&shared).await.unwrap());
    assert!(!set_logi_voice_on(&shared, false).await.unwrap());
    assert_eq!(headset.lock().unwrap().state, 0);
}

/// Only 0 and 1 are measured; anything else is an answer this does not know.
#[tokio::test]
async fn an_unknown_state_is_an_error() {
    let headset = Arc::new(Mutex::new(Headset {
        state: 2,
        silent_write: false,
    }));
    let shared = headset_channel(&headset).await;

    assert!(matches!(
        get_logi_voice_on(&shared).await,
        Err(WriteError::UnsupportedResponse {
            operation: HidppOperation::ReadLogiVoice,
            ..
        })
    ));
}

/// A write the headset never answers gives up on its own, well inside the
/// time the agent allows a headset setting's write, so the agent hears the
/// headset's timeout rather than its own.
#[tokio::test]
async fn an_unanswered_write_gives_up_inside_the_budget() {
    let headset = Arc::new(Mutex::new(Headset {
        state: 1,
        silent_write: true,
    }));
    let shared = headset_channel(&headset).await;
    let _ = get_logi_voice_on(&shared).await.unwrap();

    let started = std::time::Instant::now();
    let result = set_logi_voice_on(&shared, false).await;
    assert!(matches!(
        result,
        Err(WriteError::RequestTimedOut {
            operation: HidppOperation::WriteLogiVoice
        })
    ));
    assert!(started.elapsed() < crate::write::HEADSET_SETTING_WRITE_BUDGET);
}
