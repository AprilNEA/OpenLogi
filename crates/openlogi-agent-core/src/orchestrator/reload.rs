//! Replacing the config, and writing only the settings the new one changed.

use std::collections::HashSet;

use openlogi_core::config::{AppSettings, Config, ConfigRevision, Lighting};
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_hid::DeviceRoute;
#[cfg(test)]
use openlogi_ipc::ChosenLight;
use openlogi_ipc::SavedConfig;

use crate::pointer_speed::ReloadChange;

use super::Orchestrator;
use super::devices::{
    assignments_changed, changed_follower_cookies, changed_force_sensing, config_keeps_os_layout,
    configured_dpi, newly_kept_os_layouts, pick_current, stable_id,
};
use super::lights::{ConfigSource, LightWrite};

impl Orchestrator {
    /// For a file the agent did not see saved, as at startup or after a hand edit
    /// (see [`ConfigSource::Loaded`]).
    pub fn reload_config(&mut self, config: Config) {
        self.reload_from(config, ConfigSource::Loaded);
    }

    /// A file still at the revision the GUI wrote is its save; another was edited
    /// since, and loads as [`Self::reload_config`] loads it (see
    /// [`ConfigSource::of_saved`]).
    pub fn reload_saved_config(
        &mut self,
        config: Config,
        read: ConfigRevision,
        saved: &SavedConfig,
    ) {
        self.reload_from(config, ConfigSource::of_saved(read, saved));
    }

    fn reload_from(&mut self, config: Config, source: ConfigSource<'_>) {
        let writes = self.replace_config_from(config, source);
        self.write_lights(writes);
    }

    #[cfg(test)]
    pub(super) fn replace_config(&mut self, config: Config) -> Vec<LightWrite> {
        self.replace_config_from(config, ConfigSource::Loaded)
    }

    #[cfg(test)]
    pub(super) fn replace_saved_config(
        &mut self,
        config: Config,
        chosen: &[ChosenLight],
    ) -> Vec<LightWrite> {
        self.replace_config_from(config, ConfigSource::Saved { chosen })
    }

    fn replace_config_from(&mut self, config: Config, source: ConfigSource<'_>) -> Vec<LightWrite> {
        let previous_lights = self.effective_online_lights();
        let previous = std::mem::replace(&mut self.config, config);
        self.forget_saved_light_changes(&previous, source);
        self.shared.scroll_preferences.publish(
            self.config.app_settings.smooth_scroll,
            self.config.app_settings.vertical_scroll_sensitivity,
        );
        openlogi_inject::set_desktop_switch(desktop_switch(&self.config.app_settings));
        self.observable
            .set_launch_at_login(self.config.app_settings.launch_at_login);
        self.forget_unlinked_manual_power();
        self.current = pick_current(&self.devices, self.config.selected_device());
        self.rebuild();
        for (route, lighting, enabled) in self.configured_rgb_paints() {
            crate::hardware::set_rgb_repaint(&route, lighting, enabled);
        }
        self.apply_native_wheel_modes();
        self.apply_changed_fn_locks(&previous);
        self.apply_changed_force_sensing(&previous);
        for dev in &self.devices {
            let was_enabled = dev
                .resolve_config_key(&previous)
                .is_some_and(|key| previous.device_enabled(key.as_str()));
            let enabled = dev
                .resolve_config_key(&self.config)
                .is_some_and(|key| self.config.device_enabled(key.as_str()));
            if was_enabled
                && !enabled
                && let Some(route) = &dev.route
            {
                self.shared.write_orders.disabled_keys.retire(route);
            }
            if self.sync_disabled_keys_policy(dev)
                && dev.online
                && let Some(route) = &dev.route
            {
                let _ = self.shared.reapply_disabled_keys(route);
            }
        }

        self.apply_changed_pointer_speeds(&previous);
        self.apply_enabled_os_layouts(&previous);
        let writes = changed_follower_cookies(
            &previous,
            &self.config,
            &self.devices,
            &mut self.follower_cookies(),
        );
        self.write_follower_cookies(writes);
        // Focused mode ignores pointer contexts, so the watcher parks; a
        // switch back to pointer mode resumes it with an immediate query.
        crate::watchers::pointer::set_profile_target(self.config.app_settings.mouse_profile_target);
        self.changed_lights(&previous_lights)
    }

