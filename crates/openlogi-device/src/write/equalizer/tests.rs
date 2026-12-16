//! Tests for the `0x020d` equalizer codec and its very-long-report calls.

use std::sync::{Arc, Mutex};

use openlogi_core::hid::EqualizerPreset;

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

/// A G522's equalizer as it read back: the header byte, then ten bands.
const READ_BACK: [u8; 51] = [
    0x00, 0x00, 0x14, 0x16, 0x00, 0x78, 0x00, 0x32, 0x16, 0x00, 0x78, 0x00, 0xfa, 0x16, 0x00, 0x82,
    0x01, 0x90, 0x16, 0x00, 0x82, 0x03, 0x20, 0x16, 0x00, 0x87, 0x05, 0xdc, 0x16, 0x00, 0x8c, 0x09,
    0xc4, 0x16, 0x00, 0x91, 0x13, 0x88, 0x16, 0x00, 0x96, 0x27, 0x10, 0x16, 0x00, 0x9b, 0x4a, 0x38,
    0x16, 0x00, 0xaf,
];

/// The `0x020d` index on a G522.
const EQ_INDEX: u8 = 0x0f;
const PLAYBACK: EqualizerKind = EqualizerKind::Playback;

#[test]
fn decodes_the_bands_a_g522_reads_back() {
    let mut reply = READ_BACK.to_vec();
    reply.resize(60, 0);
    let equalizer = decode(&reply).expect("ten bands");
    let frequencies: Vec<_> = equalizer.bands.iter().map(|b| b.frequency_hz).collect();
    assert_eq!(
        frequencies,
        [20, 50, 250, 400, 800, 1500, 2500, 5000, 10000, 19000]
    );
    let gains: Vec<_> = equalizer.bands.iter().map(|b| b.gain_x20).collect();
    assert_eq!(gains, [0, 0, 10, 10, 15, 20, 25, 30, 35, 55]);
    assert!(equalizer.bands.iter().all(|band| band.q_x32 == 22));
}

#[test]
fn a_write_encodes_the_slot_and_the_read_back_layout() {
    let mut reply = READ_BACK.to_vec();
    reply.resize(60, 0);
    let equalizer = decode(&reply).expect("ten bands");
    let params = encode(&equalizer).expect("in range");
    assert_eq!(params[..3], [0, 0, 0]);
    assert_eq!(params[3..], READ_BACK[1..]);
}

#[test]
fn a_band_beyond_six_db_is_refused_before_it_is_sent() {
    let mut equalizer = EqualizerPreset::Flat.equalizer();
    equalizer.bands[0].gain_x20 = EQUALIZER_GAIN_LIMIT_X20 + 1;
    assert!(encode(&equalizer).is_none());
    // The most negative gain has no absolute value in `i16`.
    equalizer.bands[0].gain_x20 = i16::MIN;
    assert!(encode(&equalizer).is_none());
}

#[test]
fn a_read_back_gain_out_of_range_is_refused() {
    let mut reply = READ_BACK.to_vec();
    reply.resize(60, 0);
    // The first band's raw gain: below the zero point by more than `i16`
    // holds, then just past +6 dB.
    for raw in [i16::MIN, GAIN_ZERO + EQUALIZER_GAIN_LIMIT_X20 + 1] {
        reply[4..6].copy_from_slice(&raw.to_be_bytes());
        assert_eq!(decode(&reply), None, "raw gain {raw}");
    }
}

#[test]
fn only_the_matching_reply_or_error_answers_a_call() {
    let function_byte = 0x1a;
    let mut reply = vec![VERY_LONG_REPORT_ID, 0xff, EQ_INDEX, function_byte];
    reply.extend_from_slice(&READ_BACK);
    assert_eq!(
        reply_to(&reply, 0xff, EQ_INDEX, function_byte),
        Some(Ok(READ_BACK.to_vec()))
    );
    let error = [0x11, 0xff, 0xff, EQ_INDEX, function_byte, 0x03, 0, 0];
    assert_eq!(
        reply_to(&error, 0xff, EQ_INDEX, function_byte),
        Some(Err(0x03))
    );
    // Another function, another feature, and a battery event.
    assert_eq!(reply_to(&reply, 0xff, EQ_INDEX, 0x2a), None);
    assert_eq!(reply_to(&reply, 0xff, 0x05, function_byte), None);
    assert_eq!(
        reply_to(
            &[0x11, 0xff, 0x05, 0x00, 0x3c],
            0xff,
            EQ_INDEX,
            function_byte
        ),
        None
    );
}

/// A G522 that keeps the bands it is written and reads them back, on the
/// one equalizer feature `kind` names.
struct Headset {
    kind: EqualizerKind,
    params: Vec<u8>,
}

