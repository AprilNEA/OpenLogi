//! The Unifying receiver: arrival broadcasts, the arrival trigger and its retries, slot walks, and codename reads.

use std::time::Duration;

use hidpp::channel::SEND_RESPONSE_TIMEOUT;
use hidpp::protocol::DeviceIndex;
use hidpp::receiver::unifying::DeviceConnection;
use openlogi_core::device::{BatteryLevel, BatteryStatus};

use super::*;
use crate::channel::scripted::register_error;

/// Slot 1's offline re-broadcast. The exact wire bytes once misread as proof
/// that the online bit is stuck: `04 62 69 40` is an encrypted MX Master 2S
/// (wpid 0x4069) slot re-broadcast with bit 6 *set* — link not established,
/// device offline.
fn offline_mx_master_2s_arrival() -> DeviceConnection {
    let message = Message::Short(
        MessageHeader {
            device_index: DeviceIndex::new(1),
            sub_id: 0x41,
        },
        [0x04, 0x62, 0x69, 0x40],
    );
    let Some(UnifyingEvent::DeviceConnection(event)) = decode_notification(&message) else {
        panic!("expected a device-connection event");
    };
    assert!(!event.online, "bit 6 set must decode as offline");
    event
}

#[tokio::test]
async fn offline_slot_is_named_by_the_receiver_without_probing_the_device() {
    let event = offline_mx_master_2s_arrival();
    let (raw, handle) = ScriptedRawHidChannel::with_responder(|request| {
        match (request[1], request[2], request[3]) {
            // #447: the receiver keeps slot 1's name at sub-register 0x40,
            // so a stale pairing is named while its device is away.
            (0xff, 0x83, 0xb5) if request[4] == 0x40 => {
                let mut response = vec![0x11, 0xff, 0x83, 0xb5, 0x40, 0x0c];
                response.extend_from_slice(b"MX Master 2S");
                response.resize(20, 0);
                Some(response)
            }
            _ => panic!("an offline slot must not be probed: {request:02x?}"),
        }
    });
    let channel = scripted_channel(raw).await;
    let writes_before = handle.written_reports().len();

    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &ProbeTimeouts::DEFAULT,
    };
    let (device, _) = probe_unifying_slot(
        &channel,
        &event,
        &"SERIAL".into(),
        &host_lock::ReceiverRegisterPhase::uncontended(),
        pass,
    )
    .await;

    assert!(!device.online);
    assert_eq!(device.wpid, Some(0x4069));
    assert_eq!(device.codename.as_deref(), Some("MX Master 2S"));
    let writes = &handle.written_reports()[writes_before..];
    assert!(
        writes.iter().all(|report| report[1] == 0xff),
        "an offline slot must not be probed for features or battery: {writes:02x?}"
    );
}

#[tokio::test]
async fn offline_slot_name_read_is_bounded_when_the_receiver_drops_the_reply() {
    // The offline name read runs on every reconciliation under the register
    // phase, so a receiver that never answers it must cost the receiver's
    // short budget, not a full request timeout.
    let event = offline_mx_master_2s_arrival();
    let (raw, _) = ScriptedRawHidChannel::with_responder(|_| None);
    let channel = scripted_channel(raw).await;

    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &ProbeTimeouts::DEFAULT,
    };
    let started = Instant::now();
    let (device, _) = probe_unifying_slot(
        &channel,
        &event,
        &"SERIAL".into(),
        &host_lock::ReceiverRegisterPhase::uncontended(),
        pass,
    )
    .await;

    assert!(!device.online);
    assert_eq!(device.codename, None);
    let waited = started.elapsed();
    assert!(
        waited < SEND_RESPONSE_TIMEOUT,
        "the name read waited {waited:?}"
    );
}

