//! Tests for the `0x0901`–`0x0907` LOGI VOICE effect reads and writes.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

/// A G522 as measured: every effect but the `0x0906` limiter, at its own
/// index, each answering its state on function 1 and taking it on 0.
struct Headset {
    /// Feature index → (feature id, raw state byte).
    effects: BTreeMap<u8, (u16, u8)>,
}

impl Headset {
    fn g522(states: [u8; 6]) -> Self {
        let ids = [0x0901, 0x0902, 0x0903, 0x0904, 0x0905, 0x0907];
        let indexes = [12, 11, 7, 8, 9, 10];
        let effects = indexes
            .into_iter()
            .zip(ids.into_iter().zip(states))
            .collect();
        Self { effects }
    }

    fn state(&self, id: u16) -> u8 {
        self.effects
            .values()
            .find(|(candidate, _)| *candidate == id)
            .expect("effect present")
            .1
    }

    fn respond(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
            return None;
        }
        let mut payload = [0u8; 16];
        match (request[2], request[3] >> 4) {
            (0x00, 0x01) => payload[..2].copy_from_slice(&[1, 1]),
            (0x00, 0x00) => {
                let wanted = u16::from_be_bytes([request[4], request[5]]);
                if let Some((index, _)) = self.effects.iter().find(|(_, (id, _))| *id == wanted) {
                    payload[0] = *index;
                }
            }
            (index, function) => {
                let (_, state) = self.effects.get_mut(&index)?;
                match function {
                    0x00 => *state = request[4],
                    0x01 => payload[0] = *state,
                    _ => return None,
                }
            }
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

/// G HUB's Broadcaster 1 preset, as read from a G522: the limiter is absent,
/// so it is left out.
#[tokio::test]
async fn the_read_lists_the_effects_the_headset_has() {
    let headset = Arc::new(Mutex::new(Headset::g522([0, 0, 1, 1, 1, 0])));
    let shared = headset_channel(&headset).await;

    let effects = get_logi_voice_effects_on(&shared).await.unwrap();
    assert_eq!(
        effects.effects,
        vec![
            (LogiVoiceEffect::NoiseReduction, false),
            (LogiVoiceEffect::NoiseGate, false),
            (LogiVoiceEffect::Compressor, true),
            (LogiVoiceEffect::DeEsser, true),
            (LogiVoiceEffect::DePopper, true),
            (LogiVoiceEffect::HighPassFilter, false),
        ]
    );
}

#[tokio::test]
async fn a_write_answers_with_the_effect_read_back() {
    let headset = Arc::new(Mutex::new(Headset::g522([0; 6])));
    let shared = headset_channel(&headset).await;

    assert!(
        set_logi_voice_effect_on(&shared, LogiVoiceEffect::HighPassFilter, true)
            .await
            .unwrap()
    );
    assert_eq!(headset.lock().unwrap().state(0x0907), 1);
    assert_eq!(headset.lock().unwrap().state(0x0902), 0);
    assert!(
        get_logi_voice_effect_on(&shared, LogiVoiceEffect::HighPassFilter)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn an_absent_effect_cannot_be_switched() {
    let headset = Arc::new(Mutex::new(Headset::g522([0; 6])));
    let shared = headset_channel(&headset).await;

    assert!(matches!(
        set_logi_voice_effect_on(&shared, LogiVoiceEffect::Limiter, true).await,
        Err(WriteError::FeatureUnsupported {
            feature_hex: 0x0906
        })
    ));
}

#[tokio::test]
async fn an_unknown_state_is_an_error() {
    let headset = Arc::new(Mutex::new(Headset::g522([0, 2, 0, 0, 0, 0])));
    let shared = headset_channel(&headset).await;

    assert!(matches!(
        get_logi_voice_effects_on(&shared).await,
        Err(WriteError::UnsupportedResponse {
            operation: HidppOperation::ReadLogiVoiceEffects,
            ..
        })
    ));
}
