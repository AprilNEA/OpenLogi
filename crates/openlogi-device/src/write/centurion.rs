//! Logitech Centurion, the vendor protocol the G PRO X3 LIGHTSPEED dongle
//! speaks on its `0xffa0` control collection.
//!
//! Centurion is not HID++: the dongle answers request/response frames over raw
//! 64-byte reports whose first data byte is the magic `0x23`, and the headset
//! behind the dongle is reached through a *bridge* feature that forwards
//! sub-messages to the headset. Feature indexes are discovered at runtime with
//! the sub-device's Root `getFeature`, never hardcoded — they differ between
//! dongles.
//!
//! The wire format was verified byte-for-byte against the `HeadsetControl`
//! driver for this headset and a recorded capture of the user's own dongle;
//! see the framing tests at the bottom of this module for the exact exchanges.

use std::future::Future;
use std::time::Duration;

use openlogi_core::device::{BatteryInfo, BatteryStatus};
use openlogi_core::hid::SidetoneLevel;
use tracing::debug;

use crate::backend::{BackendError, HidBackend, RawIo};
use crate::channel::route::{DeviceRoute, find_raw_route_node};
use crate::inventory::mappings::legacy_battery_level_from_percentage;

use super::{HidppOperation, WriteError, device_lock};

/// Full width of one vendor report: the report id `0x50` plus 63 data bytes.
const FRAME_LEN: usize = 64;
/// The vendor collection's HID report id. IOKit consumes it as the report id;
/// hidraw passes it through as the first byte.
const REPORT_ID: u8 = 0x50;
/// First data byte of every Centurion frame.
const MAGIC: u8 = 0x23;
/// Software id stamped into the low nibble of every request's function byte.
const SOFTWARE_ID: u8 = 0x01;
/// Read requests carry function `0x00`, writes `0x10`; with the software id
/// those become the function bytes `0x01` and `0x11`.
const FUNCTION_READ: u8 = 0x00;
const FUNCTION_WRITE: u8 = 0x10;
/// The dongle-side Root feature, whose `getFeature` finds everything else.
const FEATURE_ROOT: u8 = 0x00;
/// The Centurion bridge feature id, looked up once per exchange.
const FEATURE_BRIDGE: u16 = 0x0003;
/// Battery state-of-charge feature id.
const FEATURE_BATTERY: u16 = 0x0104;
/// Auto-sleep (inactive time) feature id.
const FEATURE_AUTO_SLEEP: u16 = 0x0108;
/// Sidetone feature id.
const FEATURE_SIDETONE: u16 = 0x0604;
/// Reads per request loop. Counts frames skipped as not-yours, not timeouts.
const POLL_ATTEMPTS: usize = 8;
/// How long one input report may take before the request is abandoned.
const READ_TIMEOUT: Duration = Duration::from_millis(500);
/// How long one output report may take before the write is abandoned.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// The largest sub-message the bridge carries in a single fragment. Features
/// OpenLogi ships never approach it, so fragmentation is not implemented.
const MAX_SINGLE_BRIDGE_PAYLOAD: usize = 56;
/// The sidetone microphone the G522/PRO X3 sidetone write addresses.
const SIDETONE_MIC_ID: u8 = 0x01;
/// The fixed second parameter of a sidetone write; `0xFF` is what G HUB and
/// HeadsetControl both send for "the" microphone.
const SIDETONE_MIC_SELECTOR: u8 = 0xFF;
/// The highest sidetone step the device accepts.
const SIDETONE_DEVICE_MAX: u8 = 9;
/// Minutes bounds of the inactive-time setting.
const INACTIVE_TIME_MAX_MINUTES: u8 = 90;

/// Why one Centurion exchange failed, before it becomes a [`WriteError`].
///
/// The timeouts are stage-specific at the public boundary — discovery, sidetone,
/// and battery/inactive-time map onto different [`WriteError`] shapes — so the
/// loops below report the bare outcome and each public entry point maps it.
#[derive(Debug)]
enum ExchangeError {
    /// The exchange went past its polling window without an answer.
    Timeout,
    /// The sub-device's feature table does not list `feature_id`.
    FeatureAbsent(u16),
    /// The bridge or the headset rejected the request.
    Rejected(&'static str),
    /// A frame violated the protocol's shape.
    Protocol(&'static str),
    /// The bridge reports no headset connected behind it.
    Offline,
    /// The backend's raw channel failed.
    Backend(BackendError),
}

/// Map a discovery-phase failure: a timeout means the bridge or the feature
/// table never answered.
fn discovery_failure(error: ExchangeError) -> WriteError {
    timeout_as(error, HidppOperation::ResolveFeature)
}

/// Map [`ExchangeError::Timeout`] onto `operation`'s [`WriteError`], leaving
/// every other outcome to [`exchange_failure`].
fn timeout_as(error: ExchangeError, operation: HidppOperation) -> WriteError {
    exchange_failure(error, WriteError::RequestTimedOut { operation })
}

/// Map one Centurion exchange failure onto its [`WriteError`], with `timed_out`
/// the shape a timeout takes where this entry point reports it.
///
/// Only the timeout varies by entry point: sidetone and discovery have a typed
/// [`HidppOperation`] variant and pass it through [`timeout_as`], while the
/// battery and inactive-time reads and writes have no variant yet — they earn
/// precise ones in the agent polling pass — and pass text instead.
fn exchange_failure(error: ExchangeError, timed_out: WriteError) -> WriteError {
    match error {
        ExchangeError::Timeout => timed_out,
        ExchangeError::FeatureAbsent(feature_id) => WriteError::FeatureUnsupported {
            feature_hex: feature_id,
        },
        ExchangeError::Rejected(message) | ExchangeError::Protocol(message) => {
            WriteError::Hidpp(message.to_owned())
        }
        ExchangeError::Offline => {
            WriteError::Hidpp("the headset is powered off or not connected".to_owned())
        }
        ExchangeError::Backend(error) => error.into(),
    }
}

// ---------------------------------------------------------------------------
// Framing
// ---------------------------------------------------------------------------

/// Build the full 64-byte report that carries `payload`.
///
/// The first byte is the vendor collection's report id and the next the
/// Centurion magic; the length byte counts the payload plus one (the flags
/// byte that follows).
fn build_frame(payload: &[u8], flags: u8) -> [u8; FRAME_LEN] {
    assert!(
        payload.len() + 3 <= FRAME_LEN,
        "Centurion payload exceeds one report"
    );
    let mut frame = [0u8; FRAME_LEN];
    frame[0] = REPORT_ID;
    frame[1] = MAGIC;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the assert above bounds the payload to 60 bytes"
    )]
    let length = payload.len() as u8 + 1;
    frame[2] = length;
    frame[3] = flags;
    frame[4..4 + payload.len()].copy_from_slice(payload);
    frame
}

/// Extract the payload of one input report, or `None` when it is not a
/// Centurion frame.
///
/// What the host's raw read prepends differs by platform: hidraw passes the
/// report id through (`[0x50, 0x23, …]`) while IOKit consumes it and returns
/// data only (`[0x23, …]`). Find the magic and read the frame relative to it:
/// the length byte counts the payload plus one, and the frame is valid when
/// that many bytes fit after the magic.
fn parse_frame(report: &[u8]) -> Option<&[u8]> {
    let offset = if report.first() == Some(&MAGIC) {
        0
    } else if report.get(1) == Some(&MAGIC) {
        1
    } else {
        return None;
    };
    let length = usize::from(*report.get(offset + 1)?);
    let end = offset.checked_add(2)?.checked_add(length)?;
    if length <= 1 || end > report.len() {
        return None;
    }
    Some(&report[offset + 3..end])
}

