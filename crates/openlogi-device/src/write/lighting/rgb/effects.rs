//! Generic HID++ `RgbEffects` (`0x8071`) cluster discovery, effect resolution,
//! parameter encoding, boot-animation updates, and onboard slot enumeration.
//!
//! Effect selection is driven purely by what the device advertises per cluster
//! via `getInfo` (`fn0`) — no USB product-ID checks live here. Cluster roles
//! come from `getInfo` cluster metadata (`location`), falling back to cluster
//! `0` as primary when the firmware does not distinguish clusters by location.

use hidpp::{
    feature::rgb_effects::{
        CLUSTER_EFFECT_PARAM_COUNT, PowerModeTarget, RgbEffectsFeature, RgbNvCapabilities,
        RgbNvConfig, RgbPersistence, SlotInfoType, types::ALL_CLUSTERS,
    },
    protocol::v20::{ErrorType, Hidpp20Error},
};
use openlogi_core::{
    color::Rgb,
    config::{
        Lighting,
        lighting::{LightingEffect, StartupAnimation},
    },
};

use super::super::FRAME_GAP;
use super::{
    STATIC_RGB, WriteError, WriteScope, classify, device, find_effect, find_preferred_effect,
    open_feature,
};
use crate::{DeviceRoute, backend::HidBackend, write::with_route};

/// Effect ID for turning a cluster off (`0x0000`).
pub(super) const OFF: u16 = 0x00;
/// Effect ID for an onboard stored multi-cluster effect (`0x000C`).
pub(super) const STORED: u16 = 0x0c;

const LEGACY_CYCLE: u16 = 0x03;
const LEGACY_WAVE: u16 = 0x04;
const LEGACY_RIPPLE: u16 = 0x0b;
const SIGNATURE: u16 = 0x18;

/// Standard `0x8071` `locationEffect` value identifying the primary cluster
/// (main keys on a keyboard).
const LOCATION_PRIMARY: u16 = 0x0001;

pub(super) fn rgb(color: Rgb) -> [u8; 3] {
    let (r, g, b) = color.components();
    [r, g, b]
}

/// Role of an `0x8071` LED cluster inferred from `getInfo` (`fn0`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ClusterRole {
    /// Primary lighting cluster (keys on a keyboard, or the sole cluster).
    Primary,
    /// Secondary lighting cluster (for example a light bar, logo, or strip).
    Secondary,
}

/// One `0x8071` cluster reported by `get_cluster_info` (`fn0`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct DiscoveredCluster {
    pub(super) index: u8,
    pub(super) location: u16,
    pub(super) effects_number: u8,
    pub(super) role: ClusterRole,
}

/// One resolved `setRgbClusterEffect` write ready to send.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Effect {
    pub(super) cluster: u8,
    pub(super) index: u8,
    id: u16,
    program: LightingEffect,
    color: Rgb,
}

impl Effect {
    /// The `setRgbClusterEffect` persistence byte. Legacy wave (`0x04`) reads
    /// it as part of its layout: on a wired G815 only `0` makes the wave
    /// travel, `VOLATILE` turns it into a uniform colour cycle.
    pub(super) fn persistence(self) -> RgbPersistence {
        if self.id == LEGACY_WAVE {
            RgbPersistence::empty()
        } else {
            RgbPersistence::VOLATILE
        }
    }