#[tokio::test]
async fn hidpp10_slot_is_named_by_the_receiver_and_reports_its_battery() {
    // A Performance MX (wpid 0x101a, HID++ 1.0) re-broadcast online in slot 1.
    let message = Message::Short(
        MessageHeader {
            device_index: DeviceIndex::new(1),
            sub_id: 0x41,
        },
        [0x04, 0x22, 0x1a, 0x10],
    );
    let Some(UnifyingEvent::DeviceConnection(event)) = decode_notification(&message) else {
        panic!("expected a device-connection event");
    };
    let (raw, _) = ScriptedRawHidChannel::with_responder(|request| {
        match (request[1], request[2], request[3]) {
            // HID++ 2.0's ping reaches a HID++ 1.0 device as sub id 0x00.
            (0x01, 0x00, _) => Some(register_error(request, 0x01)),
            (0x01, 0x81, 0x0d) => Some(register_error(request, 0x02)),
            (0x01, 0x81, 0x07) => Some(vec![0x10, 0x01, 0x81, 0x07, 0x07, 0x00, 0x00]),
            // The receiver keeps slot 1's name at sub-register 0x40.
            (0xff, 0x83, 0xb5) if request[4] == 0x40 => {
                let mut response = vec![0x11, 0xff, 0x83, 0xb5, 0x40, 14];
                response.extend_from_slice(b"Performance MX");
                Some(response)
            }
            _ => panic!("unexpected request: {request:02x?}"),
        }
    });
    let channel = scripted_channel(raw).await;

    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &ProbeTimeouts::DEFAULT,
    };
    let (device, outcome) = probe_unifying_slot(
        &channel,
        &event,
        &"SERIAL".into(),
        &host_lock::ReceiverRegisterPhase::uncontended(),
        pass,
    )
    .await;

    assert_eq!(device.codename.as_deref(), Some("Performance MX"));
    assert_eq!(device.kind, DeviceKind::Mouse);
    assert!(
        device.hidpp10,
        "the GUI presumes only host-side tabs for it"
    );
    assert_eq!(
        device.capabilities, None,
        "no feature table: the UI keeps its kind-based fallback"
    );
    let battery = device.battery.expect("register 0x07 reports the battery");
    assert_eq!(battery.level, BatteryLevel::Full);
    assert_eq!(
        battery.percentage, None,
        "register 0x07 reports only a level"
    );
    assert!(
        matches!(outcome, CacheOutcome::Fresh(..)),
        "a completed HID++ 1.0 probe is memoized"
    );
}

/// A Unifying slot can be paired again with another device over the same
/// receiver channel, and its cache key would not change. A due refresh there
/// must ask what the device is, or the new device would carry the old one's
/// identity until [`REWALK_INTERVAL`] passed.
#[tokio::test]
async fn a_due_refresh_of_a_unifying_slot_identifies_its_device_again() {
    let message = Message::Short(
        MessageHeader {
            device_index: DeviceIndex::new(1),
            sub_id: 0x41,
        },
        [0x04, 0x22, 0x1a, 0x10],
    );
    let Some(UnifyingEvent::DeviceConnection(event)) = decode_notification(&message) else {
        panic!("expected a device-connection event");
    };
    // Only a probe asks for register 0x0d; a battery read of this device asks
    // for 0x07.
    let (raw, handle) = ScriptedRawHidChannel::with_responder(|request| {
        match (request[1], request[2], request[3]) {
            (0x01, 0x00, _) => Some(register_error(request, 0x01)),
            (0x01, 0x81, 0x0d) => Some(register_error(request, 0x02)),
            (0x01, 0x81, 0x07) => Some(vec![0x10, 0x01, 0x81, 0x07, 0x07, 0x00, 0x00]),
            (0xff, 0x83, 0xb5) => {
                let mut response = vec![0x11, 0xff, 0x83, 0xb5, 0x40, 14];
                response.extend_from_slice(b"Performance MX");
                Some(response)
            }
            _ => panic!("unexpected request: {request:02x?}"),
        }
    });
    let channel = scripted_channel(raw).await;
    let registers = host_lock::ReceiverRegisterPhase::uncontended();
    let identified = || {
        handle
            .written_reports()
            .iter()
            .filter(|report| report[1..4] == [0x01, 0x81, 0x0d])
            .count()
    };

    let mut cache = HashMap::new();
    let mut now = Instant::now();
    for refresh in 0..2 {
        let pass = PassContext {
            cache: &cache,
            now,
            subscriptions: None,
            timeouts: &ProbeTimeouts::DEFAULT,
        };
        let (_, outcome) =
            probe_unifying_slot(&channel, &event, &"SERIAL".into(), &registers, pass).await;
        assert_eq!(
            identified(),
            refresh + 1,
            "every due probe asks what the device is"
        );
        let CacheOutcome::Fresh(key, entry) = outcome else {
            panic!("a completed probe is memoized");
        };
        cache.insert(key, entry);
        now += REFRESH_INTERVAL + Duration::from_nanos(1);
    }
}

