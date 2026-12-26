//! Per-application profiles: the button overrides a device stores for one
//! application, and how the application in front is matched to them.
//!
//! An override replaces a whole button with a single action. Editing addresses
//! a profile by its exact key; matching goes through [`overlay_for`], which
//! also falls back from a Windows executable path to that executable's
//! `exe:<filename>` key, and then to the `app:<alias>` key of the
//! [`Config::apps`] alias that lists the application.

use std::collections::BTreeMap;

use super::{Config, WheelMode};
use crate::app::{overlay_for, profile_key_for};
use crate::binding::{Action, Binding, ButtonId};
use crate::hid::Dpi;

impl Config {
    /// Resolve the effective binding map for `device_key`, overlaying the
    /// per-app entry for `bundle_id` (if any) on top of the global per-device
    /// `bindings`. A per-app override replaces the whole button with a
    /// [`Binding::Single`]; everything else falls through.
    ///
    /// Returns an empty map when the device has no recorded bindings yet.
    /// Callers (the GUI / hook) layer their own defaults on top.
    #[must_use]
    pub fn effective_bindings(
        &self,
        device_key: &str,
        bundle_id: Option<&str>,
    ) -> BTreeMap<ButtonId, Binding> {
        let Some(device) = self.devices.get(device_key) else {
            return BTreeMap::new();
        };
        let mut out = device.bindings.clone();
        if let Some(bid) = bundle_id
            && let Some(overlay) = overlay_for(&device.per_app_bindings, &self.apps, bid)
        {
            for (k, v) in overlay {
                out.insert(*k, Binding::Single(v.clone()));
            }
        }
        out
    }

