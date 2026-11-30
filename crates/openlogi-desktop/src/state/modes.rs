//! Manual device modes state accessors and config/IPC mutations on [`AppState`].

use std::collections::BTreeMap;

use openlogi_core::binding::{Action, Binding, ButtonId};
use openlogi_core::bindings::bindings_for;
use openlogi_core::hid::DeviceRoute;

use super::AppState;
use super::device_key::DeviceKey;
use super::events::{StateEvent, StateEvents};

impl AppState {
    /// The live active mode name reported by the agent for `config_key`, or
    /// the device's configured base/default mode name when none is reported yet.
    #[must_use]
    pub fn active_mode_for(&self, config_key: &str) -> String {
        self.agent
            .active_modes
            .get(config_key)
            .cloned()
            .unwrap_or_else(|| self.config.base_mode_name(config_key).to_owned())
    }

    /// The device's base/default mode name (`default_mode` when set, otherwise
    /// `"default"`).
    #[must_use]
    pub fn default_mode_for(&self, config_key: &str) -> &str {
        self.config.base_mode_name(config_key)
    }

    /// All selectable mode names for `config_key`: base mode first, followed by
    /// named modes in sorted order.
    #[must_use]
    pub fn available_modes_for(&self, config_key: &str) -> Vec<String> {
        self.config.available_modes(config_key)
    }

    /// Named modes defined under `[devices.<key>.modes]` in sorted order.
    #[must_use]
    pub fn device_modes_for(&self, config_key: &str) -> Vec<String> {
        self.config
            .device_modes(config_key)
            .map(str::to_owned)
            .collect()
    }

    /// Base-layer single-press button bindings for `config_key` (built-in
    /// defaults + `[devices.<key>.bindings]`, without app overrides).
    #[must_use]
    pub fn base_button_bindings_for(&self, config_key: &str) -> BTreeMap<ButtonId, Action> {
        bindings_for(
            &self.config,
            Some(config_key),
            None,
            self.current_button_layout(),
        )
    }

    /// Bindings authored directly in named mode `mode` for `config_key`.
    #[must_use]
    pub fn mode_bindings_for(
        &self,
        config_key: &str,
        mode: &str,
    ) -> Option<&BTreeMap<ButtonId, Binding>> {
        self.config.mode_bindings(config_key, mode)
    }

    /// Mode-switching actions offered in action pickers for `config_key` when
    /// the device has at least one named mode configured.
    #[must_use]
    pub fn mode_actions_for(&self, config_key: &str) -> Vec<Action> {
        let modes = self.available_modes_for(config_key);
        if modes.len() < 2 {
            return Vec::new();
        }
        let base = self.default_mode_for(config_key).to_owned();
        let mut actions = Vec::with_capacity(1 + modes.len() * 2);
        actions.push(Action::CycleModes(Vec::new()));
        for mode in &modes {
            actions.push(Action::SetMode(mode.clone()));
        }
        for mode in &modes {
            if *mode != base {
                actions.push(Action::ToggleMode {
                    from: base.clone(),
                    to: mode.clone(),
                });
            }
        }
        actions
    }

    /// Ask the agent to switch `route` to manual mode `mode` immediately.
    pub fn activate_mode(&self, route: DeviceRoute, mode: String) {
        self.send_ipc(crate::services::ipc::SetDeviceMode { route, mode });
    }

    /// Create a named mode for `key`, persist `config.toml`, and reload the
    /// agent.
    pub(crate) fn commit_create_mode(&mut self, key: &DeviceKey, name: &str) -> StateEvents {
        let mut created = false;
        self.config.edit(|config| {
            created = config.create_mode(key.as_str(), name);
        });
        if !created {
            return StateEvents::none();
        }
        self.persist_and_reload("create device mode");
        StateEvent::BindingsChanged(key.clone()).into()
    }

    /// Delete named mode `name` from `key`, persist `config.toml`, and reload
    /// the agent.
    pub(crate) fn commit_remove_mode(&mut self, key: &DeviceKey, name: &str) -> StateEvents {
        let mut removed = false;
        self.config.edit(|config| {
            removed = config.remove_mode(key.as_str(), name);
        });
        if !removed {
            return StateEvents::none();
        }
        if self
            .agent
            .active_modes
            .get(key.as_str())
            .is_some_and(|active| active == name)
        {
            self.agent.active_modes.remove(key.as_str());
        }
        self.persist_and_reload("remove device mode");
        StateEvent::BindingsChanged(key.clone()).into()
    }

    /// Change `default_mode` for `key`, persist `config.toml`, and reload the
    /// agent.
    pub(crate) fn commit_set_default_mode(
        &mut self,
        key: &DeviceKey,
        mode: Option<&str>,
    ) -> StateEvents {
        self.config.edit(|config| {
            config.set_default_mode(key.as_str(), mode);
        });
        self.persist_and_reload("set default device mode");
        StateEvent::BindingsChanged(key.clone()).into()
    }

    /// Set or clear one button binding in named mode `mode`, persist
    /// `config.toml`, and reload the agent.
    pub(crate) fn commit_mode_binding(
        &mut self,
        key: &DeviceKey,
        mode: &str,
        button: ButtonId,
        binding: Option<Binding>,
    ) -> StateEvents {
        self.config.edit(|config| {
            config.set_mode_binding(key.as_str(), mode, button, binding);
        });
        self.persist_and_reload("device mode binding");
        StateEvent::BindingsChanged(key.clone()).into()
    }
}