#[tokio::test]
async fn hidpp10_trackball_slot_takes_its_kind_from_the_arrival() {
    // #2202: an M570 (wpid 0x1028, HID++ 1.0) surfaced as Unknown. With no
    // feature table, the arrival nibble is its only kind source, and the GUI
    // picks the Buttons panel from it. `0x28` is the trackball nibble plus
    // the encryption bit, not a wire capture.
    let message = Message::Short(
        MessageHeader {
            device_index: DeviceIndex::new(1),
            sub_id: 0x41,
        },
        [0x04, 0x28, 0x28, 0x10],
    );
    let Some(UnifyingEvent::DeviceConnection(event)) = decode_notification(&message) else {
        panic!("expected a device-connection event");
    };
    let (raw, _) = ScriptedRawHidChannel::with_responder(|request| {
        match (request[1], request[2], request[3]) {
            (0x01, 0x00, _) => Some(register_error(request, 0x01)),
            (0x01, 0x81, 0x0d | 0x07) => Some(register_error(request, 0x02)),
            (0xff, 0x83, 0xb5) if request[4] == 0x40 => {
                let mut response = vec![0x11, 0xff, 0x83, 0xb5, 0x40, 4];
                response.extend_from_slice(b"M570");
                // A long report is 20 bytes; a shorter one is dropped.
                response.resize(20, 0);
                Some(response)
            }
            _ => panic!("unexpected request: {request:02x?}"),
        }
    });
    let channel = scripted_channel(raw).await;

    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &ProbeTimeouts::DEFAULT,
    };
    let (device, _) = probe_unifying_slot(
        &channel,
        &event,
        &"SERIAL".into(),
        &host_lock::ReceiverRegisterPhase::uncontended(),
        pass,
    )
    .await;

    assert_eq!(device.codename.as_deref(), Some("M570"));
    assert_eq!(device.kind, DeviceKind::Trackball);
    assert_eq!(device.capabilities, None);
    assert!(device.hidpp10);
}

/// The feature table of a K470 (wpid 0x4075, firmware RQK 71.00.B0002) after
/// the root, as `(feature id, type flags)`: Solaar's dump of that keyboard,
/// which #2444's reporter confirmed reports `0x1000` at index 5.
const K470_FEATURES: [(u16, u8); 19] = [
    (0x0001, 0),
    (0x0003, 0),
    (0x0005, 0),
    (0x0020, 0),
    (0x1000, 0),
    (0x1b04, 0),
    (0x1d4b, 0),
    (0x40a2, 0),
    (0x4100, 0),
    (0x4220, 0),
    (0x4521, 0),
    (0x1810, 0x60),
    (0x1830, 0x60),
    (0x1890, 0x60),
    (0x18a0, 0x60),
    (0x18b0, 0x60),
    (0x1df3, 0x60),
    (0x1e00, 0x40),
    (0x1868, 0x60),
];

/// What one request costs on a K470's link. On #2444's reporter's receiver
/// the first-sight walk finished inside 3.5 s on some runs and ran past it on
/// most: ~100 ms a request. Half as much again covers the receiver's other
/// slot walking at the same time.
const K470_REQUEST: Duration = Duration::from_millis(150);

