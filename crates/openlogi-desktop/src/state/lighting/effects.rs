//! Pure firmware lighting rules, capability descriptors, parameter clamping,
//! and config transitions.
//!
//! Kept pure and device-ID-free so every effect selection, zone restriction,
//! and clamping edge case is proven by unit tests independently of GPUI
//! rendering and any specific keyboard model.

use std::num::NonZeroU16;

use openlogi_core::color::Rgb;
use openlogi_core::config::Lighting;
use openlogi_core::config::lighting::{
    EffectSlot, LightingEffect, LightingZone, PowerSaving, RippleRate, Signature, StartupAnimation,
    WaveDirection,
};

/// Minimum firmware effect period offered by the UI slider, in milliseconds.
pub(crate) const PERIOD_MIN_MS: u16 = 1000;
/// Maximum firmware effect period offered by the UI slider, in milliseconds.
pub(crate) const PERIOD_MAX_MS: u16 = 20_000;
/// Default firmware effect period in milliseconds.
pub(crate) const PERIOD_DEFAULT_MS: u16 = 3000;
/// Step size for the period slider, in milliseconds.
pub(crate) const PERIOD_STEP_MS: f32 = 100.;

/// Minimum ripple step interval accepted by [`RippleRate`], in milliseconds.
pub(crate) const RIPPLE_RATE_MIN_MS: u8 = 2;
/// Maximum ripple step interval accepted by [`RippleRate`], in milliseconds.
pub(crate) const RIPPLE_RATE_MAX_MS: u8 = 200;
/// Default ripple step interval in milliseconds.
pub(crate) const RIPPLE_RATE_DEFAULT_MS: u8 = 20;

/// Maximum zero-based on-device effect slot index (`0..=7`).
pub(crate) const ON_DEVICE_SLOT_MAX: u8 = 7;

/// Preset power-saving timeouts in seconds (`0` = never).
pub(crate) const POWER_SAVING_PRESETS_SECONDS: &[u16] = &[0, 60, 120, 300, 600, 900, 1800];

/// All eight firmware wave directions in display order.
pub(crate) const WAVE_DIRECTIONS: [WaveDirection; 8] = [
    WaveDirection::Horizontal,
    WaveDirection::ReverseHorizontal,
    WaveDirection::Vertical,
    WaveDirection::ReverseVertical,
    WaveDirection::CenterOut,
    WaveDirection::CenterIn,
    WaveDirection::Outward,
    WaveDirection::Inward,
];

/// All four named firmware signature presets in display order.
pub(crate) const SIGNATURE_PRESETS: [Signature; 4] = [
    Signature::Pulsar,
    Signature::RemindsMeOf,
    Signature::Neon,
    Signature::Space,
];

/// Which lighting cluster(s) the editor is targeting.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum LightingZoneTarget {
    /// All clusters synchronized (`lighting.bar == None`), or the sole cluster.
    #[default]
    Both,
    /// Primary keys cluster edited independently (`lighting.bar == Some(_)`).
    Keys,
    /// Secondary cluster (such as a light bar) edited independently
    /// (`lighting.bar == Some(_)`).
    Bar,
}

impl LightingZoneTarget {
    /// Display order in the multi-zone selector.
    pub(crate) const ALL: [Self; 3] = [Self::Both, Self::Keys, Self::Bar];
}

/// Discriminant of [`LightingEffect`] used by the effect picker.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EffectKind {
    Fixed,
    Off,
    Breathing,
    Cycle,
    Wave,
    Ripple,
    Signature,
    OnDevice,
}