impl Headset {
    fn respond(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        let reply = |id: u8, payload: &[u8]| {
            let mut response = vec![id, request[1], request[2], request[3]];
            response.extend_from_slice(payload);
            response.resize(if id == VERY_LONG_REPORT_ID { 64 } else { 20 }, 0);
            Some(response)
        };
        match (request.first()?, request.get(2)?, request.get(3)? >> 4) {
            (0x10 | 0x11, 0x00, 0x01) => reply(0x11, &[1, 1]),
            (0x10 | 0x11, 0x00, 0x00) => {
                if u16::from_be_bytes([request[4], request[5]]) == self.kind.feature_id() {
                    reply(0x11, &[EQ_INDEX, 0, 0])
                } else {
                    reply(0x11, &[0, 0, 0])
                }
            }
            (&VERY_LONG_REPORT_ID, &EQ_INDEX, 0x02) => {
                self.params = request[7..57].to_vec();
                // The write answers in a long report with nothing to say.
                reply(0x11, &[])
            }
            (&VERY_LONG_REPORT_ID, &EQ_INDEX, 0x01) => {
                let mut payload = vec![0];
                payload.extend_from_slice(&self.params);
                reply(VERY_LONG_REPORT_ID, &payload)
            }
            _ => None,
        }
    }
}

#[tokio::test]
async fn a_written_preset_reads_back_through_very_long_reports() {
    let headset = Arc::new(Mutex::new(Headset {
        kind: PLAYBACK,
        params: READ_BACK[1..].to_vec(),
    }));
    let responder = Arc::clone(&headset);
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        responder.lock().expect("headset lock").respond(request)
    });
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0x0b18,
    };
    let shared = SharedChannel::new(scripted_channel(raw).await, route);

    let bass = EqualizerPreset::BassBoost.equalizer();
    assert_eq!(
        set_equalizer_on(&shared, PLAYBACK, &bass).await.unwrap(),
        bass
    );
    assert_eq!(get_equalizer_on(&shared, PLAYBACK).await.unwrap(), bass);
}

/// The microphone equalizer travels over `0x0908` in the playback layout,
/// and asking a headset without it names the feature it lacks.
#[tokio::test]
async fn the_microphone_equalizer_goes_to_its_own_feature() {
    let headset = Arc::new(Mutex::new(Headset {
        kind: EqualizerKind::Microphone,
        params: READ_BACK[1..].to_vec(),
    }));
    let responder = Arc::clone(&headset);
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        responder.lock().expect("headset lock").respond(request)
    });
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0x0b18,
    };
    let shared = SharedChannel::new(scripted_channel(raw).await, route);

    let vocal = EqualizerPreset::Vocal.equalizer();
    assert_eq!(
        set_equalizer_on(&shared, EqualizerKind::Microphone, &vocal)
            .await
            .unwrap(),
        vocal
    );
    assert!(matches!(
        get_equalizer_on(&shared, PLAYBACK).await,
        Err(WriteError::FeatureUnsupported {
            feature_hex: 0x020d
        })
    ));
}

/// A read the headset answers too late — after the call gave up, but inside
/// the channel's grace for it — must not answer the next read of the same
/// function, which carries the same header: a Bass write's read-back would
/// otherwise show the curve from before the write.
#[tokio::test]
async fn a_late_reply_to_a_timed_out_read_does_not_answer_the_read_back() {
    let headset = Arc::new(Mutex::new(Headset {
        kind: PLAYBACK,
        params: READ_BACK[1..].to_vec(),
    }));
    // The first read's reply, held back until it is sent late.
    let late: Arc<Mutex<Option<Vec<u8>>>> = Arc::default();
    let sender: Arc<Mutex<Option<tokio::sync::mpsc::UnboundedSender<Vec<u8>>>>> = Arc::default();
    let reads = Arc::new(Mutex::new(0_u32));
    let (responder, held, inject) = (Arc::clone(&headset), Arc::clone(&late), Arc::clone(&sender));
    let (raw, _handle) = ScriptedRawHidChannel::with_dynamic_responder(move |request| {
        let reply = responder.lock().expect("headset lock").respond(request);
        if request.first() != Some(&VERY_LONG_REPORT_ID)
            || request.get(2) != Some(&EQ_INDEX)
            || request.get(3).map(|function| function >> 4) != Some(READ_FUNCTION)
        {
            return reply;
        }
        let mut reads = reads.lock().expect("read count");
        *reads += 1;
        if *reads == 1 {
            *held.lock().expect("late reply") = reply;
            return None;
        }
        // A read-back sent before the late reply landed hears it first.
        if let Some(stale) = held.lock().expect("late reply").take()
            && let Some(tx) = inject.lock().expect("sender").as_ref()
        {
            let _ = tx.send(stale);
        }
        reply
    });
    *sender.lock().expect("sender") = Some(raw.incoming_sender());
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0x0b18,
    };
    let shared = SharedChannel::new(scripted_channel(raw).await, route);

    assert!(matches!(
        get_equalizer_on(&shared, PLAYBACK).await,
        Err(WriteError::RequestTimedOut { .. })
    ));
    // The late reply lands a moment after the timeout, unless a read-back
    // went out first and drew it.
    let (held, inject) = (Arc::clone(&late), Arc::clone(&sender));
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(300)).await;
        if let Some(stale) = held.lock().expect("late reply").take()
            && let Some(tx) = inject.lock().expect("sender").as_ref()
        {
            let _ = tx.send(stale);
        }
    });
    let bass = EqualizerPreset::BassBoost.equalizer();
    assert_eq!(
        set_equalizer_on(&shared, PLAYBACK, &bass).await.unwrap(),
        bass
    );
}
