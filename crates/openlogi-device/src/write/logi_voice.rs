//! A headset's LOGI VOICE microphone processing over HID++ `0x0900
//! LogiVoice`: whether it is on.
//!
//! The headset keeps the setting, so nothing is saved to the config.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{CreatableFeature, logi_voice::LogiVoiceFeature},
};

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// Read whether LOGI VOICE is on in the headset `route` reaches.
pub async fn get_logi_voice(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<bool, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open(&channel, index).await?;
        read(&feature, HidppOperation::ReadLogiVoice).await
    })
    .await
}

/// Switch LOGI VOICE in the headset `route` reaches, and return what the
/// headset then reads back.
pub async fn set_logi_voice(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    enabled: bool,
) -> Result<bool, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open(&channel, index).await?;
        write(&feature, enabled).await
    })
    .await
}

/// [`get_logi_voice`] on an already-open [`SharedChannel`].
pub async fn get_logi_voice_on(shared: &SharedChannel) -> Result<bool, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    read(&feature, HidppOperation::ReadLogiVoice).await
}

/// [`set_logi_voice`] on an already-open [`SharedChannel`].
pub async fn set_logi_voice_on(shared: &SharedChannel, enabled: bool) -> Result<bool, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    write(&feature, enabled).await
}

async fn open(channel: &Arc<HidppChannel>, index: u8) -> Result<Arc<LogiVoiceFeature>, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    open_feature::<LogiVoiceFeature>(&mut device).await
}

async fn read(feature: &LogiVoiceFeature, operation: HidppOperation) -> Result<bool, WriteError> {
    feature
        .get_enabled()
        .await
        .map_err(|error| classify_hidpp_error(error, operation, LogiVoiceFeature::ID))
}

/// The state read back after the write is the confirmation.
async fn write(feature: &LogiVoiceFeature, enabled: bool) -> Result<bool, WriteError> {
    let operation = HidppOperation::WriteLogiVoice;
    feature
        .set_enabled(enabled)
        .await
        .map_err(|error| classify_hidpp_error(error, operation, LogiVoiceFeature::ID))?;
    read(feature, operation).await
}

#[cfg(test)]
mod tests;