impl EffectKind {
    /// Classify a [`LightingEffect`] into its picker kind.
    #[must_use]
    pub(crate) const fn from_effect(effect: LightingEffect) -> Self {
        match effect {
            LightingEffect::Fixed => Self::Fixed,
            LightingEffect::Off => Self::Off,
            LightingEffect::Breathing { .. } => Self::Breathing,
            LightingEffect::Cycle { .. } => Self::Cycle,
            LightingEffect::Wave { .. } => Self::Wave,
            LightingEffect::Ripple { .. } => Self::Ripple,
            LightingEffect::Signature { .. } => Self::Signature,
            LightingEffect::OnDevice(_) => Self::OnDevice,
        }
    }
}

/// Capabilities of an independent secondary lighting zone (such as a light bar
/// or logo cluster).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SecondaryZoneCapabilities {
    /// Effects advertised for the secondary cluster.
    pub(crate) effects: &'static [EffectKind],
}

/// Firmware lighting controls available for a device in the Lighting panel.
///
/// Constructed by [`super::AppState::lighting_effects_capabilities`], the
/// single owner of lighting-panel capability decisions. The panel and its state
/// transitions read only this descriptor and never inspect USB product IDs.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct LightingEffectsCapabilities {
    /// Effects advertised for the primary cluster (keys / sole cluster).
    pub(crate) primary_effects: &'static [EffectKind],
    /// Independent secondary cluster, when the device exposes more than one.
    pub(crate) secondary_zone: Option<SecondaryZoneCapabilities>,
    /// Whether multi-cluster on-device stored effect slots (`0x0C`) are offered
    /// when clusters are synchronized.
    pub(crate) on_device_slots: bool,
    /// Whether the persistent boot-up animation (`0x8071 fn3`) section shows.
    pub(crate) startup_animation: bool,
    /// Whether host-managed idle/off power-saving timers show.
    pub(crate) power_saving: bool,
}

impl LightingEffectsCapabilities {
    const ALL_PRIMARY_EFFECTS: &'static [EffectKind] = &[
        EffectKind::Fixed,
        EffectKind::Off,
        EffectKind::Breathing,
        EffectKind::Cycle,
        EffectKind::Wave,
        EffectKind::Ripple,
        EffectKind::Signature,
    ];

    const BAR_EFFECTS: &'static [EffectKind] = &[
        EffectKind::Fixed,
        EffectKind::Off,
        EffectKind::Breathing,
        EffectKind::Cycle,
        EffectKind::Wave,
        EffectKind::Signature,
    ];

    /// Capability profile for the wired G512 X 75 (`046d:c35f`): dual cluster
    /// (keys + 33-LED light bar), full `0x8071` effect set, onboard slots, boot
    /// animation, and host-managed idle/off timers.
    pub(crate) const G512_X_75: Self = Self {
        primary_effects: Self::ALL_PRIMARY_EFFECTS,
        secondary_zone: Some(SecondaryZoneCapabilities {
            effects: Self::BAR_EFFECTS,
        }),
        on_device_slots: true,
        startup_animation: true,
        power_saving: true,
    };

    /// Whether the device exposes an independent secondary lighting zone.
    #[must_use]
    pub(crate) const fn has_multiple_zones(&self) -> bool {
        self.secondary_zone.is_some()
    }

    /// Effects legal for `target` under these capabilities.
    ///
    /// On-device stored effects play across all clusters and are offered only
    /// in synchronized (`Both`) mode when [`Self::on_device_slots`] is set.
    #[must_use]
    pub(crate) fn available_effects(&self, target: LightingZoneTarget) -> Vec<EffectKind> {
        match target {
            LightingZoneTarget::Both => {
                let mut effects: Vec<EffectKind> = self
                    .primary_effects
                    .iter()
                    .copied()
                    .filter(|&kind| kind != EffectKind::OnDevice)
                    .collect();
                if self.on_device_slots {
                    effects.push(EffectKind::OnDevice);
                }
                effects
            }
            LightingZoneTarget::Keys => self
                .primary_effects
                .iter()
                .copied()
                .filter(|&kind| kind != EffectKind::OnDevice)
                .collect(),
            LightingZoneTarget::Bar => self
                .secondary_zone
                .map_or(&[][..], |zone| zone.effects)
                .iter()
                .copied()
                .filter(|&kind| kind != EffectKind::OnDevice)
                .collect(),
        }
    }

    /// Whether `kind` is legal for `target` under these capabilities.
    #[must_use]
    pub(crate) fn allows_effect(&self, target: LightingZoneTarget, kind: EffectKind) -> bool {
        self.available_effects(target).contains(&kind)
    }

    /// Reconcile the UI's remembered zone target against both these
    /// capabilities and the persisted `Lighting` config. Single-zone devices
    /// always target `Both`.
    #[must_use]
    pub(crate) const fn effective_zone(
        &self,
        lighting: &Lighting,
        preferred: LightingZoneTarget,
    ) -> LightingZoneTarget {
        if !self.has_multiple_zones() {
            return LightingZoneTarget::Both;
        }
        active_zone_target(lighting, preferred)
    }
}

