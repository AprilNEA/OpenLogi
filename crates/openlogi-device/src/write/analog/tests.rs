//! G HUB 39.1.2 captures from the reference tool, restricted to protocol data.
use super::*;
use crate::channel::scripted::{
    ScriptedRawHidChannel, ScriptedRawHidHandle, feature_error, ping_reply, scripted_channel,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn table() -> Vec<Key> {
    #[derive(serde::Deserialize)]
    struct Entry {
        index: u8,
        cid: u16,
        label: String,
    }
    serde_json::from_str::<Vec<Entry>>(include_str!("keymap.json"))
        .unwrap()
        .into_iter()
        .map(|e| {
            let name = names::name(hidpp::feature::reprog_controls::ControlId(e.cid));
            if !e.label.starts_with("CID_") && !matches!(e.cid, 231 | 286 | 362) {
                assert_eq!(name, e.label);
            }
            Key {
                index: e.index,
                cid: e.cid,
                name,
            }
        })
        .collect()
}

fn golden(name: &str) -> Vec<u8> {
    let captures: BTreeMap<String, String> =
        serde_json::from_str(include_str!("golden.json")).unwrap();
    captures[name]
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn settings(value: Value) -> AnalogSettings {
    serde_json::from_value(value).unwrap()
}
fn body(tag: usize, value: Value) -> Vec<u8> {
    let tags = tags::encode(&table(), &settings(value), 40).unwrap();
    assert_eq!(usize::from(tags[tag].0), tag);
    tags[tag].1.clone()
}

#[test]
fn captured_distances_and_dynamic_slots() {
    for (depth, vector) in [(2.0, "actuation_A12"), (1.5, "actuation_glob15_A12")] {
        assert_eq!(
            body(0, json!({"global_actuation":depth,"actuation":{"A":1.2}})),
            golden(vector)
        );
    }
    assert_eq!(body(1, json!({"rt_distance":{"A":0.3}})), golden("rt_A03"));
    let all = body(1, json!({"global_rt_distance":0.4,"rt_distance":{"A":0.3}}));
    assert_eq!(all.len(), 184);
    assert_eq!(&all[..4], &[0, 91, 0, 4]);
    assert_eq!(&all[52..54], &[25, 3]);
    let mut keys = table();
    keys.swap(0, 25);
    keys[0].index = 0;
    keys[25].index = 25;
    let config = settings(json!({"rt_distance":{"A":0.3}}));
    assert_eq!(tags::encode(&keys, &config, 40).unwrap()[1].1, [0, 1, 0, 3]);
}

#[test]
fn captured_pairs() {
    for (mode, full, vector) in [
        ("last", false, "kp_last_AD"),
        ("last", true, "kp_last_AD_full"),
        ("distance", false, "kp_dist_AD"),
        ("first", false, "kp_ord_AD"),
        ("second", false, "kp_rev_AD"),
        ("neutral", false, "kp_neutral_AD"),
    ] {
        assert_eq!(
            body(
                3,
                json!({"key_priority":[{"keys":["A","D"],"mode":mode,"fully_pressed":full}]})
            ),
            golden(vector)
        );
    }
    assert_eq!(
        body(
            3,
            json!({"key_priority":[{"keys":["A","D"],"mode":"last"},{"keys":["W","S"],"mode":"distance"}]})
        ),
        golden("kp_two_pairs")
    );
}

#[test]
fn captured_multi_actions() {
    for (p2, second, mode, vector) in [
        (2.0, None, "combined", "ma_W20"),
        (1.5, None, "combined", "ma_W15"),
        (4.0, Some("A"), "combined", "ma_W20_A40"),
        (3.0, Some("A"), "combined", "ma_W20_A30"),
        (4.0, Some("A"), "alternate", "ma_W20rev40_A40"),
        (4.0, Some("SHIFT_LEFT"), "combined", "ma_W20_SHIFT40"),
        (3.0, Some("B"), "alternate", "mod_none"),
        (3.0, Some("SHIFT_LEFT+B"), "alternate", "mod_shift2"),
        (3.0, Some("CTRL_LEFT+B"), "alternate", "mod_ctrl1"),
        (3.0, Some("SHIFT_LEFT+"), "alternate", "mod_only_shift"),
    ] {
        assert_eq!(
            body(
                2,
                json!({"actuation":{"W":1.0},"multi_action":[{"key":"W","p2":p2,"first":"W","second":second,"mode":mode}]})
            ),
            golden(vector),
            "{vector}"
        );
    }
}

#[test]
fn validate_before_encoding() {
    let keys = table();
    assert_eq!(
        body(1, json!({"rt_distance":{"ESC":1}})),
        body(1, json!({"rt_distance":{"G_LOGO":1}}))
    );
    for invalid in [
        json!({"multi_action":[{"key":"W","p2":3.0,"first":"SHIFT_LEFT+CTRL_LEFT"}]}),
        json!({"actuation":{"absent":1.0}}),
        json!({"rt_distance":{"A":0.3,"cid:290":0.5}}),
        json!({"actuation":{"W":2.1},"multi_action":[{"key":"W","p2":2.2,"first":"A"}]}),
        json!({"multi_action":[{"key":"W","p2":3.0,"first":"SHIFT_LEFT+CTRL_LEFT+B"}]}),
        json!({"key_priority":[{"keys":["A","cid:290"],"mode":"first"}]}),
    ] {
        tags::encode(&keys, &settings(invalid), 40).unwrap_err();
    }
    let mut many = settings(
        json!({"multi_action":keys.iter().take(51).map(|k|json!({"key":k.name,"p2":2.2,"first":"W"})).collect::<Vec<_>>()}),
    );
    assert!(tags::encode(&keys, &many, 40).unwrap_err().contains("50"));
    many.multi_action.pop();
    tags::encode(&keys, &many, 40).unwrap();
    tags::encode(&keys, &many, 21).unwrap_err();
    let smaller = tags::encode(&keys[..90], &many, 40).unwrap();
    assert_eq!(&smaller[0].1[..2], &[0, 90]);
    tags::encode(&[], &many, 40).unwrap_err();
    let mut duplicates = keys.clone();
    duplicates[1].cid = keys[0].cid;
    tags::encode(&duplicates, &many, 40).unwrap_err();
}

async fn keyboard(stride: u8, fail_block: bool) -> (SharedChannel, ScriptedRawHidHandle) {
    let mut cids = [0u16; 112];
    for key in table() {
        cids[usize::from(key.index)] = key.cid;
    }
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(move |r| {
        if let Some(reply) = ping_reply(r) {
            return Some(reply);
        }
        let mut reply = vec![0; 20];
        reply[0] = 0x11;
        reply[1..4].copy_from_slice(&r[1..4]);
        match (r[2], r[3] >> 4) {
            (0, 0) => {
                reply[4] = match u16::from_be_bytes([r[4], r[5]]) {
                    0x8101 => 9,
                    0x1b10 => 10,
                    0x1b08 => 12,
                    0x1b20 => 13,
                    _ => 0,
                }
            }
            (9, 6) if r[4] == 15 => reply[4..7].copy_from_slice(&[3, 0, 1]),
            (13, 2) if r[4] == 0 => reply[6] = 1,
            (12, 0) => reply[4..9].copy_from_slice(&[2, 5, 128, 0, 40]),
            (10, 1) => {
                if stride == 0 && !r[4].is_multiple_of(8) {
                    return Some(feature_error(r, 2));
                }
                let start = usize::from(r[4] * stride.max(1));
                for (bytes, cid) in reply[4..]
                    .as_chunks_mut::<2>()
                    .0
                    .iter_mut()
                    .zip(&cids[start..])
                {
                    bytes.copy_from_slice(&cid.to_be_bytes());
                }
            }
            (9, 3) if fail_block => return Some(feature_error(r, 2)),
            _ => {}
        }
        Some(reply)
    });
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc35f,
    };
    (
        SharedChannel::new(scripted_channel(raw).await, route),
        handle,
    )
}

#[tokio::test]
async fn padded_blocks_unpadded_crc_then_flags_without_mode_switch() {
    for stride in [1, 8, 0] {
        let (shared, handle) = keyboard(stride, false).await;
        apply_on(
            &shared,
            &settings(json!({"actuation":{"A":1.2},"rapid_trigger":true})),
            &Connection::new(&shared),
            || true,
        )
        .await
        .unwrap();
        let reports = handle.written_reports();
        let writes = &reports[reports.iter().position(|r| r[2] == 9).unwrap()..];
        assert!(writes.iter().all(|r| r[..2] == [0x11, 255]));
        assert!(!reports.iter().any(|r| r[2] == 9 && r[3] >> 4 == 6));
        assert_eq!((writes[0][3] >> 4, &writes[0][4..6]), (2, &[0, 184][..]));
        let mut padded = golden("actuation_A12");
        padded.resize(192, 0);
        for (r, expected) in writes[1..13].iter().zip(padded.chunks(16)) {
            assert_eq!(r[3] >> 4, 3);
            assert_eq!(&r[4..], expected);
        }
        assert_eq!(&writes[13][4..], golden("commit_actuation_A12"));
        assert_eq!(
            writes
                .iter()
                .filter(|r| r[3] >> 4 == 9)
                .map(|r| r[6])
                .collect::<Vec<_>>(),
            [0, 1, 2, 3]
        );
        assert_eq!(
            writes
                .iter()
                .rev()
                .take(2)
                .map(|r| (r[2], r[3] >> 4, r[4]))
                .collect::<Vec<_>>(),
            [(12, 5, 0), (12, 2, 1)]
        );
    }
}

#[tokio::test]
async fn conflict_never_enters_host_mode_and_block_failure_never_commits() {
    let (shared, handle) = keyboard(1, false).await;
    let conflict = settings(
        json!({"key_priority":[{"keys":["A","D"],"mode":"last"}],"multi_action":[{"key":"cid:290","p2":3.0,"first":"B"}]}),
    );
    assert!(
        apply_on(&shared, &conflict, &Connection::new(&shared), || true)
            .await
            .unwrap_err()
            .to_string()
            .contains("priority pair")
    );
    assert!(!handle.written_reports().iter().any(|r| r[2] == 9));
    let (shared, handle) = keyboard(1, true).await;
    let error = apply_on(
        &shared,
        &AnalogSettings::default(),
        &Connection::new(&shared),
        || true,
    )
    .await
    .unwrap_err();
    assert!(matches!(
        error,
        WriteError::HidppFeature {
            operation: HidppOperation::Analog,
            feature_hex: 0x8101,
            kind: crate::write::HidppFeatureErrorKind::InvalidArgument,
        }
    ));
    let reports = handle.written_reports();
    assert_eq!(
        reports
            .iter()
            .filter(|r| r[2] == 9)
            .map(|r| r[3] >> 4)
            .collect::<Vec<_>>(),
        [2, 3]
    );
}

#[tokio::test]
async fn show_is_read_only_and_scan_is_explicit() {
    let (shared, handle) = keyboard(1, false).await;
    let info = show_on(&shared).await.unwrap();
    assert_eq!(info.active_slot.unwrap().get(), 1);
    assert_eq!(info.max_travel_mm.to_bits(), 4.0_f64.to_bits());
    assert_eq!(info.switches.analog_slots, [16]);
    assert_eq!(info.switches.keys[16].name, "W");
    assert!(handle.written_reports().iter().all(|r| match r[2] {
        9 => r[3] >> 4 == 6 && r[4] == 15,
        13 => r[3] >> 4 == 2,
        _ => true,
    }));
    scan_on(&shared).await.unwrap();
    let reports = handle.written_reports();
    let scan = reports.last().unwrap();
    assert_eq!((scan[2], scan[3] >> 4), (13, 1));
}

#[tokio::test]
async fn supersession_stops_between_commits_and_cached_layout_is_connection_bound() {
    let (shared, handle) = keyboard(1, false).await;
    let connection = Connection::new(&shared);
    let settings = AnalogSettings::default();
    let current = || {
        !handle
            .written_reports()
            .iter()
            .any(|r| r[2] == 9 && r[3] >> 4 == 3)
    };
    assert!(
        !apply_on(&shared, &settings, &connection, current)
            .await
            .unwrap()
    );
    let reports = handle.written_reports();
    assert_eq!(reports.last().unwrap()[3] >> 4, 9);
    assert_eq!(
        reports
            .iter()
            .filter(|r| r[2] == 9 && r[3] >> 4 == 3)
            .count(),
        12
    );
    assert!(
        apply_on(&shared, &settings, &connection, || true)
            .await
            .unwrap()
    );
    let again = handle.written_reports();
    assert!(
        !again[reports.len()..]
            .iter()
            .any(|r| r[2] == 10 || (r[2] == 12 && r[3] >> 4 == 0))
    );
    let (replacement, other) = keyboard(8, false).await;
    apply_on(&replacement, &settings, &connection, || true)
        .await
        .unwrap_err();
    assert!(other.written_reports().is_empty());
}

#[tokio::test]
async fn unknown_keyboard_with_identical_features_cannot_use_the_g512_dialect() {
    let (keyboard, handle) = keyboard(8, false).await;
    let other = SharedChannel::new(
        Arc::clone(keyboard.channel()),
        DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc33c,
        },
    );
    for error in [
        apply_on(
            &other,
            &AnalogSettings::default(),
            &Connection::new(&other),
            || true,
        )
        .await
        .unwrap_err(),
        scan_on(&other).await.unwrap_err(),
    ] {
        assert!(error.to_string().contains("unsupported analog"));
    }
    assert!(handle.written_reports().is_empty());
}