    /// Encode the 10-byte parameter payload for `setRgbClusterEffect` (`fn1`).
    pub(super) fn params(self, brightness: u8) -> [u8; CLUSTER_EFFECT_PARAM_COUNT] {
        let [r, g, b] = rgb(self.color);
        match self.program {
            LightingEffect::Fixed => {
                let [r, g, b] = rgb(self.color.at_brightness(brightness));
                [r, g, b, 2, 0, 0, 0, 0, 0, 0]
            }
            LightingEffect::Off => [0; CLUSTER_EFFECT_PARAM_COUNT],
            LightingEffect::Breathing { period_ms } => {
                let [hi, lo] = period_ms.get().to_be_bytes();
                [r, g, b, hi, lo, 0, brightness, 0, 0, 0]
            }
            LightingEffect::Cycle {
                period_ms,
                saturated,
            }
            | LightingEffect::Wave {
                period_ms,
                saturated,
                ..
            } => {
                let [hi, lo] = period_ms.get().to_be_bytes();
                if self.id == LEGACY_CYCLE {
                    // Solaar LEDEffects 0x03. Unverified on hardware.
                    return [0, 0, 0, 0, 0, hi, lo, brightness, 0, 0];
                }
                let direction = if let LightingEffect::Wave { direction, .. } = self.program {
                    direction as u8
                } else {
                    0
                };
                if self.id == LEGACY_WAVE {
                    // Measured on a wired G815. Bytes 8 and 9 must be 1 and
                    // the persistence byte 0 (see `persistence`), otherwise all
                    // keys change colour at once. Only direction 1 was observed.
                    return [0, 0, 0, 0, hi, lo, brightness, direction, 1, 1];
                }
                [
                    0,
                    // Firmware reads a 0-255 saturation scale here, as for
                    // ripple; the old 0/1 flag from earlier captures shows white.
                    if saturated { 255 } else { 0 },
                    0,
                    0,
                    0,
                    0,
                    hi,
                    lo,
                    brightness,
                    direction,
                ]
            }
            LightingEffect::Ripple {
                rate_ms,
                saturation,
            } => {
                let [r, g, b] = rgb(self.color.at_brightness(brightness));
                let rate =
                    rate_ms.map_or(20, openlogi_core::config::lighting::RippleRate::into_inner);
                if self.id == LEGACY_RIPPLE {
                    // Solaar LEDEffects gives 0x0b and 0x17 the same 2..=200
                    // range and default 20. Use the step interval directly as
                    // the big-endian period. Units and layout unverified on hardware.
                    let [hi, lo] = u16::from(rate).to_be_bytes();
                    return [r, g, b, 0, hi, lo, 0, 0, 0, 0];
                }
                [r, g, b, saturation, 1, 0, 0, rate, 0, 0]
            }
            LightingEffect::Signature {
                preset,
                color1,
                color2,
                period_ms,
            } => {
                let (first, second) = preset.colors();
                let [r, g, b] = rgb(color1.unwrap_or(first));
                let [red, green, blue] = rgb(color2.unwrap_or(second));
                let [hi, lo] = period_ms.get().to_be_bytes();
                [r, g, b, red, green, blue, hi, lo, brightness, preset as u8]
            }
            LightingEffect::OnDevice(slot) => [slot.into_inner(), 0, 0, 0, 0, 0, 0x20, 0x64, 0, 0],
        }
    }
}

fn program_ids(program: LightingEffect) -> (u16, Option<u16>) {
    match program {
        LightingEffect::Off => (OFF, None),
        LightingEffect::Fixed => (STATIC_RGB, None),
        LightingEffect::Breathing { .. } => (0x0a, None),
        LightingEffect::Cycle { .. } => (0x15, Some(LEGACY_CYCLE)),
        LightingEffect::Wave { .. } => (0x16, Some(LEGACY_WAVE)),
        LightingEffect::Ripple { .. } => (0x17, Some(LEGACY_RIPPLE)),
        LightingEffect::Signature { .. } => (SIGNATURE, None),
        LightingEffect::OnDevice(_) => (STORED, None),
    }
}

/// Discovered `0x8071` effects and cluster layout ready to draw under software
/// control.
#[derive(Clone, Debug)]
pub(super) struct EffectPlan {
    effects: Vec<Effect>,
    clusters: Vec<DiscoveredCluster>,
}

