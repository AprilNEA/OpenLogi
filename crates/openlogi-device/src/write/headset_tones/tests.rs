//! Tests for the `0x060B` tones read and write.

use std::sync::{Arc, Mutex};

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

/// The `0x060B` index on a G522.
const TONES_INDEX: u8 = 0x1a;

struct Headset {
    /// The raw state byte function 0 answers.
    state: u8,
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
                if u16::from_be_bytes([request[4], request[5]]) == 0x060b {
                    payload[0] = TONES_INDEX;
                }
            }
            (TONES_INDEX, 0x00) => payload[0] = self.state,
            (TONES_INDEX, 0x01) => self.state = request[4],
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
    let headset = Arc::new(Mutex::new(Headset { state: 1 }));
    let shared = headset_channel(&headset).await;

    assert!(get_headset_tones_on(&shared).await.unwrap());
    assert!(!set_headset_tones_on(&shared, false).await.unwrap());
    assert_eq!(headset.lock().unwrap().state, 0);
}

/// Only 0 and 1 are measured; anything else is an answer this does not know.
#[tokio::test]
async fn an_unknown_state_is_an_error() {
    let headset = Arc::new(Mutex::new(Headset { state: 2 }));
    let shared = headset_channel(&headset).await;

    assert!(matches!(
        get_headset_tones_on(&shared).await,
        Err(WriteError::UnsupportedResponse {
            operation: HidppOperation::ReadHeadsetTones,
            ..
        })
    ));
}
