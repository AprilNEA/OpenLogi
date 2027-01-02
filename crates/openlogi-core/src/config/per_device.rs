//! Device-local edits and derived settings. Resolution against app-wide defaults
//! stays on [`Config`].

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use super::{
    Config, ConfigKey, DeviceConfig, DeviceIdentity, LiveKey, MomentumScrolling, OnboardMemory,
    ThumbwheelSensitivity,
};
use crate::binding::{
    Action, Binding, ButtonId, GKeyProfile, GamingLayout, KeypadPage, default_binding_on,
};

impl Config {
    /// Drop everything recorded for `device_key`.
    pub fn remove_device(&mut self, device_key: &ConfigKey) -> bool {
        self.devices.remove(device_key).is_some()
    }

    /// Seed offline placeholder cards with the identities captured while online.
    pub fn known_identities(&self) -> impl Iterator<Item = (&ConfigKey, &DeviceIdentity)> {
        self.devices
            .iter()
            .filter_map(|(key, device)| device.identity.as_ref().map(|identity| (key, identity)))
    }

    /// Every picture file a key face of any device shows: the files whose
    /// versions ([`PictureRevisions`](super::PictureRevisions)) are watched,
    /// so a picture replaced on disk is drawn again.
    #[must_use]
    pub fn key_picture_paths(&self) -> BTreeSet<PathBuf> {
        self.devices
            .values()
            .flat_map(|device| {
                device
                    .key_faces
                    .values()
                    .chain(device.per_app_key_faces.values().flat_map(BTreeMap::values))
            })
            .filter_map(|style| style.image.clone())
            .collect()
    }

    /// The device's override when set, else the app-wide default.
    #[must_use]
    pub fn thumbwheel_sensitivity(&self, device_key: &ConfigKey) -> ThumbwheelSensitivity {
        self.device(device_key)
            .thumbwheel_sensitivity
            .unwrap_or(self.app_settings.thumbwheel_sensitivity)
    }

    /// Set the device value, clearing the override when it matches the app-wide value.
    /// Returns whether the stored override changed.
    pub fn set_device_thumbwheel_sensitivity(
        &mut self,
        device_key: &ConfigKey,
        sensitivity: ThumbwheelSensitivity,
    ) -> bool {
        let sensitivity =
            (sensitivity != self.app_settings.thumbwheel_sensitivity).then_some(sensitivity);
        if self.device(device_key).thumbwheel_sensitivity == sensitivity {
            return false;
        }
        self.edit_device(device_key, |device| {
            device.thumbwheel_sensitivity = sensitivity;
        });
        true
    }

    /// The device's override when set, else the app-wide default.
    #[must_use]
    pub fn momentum_scrolling(&self, device_key: &ConfigKey) -> MomentumScrolling {
        self.device(device_key)
            .momentum_scrolling
            .unwrap_or(self.app_settings.momentum_scrolling)
    }

    /// Set the device value, clearing the override when it matches the app-wide value.
    /// Returns whether the stored override changed.
    pub fn set_device_momentum_scrolling(
        &mut self,
        device_key: &ConfigKey,
        momentum: MomentumScrolling,
    ) -> bool {
        let momentum = (momentum != self.app_settings.momentum_scrolling).then_some(momentum);
        if self.device(device_key).momentum_scrolling == momentum {
            return false;
        }
        self.edit_device(device_key, |device| device.momentum_scrolling = momentum);
        true
    }
}

impl DeviceConfig {
    /// Record model metadata without duplicating unit identifiers in the value.
    pub fn set_identity(&mut self, identity: DeviceIdentity) {
        self.identity = Some(identity.without_unit_identifiers());
    }

    /// Deleting the active profile also clears the last-applied selection.
    pub fn delete_camera_profile(&mut self, name: &str) {
        self.camera_profiles.remove(name);
        if self.camera_profile.as_deref() == Some(name) {
            self.camera_profile = None;
        }
    }

    /// Linking a device again keeps the target order already stored.
    pub fn link_host_switch_target(&mut self, target_key: &ConfigKey) {
        if !self
            .host_switch_targets
            .iter()
            .any(|target| target == target_key)
        {
            self.host_switch_targets.push(target_key.to_owned());
        }
    }

