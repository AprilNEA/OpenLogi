//! A headset's LOGI VOICE effects over HID++ `0x0901`–`0x0907`: which of them
//! it has, and whether each is on.
//!
//! The headset keeps the switches, so nothing is saved to the config.

use std::sync::Arc;
use std::time::Duration;

use hidpp::{channel::HidppChannel, device::Device, feature::logi_voice::LogiVoiceEffectFeature};
use openlogi_core::hid::{LogiVoiceEffect, LogiVoiceEffects};

use super::{HidppOperation, WriteError, headset_steps, register_feature, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;

/// Run `$body` with `ID` the feature id of `$effect`: each effect is its own
/// feature type, and the ids come from the one table in
/// [`LogiVoiceEffect::feature_id`].
macro_rules! dispatch {
    ($effect:expr, |ID| $body:expr) => {
        match $effect {
            LogiVoiceEffect::NoiseReduction => {
                const ID: u16 = LogiVoiceEffect::NoiseReduction.feature_id();
                $body
            }
            LogiVoiceEffect::NoiseGate => {
                const ID: u16 = LogiVoiceEffect::NoiseGate.feature_id();
                $body
            }
            LogiVoiceEffect::Compressor => {
                const ID: u16 = LogiVoiceEffect::Compressor.feature_id();
                $body
            }
            LogiVoiceEffect::DeEsser => {
                const ID: u16 = LogiVoiceEffect::DeEsser.feature_id();
                $body
            }
            LogiVoiceEffect::DePopper => {
                const ID: u16 = LogiVoiceEffect::DePopper.feature_id();
                $body
            }
            LogiVoiceEffect::Limiter => {
                const ID: u16 = LogiVoiceEffect::Limiter.feature_id();
                $body
            }
            LogiVoiceEffect::HighPassFilter => {
                const ID: u16 = LogiVoiceEffect::HighPassFilter.feature_id();
                $body
            }
        }
    };
}

/// The longest reading every effect can take: it looks up and reads each
/// of up to seven features, each step within the headset step timeouts, so
/// the whole read is bounded too. Whoever bounds the read must give it at
/// least this.
pub const LOGI_VOICE_EFFECTS_READ_BUDGET: Duration = Duration::from_secs(4);

/// Read which LOGI VOICE effects the headset `route` reaches has, and whether
/// each is on.
pub async fn get_logi_voice_effects(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<LogiVoiceEffects, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        read_all(&channel, index).await
    })
    .await
}

/// Switch one LOGI VOICE effect in the headset `route` reaches, and return
/// whether the headset then reads it back as on.
pub async fn set_logi_voice_effect(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    effect: LogiVoiceEffect,
    enabled: bool,
) -> Result<bool, WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        write(&channel, index, effect, enabled).await
    })
    .await
}

/// [`get_logi_voice_effects`] on an already-open [`SharedChannel`].
pub async fn get_logi_voice_effects_on(
    shared: &SharedChannel,
) -> Result<LogiVoiceEffects, WriteError> {
    read_all(shared.channel(), shared.device_index()).await
}

/// Whether one LOGI VOICE effect is on, on an already-open
/// [`SharedChannel`].
pub async fn get_logi_voice_effect_on(
    shared: &SharedChannel,
    effect: LogiVoiceEffect,
) -> Result<bool, WriteError> {
    let (channel, index) = (shared.channel(), shared.device_index());
    dispatch!(effect, |ID| read_one::<ID>(channel, index).await)
}

/// [`set_logi_voice_effect`] on an already-open [`SharedChannel`].
pub async fn set_logi_voice_effect_on(
    shared: &SharedChannel,
    effect: LogiVoiceEffect,
    enabled: bool,
) -> Result<bool, WriteError> {
    write(shared.channel(), shared.device_index(), effect, enabled).await
}

/// Every effect the headset has, in [`LogiVoiceEffect::ALL`] order; an
/// effect whose feature is absent is left out.
async fn read_all(channel: &Arc<HidppChannel>, index: u8) -> Result<LogiVoiceEffects, WriteError> {
    let read = async {
        let mut device = headset_steps::device(channel, index).await?;
        let mut effects = Vec::new();
        for effect in LogiVoiceEffect::ALL {
            let found = dispatch!(effect, |ID| find::<ID>(&mut device).await)?;
            if let Some(enabled) = found {
                effects.push((effect, enabled));
            }
        }
        Ok(LogiVoiceEffects { effects })
    };
    tokio::time::timeout(LOGI_VOICE_EFFECTS_READ_BUDGET, read)
        .await
        .map_err(|_| WriteError::RequestTimedOut {
            operation: HidppOperation::ReadLogiVoiceEffects,
        })?
}

/// The effect read back after the write is the confirmation.
async fn write(
    channel: &Arc<HidppChannel>,
    index: u8,
    effect: LogiVoiceEffect,
    enabled: bool,
) -> Result<bool, WriteError> {
    dispatch!(effect, |ID| write_one::<ID>(channel, index, enabled).await)
}

/// Whether the effect with feature `ID` is on, or `None` when the headset
/// lacks the feature.
async fn find<const ID: u16>(device: &mut Device) -> Result<Option<bool>, WriteError> {
    type Effect<const ID: u16> = LogiVoiceEffectFeature<ID>;
    let info = headset_steps::call::<Effect<ID>, _>(
        HidppOperation::ResolveFeature,
        device.root().get_feature(ID),
    )
    .await?;
    if info.is_none() {
        return Ok(None);
    }
    let (feature, _) = register_feature::<Effect<ID>>(device, info)?;
    read_state(&feature).await.map(Some)
}

async fn read_one<const ID: u16>(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<bool, WriteError> {
    let feature = headset_steps::open::<LogiVoiceEffectFeature<ID>>(channel, index).await?;
    read_state(&feature).await
}

async fn write_one<const ID: u16>(
    channel: &Arc<HidppChannel>,
    index: u8,
    enabled: bool,
) -> Result<bool, WriteError> {
    let feature = headset_steps::open::<LogiVoiceEffectFeature<ID>>(channel, index).await?;
    headset_steps::call::<LogiVoiceEffectFeature<ID>, _>(
        HidppOperation::WriteLogiVoiceEffect,
        feature.set_enabled(enabled),
    )
    .await?;
    read_state(&feature).await
}

async fn read_state<const ID: u16>(
    feature: &LogiVoiceEffectFeature<ID>,
) -> Result<bool, WriteError> {
    headset_steps::call::<LogiVoiceEffectFeature<ID>, _>(
        HidppOperation::ReadLogiVoiceEffects,
        feature.get_enabled(),
    )
    .await
}

#[cfg(test)]
mod tests;