impl EffectPlan {
    /// Discover clusters via `fn0` and resolve `lighting` purely against the
    /// effects the device advertises. Performs only reads so an unsupported
    /// configuration fails before claiming software control.
    pub(super) async fn resolve(
        feature: &RgbEffectsFeature,
        lighting: &Lighting,
        scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
    ) -> Result<Self, WriteError> {
        use LightingEffect::{Fixed, Off, OnDevice, Ripple};

        let device_info = scope
            .read(async { feature.get_device_info().await.map_err(classify) })
            .await?;
        let clusters = discover_clusters(feature, device_info.cluster_count, scope).await?;
        if clusters.is_empty() {
            return Err(WriteError::LightUnsupported {
                control: "device reports no RGB clusters".into(),
            });
        }

        let program = if lighting.enabled && lighting.brightness > 0 {
            lighting.effect
        } else {
            Off
        };

        validate(lighting, &clusters)?;

        let mut effects = Vec::new();
        // Stored effects live in the multi-cluster (`0xFF`) list. A signature
        // shared by every cluster goes there too when the device advertises
        // it: written per cluster, the G512 X 75 animates only about half of
        // its keys. All other programs are written per cluster with each
        // cluster's discovered index: writing cycle or wave to `0xFF`
        // produces a static white keyboard on verified hardware.
        let shared = shared_signature_index(
            feature,
            lighting,
            program,
            device_info.multicluster_effect_count,
            scope,
        )
        .await?;
        if let Some(index) = shared {
            effects.push(Effect {
                cluster: ALL_CLUSTERS,
                index,
                id: SIGNATURE,
                program,
                color: lighting.color,
            });
        } else if lighting.bar.is_none() && matches!(program, OnDevice(_)) {
            let index = find_effect(
                feature,
                ALL_CLUSTERS,
                device_info.multicluster_effect_count,
                STORED,
                scope,
            )
            .await?
            .ok_or_else(|| WriteError::LightUnsupported {
                control: format!("effect {STORED:#04x} on cluster {ALL_CLUSTERS:#04x}"),
            })?;
            effects.push(Effect {
                cluster: ALL_CLUSTERS,
                index,
                id: STORED,
                program,
                color: lighting.color,
            });
        } else {
            let secondary_color = lighting
                .bar
                .and_then(|bar| bar.color)
                .unwrap_or(lighting.color);
            for &cluster in &clusters {
                let (desired, color, fallback_fixed) = match cluster.role {
                    ClusterRole::Primary => (program, lighting.color, false),
                    ClusterRole::Secondary => {
                        if !lighting.enabled
                            || lighting.brightness == 0
                            || (program == Off && lighting.bar.is_none())
                        {
                            (Off, secondary_color, false)
                        } else if let Some(bar) = lighting.bar {
                            (bar.effect, secondary_color, false)
                        } else if matches!(program, Ripple { .. }) {
                            // Ripple is keys-only; a synced ripple leaves
                            // secondary clusters (e.g. light bar) solid.
                            (Fixed, lighting.color, false)
                        } else {
                            // Synced: play the primary program on secondary
                            // clusters that advertise it, falling back to a
                            // solid base when a secondary cluster (such as a
                            // single-LED logo) lacks the animation.
                            (program, lighting.color, !matches!(program, Fixed | Off))
                        }
                    }
                };
                effects.push(
                    resolve_cluster_effect(feature, cluster, desired, color, fallback_fixed, scope)
                        .await?,
                );
            }
        }
        Ok(Self { effects, clusters })
    }

    /// Write every resolved effect volatilely at full power.
    pub(super) async fn draw(
        &self,
        feature: &RgbEffectsFeature,
        brightness: u8,
        scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
    ) -> Result<(), WriteError> {
        for (position, effect) in self.effects.iter().enumerate() {
            scope.check()?;
            feature
                .set_rgb_cluster_effect(
                    effect.cluster,
                    effect.index,
                    effect.params(brightness),
                    effect.persistence(),
                    PowerModeTarget::FullPower,
                )
                .await
                .map_err(classify)?;
            if position + 1 < self.effects.len() {
                tokio::time::sleep(FRAME_GAP).await;
            }
        }
        scope.check()
    }

    /// Resolve the `Off` (`0x0000`) effect index for every discovered cluster.
    pub(super) async fn resolve_off(
        &self,
        feature: &RgbEffectsFeature,
        scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
    ) -> Result<Vec<(u8, u8)>, WriteError> {
        let mut off = Vec::with_capacity(self.clusters.len());
        for &cluster in &self.clusters {
            let index = find_effect(feature, cluster.index, cluster.effects_number, OFF, scope)
                .await?
                .ok_or_else(|| WriteError::LightUnsupported {
                    control: format!("effect {OFF:#04x} on cluster {:#04x}", cluster.index),
                })?;
            off.push((cluster.index, index));
        }
        Ok(off)
    }
}

