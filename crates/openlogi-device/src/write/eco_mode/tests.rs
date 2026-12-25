//! Tests for the `0x0618` eco-mode read and write.

use std::sync::{Arc, Mutex};

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

/// The `0x0618` index on a G522.
const ECO_INDEX: u8 = 0x19;

/// A G522 as measured: it answers a switch, then goes silent while it
/// restarts.
struct Headset {
    state: u8,
    restarting: bool,
}

impl Headset {
    fn respond(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) || self.restarting {
            return None;
        }
        let mut payload = [0u8; 16];
        match (request[2], request[3] >> 4) {
            (0x00, 0x01) => payload[..2].copy_from_slice(&[1, 1]),
            (0x00, 0x00) => {
                if u16::from_be_bytes([request[4], request[5]]) == 0x0618 {
                    payload[0] = ECO_INDEX;
                }
            }
            (ECO_INDEX, 0x00) => payload[..2].copy_from_slice(&[self.state, 0x8a]),
            (ECO_INDEX, 0x01) => {
                self.state = request[4];
                self.restarting = true;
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

/// The switch answers with the accepted state without reading the
/// restarting headset.
#[tokio::test]
async fn a_switch_is_confirmed_by_the_answer_alone() {
    let headset = Arc::new(Mutex::new(Headset {
        state: 1,
        restarting: false,
    }));
    let shared = headset_channel(&headset).await;

    assert!(get_eco_mode_on(&shared).await.unwrap());
    assert!(!set_eco_mode_on(&shared, false).await.unwrap());
    assert_eq!(headset.lock().unwrap().state, 0);
}

#[tokio::test]
async fn an_unknown_state_is_an_error() {
    let headset = Arc::new(Mutex::new(Headset {
        state: 2,
        restarting: false,
    }));
    let shared = headset_channel(&headset).await;

    assert!(matches!(
        get_eco_mode_on(&shared).await,
        Err(WriteError::UnsupportedResponse {
            operation: HidppOperation::ReadEcoMode,
            ..
        })
    ));
}
