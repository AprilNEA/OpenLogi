//! An override replaces a whole button with a [`Binding`] of any shape,
//! including a gesture direction map. The profile mirrors the device-wide one:
//! one dispatched overlay
//! ([`DeviceConfig::per_app_bindings`](super::DeviceConfig::per_app_bindings))
//! and one stash of direction maps whose gesture mode is off
//! ([`DeviceConfig::per_app_disabled_gestures`](super::DeviceConfig::per_app_disabled_gestures)),
//! which is never dispatched.

use std::collections::BTreeMap;

use super::{Config, ConfigKey, DeviceConfig};
use crate::app::{AppContext, AppId, AppProfileKey, overlay_for, profile_key_for};
use crate::binding::{
    Action, Binding, ButtonId, GestureDirection, default_binding, default_binding_for,
};

impl Config {
    /// A per-app override replaces the whole button.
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
            out.extend(overlay.iter().map(|(k, v)| (*k, v.clone())));
        }
        out
    }

    /// Turn gesture mode on for `button` in `app`'s profile only.
    ///
    /// Restores the map stashed by [`Self::disable_per_app_gestures`] when there
    /// is one. Otherwise the binding the app currently resolves to — its own
    /// override or the inherited one — is promoted, with unbound directions
    /// seeded from their defaults.
    pub fn enable_per_app_gestures(
        &mut self,
        device_key: &ConfigKey,
        app: &AppProfileKey,
        button: ButtonId,
    ) {
        let mut binding = self.app_binding(device_key, app, button);
        binding.upgrade_to_gesture();
        binding.fill_gesture_defaults();
        self.edit_device(device_key, |device| {
            if let Some(map) = device.take_per_app_stash(app, button) {
                binding = Binding::Gesture(map);
            }
            device
                .per_app_bindings
                .entry(app.clone())
                .or_default()
                .insert(button, binding);
        });
    }

    /// Turn gesture mode off for `button` in `app`'s profile only: stash the
    /// direction map the app resolves to and override the button with a
    /// [`Binding::Single`] of its `Click` action.
    pub fn disable_per_app_gestures(
        &mut self,
        device_key: &ConfigKey,
        app: &AppProfileKey,
        button: ButtonId,
    ) {
        let Binding::Gesture(map) = self.app_binding(device_key, app, button) else {
            return;
        };
        let mut single = Binding::Gesture(map.clone());
        single.demote_to_single(default_binding(button));
        self.edit_device(device_key, |device| {
            device
                .per_app_bindings
                .entry(app.clone())
                .or_default()
                .insert(button, single);
            device
                .per_app_disabled_gestures
                .entry(app.clone())
                .or_default()
                .insert(button, map);
        });
    }

    /// The first edit snapshots the map the app inherits, so later edits to the
    /// device-wide map no longer reach this app. Nothing happens when the app does
    /// not resolve `button` to a gesture map: a stale direction edit never silently
    /// promotes a single action.
    pub fn set_per_app_gesture_direction(
        &mut self,
        device_key: &ConfigKey,
        app: &AppProfileKey,
        button: ButtonId,
        direction: GestureDirection,
        action: Action,
    ) {
        // Only the edited direction changes what the button does: an OS-hook
        // button's unbound directions stay unbound.
        let mut binding = self.app_binding(device_key, app, button);
        let Binding::Gesture(map) = &mut binding else {
            return;
        };
        map.insert(direction, action);
        self.edit_device(device_key, |device| {
            device
                .per_app_bindings
                .entry(app.clone())
                .or_default()
                .insert(button, binding);
        });
    }

    /// The binding an editor for `app`'s profile shows for `button`, which is
    /// what its next edit starts from: resolved as [`Self::effective_bindings`]
    /// resolves it, so a reset exact profile shows and edits the `exe:` or
    /// alias profile it now falls back to, then Default, then the button's
    /// canonical default.
    ///
    /// A sparse map is completed as its dispatch completes it: every direction
    /// for a HID++ gesture source
    /// ([`hidpp_gesture_maps_for`](crate::bindings::hidpp_gesture_maps_for)),
    /// only the click for an OS-hook button.
    fn app_binding(
        &self,
        device_key: &ConfigKey,
        app: &AppProfileKey,
        button: ButtonId,
    ) -> Binding {
        let mut binding = self
            .effective_bindings(device_key, Some(AppContext::Profile(app)))
            .remove(&button)
            .unwrap_or_else(|| default_binding_for(button));
        if button.is_hidpp_gesture_source() {
            binding.fill_gesture_defaults();
        } else if let Binding::Gesture(map) = &mut binding {
            map.entry(GestureDirection::Click)
                .or_insert_with(|| default_binding(button));
        }
        binding
    }
}

impl DeviceConfig {
    /// A gesture map the profile held for `button` is stashed, so
    /// [`Config::enable_per_app_gestures`] restores it. Passing an action of `None`
    /// restores inheritance: it removes the override and the stashed map.
    pub fn set_per_app_binding(
        &mut self,
        profile: &AppProfileKey,
        button: ButtonId,
        action: Option<Action>,
    ) {
        let entry = self.per_app_bindings.entry(profile.clone()).or_default();
        if let Some(action) = action {
            if let Some(Binding::Gesture(map)) = entry.insert(button, Binding::Single(action)) {
                self.per_app_disabled_gestures
                    .entry(profile.clone())
                    .or_default()
                    .insert(button, map);
            }
        } else {
            entry.remove(&button);
            self.take_per_app_stash(profile, button);
        }
        self.per_app_bindings
            .retain(|_, bindings| !bindings.is_empty());
    }

    fn take_per_app_stash(
        &mut self,
        profile: &AppProfileKey,
        button: ButtonId,
    ) -> Option<BTreeMap<GestureDirection, Action>> {
        let map = self
            .per_app_disabled_gestures
            .get_mut(profile)?
            .remove(&button);
        self.per_app_disabled_gestures
            .retain(|_, stash| !stash.is_empty());
        map
    }

    /// Drop the whole button profile for `app`, stashed direction maps included.
    /// Returns whether there was one.
    pub fn remove_app_profile(&mut self, app: &AppProfileKey) -> bool {
        let bindings = self.per_app_bindings.remove(app).is_some();
        let stash = self.per_app_disabled_gestures.remove(app).is_some();
        bindings || stash
    }

    /// Exact key, deliberately: this answers "what did the user author under this
    /// key", which is what an editor needs to show and to clear. The question
    /// [`Config::has_app_override`] answers — "will the app in front hit a profile" —
    /// is the matcher's, and goes through the same `exe:` and alias fallbacks the
    /// matcher does. The two look interchangeable and are not.
    #[must_use]
    pub fn per_app_overrides(&self, app: &AppProfileKey) -> Option<&BTreeMap<ButtonId, Binding>> {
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
                .chain(device.per_app_disabled_gestures.keys())
                .chain(device.action_ring.per_app.keys())
                .find(|key| self.apps.is_undefined_reference(key))
                .map(|key| (device_key.as_str(), key.as_str()))
        })
    }
}