/// Clamp a period in milliseconds into the UI's `[PERIOD_MIN_MS, PERIOD_MAX_MS]`
/// range.
#[must_use]
pub(crate) const fn clamp_period_ms(ms: u16) -> NonZeroU16 {
    let clamped = if ms < PERIOD_MIN_MS {
        PERIOD_MIN_MS
    } else if ms > PERIOD_MAX_MS {
        PERIOD_MAX_MS
    } else {
        ms
    };
    match NonZeroU16::new(clamped) {
        Some(value) => value,
        None => NonZeroU16::MIN,
    }
}

/// Clamp a ripple step interval into [`RIPPLE_RATE_MIN_MS`]..=[`RIPPLE_RATE_MAX_MS`].
#[must_use]
pub(crate) fn clamp_ripple_rate(ms: u8) -> RippleRate {
    let clamped = ms.clamp(RIPPLE_RATE_MIN_MS, RIPPLE_RATE_MAX_MS);
    RippleRate::try_new(clamped).unwrap_or_else(|_| {
        // Fallback cannot fail: RIPPLE_RATE_DEFAULT_MS (20) is inside 2..=200.
        RippleRate::try_new(RIPPLE_RATE_DEFAULT_MS).unwrap_or_else(|_| unreachable!())
    })
}

/// Clamp a zero-based on-device slot index into `0..=7`.
#[must_use]
pub(crate) fn clamp_effect_slot(slot: u8) -> EffectSlot {
    let clamped = slot.min(ON_DEVICE_SLOT_MAX);
    EffectSlot::try_new(clamped)
        .unwrap_or_else(|_| EffectSlot::try_new(0).unwrap_or_else(|_| unreachable!()))
}

/// Clamp brightness percentage into `0..=100`.
#[must_use]
pub(crate) const fn clamp_brightness(pct: u8) -> u8 {
    if pct > 100 { 100 } else { pct }
}

/// Convert raw ripple saturation (`0..=255`) to a rounded percentage (`0..=100`).
#[must_use]
pub(crate) fn saturation_to_percent(raw: u8) -> u8 {
    let pct = (u16::from(raw) * 100 + 127) / 255;
    u8::try_from(pct).unwrap_or(100)
}

/// Convert a saturation percentage (`0..=100`, clamped) to raw `0..=255`.
#[must_use]
pub(crate) fn percent_to_saturation(pct: u8) -> u8 {
    let raw = (u16::from(pct.min(100)) * 255 + 50) / 100;
    u8::try_from(raw).unwrap_or(255)
}

/// Sorted power-saving duration options in seconds, always containing
/// `current_seconds` even when hand-edited to a non-preset value in TOML.
#[must_use]
pub(crate) fn power_saving_options(current_seconds: u16) -> Vec<u16> {
    let mut options = POWER_SAVING_PRESETS_SECONDS.to_vec();
    if !options.contains(&current_seconds) {
        options.push(current_seconds);
        options.sort_unstable();
    }
    options
}