/// The battery replies are the ones #2444's reporter read from a K470; the four
/// controls' ids are not a capture.
fn k470(request: &[u8]) -> Vec<u8> {
    const NAME: &[u8] = b"Wireless Keyboard";
    let mut response = vec![0; 20];
    response[..4].copy_from_slice(&request[..4]);
    response[0] = 0x11;
    let feature = match request[2] {
        0 => 0x0000,
        index => K470_FEATURES[usize::from(index) - 1].0,
    };
    match (feature, request[3] >> 4) {
        // Ping: HID++ 4.5.
        (0x0000, 1) => response[4..6].copy_from_slice(&[4, 5]),
        (0x0000, 0) => {
            let id = u16::from_be_bytes([request[4], request[5]]);
            let index = K470_FEATURES
                .iter()
                .position(|&(feature, _)| feature == id)
                .map_or(0, |position| position + 1);
            response[4] = u8::try_from(index).unwrap();
        }
        (0x0001, 0) => response[4] = u8::try_from(K470_FEATURES.len()).unwrap(),
        (0x0001, 1) => {
            let (id, flags) = K470_FEATURES[usize::from(request[4]) - 1];
            response[4..6].copy_from_slice(&id.to_be_bytes());
            response[6] = flags;
        }
        // Two entities; no unit id, model id, transport or serial number.
        (0x0003, 0) => response[4] = 2,
        (0x0005, 0) => response[4] = u8::try_from(NAME.len()).unwrap(),
        (0x0005, 1) => {
            let start = usize::from(request[4]);
            let chunk = &NAME[start..NAME.len().min(start + 16)];
            response[4..4 + chunk.len()].copy_from_slice(chunk);
        }
        // Device type 0: keyboard.
        (0x0005, 2) => response[4] = 0,
        // 30, next level 5, discharging.
        (0x1000, 0) => response[4..7].copy_from_slice(&[0x1e, 0x05, 0x00]),
        // Two levels, no mileage.
        (0x1000, 1) => response[4..6].copy_from_slice(&[0x02, 0x00]),
        (0x1b04, 0) => response[4] = 4,
        (0x1b04, 1) => response[4..6].copy_from_slice(&[0x00, 0xc0 + request[4]]),
        _ => panic!("unexpected request: {request:02x?}"),
    }
    response
}

#[tokio::test]
async fn a_slow_keyboards_first_sight_walk_fits_the_unifying_slot_budget() {
    // #2444: a K470 on a C534 Nano receiver surfaced as an unknown keyboard
    // without a battery. Its first-sight walk ran past the 3.5 s slot budget,
    // a cut-off walk caches nothing, and every retry ran it again under the
    // same budget. `0x21` is the keyboard nibble plus the encryption bit.
    let message = Message::Short(
        MessageHeader {
            device_index: DeviceIndex::new(1),
            sub_id: 0x41,
        },
        [0x04, 0x21, 0x75, 0x40],
    );
    let Some(UnifyingEvent::DeviceConnection(event)) = decode_notification(&message) else {
        panic!("expected a device-connection event");
    };
    assert!(event.online);
    let (raw, handle) = ScriptedRawHidChannel::with_responder(|request| Some(k470(request)));
    let channel = scripted_channel(raw).await;
    let writes_before = handle.written_reports().len();

    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &ProbeTimeouts::DEFAULT,
    };
    let (device, outcome) = probe_unifying_slot(
        &channel,
        &event,
        &"pid:c534".into(),
        &host_lock::ReceiverRegisterPhase::uncontended(),
        pass,
    )
    .await;

    assert_eq!(device.codename.as_deref(), Some("Wireless Keyboard"));
    assert_eq!(device.kind, DeviceKind::Keyboard);
    let battery = device.battery.expect("0x1000 reports the battery");
    assert_eq!(battery.status, BatteryStatus::Discharging);
    assert!(
        matches!(outcome, CacheOutcome::Fresh(..)),
        "a completed walk is memoized, so later passes only re-read the battery"
    );

    // The agent also reads the lock-key state (`0x4220`) once per connection,
    // inside the same budget; this pass has no event subscriptions to do it.
    let requests = handle.written_reports().len() - writes_before + 1;
    let walk = K470_REQUEST * u32::try_from(requests).unwrap();
    assert!(
        walk <= UNIFYING_SLOT_PROBE_TIMEOUT,
        "{requests} requests take {walk:?} on a K470 link, past the \
         {UNIFYING_SLOT_PROBE_TIMEOUT:?} first-sight budget"
    );
}

#[test]
fn unifying_arrival_liveness_survives_missing_feature_data() {
    let device = assemble_unifying_device(
        DeviceIndex::new(1),
        None,
        0x40b8,
        DeviceKind::Mouse,
        ProbedFeatures::default(),
        true,
        0,
    );
    assert!(device.online);
    assert_eq!(device.wpid, Some(0x40b8));
    assert_eq!(device.kind, DeviceKind::Mouse);
    assert!(
        !device.hidpp10,
        "a probe that did not complete says nothing of the protocol"
    );
}

