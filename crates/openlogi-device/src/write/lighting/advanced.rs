//! Extended RGB lighting queries and writes for `0x8070` (`ColorLedEffects`)
//! and `0x8071` (`RgbEffects`): effect modes, per-zone colors, `0x8070`
//! startup effect, and `0x8071` inactivity power-save timeouts.

use std::sync::Arc;
use std::time::Duration;

use hidpp::device::Device;
use hidpp::feature::CreatableFeature;
use hidpp::feature::color_led_effects::{
    ColorLedEffectsFeature, ColorLedEffectsV1Feature, EffectId, NvCapabilities, NvCapabilityState,
    Persistence, ZONE_EFFECT_PARAM_COUNT,
};
use hidpp::feature::rgb_effects::{
    CLUSTER_EFFECT_PARAM_COUNT, PowerModeTarget, RgbEffectsFeature, RgbNvCapabilities,
    RgbPersistence, SwControlFlags,
};
use openlogi_core::color::Rgb;
use openlogi_core::config::Lighting;
use openlogi_core::hid::{
    DeviceLightingCaps, DeviceLightingInfo, LightingEffect, LightingPowerConfig, LightingZoneInfo,
};
use tracing::warn;

use super::{
    FRAME_GAP, HidppOperation, RgbControlLease, WriteError, WriteScope, classify_hidpp_error,
    open_feature,
};
use crate::SharedChannel;
use crate::write::open_feature_with_version;

/// Default animation period when the user does not pick a custom speed.
const DEFAULT_PERIOD_MS: u16 = 3000;
/// Overall budget for one advanced lighting read or preflight discovery pass.
const LIGHTING_IO_BUDGET: Duration = Duration::from_secs(5);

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

