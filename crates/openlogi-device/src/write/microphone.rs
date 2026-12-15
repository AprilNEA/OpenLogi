//! A headset's microphone over HID++ `0x0601 HeadsetMicMute`: whether it is
//! live, muted or detached, and whether its mute LED lights; and its gain over
//! `0x0611 HeadsetMicGain`.
//!
//! Only the headset's own control mutes the microphone (a G522 refuses a mute
//! request), so the state is read-only here. The headset keeps the LED and
//! gain settings, so nothing is saved to the config.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{
        CreatableFeature,
        headset_mic_gain::HeadsetMicGainFeature,
        headset_mic_mute::{HeadsetMicMuteFeature, MicMuteState},
    },
};
use openlogi_core::hid::{HidppFeatureErrorKind, MicGain, MicrophoneState, MicrophoneStatus};

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// Read the microphone of the headset `route` reaches.
pub async fn get_microphone(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<MicrophoneStatus, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open(&channel, index).await?;
        read(&feature).await
    })
    .await
}

/// Set whether the mute LED of the headset `route` reaches lights, and return
/// the microphone as the headset then reports it.
pub async fn set_mute_led(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    enabled: bool,
) -> Result<MicrophoneStatus, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open(&channel, index).await?;
        write_led(&feature, enabled).await
    })
    .await
}

/// [`get_microphone`] on an already-open [`SharedChannel`].
pub async fn get_microphone_on(shared: &SharedChannel) -> Result<MicrophoneStatus, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    read(&feature).await
}

/// [`set_mute_led`] on an already-open [`SharedChannel`].
pub async fn set_mute_led_on(
    shared: &SharedChannel,
    enabled: bool,
) -> Result<MicrophoneStatus, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    write_led(&feature, enabled).await
}

async fn open(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<Arc<HeadsetMicMuteFeature>, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    open_feature::<HeadsetMicMuteFeature>(&mut device).await
}

async fn read(feature: &HeadsetMicMuteFeature) -> Result<MicrophoneStatus, WriteError> {
    let operation = HidppOperation::ReadMicrophone;
    let classify = |error| classify_hidpp_error(error, operation, HeadsetMicMuteFeature::ID);
    let state = match feature.get_state().await.map_err(classify)? {
        MicMuteState::Live => MicrophoneState::Live,
        MicMuteState::Muted => MicrophoneState::Muted,
        MicMuteState::Detached => MicrophoneState::Detached,
    };
    let mute_led = feature.get_mute_led().await.map_err(classify)?;
    Ok(MicrophoneStatus { state, mute_led })
}

/// The LED read back after the write is the confirmation: the write itself
/// answers nothing.
async fn write_led(
    feature: &HeadsetMicMuteFeature,
    enabled: bool,
) -> Result<MicrophoneStatus, WriteError> {
    feature.set_mute_led(enabled).await.map_err(|error| {
        classify_hidpp_error(
            error,
            HidppOperation::WriteMuteLed,
            HeadsetMicMuteFeature::ID,
        )
    })?;
    read(feature).await
}

/// Read the microphone gain of the headset `route` reaches.
pub async fn get_mic_gain(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<MicGain, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open_gain(&channel, index).await?;
        read_gain(&feature).await
    })
    .await
}

/// Set the microphone gain of the headset `route` reaches, and return the
/// gain the headset then reads back.
pub async fn set_mic_gain(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    gain: i8,
) -> Result<MicGain, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open_gain(&channel, index).await?;
        write_gain(&feature, gain).await
    })
    .await
}

/// [`get_mic_gain`] on an already-open [`SharedChannel`].
pub async fn get_mic_gain_on(shared: &SharedChannel) -> Result<MicGain, WriteError> {
    let feature = open_gain(shared.channel(), shared.device_index()).await?;
    read_gain(&feature).await
}

/// [`set_mic_gain`] on an already-open [`SharedChannel`].
pub async fn set_mic_gain_on(shared: &SharedChannel, gain: i8) -> Result<MicGain, WriteError> {
    let feature = open_gain(shared.channel(), shared.device_index()).await?;
    write_gain(&feature, gain).await
}

async fn open_gain(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<Arc<HeadsetMicGainFeature>, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    open_feature::<HeadsetMicGainFeature>(&mut device).await
}

async fn read_gain(feature: &HeadsetMicGainFeature) -> Result<MicGain, WriteError> {
    let classify = |error| {
        classify_hidpp_error(
            error,
            HidppOperation::ReadMicGain,
            HeadsetMicGainFeature::ID,
        )
    };
    let (min, max) = feature.get_range().await.map_err(classify)?;
    let gain = feature.get_gain().await.map_err(classify)?;
    Ok(MicGain { gain, min, max })
}

/// A gain outside the headset's range is refused before it is sent: a G522
/// leaves such a write unanswered. The gain read back after the write is the
/// confirmation.
async fn write_gain(feature: &HeadsetMicGainFeature, gain: i8) -> Result<MicGain, WriteError> {
    let operation = HidppOperation::WriteMicGain;
    let current = read_gain(feature).await?;
    if !current.takes(gain) {
        return Err(WriteError::HidppFeature {
            operation,
            feature_hex: HeadsetMicGainFeature::ID,
            kind: HidppFeatureErrorKind::OutOfRange,
        });
    }
    feature
        .set_gain(gain)
        .await
        .map_err(|error| classify_hidpp_error(error, operation, HeadsetMicGainFeature::ID))?;
    read_gain(feature).await
}

#[cfg(test)]
mod tests;