/// Resolve the active effect for `target`.
#[must_use]
pub(crate) fn effect_for(lighting: &Lighting, target: LightingZoneTarget) -> LightingEffect {
    match target {
        LightingZoneTarget::Both | LightingZoneTarget::Keys => lighting.effect,
        LightingZoneTarget::Bar => lighting.bar.map_or(lighting.effect, |bar| bar.effect),
    }
}

/// Resolve the active base color for `target`.
#[must_use]
pub(crate) fn color_for(lighting: &Lighting, target: LightingZoneTarget) -> Rgb {
    match target {
        LightingZoneTarget::Both | LightingZoneTarget::Keys => lighting.color,
        LightingZoneTarget::Bar => lighting
            .bar
            .and_then(|bar| bar.color)
            .unwrap_or(lighting.color),
    }
}

/// Effective startup animation shown by the UI, falling back to firmware
/// defaults when `lighting.startup` is omitted.
#[must_use]
pub(crate) fn effective_startup(lighting: &Lighting) -> StartupAnimation {
    lighting.startup.unwrap_or_default()
}

/// Effective power-saving timeouts shown by the UI, falling back to disabled
/// (`0` / `0`) when `lighting.power_saving` is omitted.
#[must_use]
pub(crate) fn effective_power_saving(lighting: &Lighting) -> PowerSaving {
    lighting.power_saving.unwrap_or(PowerSaving {
        idle_seconds: 0,
        off_seconds: 0,
    })
}

/// Reconcile the UI's remembered zone target against the persisted `Lighting`
/// config. When the config is synced (`bar.is_none()`), the target is always
/// `Both`; when split (`bar.is_some()`), a previous `Keys`/`Bar` selection is
/// kept and `Both` defaults to `Keys`.
#[must_use]
pub(crate) const fn active_zone_target(
    lighting: &Lighting,
    preferred: LightingZoneTarget,
) -> LightingZoneTarget {
    if lighting.bar.is_none() {
        LightingZoneTarget::Both
    } else {
        match preferred {
            LightingZoneTarget::Bar => LightingZoneTarget::Bar,
            LightingZoneTarget::Both | LightingZoneTarget::Keys => LightingZoneTarget::Keys,
        }
    }
}

/// Switch between synchronized (`Both`) and independent (`Keys` / `Bar`) mode.
#[must_use]
pub(crate) fn set_zone_mode(
    lighting: &Lighting,
    caps: &LightingEffectsCapabilities,
    target: LightingZoneTarget,
) -> Lighting {
    let mut next = lighting.clone();
    if !caps.has_multiple_zones() {
        next.bar = None;
        return next;
    }
    match target {
        LightingZoneTarget::Both => {
            next.bar = None;
        }
        LightingZoneTarget::Keys | LightingZoneTarget::Bar => {
            if next.bar.is_none() {
                if matches!(next.effect, LightingEffect::OnDevice(_)) {
                    next.effect = LightingEffect::Fixed;
                }
                let primary_kind = EffectKind::from_effect(next.effect);
                let bar_effect = if caps.allows_effect(LightingZoneTarget::Bar, primary_kind) {
                    next.effect
                } else {
                    LightingEffect::Fixed
                };
                next.bar = Some(LightingZone {
                    color: Some(next.color),
                    effect: bar_effect,
                });
            }
        }
    }
    next
}

