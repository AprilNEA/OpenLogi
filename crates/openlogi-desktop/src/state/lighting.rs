//! Per-device RGB keyboard lighting settings.

use openlogi_core::config::Lighting;
use openlogi_core::device::DeviceKind;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_core::hid::LightingEffect;
use tracing::debug;

use super::events::StateEvents;
use super::{AppState, DeviceKey, Load, StateEvent};
use crate::services::assets::ResolvedAsset;

/// Sync status of one RGB-capable device relative to the active device's
/// current lighting settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightingSyncStatus {
    Current,
    Synced,
    NotSynced,
    EffectFallback,
    Offline,
}

impl LightingSyncStatus {
    #[must_use]
    pub const fn can_sync(self) -> bool {
        matches!(self, Self::NotSynced | Self::EffectFallback | Self::Offline)
    }

    #[must_use]
    pub const fn is_highlighted(self) -> bool {
        matches!(self, Self::Current | Self::Synced)
    }
}

/// One RGB-capable device shown in the Lighting sync compatibility strip.
#[derive(Debug, Clone)]
pub struct LightingSyncDevice {
    pub config_key: String,
    pub display_name: String,
    pub kind: DeviceKind,
    pub online: bool,
    pub status: LightingSyncStatus,
    pub lighting: Lighting,
    pub asset: Option<ResolvedAsset>,
}

/// Summary of RGB sync compatibility across every known device.
#[derive(Debug, Clone, Default)]
pub struct LightingSyncSummary {
    pub compatible: Vec<LightingSyncDevice>,
    pub incompatible: Vec<String>,
}

fn lighting_matches(source: &Lighting, target: &Lighting) -> bool {
    source.enabled == target.enabled
        && source.effect == target.effect
        && source.color == target.color
        && source.brightness == target.brightness
        && source.secondary_color == target.secondary_color
        && (source.effect == LightingEffect::Solid || source.period_ms == target.period_ms)
}

impl AppState {
    /// The lighting config for the active device, or the default when none is
    /// stored / no device is selected.
    #[must_use]
    pub fn lighting(&self) -> Lighting {
        self.current_record()
            .and_then(|record| {
                let key = record.persistent_config_key()?;
                self.lighting_for(key, &record.route_key)
            })
            .unwrap_or_default()
    }
    /// The stored lighting config for `key` on `route_key`, or `None` when
    /// unset (or overridden to unset on that link).
    #[must_use]
    pub fn lighting_for(&self, key: &str, route_key: &str) -> Option<Lighting> {
        if PhysicalDeviceKey::is_transient(key)
            || self
                .devices
                .records
                .iter()
                .any(|record| record.config_key == key && !record.is_persistent())
        {
            return None;
        }
        self.config
            .devices
            .get(key)
            .and_then(|device| device.effective_lighting(route_key))
            .cloned()
    }
    /// Persist a new lighting config for the active device and push it to the
    /// hardware (best-effort). No-op when no device is selected.
    pub fn commit_lighting(&mut self, lighting: Lighting) -> StateEvents {
        let events = self.for_current_device(StateEvent::LightingChanged);
        let Some(record) = self.current_record() else {
            debug!("no active device — lighting change ignored");
            return events;
        };
        let key = record.persistent_config_key().map(str::to_string);
        let target = record.route.clone();
        if let Some(key) = key {
            self.config
                .edit(|config| config.set_lighting(&key, lighting.clone()));
            // Keep the agent's config copy fresh: it re-applies the saved colour
            // when the keyboard reconnects, and without the reload it would
            // replay whatever was saved the last time something *else* reloaded.
            if !self.persist_and_reload("lighting") {
                return events;
            }
        } else {
            debug!("transient device lighting applied without persistence");
        }
        if let Some(route) = target {
            self.send_ipc(crate::services::ipc::SetLighting { route, lighting });
        }
        events
    }

