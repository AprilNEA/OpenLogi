//! A headset's eco mode over HID++ `0x0618 HeadsetBatterySaverMode`, which
//! G HUB shows as battery protection.
//!
//! A G522 restarts after every switch and stays silent for several seconds,
//! so a write is confirmed by the headset's answer, not a read-back: the
//! state is read again once the headset returns. The headset keeps the
//! setting, so nothing is saved to the config.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{CreatableFeature, headset_battery_saver::HeadsetBatterySaverFeature},
};

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// Read whether eco mode is on in the headset `route` reaches.
pub async fn get_eco_mode(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<bool, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open(&channel, index).await?;
        read(&feature, HidppOperation::ReadEcoMode).await
    })
    .await
}

/// Switch eco mode in the headset `route` reaches, and return the state the
/// headset accepted. The headset then restarts.
pub async fn set_eco_mode(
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

/// [`get_eco_mode`] on an already-open [`SharedChannel`].
pub async fn get_eco_mode_on(shared: &SharedChannel) -> Result<bool, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    read(&feature, HidppOperation::ReadEcoMode).await
}

/// [`set_eco_mode`] on an already-open [`SharedChannel`].
pub async fn set_eco_mode_on(shared: &SharedChannel, enabled: bool) -> Result<bool, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    write(&feature, enabled).await
}

async fn open(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<Arc<HeadsetBatterySaverFeature>, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    open_feature::<HeadsetBatterySaverFeature>(&mut device).await
}

async fn read(
    feature: &HeadsetBatterySaverFeature,
    operation: HidppOperation,
) -> Result<bool, WriteError> {
    feature
        .get_enabled()
        .await
        .map_err(|error| classify_hidpp_error(error, operation, HeadsetBatterySaverFeature::ID))
}

/// The headset's answer is the confirmation: it restarts right after, so a
/// read-back would wait out its silence.
async fn write(feature: &HeadsetBatterySaverFeature, enabled: bool) -> Result<bool, WriteError> {
    feature.set_enabled(enabled).await.map_err(|error| {
        classify_hidpp_error(
            error,
            HidppOperation::WriteEcoMode,
            HeadsetBatterySaverFeature::ID,
        )
    })?;
    Ok(enabled)
}

#[cfg(test)]
mod tests;