/// Select `kind` for `target`, enforcing `caps` and preserving compatible
/// parameters (such as period or saturation) across switches.
#[must_use]
pub(crate) fn select_effect(
    lighting: &Lighting,
    caps: &LightingEffectsCapabilities,
    target: LightingZoneTarget,
    kind: EffectKind,
) -> Lighting {
    if !caps.allows_effect(target, kind) {
        return lighting.clone();
    }
    let mut next = match target {
        LightingZoneTarget::Both => {
            let mut synced = lighting.clone();
            synced.bar = None;
            synced
        }
        LightingZoneTarget::Keys | LightingZoneTarget::Bar => set_zone_mode(lighting, caps, target),
    };

    let current = effect_for(&next, target);
    let period_ms = effect_period(current).unwrap_or_else(|| clamp_period_ms(PERIOD_DEFAULT_MS));
    let saturated = effect_saturated(current).unwrap_or(true);

    let updated = match kind {
        EffectKind::Fixed => LightingEffect::Fixed,
        EffectKind::Off => LightingEffect::Off,
        EffectKind::Breathing => LightingEffect::Breathing { period_ms },
        EffectKind::Cycle => LightingEffect::Cycle {
            period_ms,
            saturated,
        },
        EffectKind::Wave => {
            let direction = match current {
                LightingEffect::Wave { direction, .. } => direction,
                _ => WaveDirection::Horizontal,
            };
            LightingEffect::Wave {
                period_ms,
                saturated,
                direction,
            }
        }
        EffectKind::Ripple => match current {
            LightingEffect::Ripple {
                rate_ms,
                saturation,
            } => LightingEffect::Ripple {
                rate_ms,
                saturation,
            },
            _ => LightingEffect::Ripple {
                rate_ms: Some(clamp_ripple_rate(RIPPLE_RATE_DEFAULT_MS)),
                saturation: 255,
            },
        },
        EffectKind::Signature => match current {
            LightingEffect::Signature {
                preset,
                color1,
                color2,
                period_ms,
            } => LightingEffect::Signature {
                preset,
                color1,
                color2,
                period_ms,
            },
            _ => LightingEffect::Signature {
                preset: Signature::Pulsar,
                color1: None,
                color2: None,
                period_ms,
            },
        },
        EffectKind::OnDevice => {
            let slot = match current {
                LightingEffect::OnDevice(slot) => slot,
                _ => clamp_effect_slot(0),
            };
            LightingEffect::OnDevice(slot)
        }
    };

    write_effect(&mut next, target, updated);
    next.enabled = true;
    next
}

/// Set the base color for `target` and ensure lighting is enabled.
#[must_use]
pub(crate) fn set_zone_color(
    lighting: &Lighting,
    caps: &LightingEffectsCapabilities,
    target: LightingZoneTarget,
    color: Rgb,
) -> Lighting {
    let mut next = if target == LightingZoneTarget::Bar {
        set_zone_mode(lighting, caps, target)
    } else {
        lighting.clone()
    };
    next.enabled = true;
    match target {
        LightingZoneTarget::Both | LightingZoneTarget::Keys => next.color = color,
        LightingZoneTarget::Bar => {
            if let Some(bar) = next.bar.as_mut() {
                bar.color = Some(color);
            }
        }
    }
    next
}

/// Set master brightness / intensity (`0..=100`, clamped) and ensure lighting
/// is enabled.
#[must_use]
pub(crate) fn set_brightness(lighting: &Lighting, pct: u8) -> Lighting {
    let mut next = lighting.clone();
    next.enabled = true;
    next.brightness = clamp_brightness(pct);
    next
}

/// Update `period_ms` (clamped) on the active periodic effect in `target`.
#[must_use]
pub(crate) fn set_period_ms(lighting: &Lighting, target: LightingZoneTarget, ms: u16) -> Lighting {
    let period_ms = clamp_period_ms(ms);
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Breathing { .. } => LightingEffect::Breathing { period_ms },
        LightingEffect::Cycle { saturated, .. } => LightingEffect::Cycle {
            period_ms,
            saturated,
        },
        LightingEffect::Wave {
            saturated,
            direction,
            ..
        } => LightingEffect::Wave {
            period_ms,
            saturated,
            direction,
        },
        LightingEffect::Signature {
            preset,
            color1,
            color2,
            ..
        } => LightingEffect::Signature {
            preset,
            color1,
            color2,
            period_ms,
        },
        other => other,
    })
}