    /// Remove one device from the linked Easy-Switch group.
    pub fn unlink_host_switch_target(&mut self, target_key: &ConfigKey) {
        self.host_switch_targets
            .retain(|target| target != target_key);
    }

    /// On unless the user turned it off, as in Logi Options+.
    #[must_use]
    pub fn keep_os_layout(&self) -> bool {
        self.keep_os_layout.unwrap_or(true)
    }

    /// The name the user gave a G-key profile, if any.
    #[must_use]
    pub fn g_key_profile_name(&self, profile: GKeyProfile) -> Option<&str> {
        self.g_key_profile_names.get(&profile).map(String::as_str)
    }

    /// Trim the name; a blank name removes it.
    pub fn set_g_key_profile_name(&mut self, profile: GKeyProfile, name: &str) {
        match name.trim() {
            "" => self.g_key_profile_names.remove(&profile),
            name => self.g_key_profile_names.insert(profile, name.to_owned()),
        };
    }

    /// The G-Shift layer, if not empty.
    #[must_use]
    pub fn gshift_overrides(&self) -> Option<&BTreeMap<ButtonId, Action>> {
        (!self.gshift_bindings.is_empty()).then_some(&self.gshift_bindings)
    }

    /// Set or clear a G-Shift binding.
    pub fn set_gshift_binding(&mut self, button: ButtonId, action: Option<Action>) {
        match action {
            Some(action) => self.gshift_bindings.insert(button, action),
            None => self.gshift_bindings.remove(&button),
        };
    }

    /// Whether a stored layer or binding uses G-Shift.
    #[must_use]
    pub fn uses_gshift(&self) -> bool {
        !self.gshift_bindings.is_empty()
            || self.bindings.values().any(Binding::is_gshift)
            || self
                .per_app_bindings
                .values()
                .flat_map(BTreeMap::values)
                .any(|action| *action == Action::GShift)
    }

    /// The stored choice, else host mode when a setting needs it.
    #[must_use]
    pub fn effective_onboard_memory(&self, layout: Option<&GamingLayout>) -> Option<OnboardMemory> {
        if self.onboard_memory.is_some() {
            return self.onboard_memory;
        }
        let layout = layout?;
        let customized = |button: &ButtonId, binding: &Binding| {
            layout.needs_host_mode(*button)
                && (!matches!(binding, Binding::Single(_))
                    || binding.click_action() != default_binding_on(Some(layout), *button))
        };
        let needs_host = self.report_rate.is_some()
            || self.uses_gshift()
            || self
                .bindings
                .iter()
                .any(|(button, binding)| customized(button, binding))
            || self
                .per_app_bindings
                .values()
                .flatten()
                .any(|(button, action)| customized(button, &Binding::Single(action.clone())));
        needs_host.then_some(OnboardMemory::Off)
    }

    /// Shrinking drops every grid binding, key face and live key on a removed page, so a page re-added
    /// later starts empty instead of resurrecting old keys.
    pub fn set_keypad_pages(&mut self, last: KeypadPage) {
        self.keypad_pages = last;
        let kept = |button: &ButtonId| button.grid_slot().is_none_or(|slot| slot.page <= last);
        self.bindings.retain(|button, _| kept(button));
        self.disabled_gestures.retain(|button, _| kept(button));
        self.key_faces.retain(|button, _| kept(button));
        self.live_keys.retain(|button, _| kept(button));
        for overlay in self.per_app_bindings.values_mut() {
            overlay.retain(|button, _| kept(button));
        }
        for faces in self.per_app_key_faces.values_mut() {
            faces.retain(|button, _| kept(button));
        }
        self.per_app_key_faces.retain(|_, faces| !faces.is_empty());
    }

