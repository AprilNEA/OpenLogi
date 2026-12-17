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

use openlogi_core::device::{BatteryInfo, BatteryStatus, CenturionVersion, HeadsetCapabilities};
use openlogi_core::hid::{
    EQ_BAND_FREQUENCIES_HZ, EqBands, INACTIVE_TIME_MAX_MINUTES, SidetoneLevel,
};
pub use openlogi_device_registry::headset::HeadsetProtocol;
use openlogi_device_registry::headset::find_gaming_headset;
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
/// Firmware/hardware version feature id. Read-only; the byte layout is
/// unverified (see [`parse_version_params`]).
const FEATURE_VERSION: u16 = 0x0100;
/// Mic-mute status feature id. On this family the mic mute is a physical
/// push-button, and this feature reads the switch's live position — it has
/// no working write path (confirmed inert during reverse-engineering: see
/// `docs/HEADSET-CENTURION-FEATURES.md`).
const FEATURE_MIC_MUTE: u16 = 0x0601;
/// 10-band EQ feature id. Write-only in practice: this feature's own read
/// never reflects what was last written (confirmed during
/// reverse-engineering — see `openlogi_core::hid::eq` and
/// `docs/HEADSET-CENTURION-FEATURES.md`), so [`write_centurion_eq`] is the
/// only entry point and there is no `read_centurion_eq`.
const FEATURE_EQ: u16 = 0x020d;
/// EQ write function.
const FUNCTION_EQ_WRITE: u8 = 0x20;
/// Fixed Q for every band, the G522 sibling's own default. Never varied
/// during reverse-engineering, so not exposed as a user control.
const EQ_Q_RAW: u8 = 22;
/// The wire encoding's zero-dB offset: a flat band (`0` dB,
/// [`openlogi_core::hid::EqGainSteps::FLAT`]) sends raw `120`.
const EQ_GAIN_ZERO_RAW: i16 = 120;
/// Reads per request loop. Counts frames skipped as not-yours, not timeouts.
const POLL_ATTEMPTS: usize = 8;
/// How long one input report may take before the request is abandoned.
const READ_TIMEOUT: Duration = Duration::from_millis(500);
/// How long one output report may take before the write is abandoned.
const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
/// How long finding the dongle's node and opening its raw channel may take.
/// Both run under the per-route device lock, so without a bound a stalled
/// open would hold every other headset control and the mute watch behind it.
const OPEN_TIMEOUT: Duration = Duration::from_secs(2);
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

/// The controls this driver implements on a Centurion headset.
///
/// The classifier stamps this onto every identity whose protocol is Centurion;
/// a driver must not advertise a control it does not implement, and an
/// identity-only headset must not inherit one.
#[must_use]
pub const fn centurion_capabilities() -> HeadsetCapabilities {
    HeadsetCapabilities {
        sidetone: true,
        battery: true,
        inactive_time: true,
        mic_mute_status: true,
        hardware_version: true,
        eq: true,
    }
}

/// Resolve a headset's control protocol only when the complete raw-HID route
/// matches a registered gaming-headset identity that speaks it.
///
/// The agent dispatches per-route headset controls through this — the same
/// shape as the Litra driver's model resolution — so a route only reaches a
/// Centurion exchange whose identity the registry confirms. A route the
/// registry does not list, one whose protocol is unimplemented, or one that
/// is not a raw-HID route at all resolves to `None`.
#[must_use]
pub fn centurion_protocol_for_route(route: &DeviceRoute) -> Option<HeadsetProtocol> {
    let DeviceRoute::RawHid {
        vendor_id,
        product_id,
        usage_page,
        usage_id,
        ..
    } = route
    else {
        return None;
    };
    find_gaming_headset(*vendor_id, *product_id, *usage_page, *usage_id)
        .and_then(|descriptor| descriptor.protocol)
}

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
        ExchangeError::Offline => WriteError::DeviceOffline,
        ExchangeError::Backend(error) => error.into(),
    }
}