/// Toggle full color saturation on `Cycle` or `Wave` in `target`.
#[must_use]
pub(crate) fn set_saturated(
    lighting: &Lighting,
    target: LightingZoneTarget,
    saturated: bool,
) -> Lighting {
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Cycle { period_ms, .. } => LightingEffect::Cycle {
            period_ms,
            saturated,
        },
        LightingEffect::Wave {
            period_ms,
            direction,
            ..
        } => LightingEffect::Wave {
            period_ms,
            saturated,
            direction,
        },
        other => other,
    })
}

/// Update the direction of a `Wave` effect in `target`.
#[must_use]
pub(crate) fn set_wave_direction(
    lighting: &Lighting,
    target: LightingZoneTarget,
    direction: WaveDirection,
) -> Lighting {
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Wave {
            period_ms,
            saturated,
            ..
        } => LightingEffect::Wave {
            period_ms,
            saturated,
            direction,
        },
        other => other,
    })
}

/// Update the step interval (clamped to `2..=200` ms) of a `Ripple` effect.
#[must_use]
pub(crate) fn set_ripple_rate(
    lighting: &Lighting,
    target: LightingZoneTarget,
    rate_ms: u8,
) -> Lighting {
    let rate = clamp_ripple_rate(rate_ms);
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Ripple { saturation, .. } => LightingEffect::Ripple {
            rate_ms: Some(rate),
            saturation,
        },
        other => other,
    })
}

/// Update ripple saturation from a `0..=100` percentage.
#[must_use]
pub(crate) fn set_ripple_saturation_percent(
    lighting: &Lighting,
    target: LightingZoneTarget,
    pct: u8,
) -> Lighting {
    let saturation = percent_to_saturation(pct);
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Ripple { rate_ms, .. } => LightingEffect::Ripple {
            rate_ms,
            saturation,
        },
        other => other,
    })
}

/// Choose a new [`Signature`] preset and clear custom palette overrides so the
/// preset's default colors take effect.
#[must_use]
pub(crate) fn set_signature_preset(
    lighting: &Lighting,
    target: LightingZoneTarget,
    preset: Signature,
) -> Lighting {
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Signature { period_ms, .. } => LightingEffect::Signature {
            preset,
            color1: None,
            color2: None,
            period_ms,
        },
        other => other,
    })
}

/// Override the primary color of a `Signature` effect in `target`.
#[must_use]
pub(crate) fn set_signature_color1(
    lighting: &Lighting,
    target: LightingZoneTarget,
    color: Rgb,
) -> Lighting {
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Signature {
            preset,
            color2,
            period_ms,
            ..
        } => LightingEffect::Signature {
            preset,
            color1: Some(color),
            color2,
            period_ms,
        },
        other => other,
    })
}

/// Override the secondary color of a `Signature` effect in `target`.
#[must_use]
pub(crate) fn set_signature_color2(
    lighting: &Lighting,
    target: LightingZoneTarget,
    color: Rgb,
) -> Lighting {
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Signature {
            preset,
            color1,
            period_ms,
            ..
        } => LightingEffect::Signature {
            preset,
            color1,
            color2: Some(color),
            period_ms,
        },
        other => other,
    })
}

/// Clear custom color overrides on a `Signature` effect, restoring its preset
/// defaults.
#[must_use]
pub(crate) fn reset_signature_colors(lighting: &Lighting, target: LightingZoneTarget) -> Lighting {
    map_target_effect(lighting, target, |effect| match effect {
        LightingEffect::Signature {
            preset, period_ms, ..
        } => LightingEffect::Signature {
            preset,
            color1: None,
            color2: None,
            period_ms,
        },
        other => other,
    })
}