const fn hidpp_effect_ids(effect: LightingEffect) -> &'static [u16] {
    match effect {
        LightingEffect::Solid => &[1],
        // Prefer waveform breathing (10); fall back to legacy pulsing (2) when
        // a zone advertises only the legacy variant.
        LightingEffect::Breathing => &[10, 2],
        LightingEffect::ColorCycle => &[3],
        LightingEffect::ColorWave => &[4],
        LightingEffect::Ripple => &[11],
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

/// Choose the advertised effect index matching `wanted_ids` (in preference
/// order), falling back to `solid_id` as `LightingEffect::Solid` when absent.
fn choose_effect_from_list(
    advertised: &[(u8, u16)],
    lighting: &Lighting,
    solid_id: u16,
) -> Option<(u8, u16, LightingEffect)> {
    let wanted_ids: &[u16] = if lighting.enabled {
        hidpp_effect_ids(lighting.effect)
    } else {
        &[u16::from(EffectId::Disabled)]
    };
    for &wanted in wanted_ids {
        if let Some(&(idx, id)) = advertised.iter().find(|&&(_, id)| id == wanted) {
            return Some((idx, id, lighting.effect));
        }
    }
    advertised
        .iter()
        .find(|&&(_, id)| id == solid_id)
        .map(|&(idx, id)| (idx, id, LightingEffect::Solid))
}

fn build_effect_params(
    effect: LightingEffect,
    effect_id: u16,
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
        LightingEffect::Breathing if effect_id == u16::from(EffectId::PulsingBreathingLegacy) => {
            // Legacy breathing (0x0002): R, G, B, 0, period_hi, period_lo,
            // intensity (no waveform byte).
            params[0] = r;
            params[1] = g;
            params[2] = b;
            params[3] = p_hi;
            params[4] = p_lo;
            params[5] = intensity;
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
/// inactivity power-timeout state from `shared` within a bounded deadline.
pub async fn read_lighting_info_on(
    shared: &SharedChannel,
) -> Result<DeviceLightingInfo, WriteError> {
    let scope = WriteScope {
        deadline: tokio::time::Instant::now() + LIGHTING_IO_BUDGET,
        cancelled: || false,
        available: || true,
    };
    let index = shared.device_index();
    let mut device = scope
        .read(async {
            Device::new(Arc::clone(shared.channel()), index)
                .await
                .map_err(|_| WriteError::DeviceUnreachable { index })
        })
        .await?;

    if let Ok((feature, version)) = scope
        .read(open_feature_with_version::<ColorLedEffectsFeature>(
            &mut device,
        ))
        .await
    {
        return read_color_led_info(&mut device, &feature, version, &scope).await;
    }

    if let Ok(feature) = scope
        .read(open_feature::<RgbEffectsFeature>(&mut device))
        .await
    {
        return read_rgb_effects_info(&feature, &scope).await;
    }

    Err(WriteError::FeatureUnsupported {
        feature_hex: ColorLedEffectsFeature::ID,
    })
}

async fn read_color_led_info(
    device: &mut Device,
    feature: &ColorLedEffectsFeature,
    version: u8,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<DeviceLightingInfo, WriteError> {
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, ColorLedEffectsFeature::ID);
    let info = scope
        .read(async { feature.get_info().await.map_err(err) })
        .await?;
    let mut zones = Vec::with_capacity(usize::from(info.zone_count));
    for z in 0..info.zone_count {
        let Ok(zi) = scope
            .read(async { feature.get_zone_info(z).await.map_err(err) })
            .await
        else {
            continue;
        };
        let mut effects = Vec::new();
        for e in 0..zi.effects_number {
            if let Ok(ei) = scope
                .read(async { feature.get_zone_effect_info(z, e).await.map_err(err) })
                .await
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
        match scope
            .read(open_feature::<ColorLedEffectsV1Feature>(device))
            .await
        {
            Ok(v1) => scope
                .read(async {
                    v1.get_nv_config(NvCapabilities::BOOT_UP_EFFECT)
                        .await
                        .map_err(err)
                })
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
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<DeviceLightingInfo, WriteError> {
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, RgbEffectsFeature::ID);
    let info = scope
        .read(async { feature.get_device_info().await.map_err(err) })
        .await?;
    let mut zones = Vec::with_capacity(usize::from(info.cluster_count));
    for c in 0..info.cluster_count {
        let Ok(ci) = scope
            .read(async { feature.get_cluster_info(c).await.map_err(err) })
            .await
        else {
            continue;
        };
        let mut effects = Vec::new();
        for e in 0..ci.effects_number {
            if let Ok(ei) = scope
                .read(async { feature.get_effect_info(c, e).await.map_err(err) })
                .await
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
    let supports_startup_effect = info
        .nv_capabilities
        .contains(RgbNvCapabilities::BOOT_UP_EFFECT);
    let startup_effect = if supports_startup_effect {
        scope
            .read(async {
                feature
                    .get_nv_config(RgbNvCapabilities::BOOT_UP_EFFECT)
                    .await
                    .map_err(err)
            })
            .await
            .ok()
            .map(|cfg| cfg.state != u8::from(NvCapabilityState::Disabled))
    } else {
        None
    };
    let power_config = scope
        .read(async { feature.get_power_mode_config().await.map_err(err) })
        .await
        .ok()
        .map(|cfg| LightingPowerConfig {
            dim_after_secs: cfg.no_activity_timeout_to_power_save,
            off_after_secs: cfg.no_activity_timeout_to_off,
        });
    Ok(DeviceLightingInfo {
        caps: DeviceLightingCaps {
            zones,
            supports_startup_effect,
            supports_power_timeouts: power_config.is_some(),
        },
        startup_effect,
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
///
/// Follows the same ownership and cancellation contract as
/// [`LightingWrite::apply_on`](super::LightingWrite::apply_on): reads obey
/// `cancelled`/`available`/deadline, preflight discovery completes before
/// claiming `0x8071` software control, existing flags (such as `POWER_MODES`)
/// are preserved, and any error after starting the claim rolls back the
/// snapshot while `available` holds.
pub async fn apply_lighting_effect_on(
    shared: &SharedChannel,
    lighting: &Lighting,
    cancelled: impl Fn() -> bool,
    available: impl Fn() -> bool,
) -> Result<Option<RgbControlLease>, WriteError> {
    let scope = WriteScope {
        deadline: tokio::time::Instant::now() + LIGHTING_IO_BUDGET,
        cancelled,
        available,
    };
    let index = shared.device_index();
    let mut device = scope
        .read(async {
            Device::new(Arc::clone(shared.channel()), index)
                .await
                .map_err(|_| WriteError::DeviceUnreachable { index })
        })
        .await?;

    if let Ok(feature) = scope
        .read(open_feature::<ColorLedEffectsFeature>(&mut device))
        .await
    {
        apply_color_led_effect(&feature, lighting, &scope).await?;
        return Ok(None);
    }

    if let Ok(feature) = scope
        .read(open_feature::<RgbEffectsFeature>(&mut device))
        .await
    {
        let lease = apply_rgb_effects(&mut device, &feature, index, lighting, &scope).await?;
        return Ok(Some(lease));
    }

    Err(WriteError::FeatureUnsupported {
        feature_hex: ColorLedEffectsFeature::ID,
    })
}

async fn apply_color_led_effect(
    feature: &ColorLedEffectsFeature,
    lighting: &Lighting,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<(), WriteError> {
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, ColorLedEffectsFeature::ID);
    let primary_raw = lighting.color;
    let secondary_raw = lighting.secondary_color.unwrap_or(lighting.color);
    let period_ms = lighting.period_ms.unwrap_or(DEFAULT_PERIOD_MS);
    let zone_count = scope
        .read(async { feature.get_info().await.map_err(err) })
        .await?
        .zone_count;
    let mut plan = Vec::with_capacity(usize::from(zone_count));
    for z in 0..zone_count {
        let Ok(zi) = scope
            .read(async { feature.get_zone_info(z).await.map_err(err) })
            .await
        else {
            scope.check()?;
            continue;
        };
        let mut advertised = Vec::with_capacity(usize::from(zi.effects_number));
        for e in 0..zi.effects_number {
            if let Ok(ei) = scope
                .read(async { feature.get_zone_effect_info(z, e).await.map_err(err) })
                .await
            {
                advertised.push((e, u16::from(ei.effect_id)));
            }
            scope.check()?;
        }
        if let Some((effect_idx, effect_id, effective_mode)) =
            choose_effect_from_list(&advertised, lighting, u16::from(EffectId::FixedColor))
        {
            plan.push((z, zi.location, effect_idx, effect_id, effective_mode));
        }
    }
    for (z, location, effect_idx, effect_id, effective_mode) in plan {
        scope.check()?;
        let raw = color_for_location(u16::from(location), primary_raw, secondary_raw);
        let color = color_for_effect(raw, lighting, effective_mode);
        let params = if lighting.enabled {
            build_effect_params(
                effective_mode,
                effect_id,
                color,
                lighting.brightness,
                period_ms,
            )
        } else {
            [0u8; ZONE_EFFECT_PARAM_COUNT]
        };
        feature
            .set_zone_effect(z, effect_idx, params, Persistence::Volatile)
            .await
            .map_err(err)?;
        tokio::time::sleep(FRAME_GAP).await;
    }
    scope.check()
}

async fn apply_rgb_effects(
    device: &mut Device,
    feature: &RgbEffectsFeature,
    index: u8,
    lighting: &Lighting,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<RgbControlLease, WriteError> {
    let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, RgbEffectsFeature::ID);
    let primary_raw = lighting.color;
    let secondary_raw = lighting.secondary_color.unwrap_or(lighting.color);
    let period_ms = lighting.period_ms.unwrap_or(DEFAULT_PERIOD_MS);

    // Read-only preflight completes BEFORE claiming software control, so any
    // cancellation, timeout, or read error leaves firmware untouched.
    let unit = scope
        .read(crate::write::unit_id::unit_id(
            device,
            HidppOperation::Lighting,
        ))
        .await?;
    let info = scope
        .read(async { feature.get_device_info().await.map_err(err) })
        .await?;
    let mut plan = Vec::with_capacity(usize::from(info.cluster_count));
    for c in 0..info.cluster_count {
        let ci = scope
            .read(async { feature.get_cluster_info(c).await.map_err(err) })
            .await?;
        let mut advertised = Vec::with_capacity(usize::from(ci.effects_number));
        for e in 0..ci.effects_number {
            let ei = scope
                .read(async { feature.get_effect_info(c, e).await.map_err(err) })
                .await?;
            advertised.push((e, ei.effect_id));
        }
        if let Some((effect_idx, effect_id, effective_mode)) =
            choose_effect_from_list(&advertised, lighting, 1)
        {
            plan.push((c, ci.location, effect_idx, effect_id, effective_mode));
        }
    }
    let previous = scope
        .read(async { feature.get_sw_control().await.map_err(err) })
        .await?;
    scope.check()?;

    // Recovery is owed from BEFORE sending the claim: a lost reply does not
    // mean firmware ignored `set_sw_control`. Preserve non-cluster flags (e.g.
    // `POWER_MODES`) rather than overwriting them.
    let result = async {
        feature
            .set_sw_control(
                previous.control | SwControlFlags::ALL_CLUSTERS,
                previous.events,
            )
            .await
            .map_err(err)?;
        for (c, location, effect_idx, effect_id, effective_mode) in plan {
            scope.check()?;
            let raw = color_for_location(location, primary_raw, secondary_raw);
            let color = color_for_effect(raw, lighting, effective_mode);
            let params = if lighting.enabled {
                build_effect_params(
                    effective_mode,
                    effect_id,
                    color,
                    lighting.brightness,
                    period_ms,
                )
            } else {
                [0u8; CLUSTER_EFFECT_PARAM_COUNT]
            };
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
        scope.check()
    }
    .await;

    if let Err(error) = result {
        // Restore even after cancellation/deadline, unless the channel retired.
        let restored = async {
            scope.check_available()?;
            feature
                .set_sw_control(previous.control, previous.events)
                .await
                .map_err(err)
        }
        .await;
        if let Err(restore_error) = restored {
            warn!(
                index,
                ?error,
                ?restore_error,
                "RGB control restoration incomplete"
            );
            return Err(restore_error);
        }
        return Err(error);
    }

    Ok(RgbControlLease::new(
        previous.control,
        previous.events,
        unit,
    ))
}

/// Enable or disable the `0x8070` or `0x8071` non-volatile boot-up / startup
/// lighting effect.
pub async fn set_startup_effect_on(
    shared: &SharedChannel,
    enabled: bool,
) -> Result<(), WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let state = if enabled {
        NvCapabilityState::Enabled
    } else {
        NvCapabilityState::Disabled
    };
    if let Ok(v1) = open_feature::<ColorLedEffectsV1Feature>(&mut device).await {
        return v1
            .set_nv_config(NvCapabilities::BOOT_UP_EFFECT, state, 0, 0)
            .await
            .map_err(|e| {
                classify_hidpp_error(e, HidppOperation::Lighting, ColorLedEffectsFeature::ID)
            });
    }
    if let Ok(rgb) = open_feature::<RgbEffectsFeature>(&mut device).await {
        let err = |e| classify_hidpp_error(e, HidppOperation::Lighting, RgbEffectsFeature::ID);
        let mut cfg = rgb
            .get_nv_config(RgbNvCapabilities::BOOT_UP_EFFECT)
            .await
            .map_err(err)?;
        cfg.state = u8::from(state);
        return rgb.set_nv_config(&cfg).await.map_err(err);
    }
    Err(WriteError::FeatureUnsupported {
        feature_hex: ColorLedEffectsFeature::ID,
    })
}

/// Compute the next `(flags, dim_secs, off_secs)` for `0x8071`
/// `set_power_mode_config`, normalizing `dim <= off` (when both are non-zero)
/// and toggling the power-save / off enable flag bits (`0x0001` / `0x0002`) so
/// `0` ("Never") is accepted cleanly.
const fn normalize_power_mode_fields(
    mut flags: u16,
    config: LightingPowerConfig,
) -> (u16, u16, u16) {
    let dim = config.dim_after_secs;
    let off = if dim > 0 && config.off_after_secs > 0 && config.off_after_secs < dim {
        dim
    } else {
        config.off_after_secs
    };
    if dim > 0 {
        flags |= 0x0001;
    } else {
        flags &= !0x0001;
    }
    if off > 0 {
        flags |= 0x0002;
    } else {
        flags &= !0x0002;
    }
    (flags, dim, off)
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
    let (flags, dim, off) = normalize_power_mode_fields(current.flags, config);
    current.flags = flags;
    current.no_activity_timeout_to_power_save = dim;
    current.no_activity_timeout_to_off = off;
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

    #[test]
    fn legacy_only_breathing_selects_id_2_and_encodes_without_waveform_byte() {
        let breathing = Lighting {
            enabled: true,
            color: Rgb::new(0x11, 0x22, 0x33),
            brightness: 80,
            effect: LightingEffect::Breathing,
            period_ms: Some(2500),
            ..Lighting::default()
        };
        let advertised = [(0_u8, 1_u16), (1_u8, 2_u16)];
        let (idx, id, mode) = choose_effect_from_list(&advertised, &breathing, 1).expect("matches");
        assert_eq!((idx, id, mode), (1, 2, LightingEffect::Breathing));
        let params = build_effect_params(mode, id, breathing.color, breathing.brightness, 2500);
        let [p_hi, p_lo] = 2500_u16.to_be_bytes();
        assert_eq!(&params[..6], &[0x11, 0x22, 0x33, p_hi, p_lo, 80]);
        assert_eq!(params[6], 0);
    }

    #[test]
    fn power_mode_fields_clamp_dim_above_off_and_toggle_never_flags() {
        let (flags, dim, off) = normalize_power_mode_fields(
            0x0003,
            LightingPowerConfig {
                dim_after_secs: 600,
                off_after_secs: 300,
            },
        );
        assert_eq!((flags & 0x0003, dim, off), (0x0003, 600, 600));

        let (flags, dim, off) = normalize_power_mode_fields(
            0x0003,
            LightingPowerConfig {
                dim_after_secs: 0,
                off_after_secs: 0,
            },
        );
        assert_eq!((flags & 0x0003, dim, off), (0x0000, 0, 0));
    }
}
