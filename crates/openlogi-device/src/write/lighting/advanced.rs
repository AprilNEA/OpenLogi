//! Extended RGB lighting queries and writes for `0x8070` (`ColorLedEffects`)
//! and `0x8071` (`RgbEffects`): effect modes, per-zone colors, `0x8070`
//! startup effect, and `0x8071` inactivity power-save timeouts.

use std::sync::Arc;

use hidpp::device::Device;
use hidpp::feature::CreatableFeature;
use hidpp::feature::color_led_effects::{
    ColorLedEffectsFeature, ColorLedEffectsV1Feature, EffectId, NvCapabilities, NvCapabilityState,
    Persistence, ZONE_EFFECT_PARAM_COUNT,
};
use hidpp::feature::rgb_effects::{
    CLUSTER_EFFECT_PARAM_COUNT, EventsNotificationFlags, PowerModeTarget, RgbEffectsFeature,
    RgbPersistence, SwControlFlags,
};
use openlogi_core::color::Rgb;
use openlogi_core::config::Lighting;
use openlogi_core::hid::{
    DeviceLightingCaps, DeviceLightingInfo, LightingEffect, LightingPowerConfig, LightingZoneInfo,
};

use super::{
    FRAME_GAP, HidppOperation, RgbControlLease, WriteError, classify_hidpp_error, open_feature,
};
use crate::SharedChannel;
use crate::write::open_feature_with_version;

/// Default animation period when the user does not pick a custom speed.
const DEFAULT_PERIOD_MS: u16 = 3000;

/// Scale an RGB color by a `0..=100` brightness percentage.
fn scale_rgb(color: Rgb, enabled: bool, brightness: u8) -> Rgb {
    if !enabled {
        return Rgb::new(0, 0, 0);
    }
    let scale = |channel: u8| -> u8 {
        let scaled = (u32::from(channel) * u32::from(brightness.min(100)) + 50) / 100;
        u8::try_from(scaled).unwrap_or(u8::MAX)
    };
    let (r, g, b) = color.components();
    Rgb::new(scale(r), scale(g), scale(b))
}

const fn hidpp_effect_id(effect: LightingEffect) -> u16 {
    match effect {
        LightingEffect::Solid => 1,
        LightingEffect::Breathing => 10,
        LightingEffect::ColorCycle => 3,
        LightingEffect::ColorWave => 4,
        LightingEffect::Ripple => 11,
    }
}

fn lighting_effect_from_id(id: u16) -> Option<LightingEffect> {
    match id {
        1 => Some(LightingEffect::Solid),
        2 | 10 => Some(LightingEffect::Breathing),
        3 => Some(LightingEffect::ColorCycle),
        4 => Some(LightingEffect::ColorWave),
        11 => Some(LightingEffect::Ripple),
        _ => None,
    }
}

fn build_effect_params(
    effect: LightingEffect,
    color: Rgb,
    brightness: u8,
    period_ms: u16,
) -> [u8; ZONE_EFFECT_PARAM_COUNT] {
    let mut params = [0u8; ZONE_EFFECT_PARAM_COUNT];
    let [p_hi, p_lo] = period_ms.to_be_bytes();
    let intensity = brightness.min(100);
    let (r, g, b) = color.components();
    match effect {
        LightingEffect::Solid => {
            params[0] = r;
            params[1] = g;
            params[2] = b;
        }
        LightingEffect::Breathing => {
            params[0] = r;
            params[1] = g;
            params[2] = b;
            params[3] = p_hi;
            params[4] = p_lo;
            params[5] = 0; // smooth waveform
            params[6] = intensity;
        }
        LightingEffect::ColorCycle => {
            params[2] = p_hi;
            params[3] = p_lo;
            params[4] = intensity;
        }
        LightingEffect::ColorWave => {
            params[0] = 0;
            params[1] = 0;
            params[2] = u8::try_from((period_ms / 100).clamp(1, 255)).unwrap_or(u8::MAX);
            params[3] = 0x01; // horizontal direction
            params[4] = intensity;
        }
        LightingEffect::Ripple => {
            params[0] = r;
            params[1] = g;
            params[2] = b;
            params[3] = p_hi;
            params[4] = p_lo;
            params[5] = intensity;
        }
    }
    params
}

