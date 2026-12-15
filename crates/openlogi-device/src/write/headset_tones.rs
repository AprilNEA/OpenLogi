//! A headset's own status tones over HID++ `0x060B HeadsetTones`: whether it
//! plays them.
//!
//! The headset keeps the setting, so nothing is saved to the config.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{CreatableFeature, headset_tones::HeadsetTonesFeature},
};

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// Read whether the headset `route` reaches plays its tones.
pub async fn get_headset_tones(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<bool, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open(&channel, index).await?;
        read(&feature, HidppOperation::ReadHeadsetTones).await
    })
    .await
}

/// Switch the tones of the headset `route` reaches, and return what the
/// headset then reads back.
pub async fn set_headset_tones(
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

/// [`get_headset_tones`] on an already-open [`SharedChannel`].
pub async fn get_headset_tones_on(shared: &SharedChannel) -> Result<bool, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    read(&feature, HidppOperation::ReadHeadsetTones).await
}

/// [`set_headset_tones`] on an already-open [`SharedChannel`].
pub async fn set_headset_tones_on(
    shared: &SharedChannel,
    enabled: bool,
) -> Result<bool, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    write(&feature, enabled).await
}

async fn open(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<Arc<HeadsetTonesFeature>, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    open_feature::<HeadsetTonesFeature>(&mut device).await
}

async fn read(
    feature: &HeadsetTonesFeature,
    operation: HidppOperation,
) -> Result<bool, WriteError> {
    feature
        .get_enabled()
        .await
        .map_err(|error| classify_hidpp_error(error, operation, HeadsetTonesFeature::ID))
}

/// The state read back after the write is the confirmation.
async fn write(feature: &HeadsetTonesFeature, enabled: bool) -> Result<bool, WriteError> {
    let operation = HidppOperation::WriteHeadsetTones;
    feature
        .set_enabled(enabled)
        .await
        .map_err(|error| classify_hidpp_error(error, operation, HeadsetTonesFeature::ID))?;
    read(feature, operation).await
}

#[cfg(test)]
mod tests;