    /// Records a per-app override. Creates the device + app entries as
    /// needed; passing an action of `None` removes the override and prunes
    /// the empty app map.
    pub fn set_per_app_binding(
        &mut self,
        device_key: &str,
        bundle_id: &str,
        button: ButtonId,
        action: Option<Action>,
    ) {
        let entry = self
            .devices
            .entry(device_key.to_string())
            .or_default()
            .per_app_bindings
            .entry(bundle_id.to_string())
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

    /// The overrides `device_key` stores for the application key `app`,
    /// or `None` when it has no profile for it.
    ///
    /// Exact key, deliberately: this answers "what did the user author under
    /// this key", which is what an editor needs to show and to clear. The
    /// question [`Self::has_app_override`] answers — "will the app in front hit
    /// a profile" — is the matcher's, and goes through the same `exe:` and
    /// alias fallbacks the matcher does. The two look interchangeable and are
    /// not.
    #[must_use]
    pub fn per_app_overrides(
        &self,
        device_key: &str,
        app: &str,
    ) -> Option<&BTreeMap<ButtonId, Action>> {
        self.devices
            .get(device_key)?
            .per_app_bindings
            .get(app)
            .filter(|overrides| !overrides.is_empty())
    }

    /// Every application key `device_key` has a profile for, in key order.
    pub fn app_profiles(&self, device_key: &str) -> impl Iterator<Item = &str> {
        self.devices
            .get(device_key)
            .into_iter()
            .flat_map(|device| device.per_app_bindings.keys().map(String::as_str))
    }

    /// Drop `device_key`'s whole profile for `app`. Nothing happens when there
    /// is none.
    pub fn remove_app_profile(&mut self, device_key: &str, app: &str) {
        if let Some(device) = self.devices.get_mut(device_key) {
            device.per_app_bindings.remove(app);
        }
    }

    /// Whether `device_key` has a non-empty per-app binding overlay for the
    /// foreground app `app`. Drives the menu-bar popover's "override
    /// active" badge — when the current app has its own bindings for this
    /// device, the global bindings are (partly) overridden.
    #[must_use]
    pub fn has_app_override(&self, device_key: &str, app: &str) -> bool {
        self.devices.get(device_key).is_some_and(|d| {
            overlay_for(&d.per_app_bindings, &self.apps, app)
                .is_some_and(|overlay| !overlay.is_empty())
        })
    }

    /// The key of the profile `device_key` runs the foreground application
    /// `app` under, matched as [`Self::effective_bindings`] matches it — the
    /// exact key, an `exe:<filename>` key, or an `app:<alias>` key — or `None`
    /// when the global bindings apply.
    #[must_use]
    pub fn app_profile_for(&self, device_key: &str, app: &str) -> Option<&str> {
        profile_key_for(
            &self.devices.get(device_key)?.per_app_bindings,
            &self.apps,
            app,
        )
    }

    /// The SmartShift wheel mode to write to `device_key` when the foreground
    /// application changes from `previous` to `current`, or `None` when the
    /// change must leave the wheel alone.
    ///
    /// - entering an application with a [`per_app_wheel`] entry → its mode;
    /// - leaving such an application for one without → the device's own
    ///   [`smartshift`] mode (`None` when the device has none saved);
    /// - moving between two applications without entries → `None`, so a manual
    ///   free-spin toggle is not undone by a focus change.
    ///
    /// Matching goes through the same `exe:` and `app:<alias>` fallbacks as
    /// per-app button profiles.
    ///
    /// [`per_app_wheel`]: crate::config::DeviceConfig::per_app_wheel
    /// [`smartshift`]: crate::config::DeviceConfig::smartshift
    #[must_use]
    pub fn per_app_wheel_switch(
        &self,
        device_key: &str,
        route_key: &str,
        previous: Option<&str>,
        current: Option<&str>,
    ) -> Option<WheelMode> {
        let device = self.devices.get(device_key)?;
        self.per_app_value_switch(&device.per_app_wheel, previous, current, || {
            device.effective_smartshift(route_key).map(|s| s.mode)
        })
    }

    /// The sensor DPI to write to `device_key` when the foreground application
    /// changes from `previous` to `current`, with the same enter / leave /
    /// leave-alone rule as [`Self::per_app_wheel_switch`]. Leaving a listed
    /// application restores the device's effective [`dpi`] on `route_key`.
    ///
    /// [`dpi`]: crate::config::DeviceConfig::dpi
    #[must_use]
    pub fn per_app_dpi_switch(
        &self,
        device_key: &str,
        route_key: &str,
        previous: Option<&str>,
        current: Option<&str>,
    ) -> Option<Dpi> {
        let device = self.devices.get(device_key)?;
        self.per_app_value_switch(&device.per_app_dpi, previous, current, || {
            device.effective_dpi(route_key)
        })
    }

    /// The one enter / leave / leave-alone decision behind every per-app
    /// device value: entering an application listed in `rules` selects its
    /// value; leaving one for an unlisted application selects `fallback`;
    /// moving between unlisted applications selects nothing, so a manual
    /// change survives the focus change.
    fn per_app_value_switch<T: Copy>(
        &self,
        rules: &BTreeMap<String, T>,
        previous: Option<&str>,
        current: Option<&str>,
        fallback: impl FnOnce() -> Option<T>,
    ) -> Option<T> {
        if rules.is_empty() {
            return None;
        }
        let rule = |app: Option<&str>| {
            app.and_then(|app| overlay_for(rules, &self.apps, app))
                .copied()
        };
        match (rule(previous), rule(current)) {
            (_, Some(value)) => Some(value),
            (Some(_), None) => fallback(),
            (None, None) => None,
        }
    }

    /// The first per-app profile, by device and then key, whose `app:` key
    /// names an alias [`Self::apps`] does not define, as `(device, key)`.
    /// Such a profile could never apply, so loading rejects it.
    #[cfg(feature = "fs")]
    pub(super) fn undefined_app_alias(&self) -> Option<(&str, &str)> {
        self.devices.iter().find_map(|(device_key, device)| {
            device
                .per_app_bindings
                .keys()
                .chain(device.action_ring.per_app.keys())
                .chain(device.per_app_wheel.keys())
                .chain(device.per_app_dpi.keys())
                .find(|key| self.apps.is_undefined_reference(key))
                .map(|key| (device_key.as_str(), key.as_str()))
        })
    }
}

#[cfg(test)]
mod per_app_wheel_tests {
    use super::super::{DeviceConfig, SmartShift};
    use super::*;
    use crate::hid::smartshift::SmartShiftAutoDisengage;