/// Build a direct (dongle-side) request payload: feature index, function byte,
/// parameters.
fn direct_payload(feature_index: u8, function: u8, params: &[u8]) -> Vec<u8> {
    let mut payload = vec![feature_index, (function & 0xF0) | SOFTWARE_ID];
    payload.extend_from_slice(params);
    payload
}

/// Build the sub-message the bridge forwards to the headset: a leading zero,
/// the feature index, the function byte, parameters.
fn bridge_sub_message(sub_index: u8, function: u8, params: &[u8]) -> Vec<u8> {
    let mut message = vec![0x00, sub_index, (function & 0xF0) | SOFTWARE_ID];
    message.extend_from_slice(params);
    message
}

/// Build the bridge envelope that carries `sub_message`: the bridge index, the
/// fragment-send function with the software id, the sub-message size (12-bit,
/// split across two bytes), then the sub-message itself.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the 12-bit masks bound both size bytes to u8 range"
)]
fn bridge_envelope(bridge: u8, sub_message: &[u8]) -> Vec<u8> {
    let size = sub_message.len();
    let mut envelope = vec![
        bridge,
        FUNCTION_WRITE | SOFTWARE_ID,
        ((size >> 8) & 0x0F) as u8,
        (size & 0xFF) as u8,
    ];
    envelope.extend_from_slice(sub_message);
    envelope
}

// ---------------------------------------------------------------------------
// Frame classification
// ---------------------------------------------------------------------------

/// Whether the frame is the dongle rejecting a bridge request before it
/// acknowledges it — the shape a disconnected headset produces.
fn is_rejection_probe(payload: &[u8], bridge: u8) -> bool {
    payload.len() >= 4
        && payload[0] == 0xFF
        && payload[1] == bridge
        && payload[2] == (FUNCTION_WRITE | SOFTWARE_ID)
}

/// Whether the frame is the dongle's connection event for `bridge`:
/// `[bridge, 0x00, 0x00, connected]`, sent when the headset powers on or off.
fn is_connection_event(payload: &[u8], bridge: u8) -> bool {
    payload.len() >= 4 && payload[0] == bridge && payload[1] == 0x00
}

/// Whether the frame answers the request for sub-device feature `sub_index`.
///
/// The normal shape puts the sub index at byte 5; a rejection puts `0xFF`
/// there and the real sub index at byte 6.
fn is_bridge_response_for(payload: &[u8], sub_index: u8) -> bool {
    if payload.len() < 6 {
        return false;
    }
    if payload[4] != 0x00 {
        return false;
    }
    if payload[5] == sub_index {
        return true;
    }
    payload[5] == 0xFF && payload.len() >= 7 && payload[6] == sub_index
}

/// The function byte a result frame carries for a request of `function`.
///
/// A write draws an echo of its own function byte (`0x11`) before the result,
/// which answers with function `0x00`; a read's result answers with the read
/// function plus the software id (`0x01`). Skipping the echo is what lets the
/// result frame — the one carrying the headset's confirmed values — be what
/// the caller sees, instead of the empty-parameter echo HeadsetControl returns
/// for writes.
fn result_function(function: u8) -> u8 {
    match function {
        FUNCTION_WRITE => 0x00,
        _ => function | SOFTWARE_ID,
    }
}

/// Whether a bridge status reply says no headset is connected: parameters 2
/// and 3 count the connected headsets, and zero of them means the headset
/// behind the bridge is gone.
fn is_bridge_status_disconnected(params: &[u8]) -> bool {
    params.len() >= 4 && params[2] == 0x00 && params[3] == 0x00
}

// ---------------------------------------------------------------------------
// Payload codecs
// ---------------------------------------------------------------------------

/// Decode a battery state-of-charge reply: `params[0]` is the percentage and
/// `params[2]` the charging state, where 1 and 2 mean charging. `params[1]`
/// is an opaque constant the protocol does not define; leave it unmodeled.
fn parse_battery_params(params: &[u8]) -> Result<BatteryInfo, ExchangeError> {
    let Some(&level) = params.first() else {
        return Err(ExchangeError::Protocol(
            "the Centurion battery reply was empty",
        ));
    };
    if level > 100 {
        return Err(ExchangeError::Protocol(
            "the Centurion battery percentage is out of range",
        ));
    }
    let status = match params.get(2) {
        Some(1 | 2) => BatteryStatus::Charging,
        _ => BatteryStatus::Discharging,
    };
    Ok(BatteryInfo {
        percentage: Some(level),
        level: legacy_battery_level_from_percentage(level),
        status,
    })
}

/// The sidetone step a percentage falls into, following G HUB's band table.
///
/// The bands are uneven — the top one is six percent wide — and HeadsetControl
/// maps linearly instead; the G HUB table is what the headset's own companion
/// app shows, so it is the one followed here.
fn sidetone_step_for(level: SidetoneLevel) -> u8 {
    match level.percent() {
        0..=5 => 0,
        6..=16 => 1,
        17..=27 => 2,
        28..=38 => 3,
        39..=49 => 4,
        50..=61 => 5,
        62..=72 => 6,
        73..=83 => 7,
        84..=94 => 8,
        _ => 9,
    }
}

/// The percentage each device sidetone step reads back as, picked as the
/// midpoint of its G HUB band so every step round-trips inside its own band.
const SIDETONE_BAND_MIDPOINTS: [u8; 10] = [2, 11, 22, 33, 44, 55, 67, 78, 89, 97];

/// Decode a sidetone reply: the level sits at `params[3]` as a device step
/// (`0..=9`), validated as the G522 driver validates it.
fn parse_sidetone_params(params: &[u8]) -> Result<SidetoneLevel, ExchangeError> {
    if params.len() < 4 {
        return Err(ExchangeError::Protocol(
            "the Centurion sidetone reply was too short",
        ));
    }
    let step = params[3];
    if step > SIDETONE_DEVICE_MAX {
        return Err(ExchangeError::Protocol(
            "the Centurion sidetone step is out of range",
        ));
    }
    let percent = SIDETONE_BAND_MIDPOINTS[usize::from(step)];
    SidetoneLevel::try_new(percent).map_err(|_| {
        ExchangeError::Protocol("the Centurion sidetone band midpoint is out of range")
    })
}

/// Build the parameters of a sidetone write: the microphone, the fixed
/// selector, and the step.
fn sidetone_write_params(level: SidetoneLevel) -> [u8; 3] {
    [
        SIDETONE_MIC_ID,
        SIDETONE_MIC_SELECTOR,
        sidetone_step_for(level),
    ]
}

/// Decode an auto-sleep reply: `[minutes, lights_dim, lights_off]`. The two
/// lighting timers are preserved by writes but not modeled.
fn parse_inactive_time_params(params: &[u8]) -> Result<u8, ExchangeError> {
    if params.len() < 3 {
        return Err(ExchangeError::Protocol(
            "the Centurion auto-sleep reply was too short",
        ));
    }
    let minutes = params[0];
    if minutes > INACTIVE_TIME_MAX_MINUTES {
        return Err(ExchangeError::Protocol(
            "the Centurion inactive-time minutes are out of range",
        ));
    }
    Ok(minutes)
}

