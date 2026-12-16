//! A headset's equalizers: playback over HID++ `0x020d
//! HeadsetAdvancedParaEQ`, and the microphone's LOGI VOICE stage over
//! `0x0908`.
//!
//! Measured on a G522 (`046d:0b18`): function 1 with `00 00 00` reads the
//! equalizer as one header byte and ten bands of five bytes — frequency
//! (big-endian Hz), Q times 32, and gain as big-endian 0.05 dB steps above
//! `120` (0 dB). Function 2 takes `00 00 00` and the same ten bands. Both are
//! wider than a HID++ long report, so they travel as very-long (`0x12`)
//! messages.
//!
//! G HUB names function 1 `getCustomEQ` and function 3 `getActiveEQ`, so the
//! leading `00 00 00` addresses the custom equalizer in slot 0, the slot a
//! G522 reports active (reverse-engineered from G HUB, not a spec). G HUB's
//! `0x0908` class derives from its `0x020d` one, and a G522's microphone
//! equalizer reads back in the same layout, so both share this codec.
//!
//! The headset keeps the equalizer itself across power cycles, so nothing is
//! saved to the config. A running G HUB writes its own equalizer back when the
//! headset reconnects.

use std::sync::Arc;
use std::time::{Duration, Instant};

use hidpp::channel::{
    AbandonedReply, ChannelError, HidppChannel, HidppMessage, VERY_LONG_REPORT_ID,
    VERY_LONG_REPORT_LENGTH,
};
use hidpp::device::Device;
use hidpp::protocol::v20::{ErrorType, Hidpp20Error};
use openlogi_core::hid::{EQUALIZER_GAIN_LIMIT_X20, Equalizer, EqualizerBand, EqualizerKind};
use tracing::debug;

use super::{HidppOperation, WriteError, classify_hidpp_error, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

const READ_FUNCTION: u8 = 1;
const WRITE_FUNCTION: u8 = 2;
/// The custom-equalizer slot both functions take ahead of the bands: slot 0,
/// the active one.
const CUSTOM_SLOT: [u8; 3] = [0; 3];
const BAND_LEN: usize = 5;
/// The headset's gain for 0 dB.
const GAIN_ZERO: i16 = 120;
/// How long resolving the feature's index may take: a ping, then a root
/// lookup.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
const REPLY_TIMEOUT: Duration = Duration::from_millis(1500);
/// The longest a write and its read-back can take: one lookup, then the two
/// calls. Whoever bounds a write must give it at least this.
pub const EQUALIZER_WRITE_BUDGET: Duration =
    LOOKUP_TIMEOUT.saturating_add(REPLY_TIMEOUT.saturating_mul(2));

/// Read the `kind` equalizer of the headset `route` reaches.
pub async fn get_equalizer(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    kind: EqualizerKind,
) -> Result<Equalizer, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        read(&channel, index, kind).await
    })
    .await
}

/// Set the `kind` equalizer of the headset `route` reaches, and return it as
/// the headset then reads it back.
pub async fn set_equalizer(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    kind: EqualizerKind,
    equalizer: &Equalizer,
) -> Result<Equalizer, WriteError> {
    let index = route.device_index();
    let equalizer = equalizer.clone();
    with_route(backend, route, move |channel| async move {
        write(&channel, index, kind, &equalizer).await
    })
    .await
}

/// [`get_equalizer`] on an already-open [`SharedChannel`].
pub async fn get_equalizer_on(
    shared: &SharedChannel,
    kind: EqualizerKind,
) -> Result<Equalizer, WriteError> {
    read(shared.channel(), shared.device_index(), kind).await
}

/// [`set_equalizer`] on an already-open [`SharedChannel`].
pub async fn set_equalizer_on(
    shared: &SharedChannel,
    kind: EqualizerKind,
    equalizer: &Equalizer,
) -> Result<Equalizer, WriteError> {
    write(shared.channel(), shared.device_index(), kind, equalizer).await
}

