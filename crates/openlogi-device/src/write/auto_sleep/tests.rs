//! Tests for the `0x0108` auto-sleep read and write.

use std::sync::{Arc, Mutex};

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

/// The `0x0108` index on a G522.
const AUTO_SLEEP_INDEX: u8 = 0x14;

/// A G522's sleep timer: shutdown, shallow and deep, as measured `1e 01 10`.
struct Headset {
    timer: [u8; 3],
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
                if u16::from_be_bytes([request[4], request[5]]) == 0x0108 {
                    payload[0] = AUTO_SLEEP_INDEX;
                    payload[2] = 4;
                }
            }
            (AUTO_SLEEP_INDEX, 0x00) => payload[..3].copy_from_slice(&self.timer),
            (AUTO_SLEEP_INDEX, 0x01) => self.timer.copy_from_slice(&request[4..7]),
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
async fn a_write_sets_only_the_shutdown_timeout() {
    let headset = Arc::new(Mutex::new(Headset {
        timer: [0x1e, 0x01, 0x10],
    }));
    let shared = headset_channel(&headset).await;

    assert_eq!(
        get_auto_sleep_on(&shared).await.unwrap(),
        AutoSleep::from_minutes(30)
    );
    assert_eq!(
        set_auto_sleep_on(&shared, AutoSleep::Never).await.unwrap(),
        AutoSleep::Never
    );
    assert_eq!(headset.lock().unwrap().timer, [0x00, 0x01, 0x10]);
    assert_eq!(
        set_auto_sleep_on(&shared, AutoSleep::from_minutes(60))
            .await
            .unwrap(),
        AutoSleep::from_minutes(60)
    );
    assert_eq!(headset.lock().unwrap().timer, [0x3c, 0x01, 0x10]);
}
