//! HID++ microphone reads and writes for Logitech's USB microphones: the
//! `0x8370` gain and mute, the `0x8360` headphone volume, the `0x8350` blend
//! and the `0x8330` polar pattern.
//!
//! The layouts were worked out on a Yeti X, not read from a spec; see
//! `hidpp::feature::microphone`. The mic keeps every one of these settings
//! itself, so nothing here is saved or written again on reconnect.

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Duration;

use hidpp::{
    channel::HidppChannel,
    device::Device,
    feature::CreatableFeature,
    feature::microphone::{
        BlendFeature, HeadphoneVolumeFeature, MicSettingsFeature, PolarPattern, PolarPatternFeature,
    },
    protocol::v20::Hidpp20Error,
};
use openlogi_core::hid::{HeadphoneVolume, MicBlend, MicGain, MicPattern};
use tracing::info;

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// How long the microphone may take to answer the ping that opens an
/// operation.
const PING_BUDGET: Duration = Duration::from_secs(1);

/// How long the lookup of the setting's feature may take.
const LOOKUP_BUDGET: Duration = Duration::from_secs(1);

/// How long the read or write itself may take.
const REQUEST_BUDGET: Duration = Duration::from_secs(2);

/// The longest one microphone read or write takes once its channel is open.
/// A caller's own deadline must be longer, or it would cut the operation
/// short and hide which step went unanswered.
pub const MICROPHONE_OPERATION_BUDGET: Duration = PING_BUDGET
    .saturating_add(LOOKUP_BUDGET)
    .saturating_add(REQUEST_BUDGET);