// ---------------------------------------------------------------------------
// I/O
// ---------------------------------------------------------------------------

/// Write one frame, bounded so a stuck transport cannot hang the caller.
async fn write_frame(io: &mut dyn RawIo, frame: &[u8; FRAME_LEN]) -> Result<(), ExchangeError> {
    match tokio::time::timeout(WRITE_TIMEOUT, io.write_output_report(frame)).await {
        Ok(result) => result.map_err(ExchangeError::Backend),
        Err(_elapsed) => Err(ExchangeError::Timeout),
    }
}

/// Read one input report, bounded the same way. A timeout here abandons the
/// whole request, as HeadsetControl's read timeout does.
async fn read_report(io: &mut dyn RawIo, buf: &mut [u8]) -> Result<usize, ExchangeError> {
    match tokio::time::timeout(READ_TIMEOUT, io.read_input_report(buf)).await {
        Ok(result) => result.map_err(ExchangeError::Backend),
        Err(_elapsed) => Err(ExchangeError::Timeout),
    }
}

/// Send one request straight to the dongle's own feature table and return the
/// parameters it answered with.
///
/// Frames that are not for `feature_index` — or, with `match_function`, not
/// echoing the request's function byte — are skipped, up to [`POLL_ATTEMPTS`]
/// reads.
async fn direct_request(
    io: &mut dyn RawIo,
    feature_index: u8,
    function: u8,
    params: &[u8],
    match_function: bool,
) -> Result<Vec<u8>, ExchangeError> {
    let frame = build_frame(&direct_payload(feature_index, function, params), 0x00);
    write_frame(io, &frame).await?;
    let function_byte = (function & 0xF0) | SOFTWARE_ID;
    for _ in 0..POLL_ATTEMPTS {
        let mut report = [0u8; FRAME_LEN];
        let filled = read_report(io, &mut report).await?;
        let Some(payload) = parse_frame(&report[..filled]) else {
            continue;
        };
        if payload.len() < 2 {
            continue;
        }
        if payload[0] != feature_index {
            continue;
        }
        if match_function && payload[1] != function_byte {
            continue;
        }
        return Ok(payload[2..].to_vec());
    }
    Err(ExchangeError::Timeout)
}

/// Ask the bridge directly whether a headset is connected, turning `original`
/// into [`ExchangeError::Offline`] only when the bridge says so.
///
/// A disconnected dongle may reject a bridge request or acknowledge it with no
/// subsequent reply; the status query distinguishes the two from other bridge
/// failures, and an unclear answer keeps the original error.
async fn probe_offline(io: &mut dyn RawIo, bridge: u8, original: ExchangeError) -> ExchangeError {
    match direct_request(io, bridge, FUNCTION_READ, &[], true).await {
        Ok(status) if is_bridge_status_disconnected(&status) => ExchangeError::Offline,
        _ => original,
    }
}

/// Send one request to a headset-side feature through the dongle's bridge, and
/// return the parameters the feature answered with.
///
/// The loop mirrors HeadsetControl's bridge loop exactly — a pre-acknowledgment
/// rejection probe, bridge-index match, connection-event check, function
/// nibble check, acknowledgment, sub-device match — with one deviation: a
/// write's echo of its own function byte is skipped so the result frame, which
/// carries the headset's confirmed values, is what the caller gets.
async fn bridge_request(
    io: &mut dyn RawIo,
    bridge: u8,
    sub_index: u8,
    function: u8,
    params: &[u8],
) -> Result<Vec<u8>, ExchangeError> {
    let sub_message = bridge_sub_message(sub_index, function, params);
    if sub_message.len() > MAX_SINGLE_BRIDGE_PAYLOAD {
        return Err(ExchangeError::Protocol(
            "the Centurion bridge message is too long to fragment",
        ));
    }
    let envelope = bridge_envelope(bridge, &sub_message);
    let frame = build_frame(&envelope, 0x00);
    write_frame(io, &frame).await?;

    let mut acknowledged = false;
    for _ in 0..POLL_ATTEMPTS {
        let mut report = [0u8; FRAME_LEN];
        let filled = match read_report(io, &mut report).await {
            Ok(filled) => filled,
            // A read timeout after the acknowledgment means the headset never
            // answered; check whether it is simply gone before reporting it.
            Err(ExchangeError::Timeout) if acknowledged => {
                return Err(probe_offline(io, bridge, ExchangeError::Timeout).await);
            }
            Err(other) => return Err(other),
        };
        let Some(payload) = parse_frame(&report[..filled]) else {
            continue;
        };

        // The dongle can reject a bridge request before acknowledging it when
        // no headset is connected. Verify the connection status rather than
        // assuming every rejection means the headset is offline.
        if is_rejection_probe(payload, bridge) {
            return Err(probe_offline(
                io,
                bridge,
                ExchangeError::Rejected("the Centurion bridge rejected the request"),
            )
            .await);
        }
        if payload.len() < 2 || payload[0] != bridge {
            continue;
        }
        if is_connection_event(payload, bridge) {
            if payload[3] == 0x00 {
                return Err(ExchangeError::Offline);
            }
            continue;
        }
        let function_sw = payload[1];
        if (function_sw >> 4) != (FUNCTION_WRITE >> 4) {
            continue;
        }
        if (function_sw & 0x0F) == SOFTWARE_ID {
            acknowledged = true;
            continue;
        }
        if (function_sw & 0x0F) != 0x00 {
            continue;
        }
        if !is_bridge_response_for(payload, sub_index) {
            continue;
        }

        // The bridge forwarded the request but the headset's sub-device rejected
        // it. Check this before the echo skip below: AutoSleep's sub index
        // (0x11) equals the write function byte the echo carries at payload[6],
        // so a rejection frame would otherwise be mistaken for an echo. A
        // connected headset answers with this, so it is not an offline probe.
        if payload[5] == 0xFF {
            return Err(ExchangeError::Rejected(
                "the Centurion sub-device rejected the request",
            ));
        }
        if payload.len() < 7 {
            return Err(ExchangeError::Protocol(
                "the Centurion bridge response was malformed",
            ));
        }
        // A write draws an echo of its own function byte before the result; skip
        // it so the result frame — the one carrying the headset's confirmed
        // values — is what the caller sees, instead of the empty echo
        // HeadsetControl returns for writes.
        if payload[6] == (FUNCTION_WRITE | SOFTWARE_ID) {
            continue;
        }
        if payload[6] == result_function(function) {
            return Ok(payload[7..].to_vec());
        }
        // Any other function byte: neither the echo nor this request's result;
        // keep polling.
    }

    // The polling window closed without a result. A request the bridge never
    // acknowledged means the dongle itself did not answer; one it acknowledged
    // means the headset behind it stayed silent, so check whether it is simply
    // gone before reporting the timeout.
    if acknowledged {
        return Err(probe_offline(io, bridge, ExchangeError::Timeout).await);
    }
    Err(ExchangeError::Timeout)
}

// ---------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------