/// Read RGB zone capabilities plus `0x8070` startup-effect or `0x8071`
/// inactivity power-timeout state from `shared`.
pub async fn read_lighting_info_on(
    shared: &SharedChannel,
) -> Result<DeviceLightingInfo, WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;

    if let Ok((feature, version)) =
        open_feature_with_version::<ColorLedEffectsFeature>(&mut device).await
    {
        return read_color_led_info(&mut device, &feature, version).await;
    }

    if let Ok(feature) = open_feature::<RgbEffectsFeature>(&mut device).await {
        return read_rgb_effects_info(&feature).await;
    }

    Err(WriteError::FeatureUnsupported {
        feature_hex: ColorLedEffectsFeature::ID,
    })
}

async fn read_color_led_info(
    device: &mut Device,
    feature: &ColorLedEffectsFeature,
    version: u8,
) -> Result<DeviceLightingInfo, WriteError> {
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, ColorLedEffectsFeature::ID);
    let info = feature.get_info().await.map_err(err)?;
    let mut zones = Vec::with_capacity(usize::from(info.zone_count));
    for z in 0..info.zone_count {
        let Ok(zi) = feature.get_zone_info(z).await else {
            continue;
        };
        let mut effects = Vec::new();
        for e in 0..zi.effects_number {
            if let Ok(ei) = feature.get_zone_effect_info(z, e).await
                && let Some(effect) = lighting_effect_from_id(u16::from(ei.effect_id))
                && !effects.contains(&effect)
            {
                effects.push(effect);
            }
        }
        zones.push(LightingZoneInfo {
            index: z,
            location: u16::from(zi.location),
            supported_effects: effects,
        });
    }
    let supports_startup_effect = version >= 1
        && info
            .nv_capabilities
            .contains(NvCapabilities::BOOT_UP_EFFECT);
    let startup_effect = if supports_startup_effect {
        match open_feature::<ColorLedEffectsV1Feature>(device).await {
            Ok(v1) => v1
                .get_nv_config(NvCapabilities::BOOT_UP_EFFECT)
                .await
                .ok()
                .map(|cfg| cfg.state != NvCapabilityState::Disabled),
            Err(_) => None,
        }
    } else {
        None
    };
    Ok(DeviceLightingInfo {
        caps: DeviceLightingCaps {
            zones,
            supports_startup_effect,
            supports_power_timeouts: false,
        },
        startup_effect,
        power_config: None,
    })
}

async fn read_rgb_effects_info(
    feature: &RgbEffectsFeature,
) -> Result<DeviceLightingInfo, WriteError> {
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, RgbEffectsFeature::ID);
    let info = feature.get_device_info().await.map_err(err)?;
    let mut zones = Vec::with_capacity(usize::from(info.cluster_count));
    for c in 0..info.cluster_count {
        let Ok(ci) = feature.get_cluster_info(c).await else {
            continue;
        };
        let mut effects = Vec::new();
        for e in 0..ci.effects_number {
            if let Ok(ei) = feature.get_effect_info(c, e).await
                && let Some(effect) = lighting_effect_from_id(ei.effect_id)
                && !effects.contains(&effect)
            {
                effects.push(effect);
            }
        }
        zones.push(LightingZoneInfo {
            index: c,
            location: ci.location,
            supported_effects: effects,
        });
    }
    let power_config = feature
        .get_power_mode_config()
        .await
        .ok()
        .map(|cfg| LightingPowerConfig {
            dim_after_secs: cfg.no_activity_timeout_to_power_save,
            off_after_secs: cfg.no_activity_timeout_to_off,
        });
    Ok(DeviceLightingInfo {
        caps: DeviceLightingCaps {
            zones,
            supports_startup_effect: false,
            supports_power_timeouts: power_config.is_some(),
        },
        startup_effect: None,
        power_config,
    })
}

/// HID++ location ID for a device's branding / logo RGB zone (`0x8070` / `0x8071`).
const LOCATION_LOGO: u16 = 0x0002;

/// Select the primary or logo color from the zone/cluster's reported HID++
/// location ID rather than its array index (G915 reports `Logo` at index 0 and
/// `Primary` at index 1, the reverse of G502).
const fn color_for_location(location: u16, primary: Rgb, secondary: Rgb) -> Rgb {
    if location == LOCATION_LOGO {
        secondary
    } else {
        primary
    }
}