    /// Whether shrinking past `page` would drop anything the user set there: a
    /// grid key bound device-wide or for an application, a styled face, or a
    /// live key.
    #[must_use]
    pub fn keypad_page_has_settings(&self, page: KeypadPage) -> bool {
        let on_page = |button: &ButtonId| button.grid_slot().is_some_and(|slot| slot.page == page);
        self.bindings
            .iter()
            .any(|(button, binding)| on_page(button) && *binding != Binding::Single(Action::None))
            || self
                .per_app_bindings
                .values()
                .flatten()
                .any(|(button, action)| on_page(button) && *action != Action::None)
            || self.key_faces.keys().any(on_page)
            || self
                .per_app_key_faces
                .values()
                .flat_map(BTreeMap::keys)
                .any(on_page)
            || self.live_keys.keys().any(on_page)
    }

    /// The keypad grid slots that show a live value, each with its live key. A
    /// `live_keys` entry under any other button is ignored: only an LCD key
    /// can show one.
    pub fn live_grid_keys(&self) -> impl Iterator<Item = (ButtonId, &LiveKey)> {
        self.live_keys
            .iter()
            .map(|(button, key)| (*button, key))
            .filter(|(button, _)| button.grid_slot().is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::{Config, ConfigKey, DeviceConfig};
    use crate::app::AppProfileKey;
    use crate::binding::{ButtonId, HeldDrag, KeypadPage};
    use crate::hid::Dpi;

    #[test]
    fn default_device_reads_and_no_op_edits_do_not_create_saved_entries() {
        let mut config = Config::default();
        let before = toml::to_string(&config).unwrap();
        assert_eq!(
            config.device(&ConfigKey::legacy_model("missing")),
            &DeviceConfig::default()
        );
        assert!(config.devices.is_empty());

        let result = config.edit_device(&ConfigKey::legacy_model("missing"), |device| {
            device.enabled = true;
            device.set_keypad_pages(KeypadPage::FIRST);
            device.set_wheel_hold(ButtonId::Back, false);
            device.set_wheel_hold(ButtonId::LeftClick, true);
            device.set_drag_hold(ButtonId::Forward, None);
            device.set_drag_hold(ButtonId::LeftClick, Some(HeldDrag::TwoFingerSwipe));
            device.set_gshift_binding(ButtonId::Back, None);
            device.set_per_app_binding(&AppProfileKey::from("editor"), ButtonId::Back, None);
            device.delete_camera_profile("absent");
            device.unlink_host_switch_target(&ConfigKey::legacy_model("absent"));
            42
        });
        assert_eq!(result, 42);
        assert_eq!(toml::to_string(&config).unwrap(), before);

        config
            .devices
            .insert(ConfigKey::legacy_model("empty"), DeviceConfig::default());
        let before = toml::to_string(&config).unwrap();
        config.edit_device(&ConfigKey::legacy_model("empty"), |_| {});
        assert_eq!(toml::to_string(&config).unwrap(), before);

        config.edit_device(&ConfigKey::legacy_model("changed"), |device| {
            device.dpi = Some(Dpi::new(1600));
        });
        assert_eq!(
            config.device(&ConfigKey::legacy_model("changed")).dpi,
            Some(Dpi::new(1600))
        );
        assert!(!config.devices.contains_key("missing"));
    }

    #[test]
    fn host_switch_target_edits_are_idempotent_and_ordered() {
        let mut config = Config::default();
        config.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
            device.link_host_switch_target(&ConfigKey::legacy_model("mouse-b"));
            device.link_host_switch_target(&ConfigKey::legacy_model("mouse-a"));
            device.link_host_switch_target(&ConfigKey::legacy_model("mouse-b"));
        });
        assert_eq!(
            config
                .device(&ConfigKey::legacy_model("keyboard"))
                .host_switch_targets
                .iter()
                .map(ConfigKey::as_str)
                .collect::<Vec<_>>(),
            ["mouse-b", "mouse-a"]
        );
        config.edit_device(&ConfigKey::legacy_model("keyboard"), |device| {
            device.unlink_host_switch_target(&ConfigKey::legacy_model("mouse-b"));
            device.unlink_host_switch_target(&ConfigKey::legacy_model("missing"));
        });
        assert_eq!(
            config
                .device(&ConfigKey::legacy_model("keyboard"))
                .host_switch_targets
                .iter()
                .map(ConfigKey::as_str)
                .collect::<Vec<_>>(),
            ["mouse-a"]
        );
    }
}