#[tokio::test]
async fn unifying_arrival_trigger_retries_one_transient_failure() {
    let mut attempts = 0;

    let result = retry_arrival_trigger(
        || {
            attempts += 1;
            std::future::ready((attempts > 1).then_some(()).ok_or("transient"))
        },
        std::time::Duration::from_secs(1),
        std::time::Duration::ZERO,
    )
    .await;

    assert_eq!(result, Some(()));
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn unifying_arrival_trigger_surfaces_a_persistent_failure() {
    let mut attempts = 0;

    let result = retry_arrival_trigger(
        || {
            attempts += 1;
            std::future::ready(Err::<(), _>("persistent"))
        },
        std::time::Duration::from_secs(1),
        std::time::Duration::ZERO,
    )
    .await;

    assert_eq!(result, None);
    assert_eq!(attempts, 2);
}

#[tokio::test]
async fn unifying_arrival_trigger_bounds_two_stalled_attempts() {
    let attempt_timeout = std::time::Duration::from_millis(1);
    let retry_delay = std::time::Duration::from_millis(1);
    let mut attempts = 0;

    let result = tokio::time::timeout(
        std::time::Duration::from_millis(100),
        retry_arrival_trigger(
            || {
                attempts += 1;
                std::future::pending::<Result<(), &str>>()
            },
            attempt_timeout,
            retry_delay,
        ),
    )
    .await
    .expect("the trigger retry must finish inside its caller's budget");

    assert_eq!(result, None);
    assert_eq!(attempts, 2);
}

#[test]
fn codename_reads_len_prefixed_name() {
    // wire-verified MX Master 2S reply: `40 0c "MX Master 2S"` then padding.
    let mut buf = vec![0x40, 0x0c];
    buf.extend_from_slice(b"MX Master 2S");
    buf.extend_from_slice(&[0u8; 2]); // trailing bytes of the 16-byte register
    assert_eq!(parse_codename(&buf).as_deref(), Some("MX Master 2S"));
}

#[test]
fn codename_clamps_overlong_len() {
    // a bogus length byte must not over-read past the buffer.
    let buf = [0x40, 0xff, b'h', b'i'];
    assert_eq!(parse_codename(&buf).as_deref(), Some("hi"));
}

#[test]
fn codename_rejects_short_response() {
    assert_eq!(parse_codename(&[0x40]), None);
}

/// A G700 at `device` answering the probe's register reads: `0x07` battery
/// full, `0x0D` refused, `0x63` 850 dpi (raw 36), `0x64` 4 ms. Its receiver
/// refuses `0xB5` — the c531 answers no pairing or name sub-register.
fn g700_registers(request: &[u8], device: u8) -> Option<Vec<u8>> {
    if request[1] == 0xff && request[2..4] == [0x83, 0xb5] {
        return Some(register_error(request, 0x03));
    }
    if request[1] != device {
        return None;
    }
    match (request[0], request[2], request[3]) {
        // HID++ 2.0's ping reaches a HID++ 1.0 device as sub id 0x00.
        (0x10, 0x00, _) => Some(register_error(request, 0x01)),
        (0x10, 0x81, 0x0d) => Some(register_error(request, 0x02)),
        (0x10, 0x81, 0x07) => Some(vec![0x10, device, 0x81, 0x07, 0x07, 0x00, 0x00]),
        (0x10, 0x81, 0x0f) => Some(vec![0x10, device, 0x81, 0x0f, 0x00, 0x02, 0x00]),
        (0x10, 0x81, 0x64) => Some(vec![0x10, device, 0x81, 0x64, 0x04, 0x00, 0x00]),
        (0x10, 0x83, 0x63) => {
            let mut reply = vec![0x11, device, 0x83, 0x63, 36, 0, 36, 0];
            reply.resize(20, 0);
            Some(reply)
        }
        _ => panic!("unexpected request: {request:02x?}"),
    }
}

/// The capabilities a G700 measures to: its DPI, its report rate and the
/// bindings of its onboard profiles.
fn g700_capabilities() -> Capabilities {
    Capabilities {
        pointer: true,
        report_rate: true,
        flash_bindings: true,
        ..Capabilities::default()
    }
}

#[tokio::test]
async fn g700_slot_measures_its_dpi_and_report_rate_registers() {
    // The arrival the G700 broadcast behind its c531 receiver, captured on
    // hardware: slot 1, WPID 0x1023.
    let message = Message::Short(
        MessageHeader {
            device_index: DeviceIndex::new(1),
            sub_id: 0x41,
        },
        [0x07, 0x12, 0x23, 0x10],
    );
    let Some(UnifyingEvent::DeviceConnection(event)) = decode_notification(&message) else {
        panic!("expected a device-connection event");
    };
    assert_eq!(event.wpid, 0x1023);
    let (raw, _) =
        ScriptedRawHidChannel::with_dynamic_responder(|request| g700_registers(request, 1));
    let channel = scripted_channel(raw.presenting_as(0xc531)).await;

    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &ProbeTimeouts::DEFAULT,
    };
    let (device, outcome) = probe_unifying_slot(
        &channel,
        &event,
        &"500F9BB6".into(),
        &host_lock::ReceiverRegisterPhase::uncontended(),
        pass,
    )
    .await;

    assert_eq!(device.kind, DeviceKind::Mouse);
    assert_eq!(
        device.codename.as_deref(),
        Some("G700"),
        "the c531 names no device, so the registry does"
    );
    assert_eq!(device.capabilities, Some(g700_capabilities()));
    let battery = device.battery.expect("register 0x07 reports the battery");
    assert_eq!(battery.level, BatteryLevel::Full);
    assert!(
        matches!(outcome, CacheOutcome::Fresh(..)),
        "a completed register probe is memoized"
    );
}

