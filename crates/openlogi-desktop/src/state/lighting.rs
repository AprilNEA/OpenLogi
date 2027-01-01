use openlogi_core::config::{Lighting, LinkSetting};
use tracing::debug;

use super::events::StateEvents;
use super::{AppState, DeviceRecord, StateEvent};

impl AppState {
    /// The lighting config for the active device, or the default when none is
    /// stored / no device is selected.
    #[must_use]
    pub fn lighting(&self) -> Lighting {
        self.current_record()
            .and_then(|record| self.lighting_for(record))
            .unwrap_or_default()
    }
    /// `None` also when overridden to unset on that link.
    #[must_use]
    pub fn lighting_for(&self, record: &DeviceRecord) -> Option<Lighting> {
        let key = record.settings_key()?;
        self.config
            .devices
            .get(key.as_str())
            .and_then(|device| device.effective_lighting(&record.route_key))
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
        let key = record.persistent_config_key().cloned();
        let target = record.route.clone();
        let route_key = record.route_key.clone();
        if let Some(key) = key {
            self.config.edit(|config| {
                config.edit_device(&key, |device| {
                    device.set_link_setting(
                        &route_key,
                        LinkSetting::Lighting(Some(lighting.clone())),
                    );
                });
            });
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
}