/// Only `Solid` lacks an effect-level intensity byte, so pre-scale RGB solely
/// for `Solid`. Animated effects (`Breathing`, `ColorCycle`, `ColorWave`,
/// `Ripple`) apply `brightness` once via their `intensity` parameter.
fn color_for_effect(color: Rgb, lighting: &Lighting, effective_mode: LightingEffect) -> Rgb {
    if !lighting.enabled {
        return Rgb::new(0, 0, 0);
    }
    match effective_mode {
        LightingEffect::Solid => scale_rgb(color, true, lighting.brightness),
        LightingEffect::Breathing
        | LightingEffect::ColorCycle
        | LightingEffect::ColorWave
        | LightingEffect::Ripple => color,
    }
}

/// Apply a full [`Lighting`] configuration (effect, speed, and primary /
/// secondary zone colors) through `0x8070` or `0x8071`.
pub async fn apply_lighting_effect_on(
    shared: &SharedChannel,
    lighting: &Lighting,
) -> Result<Option<RgbControlLease>, WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;

    let wanted_id = if lighting.enabled {
        hidpp_effect_id(lighting.effect)
    } else {
        u16::from(EffectId::Disabled)
    };

    if let Ok(feature) = open_feature::<ColorLedEffectsFeature>(&mut device).await {
        apply_color_led_effect(&feature, lighting, wanted_id).await?;
        return Ok(None);
    }

    if let Ok(feature) = open_feature::<RgbEffectsFeature>(&mut device).await {
        let lease = apply_rgb_effects(&mut device, &feature, lighting, wanted_id).await?;
        return Ok(lease);
    }

    Err(WriteError::FeatureUnsupported {
        feature_hex: ColorLedEffectsFeature::ID,
    })
}

async fn apply_color_led_effect(
    feature: &ColorLedEffectsFeature,
    lighting: &Lighting,
    wanted_id: u16,
) -> Result<(), WriteError> {
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, ColorLedEffectsFeature::ID);
    let primary_raw = lighting.color;
    let secondary_raw = lighting.secondary_color.unwrap_or(lighting.color);
    let period_ms = lighting.period_ms.unwrap_or(DEFAULT_PERIOD_MS);
    let zone_count = feature.get_info().await.map_err(err)?.zone_count;
    for z in 0..zone_count {
        let Ok(zi) = feature.get_zone_info(z).await else {
            continue;
        };
        let mut chosen = None;
        let mut solid_fallback = None;
        for e in 0..zi.effects_number {
            if let Ok(ei) = feature.get_zone_effect_info(z, e).await {
                let id = u16::from(ei.effect_id);
                if id == wanted_id {
                    chosen = Some((e, lighting.effect));
                    break;
                }
                if id == u16::from(EffectId::FixedColor) {
                    solid_fallback = Some(e);
                }
            }
        }
        let Some((effect_idx, effective_mode)) =
            chosen.or_else(|| solid_fallback.map(|e| (e, LightingEffect::Solid)))
        else {
            continue;
        };
        let raw = color_for_location(u16::from(zi.location), primary_raw, secondary_raw);
        let color = color_for_effect(raw, lighting, effective_mode);
        let params = if lighting.enabled {
            build_effect_params(effective_mode, color, lighting.brightness, period_ms)
        } else {
            [0u8; ZONE_EFFECT_PARAM_COUNT]
        };
        feature
            .set_zone_effect(z, effect_idx, params, Persistence::Volatile)
            .await
            .map_err(err)?;
        tokio::time::sleep(FRAME_GAP).await;
    }
    Ok(())
}

