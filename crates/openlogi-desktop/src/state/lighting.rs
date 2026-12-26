//! Per-device RGB keyboard lighting settings.

use openlogi_core::config::Lighting;
use openlogi_core::device_order::{DeviceStableId, PhysicalDeviceKey};
use tracing::debug;

use super::events::StateEvents;
use super::{AppState, StateEvent};

pub(crate) mod effects;

impl AppState {
    /// Firmware lighting capabilities for the selected device, or `None` when
    /// it uses the stock solid-colour controls.
    ///
    /// This is the single owner of the effect-picker capability gate. Because
    /// the v47 agent snapshot carries `Capabilities::lighting` without
    /// per-cluster `0x8071` effect lists, devices with known `0x8071` profiles
    /// are resolved here (including offline devices via their saved direct
    /// link, matching [`Self::current_keypad`]) while other RGB keyboards keep
    /// the stock solid-colour panel without exposing unadvertised effects.
    #[must_use]
    pub(crate) fn lighting_effects_capabilities(
        &self,
    ) -> Option<effects::LightingEffectsCapabilities> {
        let record = self.current_record()?;
        if !record.capabilities_or_presumed().lighting {
            return None;
        }
        let is_known_g512x = if let Some(route) = &record.route {
            route.is_g512_x_75()
        } else {
            self.config
                .devices
                .get(&record.config_key)
                .is_some_and(|device| {
                    device
                        .links
                        .keys()
                        .filter_map(|key| DeviceStableId::direct_route_of_key(key))
                        .any(|route| route.is_g512_x_75())
                })
        };
        is_known_g512x.then_some(effects::LightingEffectsCapabilities::G512_X_75)
    }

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
            let route_key = record.route_key.clone();
            self.config
                .edit(|config| config.set_effective_lighting(&key, &route_key, lighting.clone()));
            // Keep the agent's config copy fresh: it re-applies the saved colour
            // when the keyboard reconnects, and without the reload it would
            // replay whatever was saved the last time something *else* reloaded.
            // The agent applies saved G512 lighting on reload. Transient
            // devices and other keyboards still need the immediate RPC.
            if !self.persist_and_reload("lighting")
                || target
                    .as_ref()
                    .is_some_and(openlogi_core::hid::DeviceRoute::is_g512_x_75)
            {
                return events;
            }
        } else {
            debug!("transient device lighting applied without persistence");
        }
        if let Some(route) = target {
            // Only project active overrides onto the immediate RPC. The
            // persisted config above always keeps the complete layout.
            let mut lighting = lighting;
            if !lighting.uses_per_key_frame() {
                lighting.keys.clear();
            }
            self.send_ipc(crate::services::ipc::SetLighting {
                route,
                lighting: Box::new(lighting),
            });
        }
        events
    }
}