/// Find the Centurion bridge feature index on the dongle's own feature table.
///
/// The dongle-side Root answers `getFeature` for the bridge feature with the
/// bridge's index; an empty or zero index means this dongle does not speak
/// Centurion at all. The lookup runs per exchange rather than being cached —
/// feature indexes differ between dongles, and discovery is two frames.
async fn discover_bridge(io: &mut dyn RawIo) -> Result<u8, ExchangeError> {
    let params = direct_request(
        io,
        FEATURE_ROOT,
        FUNCTION_READ,
        &FEATURE_BRIDGE.to_be_bytes(),
        true,
    )
    .await?;
    if params.is_empty() || params[0] == 0 {
        return Err(ExchangeError::Protocol(
            "Centurion bridge feature not found",
        ));
    }
    Ok(params[0])
}

/// Find the headset-side index of `feature_id`, looked up through the bridge.
///
/// The sub-device's Root answers `getFeature` with `[index, flags, version]`;
/// index 0 means the feature does not exist on this headset.
async fn discover_feature(
    io: &mut dyn RawIo,
    bridge: u8,
    feature_id: u16,
) -> Result<u8, ExchangeError> {
    let params = bridge_request(
        io,
        bridge,
        FEATURE_ROOT,
        FUNCTION_READ,
        &feature_id.to_be_bytes(),
    )
    .await?;
    if params.is_empty() || params[0] == 0 {
        return Err(ExchangeError::FeatureAbsent(feature_id));
    }
    Ok(params[0])
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Run one Centurion exchange against the device `route` reaches.
///
/// Takes the per-route device lock, resolves `route` to its raw node, opens
/// the bidirectional raw channel, and discovers the bridge and `feature_id`'s
/// index. The exchange closure then owns the channel for the request itself;
/// discovery failures always map through [`discovery_failure`], while the
/// exchange's own failures take `map_exchange`, the shape this entry point
/// reports them in.
async fn with_centurion<F, Fut, T>(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    feature_id: u16,
    map_exchange: fn(ExchangeError) -> WriteError,
    exchange: F,
) -> Result<T, WriteError>
where
    F: FnOnce(Box<dyn RawIo>, u8, u8) -> Fut,
    Fut: Future<Output = Result<T, ExchangeError>>,
{
    let _lock = device_lock(route).await;
    let node = find_raw_route_node(backend, route)
        .await?
        .ok_or(WriteError::DeviceNotFound)?;
    let mut io = backend.open_raw_io(&node).await?;
    let bridge = discover_bridge(io.as_mut())
        .await
        .map_err(discovery_failure)?;
    let feature_index = discover_feature(io.as_mut(), bridge, feature_id)
        .await
        .map_err(discovery_failure)?;
    debug!(route = %route, bridge, feature_index, "resolved a Centurion feature");
    exchange(io, bridge, feature_index)
        .await
        .map_err(map_exchange)
}

/// Read the sidetone level of the headset behind the Centurion dongle `route`
/// reaches.
pub async fn read_centurion_sidetone(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<SidetoneLevel, WriteError> {
    with_centurion(
        backend,
        route,
        FEATURE_SIDETONE,
        |error| timeout_as(error, HidppOperation::ReadSidetone),
        |mut io, bridge, feature_index| async move {
            let params =
                bridge_request(io.as_mut(), bridge, feature_index, FUNCTION_READ, &[]).await?;
            parse_sidetone_params(&params)
        },
    )
    .await
}

/// Set the sidetone level of the headset behind the Centurion dongle `route`
/// reaches, and return the level the headset confirms it settled on.
pub async fn write_centurion_sidetone(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    level: SidetoneLevel,
) -> Result<SidetoneLevel, WriteError> {
    with_centurion(
        backend,
        route,
        FEATURE_SIDETONE,
        |error| timeout_as(error, HidppOperation::WriteSidetone),
        |mut io, bridge, feature_index| async move {
            // The write result carries the same shape as the read — the
            // confirmed step at `params[3]` — so the caller sees the level the
            // headset settled on rather than the one it was asked for.
            let params = bridge_request(
                io.as_mut(),
                bridge,
                feature_index,
                FUNCTION_WRITE,
                &sidetone_write_params(level),
            )
            .await?;
            parse_sidetone_params(&params)
        },
    )
    .await
}

/// Read the battery state of the headset behind the Centurion dongle `route`
/// reaches.
pub async fn read_centurion_battery(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<BatteryInfo, WriteError> {
    with_centurion(
        backend,
        route,
        FEATURE_BATTERY,
        |error| {
            exchange_failure(
                error,
                WriteError::Hidpp("timed out reading the Centurion battery status".to_owned()),
            )
        },
        |mut io, bridge, feature_index| async move {
            let params =
                bridge_request(io.as_mut(), bridge, feature_index, FUNCTION_READ, &[]).await?;
            parse_battery_params(&params)
        },
    )
    .await
}

/// Read the inactive-time (auto-sleep) setting of the headset behind the
/// Centurion dongle `route` reaches, in minutes.
pub async fn read_centurion_inactive_time(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<u8, WriteError> {
    with_centurion(
        backend,
        route,
        FEATURE_AUTO_SLEEP,
        |error| {
            exchange_failure(
                error,
                WriteError::Hidpp("timed out reading the Centurion inactive time".to_owned()),
            )
        },
        |mut io, bridge, feature_index| async move {
            let params =
                bridge_request(io.as_mut(), bridge, feature_index, FUNCTION_READ, &[]).await?;
            parse_inactive_time_params(&params)
        },
    )
    .await
}

/// Set the inactive-time (auto-sleep) setting of the headset behind the
/// Centurion dongle `route` reaches, and return the minutes it confirms.
///
/// The write carries the two lighting inactivity timers the setting shares its
/// command with, so the current values are read back and preserved rather than
/// dropped. A request above the device's ceiling fails before any device I/O.
pub async fn write_centurion_inactive_time(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    minutes: u8,
) -> Result<u8, WriteError> {
    if minutes > INACTIVE_TIME_MAX_MINUTES {
        return Err(WriteError::Hidpp(format!(
            "the Centurion inactive time must be at most {INACTIVE_TIME_MAX_MINUTES} minutes"
        )));
    }
    with_centurion(
        backend,
        route,
        FEATURE_AUTO_SLEEP,
        |error| {
            exchange_failure(
                error,
                WriteError::Hidpp("timed out writing the Centurion inactive time".to_owned()),
            )
        },
        |mut io, bridge, feature_index| async move {
            let current =
                bridge_request(io.as_mut(), bridge, feature_index, FUNCTION_READ, &[]).await?;
            let Some(lights) = current.get(1..3) else {
                return Err(ExchangeError::Protocol(
                    "the Centurion auto-sleep reply was too short",
                ));
            };
            let confirmed = bridge_request(
                io.as_mut(),
                bridge,
                feature_index,
                FUNCTION_WRITE,
                &[minutes, lights[0], lights[1]],
            )
            .await?;
            parse_inactive_time_params(&confirmed)
        },
    )
    .await
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, PoisonError};

    use hidpp::channel::HidppChannel;

    use super::*;
    use crate::backend::{HotplugStream, NodeId, NodeInfo, RawWriter};
    use openlogi_core::device::{BatteryLevel, RawDeviceAddress};

    // -----------------------------------------------------------------------
    // Test doubles
    // -----------------------------------------------------------------------

    /// What a [`ScriptedIo`] does when its input queue runs dry.
    enum Exhausted {
        /// Never answers again: reads block until the driver's read timeout
        /// abandons them.
        Hang,
        /// Answers every further read with this frame, forever.
        Reply(Vec<u8>),
    }

    /// The firmware side of one scripted exchange: the frames the driver
    /// reads, the writes it captures, and the quirks tests dial in.
    struct State {
        /// Input reports the driver has not read yet, in arrival order.
        inputs: VecDeque<Vec<u8>>,
        /// Every output report the driver wrote, in order.
        writes: Vec<Vec<u8>>,
        /// What reads do once `inputs` runs out.
        on_empty: Exhausted,
        /// When set, writes block instead of landing.
        hang_writes: bool,
    }

    impl State {
        /// A state that reads `inputs` in order and then follows `on_empty`.
        fn new(inputs: Vec<Vec<u8>>, on_empty: Exhausted) -> Self {
            Self {
                inputs: VecDeque::from(inputs),
                writes: Vec::new(),
                on_empty,
                hang_writes: false,
            }
        }
    }

    /// A raw channel over one [`State`]: reads pop the input queue (or follow
    /// `on_empty`), writes land in the captured list (or hang when asked).
    struct ScriptedIo(Arc<Mutex<State>>);

    #[hidpp::async_trait]
    impl RawWriter for ScriptedIo {
        async fn write_output_report(&mut self, report: &[u8]) -> Result<(), BackendError> {
            let hang = self
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .hang_writes;
            if hang {
                std::future::pending::<()>().await;
            }
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .writes
                .push(report.to_vec());
            Ok(())
        }
    }

    #[hidpp::async_trait]
    impl RawIo for ScriptedIo {
        async fn read_input_report(&mut self, buf: &mut [u8]) -> Result<usize, BackendError> {
            loop {
                let next = {
                    let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
                    match state.inputs.pop_front() {
                        Some(frame) => Some(frame),
                        None => match &state.on_empty {
                            Exhausted::Hang => None,
                            Exhausted::Reply(frame) => Some(frame.clone()),
                        },
                    }
                };
                let Some(frame) = next else {
                    std::future::pending::<()>().await;
                    continue;
                };
                buf.copy_from_slice(&frame);
                return Ok(frame.len());
            }
        }
    }

    /// A backend whose nodes are the scripted dongle(s); every raw open hands
    /// out a channel over the same [`State`].
    struct CenturionBackend {
        nodes: Vec<NodeInfo>,
        state: Arc<Mutex<State>>,
    }

    impl CenturionBackend {
        /// A backend enumerating `nodes`, raw opens over `state`.
        fn new(nodes: Vec<NodeInfo>, state: State) -> Self {
            Self {
                nodes,
                state: Arc::new(Mutex::new(state)),
            }
        }

        /// One scripted dongle tagged `tag` — distinct tags keep parallel
        /// tests from sharing a route lock.
        fn scripted(tag: &str, state: State) -> Self {
            Self::new(vec![centurion_node(tag)], state)
        }

        /// The route the inventory publishes for the first node.
        fn route(&self) -> DeviceRoute {
            route_for(&self.nodes[0])
        }

        /// Every output report captured so far, in order.
        fn writes(&self) -> Vec<Vec<u8>> {
            self.state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .writes
                .clone()
        }
    }

    /// The route the inventory publishes for one node's raw identity.
    fn route_for(node: &NodeInfo) -> DeviceRoute {
        DeviceRoute::from(&RawDeviceAddress {
            vendor_id: node.vendor_id,
            product_id: node.product_id,
            usage_page: node.usage_page,
            usage_id: node.usage_id,
            identity: node.identity(),
        })
    }

    /// The G PRO X3 LIGHTSPEED dongle node: `046D:0B45`, the `0xffa0`
    /// consumer-control collection Centurion lives on.
    fn centurion_node(tag: &str) -> NodeInfo {
        NodeInfo {
            id: NodeId::from(format!("centurion-test-{tag}")),
            vendor_id: crate::LOGITECH_VENDOR_ID,
            product_id: 0x0b45,
            usage_page: 0xffa0,
            usage_id: 0x0001,
            name: "Logitech G PRO X3 LIGHTSPEED".into(),
            manufacturer: Some("Logitech".into()),
            serial_number: None,
        }
    }

    #[hidpp::async_trait]
    impl HidBackend for CenturionBackend {
        async fn enumerate(&self) -> Result<Vec<NodeInfo>, BackendError> {
            Ok(self.nodes.clone())
        }

        async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, BackendError> {
            Ok(Vec::new())
        }

        async fn open_hidpp(
            &self,
            _node: &NodeInfo,
        ) -> Result<Option<Arc<HidppChannel>>, BackendError> {
            Ok(None)
        }

        async fn open_raw_writer(
            &self,
            _node: &NodeInfo,
        ) -> Result<Box<dyn RawWriter>, BackendError> {
            Err(BackendError::Backend(
                "the centurion test backend has no raw writer".into(),
            ))
        }

        async fn open_raw_io(&self, _node: &NodeInfo) -> Result<Box<dyn RawIo>, BackendError> {
            Ok(Box::new(ScriptedIo(Arc::clone(&self.state))))
        }

        fn watch(&self) -> Result<HotplugStream, BackendError> {
            Ok(Box::new(futures_lite::stream::empty()))
        }
    }

    /// Wrap one payload in the 64-byte report shape both directions share: the
    /// report id, the magic, the length byte (payload plus the flags byte),
    /// the flags, the payload, zero-padded to a full report.
    ///
    /// Built independently of [`build_frame`] so the capture assertions pin
    /// the wire format itself rather than the code that produces it.
    fn wrap(payload: &[u8]) -> Vec<u8> {
        let mut report = vec![REPORT_ID, MAGIC];
        #[expect(
            clippy::cast_possible_truncation,
            reason = "test payloads stay far below one report"
        )]
        let length = payload.len() as u8 + 1;
        report.push(length);
        report.push(0x00);
        report.extend_from_slice(payload);
        report.resize(FRAME_LEN, 0x00);
        report
    }

    /// The input frames discovery consumes: the dongle's Root answering the
    /// bridge-feature lookup with bridge index 3, then the sub-device's Root
    /// answering the feature lookup with `feature_index`.
    fn discovery_inputs(feature_index: u8) -> Vec<Vec<u8>> {
        vec![
            wrap(&[0x00, 0x01, 0x03, 0x00, 0x01]),
            wrap(&[0x03, 0x11]),
            wrap(&[
                0x03,
                0x10,
                0x00,
                0x06,
                0x00,
                0x00,
                0x01,
                feature_index,
                0x00,
                0x03,
            ]),
        ]
    }

    /// One exchange's full input queue: discovery for `feature_index`, then
    /// the frames the exchange itself reads.
    fn exchange_inputs(feature_index: u8, exchange: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
        let mut inputs = discovery_inputs(feature_index);
        inputs.extend(exchange);
        inputs
    }

    /// The bridge status reply the offline probe reads: the parameters count
    /// connected headsets, so `01` means connected and `00` means gone.
    fn status_reply(connected: bool) -> Vec<u8> {
        wrap(&[0x03, 0x01, 0x03, 0xe8, 0x00, u8::from(connected), 0x01])
    }

    // -----------------------------------------------------------------------
    // Framing and classification
    // -----------------------------------------------------------------------

    #[test]
    fn frames_round_trip_through_both_host_report_layouts() {
        let payload = [0x03, 0x11, 0x00, 0x03, 0x00, 0x05, 0x01];
        let frame = build_frame(&payload, 0x00);

        // hidraw passes the report id through; the driver reads it as-is.
        assert_eq!(parse_frame(&frame), Some(payload.as_slice()));

        // IOKit consumes the report id and returns data only.
        assert_eq!(parse_frame(&frame[1..]), Some(payload.as_slice()));
    }

    #[test]
    fn frames_that_are_not_centurion_are_rejected() {
        // No magic at either end.
        assert_eq!(parse_frame(&[0x50, 0x00, 0x03, 0x00, 0x01, 0x02]), None);
        // A length of one leaves no payload.
        assert_eq!(parse_frame(&[0x50, 0x23, 0x01, 0x00]), None);
        // The declared length runs past the report.
        assert_eq!(parse_frame(&[0x50, 0x23, 0x40, 0x00, 0x01]), None);
    }

    #[test]
    fn bridge_responses_match_their_sub_device_and_rejection_shape() {
        // Normal result: the sub index sits at byte 5, `sub_cpl` zero at 4.
        assert!(is_bridge_response_for(
            &[0x03, 0x10, 0x00, 0x06, 0x00, 0x05, 0x01, 0x5b],
            0x05,
        ));
        // Rejection: 0xFF at byte 5, the real sub index at byte 6.
        assert!(is_bridge_response_for(
            &[0x03, 0x10, 0x00, 0x06, 0x00, 0xFF, 0x05],
            0x05,
        ));
        // A rejection naming another sub device is not ours.
        assert!(!is_bridge_response_for(
            &[0x03, 0x10, 0x00, 0x06, 0x00, 0xFF, 0x11],
            0x05,
        ));
        // Another sub device's answer is not ours.
        assert!(!is_bridge_response_for(
            &[0x03, 0x10, 0x00, 0x06, 0x00, 0x11, 0x01],
            0x05,
        ));
        // A non-zero `sub_cpl` byte means the frame is not a bridge reply.
        assert!(!is_bridge_response_for(
            &[0x03, 0x10, 0x00, 0x06, 0x01, 0x05, 0x01],
            0x05,
        ));
        // Too short to identify anything.
        assert!(!is_bridge_response_for(&[0x03, 0x11], 0x05));
    }

    #[test]
    fn result_functions_turn_writes_into_the_byte_results_answer_with() {
        // A read's result answers with the read function plus the software id.
        assert_eq!(result_function(FUNCTION_READ), 0x01);
        // A write's result answers with the bare write function.
        assert_eq!(result_function(FUNCTION_WRITE), 0x00);
    }

    #[test]
    fn frame_classifiers_separate_rejections_events_and_status() {
        // The dongle rejecting a bridge request before acknowledging it.
        assert!(is_rejection_probe(&[0xFF, 0x03, 0x11, 0x00], 0x03));
        assert!(!is_rejection_probe(&[0x03, 0x11, 0x00, 0x00], 0x03));
        assert!(!is_rejection_probe(&[0xFF, 0x04, 0x11, 0x00], 0x03));

        // Connection events for the bridge, whatever they announce.
        assert!(is_connection_event(&[0x03, 0x00, 0x00, 0x00], 0x03));
        assert!(is_connection_event(&[0x03, 0x00, 0x00, 0x01], 0x03));
        assert!(!is_connection_event(&[0x03, 0x11], 0x03));
        assert!(!is_connection_event(&[0x04, 0x00, 0x00, 0x00], 0x03));

        // Status parameters count connected headsets at bytes 2 and 3.
        assert!(is_bridge_status_disconnected(&[
            0x03, 0xe8, 0x00, 0x00, 0x01
        ]));
        assert!(!is_bridge_status_disconnected(&[
            0x03, 0xe8, 0x00, 0x01, 0x01
        ]));
        assert!(!is_bridge_status_disconnected(&[0x03, 0xe8, 0x00]));
    }

    // -----------------------------------------------------------------------
    // Payload codecs
    // -----------------------------------------------------------------------

    #[test]
    fn sidetone_steps_follow_the_ghub_band_table() {
        // Band edges, both sides: the first and the last percent of each band.
        for (percent, step) in [
            (0, 0),
            (5, 0),
            (6, 1),
            (16, 1),
            (17, 2),
            (27, 2),
            (28, 3),
            (38, 3),
            (39, 4),
            (49, 4),
            (50, 5),
            (61, 5),
            (62, 6),
            (72, 6),
            (73, 7),
            (83, 7),
            (84, 8),
            (94, 8),
            (95, 9),
            (100, 9),
        ] {
            let level = SidetoneLevel::try_new(percent).expect("a valid level");
            assert_eq!(
                sidetone_step_for(level),
                step,
                "{percent}% falls in band {step}",
            );
        }
    }

    #[test]
    fn every_band_midpoint_round_trips_to_its_own_step() {
        for (step, midpoint) in SIDETONE_BAND_MIDPOINTS.iter().enumerate() {
            let level = SidetoneLevel::try_new(*midpoint).expect("a valid level");
            assert_eq!(
                sidetone_step_for(level),
                u8::try_from(step).expect("a device step"),
                "the {midpoint}% midpoint belongs to step {step}",
            );
        }
    }

    #[test]
    fn sidetone_replies_decode_the_step_reads_and_writes_share() {
        // The capture's sidetone read: step 0.
        assert_eq!(
            parse_sidetone_params(&[0x01, 0x01, 0x00, 0x00]).expect("a valid reply"),
            SidetoneLevel::try_new(2).expect("a valid level"),
        );
        // The capture's sidetone write result: step 5.
        assert_eq!(
            parse_sidetone_params(&[0x01, 0x01, 0x3c, 0x05]).expect("a valid reply"),
            SidetoneLevel::try_new(55).expect("a valid level"),
        );
        // A reply too short to carry a step.
        assert!(matches!(
            parse_sidetone_params(&[0x01, 0x01, 0x00]),
            Err(ExchangeError::Protocol(_)),
        ));
        // A step above the device maximum.
        assert!(matches!(
            parse_sidetone_params(&[0x01, 0x01, 0x00, 0x0a]),
            Err(ExchangeError::Protocol(_)),
        ));
    }

    #[test]
    fn battery_replies_decode_percentage_and_charging_state() {
        // The capture's battery read: 91%, charging.
        assert_eq!(
            parse_battery_params(&[0x5b, 0x5a, 0x02]).expect("a valid reply"),
            BatteryInfo {
                percentage: Some(91),
                level: BatteryLevel::Full,
                status: BatteryStatus::Charging,
            },
        );
        // Charging state 1 charges as well.
        assert_eq!(
            parse_battery_params(&[0x32, 0x5a, 0x01])
                .expect("a valid reply")
                .status,
            BatteryStatus::Charging,
        );
        // State 0 — and a reply without the byte at all — discharges.
        assert_eq!(
            parse_battery_params(&[0x32, 0x5a, 0x00])
                .expect("a valid reply")
                .status,
            BatteryStatus::Discharging,
        );
        assert_eq!(
            parse_battery_params(&[0x32, 0x5a])
                .expect("a valid reply")
                .status,
            BatteryStatus::Discharging,
        );
        // The coarse bucket follows the percentage.
        for (percentage, level) in [
            (100, BatteryLevel::Full),
            (90, BatteryLevel::Full),
            (89, BatteryLevel::Good),
            (50, BatteryLevel::Good),
            (49, BatteryLevel::Low),
            (20, BatteryLevel::Low),
            (19, BatteryLevel::Critical),
            (0, BatteryLevel::Critical),
        ] {
            let params = [percentage, 0x5a, 0x00];
            assert_eq!(
                parse_battery_params(&params).expect("a valid reply").level,
                level,
            );
        }
        // An empty reply, or one above the scale, is malformed.
        assert!(matches!(
            parse_battery_params(&[]),
            Err(ExchangeError::Protocol(_)),
        ));
        assert!(matches!(
            parse_battery_params(&[101, 0x5a, 0x00]),
            Err(ExchangeError::Protocol(_)),
        ));
    }

    #[test]
    fn inactive_time_replies_decode_the_minutes_and_reject_bad_ones() {
        // The capture's auto-sleep read: 30 minutes.
        assert_eq!(
            parse_inactive_time_params(&[0x1e, 0x00, 0x00]).expect("a valid reply"),
            30,
        );
        // Minutes share their command with the lighting timers, which are
        // decoded past.
        assert_eq!(
            parse_inactive_time_params(&[0x0a, 0x07, 0x03]).expect("a valid reply"),
            10,
        );
        // A reply too short to carry minutes.
        assert!(matches!(
            parse_inactive_time_params(&[0x1e]),
            Err(ExchangeError::Protocol(_)),
        ));
        // Minutes above the device ceiling.
        assert!(matches!(
            parse_inactive_time_params(&[91, 0x00, 0x00]),
            Err(ExchangeError::Protocol(_)),
        ));
    }

    // -----------------------------------------------------------------------
    // Capture replays
    // -----------------------------------------------------------------------

    #[tokio::test]
    async fn sidetone_read_replays_the_capture() {
        let backend = CenturionBackend::scripted(
            "sidetone-read",
            State::new(
                exchange_inputs(
                    0x0d,
                    vec![
                        wrap(&[0x03, 0x11]),
                        wrap(&[
                            0x03, 0x10, 0x00, 0x07, 0x00, 0x0d, 0x01, 0x01, 0x01, 0x00, 0x00,
                        ]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let level = read_centurion_sidetone(&backend, &route)
            .await
            .expect("the capture replays cleanly");

        assert_eq!(level, SidetoneLevel::try_new(2).expect("a valid level"));
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x06, 0x04]),
                wrap(&[0x03, 0x11, 0x00, 0x03, 0x00, 0x0d, 0x01]),
            ],
            "the driver must replay the capture's exchanges byte for byte",
        );
    }

    #[tokio::test]
    async fn battery_read_replays_the_capture() {
        let backend = CenturionBackend::scripted(
            "battery-read",
            State::new(
                exchange_inputs(
                    0x05,
                    vec![
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x05, 0x01, 0x5b, 0x5a, 0x02]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let battery = read_centurion_battery(&backend, &route)
            .await
            .expect("the capture replays cleanly");

        assert_eq!(
            battery,
            BatteryInfo {
                percentage: Some(91),
                level: BatteryLevel::Full,
                status: BatteryStatus::Charging,
            },
        );
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x01, 0x04]),
                wrap(&[0x03, 0x11, 0x00, 0x03, 0x00, 0x05, 0x01]),
            ],
            "the driver must replay the capture's exchanges byte for byte",
        );
    }

    #[tokio::test]
    async fn inactive_time_read_replays_the_capture() {
        let backend = CenturionBackend::scripted(
            "inactive-time-read",
            State::new(
                exchange_inputs(
                    0x11,
                    vec![
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x11, 0x01, 0x1e, 0x00, 0x00]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let minutes = read_centurion_inactive_time(&backend, &route)
            .await
            .expect("the capture replays cleanly");

        assert_eq!(minutes, 30);
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x01, 0x08]),
                wrap(&[0x03, 0x11, 0x00, 0x03, 0x00, 0x11, 0x01]),
            ],
            "the driver must replay the capture's exchanges byte for byte",
        );
    }

    #[tokio::test]
    async fn inactive_time_write_skips_the_echo_and_returns_the_confirmation() {
        let backend = CenturionBackend::scripted(
            "inactive-time-write",
            State::new(
                exchange_inputs(
                    0x11,
                    vec![
                        // The read-back of the current setting (30 minutes).
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x11, 0x01, 0x1e, 0x00, 0x00]),
                        // The write: acknowledgment, echo, result.
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x03, 0x00, 0x11, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x11, 0x00, 0x0a, 0x00, 0x00]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let minutes = write_centurion_inactive_time(&backend, &route, 10)
            .await
            .expect("the capture replays cleanly");

        assert_eq!(minutes, 10);
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x01, 0x08]),
                wrap(&[0x03, 0x11, 0x00, 0x03, 0x00, 0x11, 0x01]),
                wrap(&[0x03, 0x11, 0x00, 0x06, 0x00, 0x11, 0x11, 0x0a, 0x00, 0x00]),
            ],
            "the driver must replay the capture's exchanges byte for byte",
        );
    }

    #[tokio::test]
    async fn inactive_time_write_preserves_the_current_lighting_timers() {
        let backend = CenturionBackend::scripted(
            "inactive-time-lights",
            State::new(
                exchange_inputs(
                    0x11,
                    vec![
                        // Current setting: 30 minutes, lighting timers 7 and 3.
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x11, 0x01, 0x1e, 0x07, 0x03]),
                        // The write: acknowledgment, echo, result.
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x03, 0x00, 0x11, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x11, 0x00, 0x0a, 0x07, 0x03]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let minutes = write_centurion_inactive_time(&backend, &route, 10)
            .await
            .expect("the capture replays cleanly");

        assert_eq!(minutes, 10);
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x01, 0x08]),
                wrap(&[0x03, 0x11, 0x00, 0x03, 0x00, 0x11, 0x01]),
                wrap(&[0x03, 0x11, 0x00, 0x06, 0x00, 0x11, 0x11, 0x0a, 0x07, 0x03]),
            ],
            "the write must carry the current lighting timers through",
        );
    }

    #[tokio::test]
    async fn sidetone_write_replays_the_capture() {
        let backend = CenturionBackend::scripted(
            "sidetone-write",
            State::new(
                exchange_inputs(
                    0x0d,
                    vec![
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x03, 0x00, 0x0d, 0x11]),
                        wrap(&[
                            0x03, 0x10, 0x00, 0x07, 0x00, 0x0d, 0x00, 0x01, 0x01, 0x3c, 0x05,
                        ]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let level = write_centurion_sidetone(
            &backend,
            &route,
            SidetoneLevel::try_new(55).expect("a valid level"),
        )
        .await
        .expect("the capture replays cleanly");

        assert_eq!(level, SidetoneLevel::try_new(55).expect("a valid level"));
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x06, 0x04]),
                wrap(&[0x03, 0x11, 0x00, 0x06, 0x00, 0x0d, 0x11, 0x01, 0xff, 0x05]),
            ],
            "the driver must replay the capture's exchanges byte for byte",
        );
    }

    // -----------------------------------------------------------------------
    // Failure paths
    // -----------------------------------------------------------------------

    #[tokio::test(start_paused = true)]
    async fn a_sidetone_read_that_never_answers_reports_the_sidetone_operation() {
        let backend = CenturionBackend::scripted(
            "sidetone-timeout",
            State::new(discovery_inputs(0x0d), Exhausted::Hang),
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_sidetone(&backend, &route).await,
            Err(WriteError::RequestTimedOut {
                operation: HidppOperation::ReadSidetone,
            }),
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_hung_discovery_write_reports_feature_resolution() {
        let backend = CenturionBackend::new(
            vec![centurion_node("discovery-hang")],
            State {
                inputs: VecDeque::new(),
                writes: Vec::new(),
                on_empty: Exhausted::Hang,
                hang_writes: true,
            },
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_battery(&backend, &route).await,
            Err(WriteError::RequestTimedOut {
                operation: HidppOperation::ResolveFeature,
            }),
        );
    }

    #[tokio::test]
    async fn an_acked_exchange_that_never_answers_keeps_its_timeout_when_the_probe_sees_a_headset()
    {
        let backend = CenturionBackend::scripted(
            "battery-acked-timeout",
            State::new(
                exchange_inputs(0x05, vec![wrap(&[0x03, 0x11])]),
                Exhausted::Reply(status_reply(true)),
            ),
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_battery(&backend, &route).await,
            Err(WriteError::Hidpp(
                "timed out reading the Centurion battery status".into(),
            )),
        );
    }

    #[tokio::test]
    async fn an_acked_exchange_that_never_answers_becomes_offline_when_the_probe_sees_none() {
        let backend = CenturionBackend::scripted(
            "battery-acked-offline",
            State::new(
                exchange_inputs(0x05, vec![wrap(&[0x03, 0x11])]),
                Exhausted::Reply(status_reply(false)),
            ),
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_battery(&backend, &route).await,
            Err(WriteError::Hidpp(
                "the headset is powered off or not connected".into(),
            )),
        );
    }

    #[tokio::test]
    async fn a_bridge_rejection_keeps_its_error_when_the_probe_sees_a_headset() {
        let backend = CenturionBackend::scripted(
            "bridge-rejection",
            State::new(
                exchange_inputs(0x11, vec![wrap(&[0xFF, 0x03, 0x11, 0x00])]),
                Exhausted::Reply(status_reply(true)),
            ),
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_inactive_time(&backend, &route).await,
            Err(WriteError::Hidpp(
                "the Centurion bridge rejected the request".into(),
            )),
        );
    }

    #[tokio::test]
    async fn a_bridge_rejection_becomes_offline_when_the_probe_sees_none() {
        let backend = CenturionBackend::scripted(
            "bridge-rejection-offline",
            State::new(
                exchange_inputs(0x11, vec![wrap(&[0xFF, 0x03, 0x11, 0x00])]),
                Exhausted::Reply(status_reply(false)),
            ),
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_inactive_time(&backend, &route).await,
            Err(WriteError::Hidpp(
                "the headset is powered off or not connected".into(),
            )),
        );
    }

    #[tokio::test]
    async fn a_sub_device_rejection_is_not_mistaken_for_the_write_echo() {
        let backend = CenturionBackend::scripted(
            "sub-device-rejection",
            State::new(
                exchange_inputs(
                    0x11,
                    vec![
                        // The read-back of the current setting.
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x11, 0x01, 0x1e, 0x00, 0x00]),
                        // The write: acknowledged, then a rejection whose byte 6
                        // equals AutoSleep's own sub index (0x11) — the echo's
                        // function byte — so checking the echo first would skip
                        // the rejection as an echo.
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0xFF, 0x11, 0x00, 0x00]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        assert_eq!(
            write_centurion_inactive_time(&backend, &route, 10).await,
            Err(WriteError::Hidpp(
                "the Centurion sub-device rejected the request".into(),
            )),
        );
    }

    #[tokio::test]
    async fn a_power_off_connection_event_means_the_headset_is_gone() {
        let backend = CenturionBackend::scripted(
            "connection-event-off",
            State::new(
                exchange_inputs(0x11, vec![wrap(&[0x03, 0x00, 0x00, 0x00])]),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_inactive_time(&backend, &route).await,
            Err(WriteError::Hidpp(
                "the headset is powered off or not connected".into(),
            )),
        );
    }

    #[tokio::test]
    async fn a_power_on_connection_event_is_skipped_and_the_reply_still_arrives() {
        let backend = CenturionBackend::scripted(
            "connection-event-on",
            State::new(
                exchange_inputs(
                    0x05,
                    vec![
                        wrap(&[0x03, 0x00, 0x00, 0x01]),
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x05, 0x01, 0x5b, 0x5a, 0x00]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let battery = read_centurion_battery(&backend, &route)
            .await
            .expect("the event is skipped, not fatal");

        assert_eq!(battery.percentage, Some(91));
        assert_eq!(battery.status, BatteryStatus::Discharging);
    }

    #[tokio::test]
    async fn a_feature_the_headset_does_not_list_is_unsupported() {
        let backend = CenturionBackend::scripted(
            "feature-absent",
            State::new(
                vec![
                    wrap(&[0x00, 0x01, 0x03, 0x00, 0x01]),
                    wrap(&[0x03, 0x11]),
                    // The sub-device's Root answers with index 0: absent.
                    wrap(&[0x03, 0x10, 0x00, 0x06, 0x00, 0x00, 0x01, 0x00, 0x00, 0x03]),
                ],
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_sidetone(&backend, &route).await,
            Err(WriteError::FeatureUnsupported {
                feature_hex: 0x0604,
            }),
        );
    }

    #[tokio::test]
    async fn a_dongle_without_a_bridge_feature_says_so() {
        let backend = CenturionBackend::scripted(
            "no-bridge",
            State::new(vec![wrap(&[0x00, 0x01, 0x00, 0x00, 0x01])], Exhausted::Hang),
        );
        let route = backend.route();

        assert_eq!(
            read_centurion_battery(&backend, &route).await,
            Err(WriteError::Hidpp(
                "Centurion bridge feature not found".into(),
            )),
        );
    }

    #[tokio::test]
    async fn a_route_with_no_node_is_not_found() {
        let backend = CenturionBackend::new(Vec::new(), State::new(Vec::new(), Exhausted::Hang));
        let route = route_for(&centurion_node("absent"));

        assert_eq!(
            read_centurion_battery(&backend, &route).await,
            Err(WriteError::DeviceNotFound),
        );
    }

    #[tokio::test]
    async fn an_inactive_time_above_the_ceiling_fails_before_touching_the_device() {
        let backend = CenturionBackend::scripted(
            "inactive-time-ceiling",
            State::new(Vec::new(), Exhausted::Hang),
        );
        let route = backend.route();

        assert_eq!(
            write_centurion_inactive_time(&backend, &route, 91).await,
            Err(WriteError::Hidpp(
                "the Centurion inactive time must be at most 90 minutes".into(),
            )),
        );
        assert!(
            backend.writes().is_empty(),
            "nothing goes out to the device"
        );
    }
}
