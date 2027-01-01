use openlogi_core::binding::GKeyProfile;
use openlogi_core::config::{ConfigKey, GKeyOwner, GamingKeyMode};

use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::{AppState, StateEvent};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GamingKeys {
    /// HID++ `0x8020`.
    pub(crate) m_keys: bool,
    /// HID++ `0x8030`.
    pub(crate) macro_record: bool,
    pub(crate) software_control: bool,
    /// What M1–M3 do while OpenLogi runs G1–G5.
    pub(crate) mode: GamingKeyMode,
}

impl AppState {
    #[must_use]
    pub(crate) fn current_gaming_keys(&self) -> Option<GamingKeys> {
        let record = self.current_record()?;
        let capabilities = record.capabilities.filter(|c| c.g_keys)?;
        let key = record.persistent_config_key();
        Some(GamingKeys {
            m_keys: capabilities.m_keys,
            macro_record: capabilities.macro_record,
            software_control: key
                .is_some_and(|key| self.config.device(key).g_key_owner == GKeyOwner::OpenLogi),
            mode: key.map_or_else(GamingKeyMode::default, |key| {
                self.config.device(key).gaming_key_mode
            }),
        })
    }

    /// The agent takes or releases the row on reload.
    pub(crate) fn commit_g_key_owner(&mut self, owner: GKeyOwner) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self.gaming_config_key() else {
            return events;
        };
        if self.config.device(&key).g_key_owner != owner {
            self.config
                .edit(|config| config.edit_device(&key, |device| device.g_key_owner = owner));
            self.persist_and_reload("G-key owner");
        }
        events
    }

    pub(crate) fn commit_gaming_key_mode(&mut self, mode: GamingKeyMode) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self.gaming_config_key() else {
            return events;
        };
        if self.config.device(&key).gaming_key_mode != mode {
            self.config
                .edit(|config| config.edit_device(&key, |device| device.gaming_key_mode = mode));
            self.persist_and_reload("G-key mode");
        }
        events
    }

    #[must_use]
    pub(crate) fn current_g_key_profile_name(&self, profile: GKeyProfile) -> Option<&str> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?;
        self.config.device(key).g_key_profile_name(profile)
    }

    /// The name only labels the profile here, so the agent is not reloaded.
    pub(crate) fn commit_g_key_profile_name(
        &mut self,
        profile: GKeyProfile,
        name: &str,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self.gaming_config_key() else {
            return events;
        };
        let name = name.trim();
        if self
            .config
            .device(&key)
            .g_key_profile_name(profile)
            .unwrap_or_default()
            != name
        {
            self.config.edit(|config| {
                config.edit_device(&key, |device| device.set_g_key_profile_name(profile, name));
            });
            self.persist_config("G-key profile name");
        }
        events
    }

    fn gaming_config_key(&self) -> Option<ConfigKey> {
        self.current_record()
            .filter(|record| record.capabilities.is_some_and(|c| c.g_keys))
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
    }
}