    /// Compatibility and sync state across every known device relative to the
    /// active device's `source` lighting config.
    #[must_use]
    pub fn lighting_sync_summary(&self, source: &Lighting) -> LightingSyncSummary {
        let current_key = self.current_record().map(super::DeviceRecord::device_key);
        let mut compatible = Vec::new();
        let mut incompatible = Vec::new();
        for record in &self.devices.records {
            let caps = record.capabilities;
            let is_rgb = record.is_persistent() && caps.is_some_and(|c| c.lighting);
            if !is_rgb {
                incompatible.push(record.display_name.clone());
                continue;
            }
            let Some(config_key) = record.persistent_config_key() else {
                continue;
            };
            let device_key = record.device_key();
            let is_current = current_key.as_ref() == Some(&device_key);
            let target_lighting = self
                .lighting_for(config_key, &record.route_key)
                .unwrap_or_default();
            let unsupported_effect = self.effect_unsupported_on(&device_key, caps, source.effect);
            let status = if is_current {
                LightingSyncStatus::Current
            } else if !record.is_online() {
                LightingSyncStatus::Offline
            } else if unsupported_effect {
                LightingSyncStatus::EffectFallback
            } else if lighting_matches(source, &target_lighting) {
                LightingSyncStatus::Synced
            } else {
                LightingSyncStatus::NotSynced
            };
            compatible.push(LightingSyncDevice {
                config_key: config_key.to_string(),
                display_name: record.display_name.clone(),
                kind: record.kind,
                online: record.is_online(),
                status,
                lighting: if is_current {
                    source.clone()
                } else {
                    target_lighting
                },
                asset: record.asset.clone(),
            });
        }
        LightingSyncSummary {
            compatible,
            incompatible,
        }
    }

    fn effect_unsupported_on(
        &self,
        device_key: &DeviceKey,
        caps: Option<openlogi_core::device::Capabilities>,
        effect: LightingEffect,
    ) -> bool {
        if let Some(Load::Ready(info)) = self.lighting_info_cache.get(device_key)
            && !info.caps.zones.is_empty()
        {
            return !info
                .caps
                .zones
                .iter()
                .any(|z| z.supported_effects.contains(&effect));
        }
        matches!(effect, LightingEffect::ColorWave | LightingEffect::Ripple)
            && !caps.is_some_and(|c| c.rgb_power_config)
    }

    fn adapted_lighting_for(
        &self,
        device_key: &DeviceKey,
        caps: Option<openlogi_core::device::Capabilities>,
        lighting: &Lighting,
    ) -> Lighting {
        let mut next = lighting.clone();
        if self.effect_unsupported_on(device_key, caps, lighting.effect) {
            next.effect = LightingEffect::Solid;
        }
        next
    }

    /// Copy `lighting` to one persistent RGB-capable device (falling back to
    /// `Solid` if that device does not support the effect) and push it if
    /// online.
    pub fn commit_lighting_to_device(
        &mut self,
        target_config_key: &str,
        lighting: &Lighting,
    ) -> StateEvents {
        let Some((device_key, caps, route)) = self
            .devices
            .records
            .iter()
            .find(|r| {
                r.is_persistent()
                    && r.capabilities.is_some_and(|c| c.lighting)
                    && r.persistent_config_key() == Some(target_config_key)
            })
            .map(|r| (r.device_key(), r.capabilities, r.route.clone()))
        else {
            return StateEvents::none();
        };
        let adapted = self.adapted_lighting_for(&device_key, caps, lighting);
        let events = self
            .for_current_device(StateEvent::LightingChanged)
            .and(StateEvent::LightingChanged(device_key));
        self.config
            .edit(|config| config.set_lighting(target_config_key, adapted.clone()));
        if !self.persist_and_reload("sync device lighting") {
            return events;
        }
        if let Some(route) = route {
            self.send_ipc(crate::services::ipc::SetLighting {
                route,
                lighting: adapted,
            });
        }
        events
    }

    /// Copy `lighting` to every persistent RGB-capable device and push it to
    /// every online one.
    pub fn commit_lighting_to_all(&mut self, lighting: &Lighting) -> StateEvents {
        let mut events = StateEvents::default();
        let targets: Vec<(
            String,
            Option<openlogi_core::hid::DeviceRoute>,
            DeviceKey,
            Lighting,
        )> = self
            .devices
            .records
            .iter()
            .filter(|record| {
                record.is_persistent() && record.capabilities.is_some_and(|caps| caps.lighting)
            })
            .filter_map(|record| {
                let device_key = record.device_key();
                let adapted = self.adapted_lighting_for(&device_key, record.capabilities, lighting);
                Some((
                    record.persistent_config_key()?.to_string(),
                    record.route.clone(),
                    device_key,
                    adapted,
                ))
            })
            .collect();
        if targets.is_empty() {
            return events;
        }
        self.config.edit(|config| {
            for (key, _, _, adapted) in &targets {
                config.set_lighting(key, adapted.clone());
            }
        });
        if !self.persist_and_reload("sync lighting") {
            return events;
        }
        for (_, route, device_key, adapted) in targets {
            events = events.and(StateEvent::LightingChanged(device_key));
            if let Some(route) = route {
                self.send_ipc(crate::services::ipc::SetLighting {
                    route,
                    lighting: adapted,
                });
            }
        }
        events
    }
}
