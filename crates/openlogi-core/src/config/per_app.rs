use std::collections::BTreeMap;

use super::{Config, ConfigKey, DeviceConfig, KeyColor};
use crate::app::{AppContext, AppId, AppProfileKey, overlay_for, profile_key_for};
use crate::binding::{Action, Binding, ButtonId};

impl Config {
    /// The colours `button` shows on `device_key`: the foreground application's
    /// override when it has one, else the device's own.
    #[must_use]
    pub fn key_color(
        &self,
        device_key: &ConfigKey,
        button: ButtonId,
        app: Option<AppContext<'_>>,
    ) -> Option<KeyColor> {
        let device = self.device(device_key);
        app.and_then(|context| overlay_for(&device.per_app_key_colors, &self.apps, context))
            .and_then(|overlay| overlay.get(&button))
            .or_else(|| device.key_colors.get(&button))
            .copied()
    }

    /// A per-app override replaces the whole button with a [`Binding::Single`].
    /// Callers (the GUI / hook) layer their own defaults on top.
    #[must_use]
    pub fn effective_bindings(
        &self,
        device_key: &ConfigKey,
        app: Option<AppContext<'_>>,
    ) -> BTreeMap<ButtonId, Binding> {
        let device = self.device(device_key);
        let mut out = device.bindings.clone();
        if let Some(bid) = app
            && let Some(overlay) = overlay_for(&device.per_app_bindings, &self.apps, bid)
        {
            for (k, v) in overlay {
                out.insert(*k, Binding::Single(v.clone()));
            }
        }
        out
    }
}

impl DeviceConfig {
    /// Passing an action of `None` removes the override.
    pub fn set_per_app_binding(
        &mut self,
        profile: &AppProfileKey,
        button: ButtonId,
        action: Option<Action>,
    ) {
        let entry = self.per_app_bindings.entry(profile.clone()).or_default();
        match action {
            Some(a) => {
                entry.insert(button, a);
            }
            None => {
                entry.remove(&button);
            }
        }
        self.per_app_bindings
            .retain(|_, bindings| !bindings.is_empty());
    }

    /// Exact key, deliberately: this answers "what did the user author under this
    /// key", which is what an editor needs to show and to clear. The question
    /// [`Config::has_app_override`] answers — "will the app in front hit a profile" —
    /// is the matcher's, and goes through the same `exe:` and alias fallbacks the
    /// matcher does. The two look interchangeable and are not.
    #[must_use]
    pub fn per_app_overrides(&self, app: &AppProfileKey) -> Option<&BTreeMap<ButtonId, Action>> {
        self.per_app_bindings
            .get(app)
            .filter(|overrides| !overrides.is_empty())
    }
}

impl Config {
    /// Whether `device_key` has a non-empty overlay for the foreground app `app`.
    #[must_use]
    pub fn has_app_override(&self, device_key: &ConfigKey, app: &AppId) -> bool {
        overlay_for(
            &self.device(device_key).per_app_bindings,
            &self.apps,
            AppContext::Foreground(app),
        )
        .is_some_and(|overlay| !overlay.is_empty())
    }

    /// Matched as [`Self::effective_bindings`] matches it; `None` when the global
    /// bindings apply.
    #[must_use]
    pub fn app_profile_for(&self, device_key: &ConfigKey, app: &AppId) -> Option<&AppProfileKey> {
        profile_key_for(&self.device(device_key).per_app_bindings, &self.apps, app)
    }

    /// A profile whose `app:` key names no defined alias could never apply, so
    /// loading rejects it.
    #[cfg(feature = "fs")]
    pub(super) fn undefined_app_alias(&self) -> Option<(&str, &str)> {
        self.devices.iter().find_map(|(device_key, device)| {
            device
                .per_app_bindings
                .keys()
                .chain(device.action_ring.per_app.keys())
                .find(|key| self.apps.is_undefined_reference(key))
                .map(|key| (device_key.as_str(), key.as_str()))
        })
    }
}