/// Build the full 64-byte report that carries `payload`.
///
/// The first byte is the vendor collection's report id and the next the
/// Centurion magic; the length byte counts the payload plus one (the flags
/// byte that follows).
fn build_frame(payload: &[u8], flags: u8) -> [u8; FRAME_LEN] {
    assert!(
        payload.len() + 4 <= FRAME_LEN,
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
/// A sidetone or auto-sleep write (`0x10`) draws an echo of its own function
/// byte (`0x11`) before the result, which answers with function `0x00`; a
/// read's result answers with the read function plus the software id
/// (`0x01`). Skipping that echo is what lets the result frame — the one
/// carrying the headset's confirmed values — be what the caller sees, instead
/// of the empty-parameter echo HeadsetControl returns for writes.
///
/// Every other write function answers with its own function byte plus the
/// software id and no separate result frame: the EQ write (`0x20`) is
/// answered by a `0x21` frame in the capture, so that answer is the result.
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

/// Decode a battery state-of-charge reply: `params[0]` is the percentage and
/// `params[2]` the charging state, where 0 means discharging and 1 and 2
/// charging. Any other state is one this build does not model, and a reply
/// without the byte is malformed. `params[1]` is an opaque constant the
/// protocol does not define; leave it unmodeled.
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
        Some(0) => BatteryStatus::Discharging,
        Some(1 | 2) => BatteryStatus::Charging,
        Some(_) => BatteryStatus::Unknown,
        None => {
            return Err(ExchangeError::Protocol(
                "the Centurion battery reply has no charging state",
            ));
        }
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

/// Decode a mic-mute status reply: `params[0]` is the physical mute switch's
/// live position, `0` unmuted or `1` muted. Any other value means this reply
/// isn't the boolean switch state the reverse-engineered protocol expects.
fn parse_mic_mute_params(params: &[u8]) -> Result<bool, ExchangeError> {
    match params.first() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(ExchangeError::Protocol(
            "the Centurion mic-mute reply was empty or out of range",
        )),
    }
}

/// Decode a version reply into its raw bytes.
///
/// Deliberately not decomposed into version fields: no reference decodes
/// this payload's byte layout, so the bytes are kept opaque rather than
/// asserting an unverified meaning.
fn parse_version_params(params: &[u8]) -> Result<CenturionVersion, ExchangeError> {
    if params.is_empty() {
        return Err(ExchangeError::Protocol(
            "the Centurion version reply was empty",
        ));
    }
    Ok(CenturionVersion(params.to_vec()))
}

/// Encode an EQ write: `00 00 00` (a fixed header; always zero in every
/// capture this session took) followed by one `[freq BE16, Q, gain BE16]`
/// quintuple per band, in [`EQ_BAND_FREQUENCIES_HZ`] order.
fn eq_write_params(bands: &EqBands) -> [u8; 53] {
    let mut params = [0u8; 53];
    for (i, (&freq_hz, gain)) in EQ_BAND_FREQUENCIES_HZ.iter().zip(bands.bands()).enumerate() {
        let offset = 3 + i * 5;
        let [freq_hi, freq_lo] = freq_hz.to_be_bytes();
        params[offset] = freq_hi;
        params[offset + 1] = freq_lo;
        params[offset + 2] = EQ_Q_RAW;
        #[expect(
            clippy::cast_sign_loss,
            reason = "gain is validated into -120..=120; +120 always yields a non-negative 0..=240"
        )]
        let gain_raw = (i16::from(gain.into_inner()) + EQ_GAIN_ZERO_RAW) as u16;
        let [gain_hi, gain_lo] = gain_raw.to_be_bytes();
        params[offset + 3] = gain_hi;
        params[offset + 4] = gain_lo;
    }
    params
}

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
/// Frames that are not for `feature_index`, or do not echo the request's
/// function byte, are skipped, up to [`POLL_ATTEMPTS`] reads.
async fn direct_request(
    io: &mut dyn RawIo,
    feature_index: u8,
    function: u8,
    params: &[u8],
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
        if payload[1] != function_byte {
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
    match direct_request(io, bridge, FUNCTION_READ, &[]).await {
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
    let mut io = match tokio::time::timeout(OPEN_TIMEOUT, open_channel(backend, route)).await {
        Ok(opened) => opened?,
        Err(_elapsed) => return Err(discovery_failure(ExchangeError::Timeout)),
    };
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

/// Resolve `route` to its raw node and open the bidirectional channel to it —
/// the setup [`with_centurion`] bounds by [`OPEN_TIMEOUT`].
async fn open_channel(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<Box<dyn RawIo>, WriteError> {
    let node = find_raw_route_node(backend, route)
        .await?
        .ok_or(WriteError::DeviceNotFound)?;
    Ok(backend.open_raw_io(&node).await?)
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

/// Map a mic-mute exchange failure, read or watch, onto its [`WriteError`].
fn mic_mute_failure(error: ExchangeError) -> WriteError {
    exchange_failure(
        error,
        WriteError::Hidpp("timed out reading the Centurion mic-mute status".to_owned()),
    )
}

/// Read the live mic-mute switch position of the headset behind the
/// Centurion dongle `route` reaches. Read-only: on this family the mute is a
/// physical push-button, and the feature (`0x0601`) has no working write.
pub async fn read_centurion_mic_mute_status(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<bool, WriteError> {
    with_centurion(
        backend,
        route,
        FEATURE_MIC_MUTE,
        mic_mute_failure,
        |mut io, bridge, feature_index| async move {
            let params =
                bridge_request(io.as_mut(), bridge, feature_index, FUNCTION_READ, &[]).await?;
            parse_mic_mute_params(&params)
        },
    )
    .await
}

/// What a [`MicMuteWatch`] heard from the dongle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicMuteSignal {
    /// The headset's mute button switched the mic.
    Switched {
        /// The new switch position: `true` muted.
        muted: bool,
    },
    /// The headset connected to or disconnected from the dongle. The feature
    /// index the watch listens for belongs to the headset that was behind the
    /// dongle when it opened, so the watch is spent: read the switch again and
    /// open a new one.
    ConnectionChanged,
}

/// The mic-mute changes a Centurion headset announces on its own.
///
/// The headset sends one notification per press of its mute button, shaped
/// like a bridge result for the mic-mute feature but with function and
/// software id `0`. The watch holds its own raw channel on the dongle, outside
/// the route's device lock, so every other exchange keeps its own channel: the
/// host hands each open channel its own copy of every input report, and each
/// side skips the frames that are not its own.
pub struct MicMuteWatch {
    io: Box<dyn RawIo>,
    bridge: u8,
    mic_mute: u8,
    muted: bool,
}

impl MicMuteWatch {
    /// The switch position read when the watch opened.
    #[must_use]
    pub fn muted(&self) -> bool {
        self.muted
    }

    /// Wait for the next notification the watch listens for.
    ///
    /// Waits as long as the dongle stays quiet: the headset only speaks when
    /// its button is pressed.
    ///
    /// # Errors
    ///
    /// Returns the backend's error once the channel fails, and
    /// [`WriteError::Hidpp`] for a notification whose value is not a switch
    /// position. Either way the watch is spent.
    pub async fn next(&mut self) -> Result<MicMuteSignal, WriteError> {
        loop {
            let mut report = [0u8; FRAME_LEN];
            let filled = self.io.read_input_report(&mut report).await?;
            let Some(payload) = parse_frame(&report[..filled]) else {
                continue;
            };
            if let Some(signal) = mic_mute_signal(payload, self.bridge, self.mic_mute) {
                return signal.map_err(mic_mute_failure);
            }
        }
    }
}

/// Decode one frame a [`MicMuteWatch`] read, or `None` when it is not for
/// the watch: a reply to some other request, from this process or another.
///
/// A notification is a bridge frame (`[bridge, 0x10, size, size, 0x00]`) for
/// the mic-mute sub index whose sub-message function byte is `0x00`. A read
/// result answers with `0x01`, so another client's mic-mute read is skipped;
/// a write result also answers with `0x00`, but the mic-mute feature has no
/// write, so nothing else carries that shape for this sub index.
fn mic_mute_signal(
    payload: &[u8],
    bridge: u8,
    mic_mute: u8,
) -> Option<Result<MicMuteSignal, ExchangeError>> {
    if is_connection_event(payload, bridge) {
        return Some(Ok(MicMuteSignal::ConnectionChanged));
    }
    let notification = payload.len() >= 7
        && payload[0] == bridge
        && payload[1] == FUNCTION_WRITE
        && payload[4] == 0x00
        && payload[5] == mic_mute
        && payload[6] == 0x00;
    notification.then(|| {
        parse_mic_mute_params(&payload[7..]).map(|muted| MicMuteSignal::Switched { muted })
    })
}

/// Read the mic-mute switch position of the headset behind the Centurion
/// dongle `route` reaches, and keep listening for the changes it announces.
pub async fn watch_centurion_mic_mute(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<MicMuteWatch, WriteError> {
    with_centurion(
        backend,
        route,
        FEATURE_MIC_MUTE,
        mic_mute_failure,
        |mut io, bridge, mic_mute| async move {
            let params = bridge_request(io.as_mut(), bridge, mic_mute, FUNCTION_READ, &[]).await?;
            Ok(MicMuteWatch {
                muted: parse_mic_mute_params(&params)?,
                io,
                bridge,
                mic_mute,
            })
        },
    )
    .await
}

/// Read the firmware/hardware version identifier of the headset behind the
/// Centurion dongle `route` reaches. Read-only; see [`CenturionVersion`].
pub async fn read_centurion_version(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<CenturionVersion, WriteError> {
    with_centurion(
        backend,
        route,
        FEATURE_VERSION,
        |error| {
            exchange_failure(
                error,
                WriteError::Hidpp("timed out reading the Centurion version".to_owned()),
            )
        },
        |mut io, bridge, feature_index| async move {
            let params =
                bridge_request(io.as_mut(), bridge, feature_index, FUNCTION_READ, &[]).await?;
            parse_version_params(&params)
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

/// Write a 10-band EQ curve to the headset behind the Centurion dongle
/// `route` reaches.
///
/// There is no confirmed value to return: this feature's own read never
/// reflects what was last written (feature `0x020d`), so OpenLogi treats
/// the curve as config-authoritative and pushes it on every reconnect
/// rather than reading it back. This still waits for the headset's answer —
/// the `0x21` frame the capture shows for an EQ write — so a caller learns
/// when the bridge or the headset rejects the write outright instead of
/// answering it.
pub async fn write_centurion_eq(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    bands: &EqBands,
) -> Result<(), WriteError> {
    let params = eq_write_params(bands);
    with_centurion(
        backend,
        route,
        FEATURE_EQ,
        |error| {
            exchange_failure(
                error,
                WriteError::Hidpp("timed out writing the Centurion EQ".to_owned()),
            )
        },
        |mut io, bridge, feature_index| async move {
            bridge_request(
                io.as_mut(),
                bridge,
                feature_index,
                FUNCTION_EQ_WRITE,
                &params,
            )
            .await?;
            Ok(())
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
        /// When set, opening the raw channel never completes.
        hang_open: bool,
    }

    impl State {
        /// A state that reads `inputs` in order and then follows `on_empty`.
        fn new(inputs: Vec<Vec<u8>>, on_empty: Exhausted) -> Self {
            Self {
                inputs: VecDeque::from(inputs),
                writes: Vec::new(),
                on_empty,
                hang_writes: false,
                hang_open: false,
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

    #[test]
    fn route_resolution_confirms_registry_identity_only() {
        let pro_x3 = route_for(&centurion_node("resolver"));
        assert_eq!(
            centurion_protocol_for_route(&pro_x3),
            Some(HeadsetProtocol::Centurion)
        );

        // The G735 identity is registered but identity-only: its control
        // protocol is unimplemented, so it resolves to nothing.
        let g735 = DeviceRoute::from(&RawDeviceAddress {
            vendor_id: crate::LOGITECH_VENDOR_ID,
            product_id: 0x0ad8,
            usage_page: 0xff00,
            usage_id: 0x0001,
            identity: "g735-resolver".into(),
        });
        assert_eq!(centurion_protocol_for_route(&g735), None);

        // The PRO X3's other vendor channel is not its identity node, so it
        // does not resolve either — the match is on the complete identity.
        let other_channel = DeviceRoute::from(&RawDeviceAddress {
            vendor_id: crate::LOGITECH_VENDOR_ID,
            product_id: 0x0b45,
            usage_page: 0xff13,
            usage_id: 0x0001,
            identity: "prox3-other-channel".into(),
        });
        assert_eq!(centurion_protocol_for_route(&other_channel), None);

        // Routes that are not raw-HID never resolve.
        let direct = DeviceRoute::Direct {
            vendor_id: crate::LOGITECH_VENDOR_ID,
            product_id: 0x0b45,
        };
        assert_eq!(centurion_protocol_for_route(&direct), None);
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
            let hang = self
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .hang_open;
            if hang {
                std::future::pending::<()>().await;
            }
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
        // State 0 discharges.
        assert_eq!(
            parse_battery_params(&[0x32, 0x5a, 0x00])
                .expect("a valid reply")
                .status,
            BatteryStatus::Discharging,
        );
        // A state this build does not model is reported as unknown, never
        // as discharging.
        assert_eq!(
            parse_battery_params(&[0x64, 0x5a, 0x03])
                .expect("a valid reply")
                .status,
            BatteryStatus::Unknown,
        );
        // A reply without the charging state is malformed.
        assert!(
            matches!(
                parse_battery_params(&[0x32, 0x5a]),
                Err(ExchangeError::Protocol(_))
            ),
            "a reply missing the charging state is rejected"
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

    #[test]
    fn mic_mute_replies_decode_the_switch_position_and_reject_bad_ones() {
        assert!(!parse_mic_mute_params(&[0x00]).expect("a valid reply"));
        assert!(parse_mic_mute_params(&[0x01]).expect("a valid reply"));
        // An empty reply, or any value past the boolean's two states.
        assert!(matches!(
            parse_mic_mute_params(&[]),
            Err(ExchangeError::Protocol(_)),
        ));
        assert!(matches!(
            parse_mic_mute_params(&[0x02]),
            Err(ExchangeError::Protocol(_)),
        ));
    }

    #[test]
    fn mic_mute_signals_come_only_from_the_headsets_own_notifications() {
        let signal = |payload: &[u8]| mic_mute_signal(payload, 0x03, 0x12);

        // A press, captured from the G PRO X3: the bridge frame for sub index
        // 0x12 with sub-message function 0x00, then the new position.
        assert!(matches!(
            signal(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x00, 0x01]),
            Some(Ok(MicMuteSignal::Switched { muted: true })),
        ));
        assert!(matches!(
            signal(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x00, 0x00]),
            Some(Ok(MicMuteSignal::Switched { muted: false })),
        ));
        // The headset powering off or on behind the dongle.
        assert!(matches!(
            signal(&[0x03, 0x00, 0x00, 0x01]),
            Some(Ok(MicMuteSignal::ConnectionChanged)),
        ));

        // Another client's traffic on the same dongle: its mic-mute read
        // result (function 0x01), the bridge acknowledging a request, a
        // sidetone write result (function 0x00, another sub index), and a
        // dongle-side Root lookup.
        for traffic in [
            &[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x01, 0x01][..],
            &[0x03, 0x11],
            &[
                0x03, 0x10, 0x00, 0x07, 0x00, 0x0d, 0x00, 0x01, 0x01, 0x00, 0x00,
            ],
            &[0x00, 0x01, 0x03, 0x00, 0x01],
        ] {
            assert!(
                signal(traffic).is_none(),
                "{traffic:02x?} is not for the watch"
            );
        }

        // A notification whose value is not a switch position.
        for malformed in [
            &[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x00, 0x02][..],
            &[0x03, 0x10, 0x00, 0x03, 0x00, 0x12, 0x00],
        ] {
            assert!(matches!(
                signal(malformed),
                Some(Err(ExchangeError::Protocol(_)))
            ));
        }
    }

    #[test]
    fn version_replies_are_kept_as_opaque_bytes() {
        // The capture's headset-side version read.
        assert_eq!(
            parse_version_params(&[0x4d, 0xff, 0x05, 0x09, 0x80, 0x00, 0x00, 0x00, 0x01])
                .expect("a valid reply"),
            CenturionVersion(vec![0x4d, 0xff, 0x05, 0x09, 0x80, 0x00, 0x00, 0x00, 0x01]),
        );
        // An empty reply carries no identifier at all.
        assert!(matches!(
            parse_version_params(&[]),
            Err(ExchangeError::Protocol(_)),
        ));
    }

    #[test]
    fn eq_params_match_the_capture() {
        // The capture's flat default preset (every band 0 dB -> raw 120).
        assert_eq!(
            eq_write_params(&EqBands::FLAT),
            [
                0x00, 0x00, 0x00, 0x00, 0x14, 0x16, 0x00, 0x78, 0x00, 0x32, 0x16, 0x00, 0x78, 0x00,
                0x7d, 0x16, 0x00, 0x78, 0x00, 0xfa, 0x16, 0x00, 0x78, 0x01, 0xf4, 0x16, 0x00, 0x78,
                0x03, 0xe8, 0x16, 0x00, 0x78, 0x09, 0xc4, 0x16, 0x00, 0x78, 0x13, 0x88, 0x16, 0x00,
                0x78, 0x27, 0x10, 0x16, 0x00, 0x78, 0x4e, 0x20, 0x16, 0x00, 0x78,
            ],
        );
        // The capture's +3 dB @ 1 kHz variant (band 5's gain raw 120 -> 180).
        let variant = EqBands::FLAT.with_band(
            5,
            openlogi_core::hid::EqGainSteps::try_new(60).expect("+3 dB is in range"),
        );
        assert_eq!(
            eq_write_params(&variant),
            [
                0x00, 0x00, 0x00, 0x00, 0x14, 0x16, 0x00, 0x78, 0x00, 0x32, 0x16, 0x00, 0x78, 0x00,
                0x7d, 0x16, 0x00, 0x78, 0x00, 0xfa, 0x16, 0x00, 0x78, 0x01, 0xf4, 0x16, 0x00, 0x78,
                0x03, 0xe8, 0x16, 0x00, 0xb4, 0x09, 0xc4, 0x16, 0x00, 0x78, 0x13, 0x88, 0x16, 0x00,
                0x78, 0x27, 0x10, 0x16, 0x00, 0x78, 0x4e, 0x20, 0x16, 0x00, 0x78,
            ],
        );
    }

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
    async fn mic_mute_status_read_replays_the_capture() {
        let backend = CenturionBackend::scripted(
            "mic-mute-read",
            State::new(
                exchange_inputs(
                    0x12,
                    vec![
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x01, 0x00]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let muted = read_centurion_mic_mute_status(&backend, &route)
            .await
            .expect("the capture replays cleanly");

        assert!(!muted);
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x06, 0x01]),
                wrap(&[0x03, 0x11, 0x00, 0x03, 0x00, 0x12, 0x01]),
            ],
            "the driver must replay the capture's exchanges byte for byte",
        );
    }

    #[tokio::test]
    async fn mic_mute_watch_reads_the_switch_then_hears_each_press() {
        let backend = CenturionBackend::scripted(
            "mic-mute-watch",
            State::new(
                exchange_inputs(
                    0x12,
                    vec![
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x01, 0x00]),
                        // Another client's request and its answer.
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x01, 0x00]),
                        wrap(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x00, 0x01]),
                        wrap(&[0x03, 0x10, 0x00, 0x04, 0x00, 0x12, 0x00, 0x00]),
                        wrap(&[0x03, 0x00, 0x00, 0x00]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let mut watch = watch_centurion_mic_mute(&backend, &route)
            .await
            .expect("the capture replays cleanly");

        assert!(!watch.muted());
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x06, 0x01]),
                wrap(&[0x03, 0x11, 0x00, 0x03, 0x00, 0x12, 0x01]),
            ],
            "opening the watch is the mic-mute read, byte for byte",
        );
        tokio::time::timeout(Duration::from_secs(1), device_lock(&route))
            .await
            .expect("a live watch does not hold the route's device lock");

        for expected in [
            MicMuteSignal::Switched { muted: true },
            MicMuteSignal::Switched { muted: false },
            MicMuteSignal::ConnectionChanged,
        ] {
            let signal = tokio::time::timeout(Duration::from_secs(1), watch.next())
                .await
                .expect("each scripted notification arrives at once")
                .expect("the notifications decode");
            assert_eq!(signal, expected);
        }
        assert_eq!(backend.writes().len(), 3, "listening sends nothing");
    }

    #[tokio::test]
    async fn version_read_replays_the_capture() {
        let backend = CenturionBackend::scripted(
            "version-read",
            State::new(
                exchange_inputs(
                    0x03,
                    vec![
                        wrap(&[0x03, 0x11]),
                        wrap(&[
                            0x03, 0x10, 0x00, 0x0c, 0x00, 0x03, 0x01, 0x4d, 0xff, 0x05, 0x09, 0x80,
                            0x00, 0x00, 0x00, 0x01,
                        ]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        let version = read_centurion_version(&backend, &route)
            .await
            .expect("the capture replays cleanly");

        assert_eq!(
            version,
            CenturionVersion(vec![0x4d, 0xff, 0x05, 0x09, 0x80, 0x00, 0x00, 0x00, 0x01]),
        );
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x01, 0x00]),
                wrap(&[0x03, 0x11, 0x00, 0x03, 0x00, 0x03, 0x01]),
            ],
            "the driver must replay the capture's exchanges byte for byte",
        );
    }

    #[tokio::test]
    async fn eq_write_replays_the_capture() {
        let backend = CenturionBackend::scripted(
            "eq-write",
            State::new(
                exchange_inputs(
                    0x0f,
                    vec![
                        wrap(&[0x03, 0x11]),
                        // The result/echo of our own write function (0x21);
                        // the capture's other frames — a result from an
                        // unrelated sub-device (19) and the full 53-byte
                        // echo — arrive after this one, so the driver never
                        // needs to read them.
                        wrap(&[0x03, 0x10, 0x00, 0x03, 0x00, 0x0f, 0x21]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        write_centurion_eq(&backend, &route, &EqBands::FLAT)
            .await
            .expect("the capture replays cleanly");

        let params = eq_write_params(&EqBands::FLAT);
        let mut write_payload = vec![0x03, 0x11, 0x00, 0x38, 0x00, 0x0f, 0x21];
        write_payload.extend_from_slice(&params);
        assert_eq!(
            backend.writes(),
            [
                wrap(&[0x00, 0x01, 0x00, 0x03]),
                wrap(&[0x03, 0x11, 0x00, 0x05, 0x00, 0x00, 0x01, 0x02, 0x0d]),
                wrap(&write_payload),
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
                hang_open: false,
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

    #[tokio::test(start_paused = true)]
    async fn a_stalled_open_gives_up_and_frees_the_route_for_the_next_control() {
        let backend = CenturionBackend::new(
            vec![centurion_node("open-hang")],
            State {
                hang_open: true,
                ..State::new(Vec::new(), Exhausted::Hang)
            },
        );
        let route = backend.route();

        let started = tokio::time::Instant::now();
        assert_eq!(
            read_centurion_sidetone(&backend, &route).await,
            Err(WriteError::RequestTimedOut {
                operation: HidppOperation::ResolveFeature,
            }),
        );
        assert_eq!(
            started.elapsed(),
            OPEN_TIMEOUT,
            "the open is bounded by its own deadline"
        );
        tokio::time::timeout(Duration::from_millis(1), device_lock(&route))
            .await
            .expect("an abandoned open releases the route's device lock");
        assert!(
            backend.writes().is_empty(),
            "nothing is sent over a channel that never opened"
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
            Err(WriteError::DeviceOffline),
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
            Err(WriteError::DeviceOffline),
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

    /// An EQ write answers with its own `0x21` frame and nothing separate
    /// after it; a headset that refuses the curve sends the `0xFF` rejection
    /// in that frame's place, and the caller sees it.
    #[tokio::test]
    async fn an_eq_write_the_headset_rejects_is_reported() {
        let backend = CenturionBackend::scripted(
            "eq-rejection",
            State::new(
                exchange_inputs(
                    0x0f,
                    vec![
                        wrap(&[0x03, 0x11]),
                        wrap(&[0x03, 0x10, 0x00, 0x03, 0x00, 0xFF, 0x0f]),
                    ],
                ),
                Exhausted::Hang,
            ),
        );
        let route = backend.route();

        assert_eq!(
            write_centurion_eq(&backend, &route, &EqBands::FLAT).await,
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
            Err(WriteError::DeviceOffline),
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
