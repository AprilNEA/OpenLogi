use std::collections::BTreeMap;

use super::Config;
use crate::app::{AppContext, AppId, AppProfileKey, overlay_for, profile_key_for};
use crate::binding::{Action, Binding, ButtonId};

impl Config {
    /// A per-app override replaces the whole button with a [`Binding::Single`].
    /// Callers (the GUI / hook) layer their own defaults on top.
    #[must_use]
    pub fn effective_bindings(
        &self,
        device_key: &str,
        app: Option<AppContext<'_>>,
    ) -> BTreeMap<ButtonId, Binding> {
        let Some(device) = self.devices.get(device_key) else {
            return BTreeMap::new();
        };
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

    /// Passing an action of `None` removes the override.
    pub fn set_per_app_binding(
        &mut self,
        device_key: &str,
        profile: &AppProfileKey,
        button: ButtonId,
        action: Option<Action>,
    ) {
        let entry = self
            .device_mut(device_key)
            .per_app_bindings
            .entry(profile.clone())
            .or_default();
        match action {
            Some(a) => {
                entry.insert(button, a);
            }
            None => {
                entry.remove(&button);
            }
        }
        if let Some(d) = self.devices.get_mut(device_key) {
            d.per_app_bindings.retain(|_, m| !m.is_empty());
        }
    }

    /// Exact key, deliberately: this answers "what did the user author under this
    /// key", which is what an editor needs to show and to clear. The question
    /// [`Self::has_app_override`] answers — "will the app in front hit a profile" —
    /// is the matcher's, and goes through the same `exe:` and alias fallbacks the
    /// matcher does. The two look interchangeable and are not.
    #[must_use]
    pub fn per_app_overrides(
        &self,
        device_key: &str,
        app: &AppProfileKey,
    ) -> Option<&BTreeMap<ButtonId, Action>> {
        self.devices
            .get(device_key)?
            .per_app_bindings
            .get(app)
            .filter(|overrides| !overrides.is_empty())
    }

    /// Every application key `device_key` has a profile for, in key order.
    pub fn app_profiles(&self, device_key: &str) -> impl Iterator<Item = &AppProfileKey> {
        self.devices
            .get(device_key)
            .into_iter()
            .flat_map(|device| device.per_app_bindings.keys())
    }

    /// Drop `device_key`'s whole profile for `app`.
    pub fn remove_app_profile(&mut self, device_key: &str, app: &AppProfileKey) {
        if let Some(device) = self.devices.get_mut(device_key) {
            device.per_app_bindings.remove(app);
        }
    }

    /// Whether `device_key` has a non-empty overlay for the foreground app `app`.
    #[must_use]
    pub fn has_app_override(&self, device_key: &str, app: &AppId) -> bool {
        self.devices.get(device_key).is_some_and(|d| {
            overlay_for(&d.per_app_bindings, &self.apps, AppContext::Foreground(app))
                .is_some_and(|overlay| !overlay.is_empty())
        })
    }

    /// Matched as [`Self::effective_bindings`] matches it; `None` when the global
    /// bindings apply.
    #[must_use]
    pub fn app_profile_for(&self, device_key: &str, app: &AppId) -> Option<&AppProfileKey> {
        profile_key_for(
            &self.devices.get(device_key)?.per_app_bindings,
            &self.apps,
            app,
        )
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