async fn apply_rgb_effects(
    device: &mut Device,
    feature: &RgbEffectsFeature,
    lighting: &Lighting,
    wanted_id: u16,
) -> Result<Option<RgbControlLease>, WriteError> {
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, RgbEffectsFeature::ID);
    let primary_raw = lighting.color;
    let secondary_raw = lighting.secondary_color.unwrap_or(lighting.color);
    let period_ms = lighting.period_ms.unwrap_or(DEFAULT_PERIOD_MS);
    let unit = crate::write::unit_id::unit_id(device, HidppOperation::Lighting)
        .await
        .ok()
        .flatten();
    let info = feature.get_device_info().await.map_err(err)?;
    let before = feature.get_sw_control().await.ok();
    let prev_control = before
        .as_ref()
        .map_or_else(SwControlFlags::empty, |b| b.control);
    let prev_events = before
        .as_ref()
        .map_or_else(EventsNotificationFlags::empty, |b| b.events);
    let lease = if feature
        .set_sw_control(SwControlFlags::ALL_CLUSTERS, prev_events)
        .await
        .is_ok()
    {
        Some(RgbControlLease::new(prev_control, prev_events, unit))
    } else {
        None
    };
    for c in 0..info.cluster_count {
        let Ok(ci) = feature.get_cluster_info(c).await else {
            continue;
        };
        let mut chosen = None;
        let mut solid_fallback = None;
        for e in 0..ci.effects_number {
            if let Ok(ei) = feature.get_effect_info(c, e).await {
                if ei.effect_id == wanted_id {
                    chosen = Some((e, lighting.effect));
                    break;
                }
                if ei.effect_id == 1 {
                    solid_fallback = Some(e);
                }
            }
        }
        let Some((effect_idx, effective_mode)) =
            chosen.or_else(|| solid_fallback.map(|e| (e, LightingEffect::Solid)))
        else {
            continue;
        };
        let raw = color_for_location(ci.location, primary_raw, secondary_raw);
        let color = color_for_effect(raw, lighting, effective_mode);
        let mut params = [0u8; CLUSTER_EFFECT_PARAM_COUNT];
        if lighting.enabled {
            params = build_effect_params(effective_mode, color, lighting.brightness, period_ms);
        }
        feature
            .set_rgb_cluster_effect(
                c,
                effect_idx,
                params,
                RgbPersistence::VOLATILE,
                PowerModeTarget::FullPower,
            )
            .await
            .map_err(err)?;
        tokio::time::sleep(FRAME_GAP).await;
    }
    Ok(lease)
}

/// Enable or disable the `0x8070` non-volatile boot-up / startup effect.
pub async fn set_startup_effect_on(
    shared: &SharedChannel,
    enabled: bool,
) -> Result<(), WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let v1 = open_feature::<ColorLedEffectsV1Feature>(&mut device).await?;
    let state = if enabled {
        NvCapabilityState::Enabled
    } else {
        NvCapabilityState::Disabled
    };
    v1.set_nv_config(NvCapabilities::BOOT_UP_EFFECT, state, 0, 0)
        .await
        .map_err(|e| classify_hidpp_error(e, HidppOperation::Lighting, ColorLedEffectsFeature::ID))
}

/// Update `0x8071` inactivity dimming and power-off timeouts.
pub async fn set_lighting_power_config_on(
    shared: &SharedChannel,
    config: LightingPowerConfig,
) -> Result<(), WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let feature = open_feature::<RgbEffectsFeature>(&mut device).await?;
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, RgbEffectsFeature::ID);
    let mut current = feature.get_power_mode_config().await.map_err(err)?;
    current.no_activity_timeout_to_power_save = config.dim_after_secs;
    current.no_activity_timeout_to_off = config.off_after_secs;
    feature.set_power_mode_config(current).await.map_err(err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zone_color_follows_hidpp_location_not_index() {
        let primary = Rgb::new(0xff, 0x95, 0x00);
        let logo = Rgb::new(0x00, 0x7a, 0xff);
        assert_eq!(color_for_location(0x0001, primary, logo), primary);
        assert_eq!(color_for_location(0x0002, primary, logo), logo);
    }

    #[test]
    fn animated_effects_do_not_double_dim_rgb() {
        let orange = Rgb::new(0xff, 0x80, 0x00);
        let breathing = Lighting {
            enabled: true,
            color: orange,
            brightness: 50,
            effect: LightingEffect::Breathing,
            ..Lighting::default()
        };
        assert_eq!(
            color_for_effect(orange, &breathing, LightingEffect::Breathing),
            orange
        );
        assert_eq!(
            color_for_effect(orange, &breathing, LightingEffect::Solid),
            Rgb::new(0x80, 0x40, 0x00)
        );
    }
}