/// Where a call goes: the headset, its equalizer feature and that feature's
/// index.
#[derive(Clone, Copy)]
struct Target {
    device_index: u8,
    feature_id: u16,
    feature_index: u8,
}

async fn read(
    channel: &Arc<HidppChannel>,
    device_index: u8,
    kind: EqualizerKind,
) -> Result<Equalizer, WriteError> {
    let target = resolve(channel, device_index, kind).await?;
    read_at(channel, target).await
}

async fn read_at(channel: &HidppChannel, target: Target) -> Result<Equalizer, WriteError> {
    let reply = call(
        channel,
        target,
        READ_FUNCTION,
        &CUSTOM_SLOT,
        HidppOperation::ReadEqualizer,
    )
    .await?;
    decode(&reply).ok_or(WriteError::UnsupportedResponse {
        operation: HidppOperation::ReadEqualizer,
        feature_hex: target.feature_id,
    })
}

/// The equalizer read back after the write is the confirmation: the write
/// itself answers nothing.
async fn write(
    channel: &Arc<HidppChannel>,
    device_index: u8,
    kind: EqualizerKind,
    equalizer: &Equalizer,
) -> Result<Equalizer, WriteError> {
    let params = encode(equalizer).ok_or_else(|| {
        WriteError::Hidpp("equalizer band out of range: gain beyond ±6 dB or Q of 0".to_owned())
    })?;
    let target = resolve(channel, device_index, kind).await?;
    // A headset was once seen dropping its link after quick preset changes;
    // timing each write tells a refused or slow write from a link that fell
    // away on its own.
    let started = Instant::now();
    let result = call(
        channel,
        target,
        WRITE_FUNCTION,
        &params,
        HidppOperation::WriteEqualizer,
    )
    .await;
    debug!(
        device_index,
        ?kind,
        elapsed_ms = started.elapsed().as_millis(),
        ?result,
        "equalizer written"
    );
    result?;
    read_at(channel, target).await
}

/// The index of `kind`'s feature on the headset, within [`LOOKUP_TIMEOUT`].
async fn resolve(
    channel: &Arc<HidppChannel>,
    device_index: u8,
    kind: EqualizerKind,
) -> Result<Target, WriteError> {
    let feature_id = kind.feature_id();
    let lookup = async {
        let device = Device::new(Arc::clone(channel), device_index)
            .await
            .map_err(|_| WriteError::DeviceUnreachable {
                index: device_index,
            })?;
        device
            .root()
            .get_feature(feature_id)
            .await
            .map_err(|error| {
                classify_hidpp_error(error, HidppOperation::ResolveFeature, feature_id)
            })?
            .map(|info| Target {
                device_index,
                feature_id,
                feature_index: info.index,
            })
            .ok_or(WriteError::FeatureUnsupported {
                feature_hex: feature_id,
            })
    };
    tokio::time::timeout(LOOKUP_TIMEOUT, lookup)
        .await
        .map_err(|_| WriteError::RequestTimedOut {
            operation: HidppOperation::ResolveFeature,
        })?
}