async fn resolve_cluster_effect(
    feature: &RgbEffectsFeature,
    cluster: DiscoveredCluster,
    desired: LightingEffect,
    color: Rgb,
    fallback_fixed: bool,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<Effect, WriteError> {
    let selected = |program, index, id| Effect {
        cluster: cluster.index,
        index,
        id,
        program,
        color,
    };
    let (id, legacy) = program_ids(desired);
    if let Some((index, resolved)) = find_preferred_effect(
        feature,
        cluster.index,
        cluster.effects_number,
        id,
        legacy,
        scope,
    )
    .await?
    {
        return Ok(selected(desired, index, resolved));
    }
    if fallback_fixed
        && let Some(index) = find_effect(
            feature,
            cluster.index,
            cluster.effects_number,
            STATIC_RGB,
            scope,
        )
        .await?
    {
        return Ok(selected(LightingEffect::Fixed, index, STATIC_RGB));
    }
    Err(WriteError::LightUnsupported {
        control: format!("effect {id:#04x} on cluster {:#04x}", cluster.index),
    })
}

async fn discover_clusters(
    feature: &RgbEffectsFeature,
    cluster_count: u8,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<Vec<DiscoveredCluster>, WriteError> {
    let mut raw = Vec::with_capacity(usize::from(cluster_count));
    for cluster in 0..cluster_count {
        let info = scope
            .read(async { feature.get_cluster_info(cluster).await.map_err(classify) })
            .await?;
        raw.push(info);
    }
    Ok(assign_cluster_roles(&raw))
}

/// Assign primary vs secondary roles from `0x8071` cluster metadata.
///
/// When a multi-cluster device uniquely tags one cluster with
/// [`LOCATION_PRIMARY`], that cluster is primary and the rest are secondary.
/// Otherwise (single cluster, identical locations, or device-specific codes),
/// cluster `0` is primary and later clusters are secondary.
pub(super) fn assign_cluster_roles(
    infos: &[hidpp::feature::rgb_effects::RgbClusterInfo],
) -> Vec<DiscoveredCluster> {
    let primary_cluster = if infos.len() <= 1 {
        infos.first().map(|info| info.cluster_index)
    } else {
        let primary_tagged: Vec<u8> = infos
            .iter()
            .filter(|info| info.location == LOCATION_PRIMARY)
            .map(|info| info.cluster_index)
            .collect();
        if primary_tagged.len() == 1 {
            Some(primary_tagged[0])
        } else {
            infos.first().map(|info| info.cluster_index)
        }
    };
    infos
        .iter()
        .map(|info| DiscoveredCluster {
            index: info.cluster_index,
            location: info.location,
            effects_number: info.effects_number,
            role: if Some(info.cluster_index) == primary_cluster {
                ClusterRole::Primary
            } else {
                ClusterRole::Secondary
            },
        })
        .collect()
}

/// Reject a configuration the device's clusters cannot play.
fn validate(lighting: &Lighting, clusters: &[DiscoveredCluster]) -> Result<(), WriteError> {
    use LightingEffect::OnDevice;
    if let Some(bar) = lighting.bar {
        if !clusters
            .iter()
            .any(|cluster| cluster.role == ClusterRole::Secondary)
        {
            return Err(WriteError::LightUnsupported {
                control: "device has no secondary lighting cluster".into(),
            });
        }
        if matches!(lighting.effect, OnDevice(_)) || matches!(bar.effect, OnDevice(_)) {
            return Err(WriteError::LightUnsupported {
                control: "stored effects require synced clusters".into(),
            });
        }
    }
    Ok(())
}

/// The multi-cluster index of a signature every cluster shares, if the device
/// advertises it there.
async fn shared_signature_index(
    feature: &RgbEffectsFeature,
    lighting: &Lighting,
    program: LightingEffect,
    multicluster_count: u8,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<Option<u8>, WriteError> {
    if !matches!(program, LightingEffect::Signature { .. })
        || lighting.bar.is_some_and(|bar| bar.effect != program)
    {
        return Ok(None);
    }
    find_effect(feature, ALL_CLUSTERS, multicluster_count, SIGNATURE, scope).await
}

/// Look up an effect ID on `cluster` (or `ALL_CLUSTERS` for multi-cluster
/// effects) via `getInfo` (`fn0`).
pub(super) async fn lookup(
    feature: &RgbEffectsFeature,
    cluster: u8,
    id: u16,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<u8, WriteError> {
    let count = if cluster == ALL_CLUSTERS {
        scope
            .read(async { feature.get_device_info().await.map_err(classify) })
            .await?
            .multicluster_effect_count
    } else {
        scope
            .read(async { feature.get_cluster_info(cluster).await.map_err(classify) })
            .await?
            .effects_number
    };
    find_effect(feature, cluster, count, id, scope)
        .await?
        .ok_or_else(|| WriteError::LightUnsupported {
            control: format!("effect {id:#04x} on cluster {cluster:#04x}"),
        })
}

/// The startup-animation write `animation` needs, if any.
///
/// Without a readable current value, writing blindly would wear the device's
/// non-volatile memory on every apply, so an unreadable value skips only the
/// startup animation instead of failing the whole lighting transaction.
pub(super) async fn startup_change(
    feature: &RgbEffectsFeature,
    animation: StartupAnimation,
    index: u8,
    scope: &WriteScope<impl Fn() -> bool, impl Fn() -> bool>,
) -> Result<Option<RgbNvConfig>, WriteError> {
    let read = scope
        .read(async {
            feature
                .get_nv_config(RgbNvCapabilities::BOOT_UP_EFFECT)
                .await
                .map_err(classify)
        })
        .await;
    match read {
        Ok(mut nv) if nv.capability == RgbNvCapabilities::BOOT_UP_EFFECT => {
            let current = nv;
            nv.state = if animation.enabled { 1 } else { 2 };
            nv.params[..3].copy_from_slice(&rgb(animation.color1));
            nv.params[3..].copy_from_slice(&rgb(animation.color2));
            Ok((nv != current).then_some(nv))
        }
        Ok(_) => {
            tracing::warn!(
                index,
                "startup animation read echoed another capability; skipping it"
            );
            Ok(None)
        }
        Err(error) => {
            // A cancelled, expired or vanished transaction still fails.
            scope.check()?;
            tracing::warn!(
                index,
                ?error,
                "could not read the startup animation; skipping it"
            );
            Ok(None)
        }
    }
}

/// One named onboard firmware effect discovered from `0x8071` (`0x0C` slots).
#[derive(Debug, PartialEq, Eq)]
pub struct StoredEffect {
    /// Zero-based program slot.
    pub slot: u8,
    /// Raw UUID in page order.
    pub uuid: [u8; 16],
    /// UTF-8 name from the three available name pages.
    pub name: String,
}

/// Enumerate the named synchronized onboard programs of any `0x8071` device in
/// slot order.
pub async fn stored_effects(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<Vec<StoredEffect>, WriteError> {
    with_route(backend, route, |channel| async move {
        let mut dev = device(&channel, route.device_index()).await?;
        let feature = open_feature::<RgbEffectsFeature>(&mut dev).await?;
        slots(&feature).await
    })
    .await
}

/// Enumerate onboard `0x0C` effect slots on an open `0x8071` feature.
pub(super) async fn slots(feature: &RgbEffectsFeature) -> Result<Vec<StoredEffect>, WriteError> {
    use SlotInfoType::{
        EffectName0To10, EffectName11To21, EffectName21To31, Uuid0To10, Uuid11To16,
    };
    let scope = WriteScope::new(|| false, || true);
    let index = lookup(feature, ALL_CLUSTERS, STORED, &scope).await?;
    let mut result = Vec::new();
    for slot in 0..8 {
        let page = async |kind| {
            let data = feature
                .get_onboard_effect_info(ALL_CLUSTERS, index, slot, kind)
                .await?;
            // The raw wrapper starts at byte 3. Slot and page occupy
            // bytes 3 and 4, leaving eleven bytes from offset 5.
            Ok::<_, Hidpp20Error>(data[2..].to_vec())
        };
        let mut uuid = [0; 16];
        match page(Uuid0To10).await {
            Ok(data) => uuid[..11].copy_from_slice(&data),
            Err(Hidpp20Error::Feature(ErrorType::InvalidArgument | ErrorType::OutOfRange)) => break,
            Err(error) => return Err(classify(error)),
        }
        uuid[11..].copy_from_slice(&page(Uuid11To16).await.map_err(classify)?[..5]);
        if uuid == [0; 16] {
            break;
        }
        let mut name = Vec::new();
        for kind in [EffectName0To10, EffectName11To21, EffectName21To31] {
            name.extend(page(kind).await.map_err(classify)?);
        }
        let text = name.split(|&v| v == 0).next().unwrap_or_default();
        result.push(StoredEffect {
            slot,
            uuid,
            name: String::from_utf8_lossy(text).into_owned(),
        });
    }
    Ok(result)
}
