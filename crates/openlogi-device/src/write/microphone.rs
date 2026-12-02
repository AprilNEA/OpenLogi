//! HID++ microphone reads and writes: the `0x8360` gain and the `0x8370`
//! mute of Logitech's USB microphones.
//!
//! Both layouts were worked out on a Yeti X, not read from a spec; see
//! `hidpp::feature::microphone`. The mic keeps both settings itself, so
//! nothing here is saved or written again on reconnect.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::CreatableFeature,
    feature::microphone::{MicGainFeature, MicSettingsFeature},
    protocol::v20::Hidpp20Error,
};
use openlogi_core::hid::MicGain;
use tracing::debug;

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// Read the gain of the microphone `route` reaches.
pub async fn get_mic_gain(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<MicGain, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open::<MicGainFeature>(&channel, index).await?;
        read_gain(&feature).await
    })
    .await
}

/// Write `gain` to the microphone `route` reaches and return the gain it
/// confirms.
pub async fn set_mic_gain(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    gain: MicGain,
) -> Result<MicGain, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open::<MicGainFeature>(&channel, index).await?;
        write_gain(&feature, index, gain).await
    })
    .await
}

/// Read the microphone gain on an already-open [`SharedChannel`].
pub async fn get_mic_gain_on(shared: &SharedChannel) -> Result<MicGain, WriteError> {
    let feature = open::<MicGainFeature>(shared.channel(), shared.device_index()).await?;
    read_gain(&feature).await
}

/// Write `gain` on an already-open [`SharedChannel`] and return the gain the
/// microphone confirms.
pub async fn set_mic_gain_on(shared: &SharedChannel, gain: MicGain) -> Result<MicGain, WriteError> {
    let index = shared.device_index();
    let feature = open::<MicGainFeature>(shared.channel(), index).await?;
    write_gain(&feature, index, gain).await
}

/// Read whether the microphone `route` reaches is muted.
pub async fn get_mic_mute(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<bool, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open::<MicSettingsFeature>(&channel, index).await?;
        read_mute(&feature).await
    })
    .await
}

/// Mute or unmute the microphone `route` reaches and return the state it
/// confirms.
pub async fn set_mic_mute(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    mute: bool,
) -> Result<bool, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open::<MicSettingsFeature>(&channel, index).await?;
        write_mute(&feature, index, mute).await
    })
    .await
}

/// Read the microphone mute on an already-open [`SharedChannel`].
pub async fn get_mic_mute_on(shared: &SharedChannel) -> Result<bool, WriteError> {
    let feature = open::<MicSettingsFeature>(shared.channel(), shared.device_index()).await?;
    read_mute(&feature).await
}

/// Mute or unmute on an already-open [`SharedChannel`] and return the state
/// the microphone confirms.
pub async fn set_mic_mute_on(shared: &SharedChannel, mute: bool) -> Result<bool, WriteError> {
    let index = shared.device_index();
    let feature = open::<MicSettingsFeature>(shared.channel(), index).await?;
    write_mute(&feature, index, mute).await
}

async fn read_gain(feature: &MicGainFeature) -> Result<MicGain, WriteError> {
    let raw = feature
        .get_gain()
        .await
        .map_err(|error| classify_gain(error, HidppOperation::ReadMicGain))?;
    parse_gain(raw, HidppOperation::ReadMicGain)
}

/// The confirmation is the write's own echo.
async fn write_gain(
    feature: &MicGainFeature,
    index: u8,
    gain: MicGain,
) -> Result<MicGain, WriteError> {
    let raw = feature
        .set_gain(gain.into_inner())
        .await
        .map_err(|error| classify_gain(error, HidppOperation::WriteMicGain))?;
    let applied = parse_gain(raw, HidppOperation::WriteMicGain)?;
    debug!(index, %gain, %applied, "microphone gain written");
    Ok(applied)
}

async fn read_mute(feature: &MicSettingsFeature) -> Result<bool, WriteError> {
    feature
        .get_mute()
        .await
        .map_err(|error| classify_mute(error, HidppOperation::ReadMicMute))
}

/// The confirmation is the write's own echo.
async fn write_mute(
    feature: &MicSettingsFeature,
    index: u8,
    mute: bool,
) -> Result<bool, WriteError> {
    let applied = feature
        .set_mute(mute)
        .await
        .map_err(|error| classify_mute(error, HidppOperation::WriteMicMute))?;
    debug!(index, mute, applied, "microphone mute written");
    Ok(applied)
}

/// The wrapper already refuses a gain above 100, so this cannot fail on a
/// reply it accepted; the conversion still goes through the checked type.
fn parse_gain(raw: u8, operation: HidppOperation) -> Result<MicGain, WriteError> {
    MicGain::try_new(raw).map_err(|_| classify_gain(Hidpp20Error::UnsupportedResponse, operation))
}

fn classify_gain(error: Hidpp20Error, operation: HidppOperation) -> WriteError {
    classify_hidpp_error(error, operation, MicGainFeature::ID)
}

fn classify_mute(error: Hidpp20Error, operation: HidppOperation) -> WriteError {
    classify_hidpp_error(error, operation, MicSettingsFeature::ID)
}

async fn open<F: CreatableFeature + 'static>(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<Arc<F>, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    open_feature::<F>(&mut device).await
}