#[tokio::test]
async fn another_hidpp10_slot_behind_a_g700_receiver_measures_nothing() {
    // Slot 2 is not where the G700 answers, so its registers are not read
    // as a G700's: the probe stops at the battery register.
    let message = Message::Short(
        MessageHeader {
            device_index: DeviceIndex::new(2),
            sub_id: 0x41,
        },
        [0x07, 0x12, 0x23, 0x10],
    );
    let Some(UnifyingEvent::DeviceConnection(event)) = decode_notification(&message) else {
        panic!("expected a device-connection event");
    };
    let (raw, handle) =
        ScriptedRawHidChannel::with_dynamic_responder(|request| g700_registers(request, 2));
    let channel = scripted_channel(raw.presenting_as(0xc531)).await;
    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &ProbeTimeouts::DEFAULT,
    };

    let (device, _) = probe_unifying_slot(
        &channel,
        &event,
        &"500F9BB6".into(),
        &host_lock::ReceiverRegisterPhase::uncontended(),
        pass,
    )
    .await;

    assert_eq!(device.capabilities, None);
    assert!(
        handle
            .written_reports()
            .iter()
            .all(|report| !matches!(report[3], 0x63 | 0x64)),
        "no pointer register is read"
    );
}

#[tokio::test]
async fn a_g700_on_its_cable_is_probed_under_its_register_phase() {
    let mut info = scripted_node_info(&format!("g700-cable-{}", std::process::id()));
    info.usb.product = 0xc06b;
    // The cable answers at 0xFF.
    let (raw, _) =
        ScriptedRawHidChannel::with_dynamic_responder(|request| g700_registers(request, 0xff));
    let channel = scripted_channel(raw.presenting_as(0xc06b)).await;
    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &ProbeTimeouts::DEFAULT,
    };

    // Another process holding the node's phase defers the probe.
    let held = host_lock::try_lock(&host_lock::node_lock_name(&info.id))
        .unwrap()
        .expect("the test takes the phase first");
    let timeouts = ProbeTimeouts {
        register_lock: Duration::from_millis(50),
        ..ProbeTimeouts::DEFAULT
    };
    let deferred = probe_one(
        info.clone(),
        Arc::clone(&channel),
        PassContext {
            timeouts: &timeouts,
            ..pass
        },
    )
    .await;
    assert!(matches!(deferred.result, ProbeResult::Deferred));
    drop(held);

    let probe = probe_one(info, channel, pass).await;

    let ProbeResult::Healthy(Some(inventory)) = probe.result else {
        panic!("the cable is a device");
    };
    let [device] = inventory.paired.as_slice() else {
        panic!("one device: {:?}", inventory.paired);
    };
    assert_eq!(device.slot, DIRECT_DEVICE_INDEX);
    assert_eq!(device.capabilities, Some(g700_capabilities()));
    assert!(device.battery.is_some());
}