    /// The configured lighting of each device with a route, as a reconnect
    /// writes it: what a wake of its lighting paints again. A reload writes
    /// no keyboard lighting, so a changed or removed entry reaches the wake
    /// only through this. The key is the one the current config resolves for
    /// the device, not the key that inventory stored: a reload can move the
    /// settings of a device from a legacy key to its identity key. The last
    /// value tells whether the config enables the device.
    fn configured_rgb_paints(&self) -> Vec<(DeviceRoute, Option<Lighting>, bool)> {
        self.devices
            .iter()
            .filter_map(|dev| {
                let route = dev.route.clone()?;
                let key = dev
                    .resolve_config_key(&self.config)
                    .or_else(|| PhysicalDeviceKey::parse(&dev.config_key))?;
                let route_key = stable_id(dev).route_key();
                let lighting = self
                    .config
                    .devices
                    .get(key.as_str())
                    .and_then(|device| device.effective_lighting(&route_key))
                    .cloned();
                Some((route, lighting, self.config.device_enabled(key.as_str())))
            })
            .collect()
    }

    /// Turning the setting off leaves the keyboard's layout where it is, as in Logi
    /// Options+, and withdraws a layout write still queued for it.
    fn apply_enabled_os_layouts(&self, previous: &Config) {
        self.kept_os_layouts
            .retain(|key| config_keeps_os_layout(&self.config, key));
        for dev in newly_kept_os_layouts(previous, &self.config, &self.devices) {
            self.keep_os_layout(dev);
        }
    }

    /// Only the values that differ from `previous` are written, so an unrelated
    /// save never undoes an Fn+Esc the user pressed on the keyboard. The GUI toggle
    /// also writes directly through [`SharedHandles::set_fn_lock`]; both writes are
    /// ordered per keyboard, so the newest request is the one that stays.
    ///
    /// [`SharedHandles::set_fn_lock`]: super::SharedHandles::set_fn_lock
    fn apply_changed_fn_locks(&self, previous: &Config) {
        for dev in self.devices.iter().filter(|dev| dev.online) {
            let Some(route) = dev.route.clone() else {
                continue;
            };
            let fn_lock = self.config.fn_lock(&dev.config_key);
            if fn_lock == previous.fn_lock(&dev.config_key) {
                continue;
            }
            if let Some(fn_lock) = fn_lock {
                self.shared.write_fn_lock_in_background(&route, fn_lock);
            }
        }
    }

    /// The GUI also writes directly through [`SharedHandles::set_force_sensing`];
    /// both writes are ordered per device, so the newest request is the one that
    /// stays.
    ///
    /// [`SharedHandles::set_force_sensing`]: super::SharedHandles::set_force_sensing
    fn apply_changed_force_sensing(&self, previous: &Config) {
        for (route, force) in changed_force_sensing(previous, &self.config, &self.devices) {
            self.shared.write_force_sensing_in_background(&route, force);
        }
    }

    /// An unrelated save writes nothing, as for [`Self::apply_changed_fn_locks`].
    fn apply_changed_pointer_speeds(&self, previous: &Config) {
        // A DPI is saved per link, so it is compared for the link each known
        // mouse is on.
        let dpi_changed: HashSet<&str> = self
            .devices
            .iter()
            .filter(|dev| configured_dpi(previous, dev) != configured_dpi(&self.config, dev))
            .map(|dev| dev.config_key.as_str())
            .collect();
        let change = |key: &str| ReloadChange {
            speed: self.config.pointer_speed(key) != previous.pointer_speed(key)
                || dpi_changed.contains(key),
            assignments: assignments_changed(previous, &self.config, key),
        };
        for write in self.shared.pointer_speeds.reload(change, self.speed_mice()) {
            self.write_pointer_speed(write);
        }
    }
}

pub(super) fn desktop_switch(settings: &AppSettings) -> openlogi_inject::DesktopSwitch {
    if settings.animate_desktop_switch {
        openlogi_inject::DesktopSwitch::Animated
    } else {
        openlogi_inject::DesktopSwitch::Instant
    }
}
