//! A headset's auto-sleep timeout over HID++ `0x0108 AutoSleep`: how long it
//! stays on while idle.
//!
//! Only the shutdown timeout is set, as G HUB's settings do; the shallow- and
//! deep-sleep timeouts are written back as read. The headset keeps the
//! timeout, so nothing is saved to the config.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::{
        CreatableFeature,
        auto_sleep::{AutoSleepFeature, SleepTimer},
    },
};
use openlogi_core::hid::AutoSleep;

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// Read the auto-sleep timeout of the headset `route` reaches.
pub async fn get_auto_sleep(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<AutoSleep, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open(&channel, index).await?;
        read(&feature, HidppOperation::ReadAutoSleep)
            .await
            .map(|timer| AutoSleep::from_minutes(timer.shutdown))
    })
    .await
}

/// Set the auto-sleep timeout of the headset `route` reaches, and return the
/// timeout the headset then reads back.
pub async fn set_auto_sleep(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    timeout: AutoSleep,
) -> Result<AutoSleep, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open(&channel, index).await?;
        write(&feature, timeout).await
    })
    .await
}

/// [`get_auto_sleep`] on an already-open [`SharedChannel`].
pub async fn get_auto_sleep_on(shared: &SharedChannel) -> Result<AutoSleep, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    read(&feature, HidppOperation::ReadAutoSleep)
        .await
        .map(|timer| AutoSleep::from_minutes(timer.shutdown))
}

/// [`set_auto_sleep`] on an already-open [`SharedChannel`].
pub async fn set_auto_sleep_on(
    shared: &SharedChannel,
    timeout: AutoSleep,
) -> Result<AutoSleep, WriteError> {
    let feature = open(shared.channel(), shared.device_index()).await?;
    write(&feature, timeout).await
}

async fn open(channel: &Arc<HidppChannel>, index: u8) -> Result<Arc<AutoSleepFeature>, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    open_feature::<AutoSleepFeature>(&mut device).await
}

async fn read(
    feature: &AutoSleepFeature,
    operation: HidppOperation,
) -> Result<SleepTimer, WriteError> {
    feature
        .get_sleep_timer()
        .await
        .map_err(|error| classify_hidpp_error(error, operation, AutoSleepFeature::ID))
}

/// The timeout read back after the write is the confirmation.
async fn write(feature: &AutoSleepFeature, timeout: AutoSleep) -> Result<AutoSleep, WriteError> {
    let operation = HidppOperation::WriteAutoSleep;
    let current = read(feature, operation).await?;
    feature
        .set_sleep_timer(SleepTimer {
            shutdown: timeout.minutes(),
            ..current
        })
        .await
        .map_err(|error| classify_hidpp_error(error, operation, AutoSleepFeature::ID))?;
    read(feature, operation)
        .await
        .map(|timer| AutoSleep::from_minutes(timer.shutdown))
}

#[cfg(test)]
mod tests;