/// Generates the four entry points of one microphone setting: read and
/// write through a route, and read and write on an already-open
/// [`SharedChannel`]. They differ only in the feature, the read/write
/// helpers they call, and the operations a failure names.
macro_rules! entry_points {
    (
        $feature:ty, $value:ty,
        $(#[$get_doc:meta])* get: $get:ident, $get_on:ident => $read:ident as $read_op:ident;
        $(#[$set_doc:meta])* set: $set:ident, $set_on:ident => $write:ident as $write_op:ident;
    ) => {
        $(#[$get_doc])*
        pub async fn $get(
            backend: &dyn HidBackend,
            route: &DeviceRoute,
        ) -> Result<$value, WriteError> {
            let index = route.device_index();
            with_route(backend, route, move |channel| async move {
                const OP: HidppOperation = HidppOperation::$read_op;
                let feature = open::<$feature>(&channel, index, OP).await?;
                within(REQUEST_BUDGET, OP, $read(&feature)).await
            })
            .await
        }

        $(#[$set_doc])*
        pub async fn $set(
            backend: &dyn HidBackend,
            route: &DeviceRoute,
            value: $value,
        ) -> Result<$value, WriteError> {
            let index = route.device_index();
            with_route(backend, route, move |channel| async move {
                const OP: HidppOperation = HidppOperation::$write_op;
                let feature = open::<$feature>(&channel, index, OP).await?;
                within(REQUEST_BUDGET, OP, $write(&feature, index, value)).await
            })
            .await
        }

        $(#[$get_doc])*
        ///
        /// Runs on an already-open [`SharedChannel`].
        pub async fn $get_on(shared: &SharedChannel) -> Result<$value, WriteError> {
            const OP: HidppOperation = HidppOperation::$read_op;
            let feature = open::<$feature>(shared.channel(), shared.device_index(), OP).await?;
            within(REQUEST_BUDGET, OP, $read(&feature)).await
        }

        $(#[$set_doc])*
        ///
        /// Runs on an already-open [`SharedChannel`].
        pub async fn $set_on(shared: &SharedChannel, value: $value) -> Result<$value, WriteError> {
            const OP: HidppOperation = HidppOperation::$write_op;
            let index = shared.device_index();
            let feature = open::<$feature>(shared.channel(), index, OP).await?;
            within(REQUEST_BUDGET, OP, $write(&feature, index, value)).await
        }
    };
}

entry_points! {
    MicSettingsFeature, MicGain,
    /// Read the gain of the microphone `route` reaches.
    get: get_mic_gain, get_mic_gain_on => read_gain as ReadMicGain;
    /// Write a gain to the microphone and return the gain it confirms.
    set: set_mic_gain, set_mic_gain_on => write_gain as WriteMicGain;
}

entry_points! {
    MicSettingsFeature, bool,
    /// Read whether the microphone is muted.
    get: get_mic_mute, get_mic_mute_on => read_mute as ReadMicMute;
    /// Mute or unmute the microphone and return the state it confirms.
    set: set_mic_mute, set_mic_mute_on => write_mute as WriteMicMute;
}

entry_points! {
    HeadphoneVolumeFeature, HeadphoneVolume,
    /// Read the microphone's headphone volume.
    get: get_headphone_volume, get_headphone_volume_on => read_volume as ReadHeadphoneVolume;
    /// Write the microphone's headphone volume and return the volume it
    /// confirms.
    set: set_headphone_volume, set_headphone_volume_on => write_volume as WriteHeadphoneVolume;
}

entry_points! {
    PolarPatternFeature, MicPattern,
    /// Read the microphone's polar pattern.
    get: get_mic_pattern, get_mic_pattern_on => read_pattern as ReadMicPattern;
    /// Select a polar pattern and return the pattern the microphone
    /// confirms.
    set: set_mic_pattern, set_mic_pattern_on => write_pattern as WriteMicPattern;
}

entry_points! {
    BlendFeature, MicBlend,
    /// Read what the microphone's headphone output plays.
    get: get_mic_blend, get_mic_blend_on => read_blend as ReadMicBlend;
    /// Write what the microphone's headphone output plays and return the
    /// blend it confirms.
    set: set_mic_blend, set_mic_blend_on => write_blend as WriteMicBlend;
}

async fn read_gain(feature: &MicSettingsFeature) -> Result<MicGain, WriteError> {
    const OP: HidppOperation = HidppOperation::ReadMicGain;
    let raw = feature
        .get_gain()
        .await
        .map_err(|e| classify_settings(e, OP))?;
    MicGain::try_new(raw).map_err(|_| classify_settings(Hidpp20Error::UnsupportedResponse, OP))
}

/// The confirmation is the write's own echo.
async fn write_gain(
    feature: &MicSettingsFeature,
    index: u8,
    gain: MicGain,
) -> Result<MicGain, WriteError> {
    const OP: HidppOperation = HidppOperation::WriteMicGain;
    let raw = feature
        .set_gain(gain.into_inner())
        .await
        .map_err(|e| classify_settings(e, OP))?;
    let applied = MicGain::try_new(raw)
        .map_err(|_| classify_settings(Hidpp20Error::UnsupportedResponse, OP))?;
    info!(index, %gain, %applied, "microphone gain written");
    Ok(applied)
}

async fn read_mute(feature: &MicSettingsFeature) -> Result<bool, WriteError> {
    feature
        .get_mute()
        .await
        .map_err(|e| classify_settings(e, HidppOperation::ReadMicMute))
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
        .map_err(|e| classify_settings(e, HidppOperation::WriteMicMute))?;
    info!(index, mute, applied, "microphone mute written");
    Ok(applied)
}

async fn read_volume(feature: &HeadphoneVolumeFeature) -> Result<HeadphoneVolume, WriteError> {
    const OP: HidppOperation = HidppOperation::ReadHeadphoneVolume;
    let raw = feature
        .get_volume()
        .await
        .map_err(|e| classify_volume(e, OP))?;
    HeadphoneVolume::try_new(raw)
        .map_err(|_| classify_volume(Hidpp20Error::UnsupportedResponse, OP))
}

/// The confirmation is the write's own echo.
async fn write_volume(
    feature: &HeadphoneVolumeFeature,
    index: u8,
    volume: HeadphoneVolume,
) -> Result<HeadphoneVolume, WriteError> {
    const OP: HidppOperation = HidppOperation::WriteHeadphoneVolume;
    let raw = feature
        .set_volume(volume.into_inner())
        .await
        .map_err(|e| classify_volume(e, OP))?;
    let applied = HeadphoneVolume::try_new(raw)
        .map_err(|_| classify_volume(Hidpp20Error::UnsupportedResponse, OP))?;
    info!(index, %volume, %applied, "microphone headphone volume written");
    Ok(applied)
}

async fn read_pattern(feature: &PolarPatternFeature) -> Result<MicPattern, WriteError> {
    let pattern = feature
        .get_pattern()
        .await
        .map_err(|e| classify_pattern(e, HidppOperation::ReadMicPattern))?;
    Ok(from_wire(pattern))
}

/// The confirmation is the write's own echo.
async fn write_pattern(
    feature: &PolarPatternFeature,
    index: u8,
    pattern: MicPattern,
) -> Result<MicPattern, WriteError> {
    let echoed = feature
        .set_pattern(to_wire(pattern))
        .await
        .map_err(|e| classify_pattern(e, HidppOperation::WriteMicPattern))?;
    let applied = from_wire(echoed);
    info!(
        index,
        ?pattern,
        ?applied,
        "microphone polar pattern written"
    );
    Ok(applied)
}

async fn read_blend(feature: &BlendFeature) -> Result<MicBlend, WriteError> {
    const OP: HidppOperation = HidppOperation::ReadMicBlend;
    let raw = feature
        .get_blend()
        .await
        .map_err(|e| classify_blend(e, OP))?;
    MicBlend::try_new(raw).map_err(|_| classify_blend(Hidpp20Error::UnsupportedResponse, OP))
}

/// The confirmation is the write's own echo.
async fn write_blend(
    feature: &BlendFeature,
    index: u8,
    blend: MicBlend,
) -> Result<MicBlend, WriteError> {
    const OP: HidppOperation = HidppOperation::WriteMicBlend;
    let raw = feature
        .set_blend(blend.into_inner())
        .await
        .map_err(|e| classify_blend(e, OP))?;
    let applied = MicBlend::try_new(raw)
        .map_err(|_| classify_blend(Hidpp20Error::UnsupportedResponse, OP))?;
    info!(index, %blend, %applied, "microphone blend written");
    Ok(applied)
}

/// The protocol crate's pattern and the wire-safe one name the same four
/// patterns; this boundary is the only place they meet.
const fn from_wire(pattern: PolarPattern) -> MicPattern {
    match pattern {
        PolarPattern::Stereo => MicPattern::Stereo,
        PolarPattern::Cardioid => MicPattern::Cardioid,
        PolarPattern::Bidirectional => MicPattern::Bidirectional,
        PolarPattern::Omnidirectional => MicPattern::Omnidirectional,
    }
}

const fn to_wire(pattern: MicPattern) -> PolarPattern {
    match pattern {
        MicPattern::Stereo => PolarPattern::Stereo,
        MicPattern::Cardioid => PolarPattern::Cardioid,
        MicPattern::Bidirectional => PolarPattern::Bidirectional,
        MicPattern::Omnidirectional => PolarPattern::Omnidirectional,
    }
}

fn classify_settings(error: Hidpp20Error, operation: HidppOperation) -> WriteError {
    classify_hidpp_error(error, operation, MicSettingsFeature::ID)
}

fn classify_volume(error: Hidpp20Error, operation: HidppOperation) -> WriteError {
    classify_hidpp_error(error, operation, HeadphoneVolumeFeature::ID)
}

fn classify_pattern(error: Hidpp20Error, operation: HidppOperation) -> WriteError {
    classify_hidpp_error(error, operation, PolarPatternFeature::ID)
}

fn classify_blend(error: Hidpp20Error, operation: HidppOperation) -> WriteError {
    classify_hidpp_error(error, operation, BlendFeature::ID)
}

/// Reach the microphone and look its feature up for `operation`, each step
/// within its own budget.
async fn open<F: CreatableFeature + 'static>(
    channel: &Arc<HidppChannel>,
    index: u8,
    operation: HidppOperation,
) -> Result<Arc<F>, WriteError> {
    let mut device = within(PING_BUDGET, operation, async {
        Device::new(Arc::clone(channel), index)
            .await
            .map_err(|_| WriteError::DeviceUnreachable { index })
    })
    .await?;
    within(LOOKUP_BUDGET, operation, open_feature::<F>(&mut device)).await
}

/// Run one step of `operation`, giving up after `budget`.
async fn within<T>(
    budget: Duration,
    operation: HidppOperation,
    step: impl Future<Output = Result<T, WriteError>>,
) -> Result<T, WriteError> {
    tokio::time::timeout(budget, step)
        .await
        .map_err(|_| WriteError::RequestTimedOut { operation })?
}