/// Select an on-device stored effect slot (`0..=7`, clamped), synchronizing
/// clusters as required by firmware.
#[must_use]
pub(crate) fn set_on_device_slot(lighting: &Lighting, slot: u8) -> Lighting {
    let mut next = lighting.clone();
    next.bar = None;
    next.effect = LightingEffect::OnDevice(clamp_effect_slot(slot));
    next.enabled = true;
    next
}

/// Enable or disable the persistent boot animation, initializing colors from
/// factory defaults when `startup` was previously unmanaged.
#[must_use]
pub(crate) fn set_startup_enabled(lighting: &Lighting, enabled: bool) -> Lighting {
    let mut next = lighting.clone();
    let mut startup = effective_startup(lighting);
    startup.enabled = enabled;
    next.startup = Some(startup);
    next
}

/// Set the boot animation's primary color.
#[must_use]
pub(crate) fn set_startup_color1(lighting: &Lighting, color: Rgb) -> Lighting {
    let mut next = lighting.clone();
    let mut startup = effective_startup(lighting);
    startup.color1 = color;
    next.startup = Some(startup);
    next
}

/// Set the boot animation's secondary color.
#[must_use]
pub(crate) fn set_startup_color2(lighting: &Lighting, color: Rgb) -> Lighting {
    let mut next = lighting.clone();
    let mut startup = effective_startup(lighting);
    startup.color2 = color;
    next.startup = Some(startup);
    next
}

/// Set the power-saving inactivity timeout in seconds (`0` disables idle and
/// the subsequent off countdown).
#[must_use]
pub(crate) fn set_power_saving_idle(lighting: &Lighting, seconds: u16) -> Lighting {
    let mut next = lighting.clone();
    let mut power = effective_power_saving(lighting);
    power.idle_seconds = seconds;
    next.power_saving = Some(power);
    next
}

/// Set the power-saving off countdown after idle, in seconds (`0` disables
/// turning off).
#[must_use]
pub(crate) fn set_power_saving_off(lighting: &Lighting, seconds: u16) -> Lighting {
    let mut next = lighting.clone();
    let mut power = effective_power_saving(lighting);
    power.off_seconds = seconds;
    next.power_saving = Some(power);
    next
}

fn map_target_effect(
    lighting: &Lighting,
    target: LightingZoneTarget,
    f: impl FnOnce(LightingEffect) -> LightingEffect,
) -> Lighting {
    let mut next = lighting.clone();
    let current = effect_for(&next, target);
    let updated = f(current);
    if updated == current {
        return next;
    }
    write_effect(&mut next, target, updated);
    next.enabled = true;
    next
}

fn write_effect(lighting: &mut Lighting, target: LightingZoneTarget, effect: LightingEffect) {
    match target {
        LightingZoneTarget::Both | LightingZoneTarget::Keys => lighting.effect = effect,
        LightingZoneTarget::Bar => {
            if let Some(bar) = lighting.bar.as_mut() {
                bar.effect = effect;
            }
        }
    }
}

const fn effect_period(effect: LightingEffect) -> Option<NonZeroU16> {
    match effect {
        LightingEffect::Breathing { period_ms }
        | LightingEffect::Cycle { period_ms, .. }
        | LightingEffect::Wave { period_ms, .. }
        | LightingEffect::Signature { period_ms, .. } => Some(period_ms),
        LightingEffect::Fixed
        | LightingEffect::Off
        | LightingEffect::Ripple { .. }
        | LightingEffect::OnDevice(_) => None,
    }
}

const fn effect_saturated(effect: LightingEffect) -> Option<bool> {
    match effect {
        LightingEffect::Cycle { saturated, .. } | LightingEffect::Wave { saturated, .. } => {
            Some(saturated)
        }
        LightingEffect::Fixed
        | LightingEffect::Off
        | LightingEffect::Breathing { .. }
        | LightingEffect::Ripple { .. }
        | LightingEffect::Signature { .. }
        | LightingEffect::OnDevice(_) => None,
    }
}