    const DEV: &str = "serial:test";
    const ROUTE: &str = "direct:046d:b034";

    fn config(default_mode: Option<WheelMode>) -> Config {
        let mut device = DeviceConfig::default();
        device
            .per_app_wheel
            .insert("exe:brave.exe".to_owned(), WheelMode::Free);
        device
            .per_app_wheel
            .insert("exe:code.exe".to_owned(), WheelMode::Ratchet);
        device.smartshift = default_mode.map(|mode| SmartShift {
            mode,
            auto_disengage: SmartShiftAutoDisengage::Permanent,
            tunable_torque: None,
        });
        let mut config = Config::default();
        config.devices.insert(DEV.to_owned(), device);
        config
    }

    #[test]
    fn entering_a_listed_app_selects_its_mode() {
        let c = config(Some(WheelMode::Ratchet));
        assert_eq!(
            c.per_app_wheel_switch(DEV, ROUTE, Some("exe:notepad.exe"), Some("exe:brave.exe")),
            Some(WheelMode::Free)
        );
        assert_eq!(
            c.per_app_wheel_switch(DEV, ROUTE, Some("exe:brave.exe"), Some("exe:code.exe")),
            Some(WheelMode::Ratchet)
        );
    }

    #[test]
    fn leaving_a_listed_app_restores_the_device_mode() {
        let c = config(Some(WheelMode::Ratchet));
        assert_eq!(
            c.per_app_wheel_switch(DEV, ROUTE, Some("exe:brave.exe"), Some("exe:notepad.exe")),
            Some(WheelMode::Ratchet)
        );
        assert_eq!(
            c.per_app_wheel_switch(DEV, ROUTE, Some("exe:brave.exe"), None),
            Some(WheelMode::Ratchet)
        );
    }

    #[test]
    fn leaving_without_a_saved_device_mode_writes_nothing() {
        let c = config(None);
        assert_eq!(
            c.per_app_wheel_switch(DEV, ROUTE, Some("exe:brave.exe"), Some("exe:notepad.exe")),
            None
        );
    }

    #[test]
    fn unlisted_to_unlisted_leaves_a_manual_toggle_alone() {
        let c = config(Some(WheelMode::Ratchet));
        assert_eq!(
            c.per_app_wheel_switch(
                DEV,
                ROUTE,
                Some("exe:notepad.exe"),
                Some("exe:explorer.exe")
            ),
            None
        );
    }

    #[test]
    fn windows_path_falls_back_to_the_exe_key() {
        let c = config(Some(WheelMode::Ratchet));
        assert_eq!(
            c.per_app_wheel_switch(
                DEV,
                ROUTE,
                None,
                Some(r"c:\program files\bravesoftware\brave-browser\application\brave.exe")
            ),
            Some(WheelMode::Free)
        );
    }

    #[test]
    fn per_app_dpi_enters_restores_and_leaves_alone() {
        let mut c = config(Some(WheelMode::Ratchet));
        let device = c.devices.get_mut(DEV).expect("device");
        device.dpi = Some(Dpi::new(3200));
        device
            .per_app_dpi
            .insert("exe:photoshop.exe".to_owned(), Dpi::new(1200));
        assert_eq!(
            c.per_app_dpi_switch(DEV, ROUTE, Some("exe:brave.exe"), Some("exe:photoshop.exe")),
            Some(Dpi::new(1200))
        );
        assert_eq!(
            c.per_app_dpi_switch(DEV, ROUTE, Some("exe:photoshop.exe"), Some("exe:brave.exe")),
            Some(Dpi::new(3200))
        );
        assert_eq!(
            c.per_app_dpi_switch(DEV, ROUTE, Some("exe:brave.exe"), Some("exe:notepad.exe")),
            None
        );
    }

    #[test]
    fn devices_without_rules_or_unknown_devices_write_nothing() {
        let c = config(Some(WheelMode::Ratchet));
        assert_eq!(
            c.per_app_wheel_switch("serial:other", ROUTE, None, Some("exe:brave.exe")),
            None
        );
    }
}
