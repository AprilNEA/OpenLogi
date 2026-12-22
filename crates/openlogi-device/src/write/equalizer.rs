//! HID++ `0x8310 Equalizer` reads and writes: per-band hardware EQ stored on
//! the headset DAC and optional hardware microphone noise reduction.

use std::sync::Arc;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::CreatableFeature,
    feature::equalizer::{EqualizerFeature, GainLocation, GainPersistence},
    protocol::v20::{ErrorType, Hidpp20Error},
};
use openlogi_core::hid::{EqualizerBand, EqualizerState};
use tracing::debug;

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// Read the equalizer table and optional mic noise-reduction state of the
/// headset `route` reaches.
pub async fn get_equalizer(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<EqualizerState, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open_equalizer_feature(&channel, index).await?;
        read(&feature).await
    })
    .await
}

/// Write per-band gains (dB) to the headset `route` reaches (persisted to DAC
/// EEPROM and applied immediately to RAM) and return the echoed gains.
pub async fn set_equalizer_gains(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    gains: &[i8],
) -> Result<Vec<i8>, WriteError> {
    let index = route.device_index();
    let gains = gains.to_vec();
    with_route(backend, route, move |channel| async move {
        let feature = open_equalizer_feature(&channel, index).await?;
        write_gains(&feature, index, &gains).await
    })
    .await
}

/// Enable or disable hardware microphone noise reduction on the headset
/// `route` reaches.
pub async fn set_mic_noise_reduction(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    enabled: bool,
) -> Result<bool, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        let feature = open_equalizer_feature(&channel, index).await?;
        write_noise_reduction(&feature, index, enabled).await
    })
    .await
}

/// Read the equalizer state on an already-open [`SharedChannel`].
pub async fn get_equalizer_on(shared: &SharedChannel) -> Result<EqualizerState, WriteError> {
    let feature = open_equalizer_feature(shared.channel(), shared.device_index()).await?;
    read(&feature).await
}

/// Write per-band gains (dB) on an already-open [`SharedChannel`] and return
/// the gains confirmed by the headset.
pub async fn set_equalizer_gains_on(
    shared: &SharedChannel,
    gains: &[i8],
) -> Result<Vec<i8>, WriteError> {
    let index = shared.device_index();
    let feature = open_equalizer_feature(shared.channel(), index).await?;
    write_gains(&feature, index, gains).await
}

/// Enable or disable hardware microphone noise reduction on an already-open
/// [`SharedChannel`].
pub async fn set_mic_noise_reduction_on(
    shared: &SharedChannel,
    enabled: bool,
) -> Result<bool, WriteError> {
    let index = shared.device_index();
    let feature = open_equalizer_feature(shared.channel(), index).await?;
    write_noise_reduction(&feature, index, enabled).await
}

async fn read(feature: &EqualizerFeature) -> Result<EqualizerState, WriteError> {
    let info = feature
        .get_eq_info()
        .await
        .map_err(|error| classify(error, HidppOperation::ReadEqualizer))?;
    let (db_min, db_max) = info.effective_range();
    let frequencies = feature
        .get_frequencies(info.band_count)
        .await
        .map_err(|error| classify(error, HidppOperation::ReadEqualizer))?;
    let gains = feature
        .get_frequency_gains(GainLocation::Eeprom, info.band_count)
        .await
        .map_err(|error| classify(error, HidppOperation::ReadEqualizer))?;
    let bands = frequencies
        .into_iter()
        .zip(gains)
        .map(|(freq_hz, gain_db)| EqualizerBand { freq_hz, gain_db })
        .collect();
    let mic_noise_reduction = match feature.get_mic_noise_reduction().await {
        Ok(enabled) => Some(enabled),
        Err(
            Hidpp20Error::Feature(ErrorType::InvalidFunctionId | ErrorType::Unsupported)
            | Hidpp20Error::UnsupportedResponse,
        ) => None,
        Err(error) => {
            debug!(%error, "could not read 0x8310 mic noise reduction; treating as unsupported");
            None
        }
    };
    Ok(EqualizerState {
        bands,
        db_min,
        db_max,
        mic_noise_reduction,
    })
}

async fn write_gains(
    feature: &EqualizerFeature,
    index: u8,
    gains: &[i8],
) -> Result<Vec<i8>, WriteError> {
    let applied = feature
        .set_frequency_gains(GainPersistence::VolatileAndNonVolatile, gains)
        .await
        .map_err(|error| classify(error, HidppOperation::WriteEqualizer))?;
    debug!(index, ?gains, ?applied, "equalizer gains written");
    Ok(applied)
}

async fn write_noise_reduction(
    feature: &EqualizerFeature,
    index: u8,
    enabled: bool,
) -> Result<bool, WriteError> {
    feature
        .set_mic_noise_reduction(enabled)
        .await
        .map_err(|error| classify(error, HidppOperation::WriteEqualizer))?;
    debug!(index, enabled, "mic noise reduction written");
    Ok(enabled)
}

fn classify(error: Hidpp20Error, operation: HidppOperation) -> WriteError {
    classify_hidpp_error(error, operation, EqualizerFeature::ID)
}

async fn open_equalizer_feature(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<Arc<EqualizerFeature>, WriteError> {
    let mut device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    open_feature::<EqualizerFeature>(&mut device).await
}
