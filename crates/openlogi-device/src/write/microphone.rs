//! A headset's microphone over HID++ `0x0601 HeadsetMicMute`: whether it is
//! live, muted or detached, and whether its mute LED lights.
//!
//! Only the headset's own control mutes the microphone (a G522 refuses a mute
//! request), so the state is read-only here. The headset keeps the LED
//! setting, so nothing is saved to the config.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{
        CreatableFeature,
        headset_mic_mute::{HeadsetMicMuteFeature, MicMuteState},
    },
};
use openlogi_core::hid::{MicrophoneState, MicrophoneStatus};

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

#[cfg(test)]
mod tests;