/// Call `function` of `target` in a very-long report and return the reply's
/// parameters.
///
/// The call goes through the channel's request tracking, so a reply to an
/// earlier call that timed out cannot answer this one: every call of a
/// function carries the same header.
async fn call(
    channel: &HidppChannel,
    target: Target,
    function: u8,
    params: &[u8],
    operation: HidppOperation,
) -> Result<Vec<u8>, WriteError> {
    let Target {
        device_index,
        feature_id,
        feature_index,
    } = target;
    let function_byte = function << 4 | channel.get_sw_id().to_lo();
    let mut payload = [0_u8; VERY_LONG_REPORT_LENGTH - 1];
    payload[..3].copy_from_slice(&[device_index, feature_index, function_byte]);
    payload
        .get_mut(3..3 + params.len())
        .ok_or_else(|| WriteError::Hidpp(format!("{operation:?} parameters too long")))?
        .copy_from_slice(params);

    let answers = move |reply: &HidppMessage| {
        reply_to(&raw(reply), device_index, feature_index, function_byte).is_some()
    };
    let reply = channel
        .send_with(
            HidppMessage::VeryLong(payload),
            answers,
            REPLY_TIMEOUT,
            AbandonedReply::Quarantine,
        )
        .await
        .map_err(|error| match error {
            ChannelError::Timeout => WriteError::RequestTimedOut { operation },
            other => WriteError::Hidpp(format!("{other:?}")),
        })?;
    reply_to(&raw(&reply), device_index, feature_index, function_byte)
        .ok_or(WriteError::RequestTimedOut { operation })?
        .map_err(|code| {
            let error = ErrorType::try_from(code)
                .map_or(Hidpp20Error::UnsupportedResponse, Hidpp20Error::Feature);
            classify_hidpp_error(error, operation, feature_id)
        })
}

/// `message` as the report it travels in.
fn raw(message: &HidppMessage) -> Vec<u8> {
    let mut report = vec![0_u8; VERY_LONG_REPORT_LENGTH];
    let len = message.write_raw(&mut report);
    report.truncate(len);
    report
}

/// The answer in `report` to the call whose header is `device_index,
/// feature_index, function_byte`: its parameters, or the HID++ error code it
/// was refused with; `None` for any other report.
fn reply_to(
    report: &[u8],
    device_index: u8,
    feature_index: u8,
    function_byte: u8,
) -> Option<Result<Vec<u8>, u8>> {
    match report {
        [id, device, 0xff, feature, function, code, ..]
            if hidpp::channel::is_hidpp_report_id(*id)
                && *device == device_index
                && *feature == feature_index
                && *function == function_byte =>
        {
            Some(Err(*code))
        }
        [id, device, feature, function, params @ ..]
            if matches!(*id, VERY_LONG_REPORT_ID | hidpp::channel::LONG_REPORT_ID)
                && *device == device_index
                && *feature == feature_index
                && *function == function_byte =>
        {
            Some(Ok(params.to_vec()))
        }
        _ => None,
    }
}

/// The bands of a function 1 reply: one header byte, then the bands until
/// the padding (a band at 0 Hz).
fn decode(reply: &[u8]) -> Option<Equalizer> {
    let bands = reply
        .get(1..)?
        .as_chunks::<BAND_LEN>()
        .0
        .iter()
        .take_while(|band| u16::from_be_bytes([band[0], band[1]]) != 0)
        .map(|band| {
            let gain_x20 = i16::from_be_bytes([band[3], band[4]]).checked_sub(GAIN_ZERO)?;
            gain_in_range(gain_x20).then_some(EqualizerBand {
                frequency_hz: u16::from_be_bytes([band[0], band[1]]),
                q_x32: band[2],
                gain_x20,
            })
        })
        .collect::<Option<Vec<_>>>()?;
    (!bands.is_empty()).then_some(Equalizer { bands })
}

/// Whether `gain_x20` is within the headset's ±6 dB.
fn gain_in_range(gain_x20: i16) -> bool {
    (-EQUALIZER_GAIN_LIMIT_X20..=EQUALIZER_GAIN_LIMIT_X20).contains(&gain_x20)
}

/// Function 2's parameters for `equalizer`, or `None` when a band is out of
/// the headset's range.
fn encode(equalizer: &Equalizer) -> Option<Vec<u8>> {
    let mut params = CUSTOM_SLOT.to_vec();
    for band in &equalizer.bands {
        if !gain_in_range(band.gain_x20) || band.q_x32 == 0 {
            return None;
        }
        params.extend_from_slice(&band.frequency_hz.to_be_bytes());
        params.push(band.q_x32);
        params.extend_from_slice(&(band.gain_x20 + GAIN_ZERO).to_be_bytes());
    }
    Some(params)
}

#[cfg(test)]
mod tests;
