//! Manual device modes (named binding layers) and their resolution rules.
//!
//! A device may define a base [`DeviceConfig::bindings`] map alongside any
//! number of named [`DeviceConfig::modes`]. When a mode is active, its bindings
//! overlay the base `bindings` map (so buttons omitted from the mode fall
//! through to the base map), and [`DeviceConfig::per_app_bindings`] still
//! overlays on top of the active mode.
//!
//! [`DeviceConfig::default_mode`] names the device's initial/base layer (for
//! example `"productivity"`). When omitted, [`BASE_MODE_NAME`] (`"default"`)
//! identifies the base layer.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::button_map::deserialize_button_map;
use super::{Config, DeviceConfig};
use crate::app::overlay_for;
use crate::binding::{Binding, ButtonId};

/// Fallback name for a device's base [`DeviceConfig::bindings`] layer when
/// [`DeviceConfig::default_mode`] is unset.
pub const BASE_MODE_NAME: &str = "default";

/// One named binding layer under `[devices.<id>.modes.<name>]`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeConfig {
    /// Button bindings active while this mode is selected. Buttons omitted here
    /// fall through to the device's base [`DeviceConfig::bindings`].
    #[serde(
        default,
        deserialize_with = "deserialize_button_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub bindings: BTreeMap<ButtonId, Binding>,
}

/// Normalize a user-supplied mode name, returning `None` for empty/whitespace-only
/// names.
#[must_use]
pub fn normalize_mode_name(name: &str) -> Option<&str> {
    let trimmed = name.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

impl DeviceConfig {
    /// Name of the device's base/default mode: [`Self::default_mode`] when set,
    /// otherwise [`BASE_MODE_NAME`].
    #[must_use]
    pub fn base_mode_name(&self) -> &str {
        self.default_mode
            .as_deref()
            .and_then(normalize_mode_name)
            .unwrap_or(BASE_MODE_NAME)
    }

    /// Whether this device declares any manual modes or an explicit default mode
    /// name.
    #[must_use]
    pub fn has_modes(&self) -> bool {
        self.default_mode
            .as_deref()
            .and_then(normalize_mode_name)
            .is_some()
            || !self.modes.is_empty()
    }

    /// Ordered list of selectable mode names for this device: the base mode
    /// name first, followed by every named entry in [`Self::modes`] in sorted
    /// order (without duplicating the base name).
    #[must_use]
    pub fn available_modes(&self) -> Vec<String> {
        let base = self.base_mode_name();
        let mut out = Vec::with_capacity(self.modes.len() + 1);
        out.push(base.to_owned());
        for name in self.modes.keys() {
            if name != base {
                out.push(name.clone());
            }
        }
        out
    }

    /// Whether `name` is a valid mode for this device (either its base mode
    /// name or a key in [`Self::modes`]).
    #[must_use]
    pub fn has_mode(&self, name: &str) -> bool {
        let Some(name) = normalize_mode_name(name) else {
            return false;
        };
        name == self.base_mode_name() || self.modes.contains_key(name)
    }

    /// Validate a direct mode switch (`SetMode`) to `target`.
    ///
    /// Returns the normalized target mode name if it exists on this device.
    #[must_use]
    pub fn resolve_set_mode(&self, target: &str) -> Option<String> {
        let target = normalize_mode_name(target)?;
        self.has_mode(target).then(|| target.to_owned())
    }

    /// Compute the next mode for `CycleModes(candidates)` given the device's
    /// `current` active mode (`None` means the base mode).
    ///
    /// When `candidates` is empty, cycles through [`Self::available_modes`].
    /// Unknown mode names in `candidates` are ignored so a deleted mode cannot
    /// wedge a cycle button. Returns `None` when no valid mode exists or when
    /// only the current mode is available.
    #[must_use]
    pub fn resolve_cycle_modes(
        &self,
        current: Option<&str>,
        candidates: &[String],
    ) -> Option<String> {
        let pool: Vec<String> = if candidates.is_empty() {
            if !self.has_modes() {
                return None;
            }
            self.available_modes()
        } else {
            let mut valid = Vec::with_capacity(candidates.len());
            for candidate in candidates {
                if let Some(name) = normalize_mode_name(candidate)
                    && self.has_mode(name)
                    && !valid.iter().any(|existing| existing == name)
                {
                    valid.push(name.to_owned());
                }
            }
            valid
        };

        if pool.is_empty() {
            return None;
        }
        let active = current
            .filter(|name| self.has_mode(name))
            .unwrap_or_else(|| self.base_mode_name());

        if let Some(index) = pool.iter().position(|name| name == active) {
            if pool.len() == 1 {
                return None;
            }
            Some(pool[(index + 1) % pool.len()].clone())
        } else {
            Some(pool[0].clone())
        }
    }

    /// Compute the next mode for `ToggleMode { from, to }` given the device's
    /// `current` active mode (`None` means the base mode).
    ///
    /// Switches from `to` back to `from`, and from any other mode (including
    /// `from`) to `to`. Returns `None` if the chosen destination mode does not
    /// exist on this device or equals the active mode.
    #[must_use]
    pub fn resolve_toggle_mode(
        &self,
        current: Option<&str>,
        from: &str,
        to: &str,
    ) -> Option<String> {
        let from = normalize_mode_name(from)?;
        let to = normalize_mode_name(to)?;
        let active = current
            .filter(|name| self.has_mode(name))
            .unwrap_or_else(|| self.base_mode_name());

        let target = if active == to { from } else { to };
        (target != active && self.has_mode(target)).then(|| target.to_owned())
    }
}

impl Config {
    /// Resolve the effective binding map for `device_key`, layering:
    /// 1. the device's base [`DeviceConfig::bindings`],
    /// 2. the active manual mode's [`ModeConfig::bindings`] (defaulting to
    ///    [`DeviceConfig::default_mode`] when `mode` is `None`),
    /// 3. the per-application [`DeviceConfig::per_app_bindings`] entry for
    ///    `bundle_id` (if any), which takes precedence over both base and mode
    ///    bindings.
    ///
    /// Returns an empty map when the device has no recorded entry yet.
    #[must_use]
    pub fn effective_bindings_for_mode(
        &self,
        device_key: &str,
        mode: Option<&str>,
        bundle_id: Option<&str>,
    ) -> BTreeMap<ButtonId, Binding> {
        let Some(device) = self.devices.get(device_key) else {
            return BTreeMap::new();
        };
        let mut out = device.bindings.clone();
        let active_mode = mode
            .and_then(normalize_mode_name)
            .or_else(|| device.default_mode.as_deref().and_then(normalize_mode_name));
        if let Some(name) = active_mode
            && let Some(mode_cfg) = device.modes.get(name)
        {
            for (button, binding) in &mode_cfg.bindings {
                out.insert(*button, binding.clone());
            }
        }
        if let Some(bid) = bundle_id
            && let Some(overlay) = overlay_for(&device.per_app_bindings, &self.apps, bid)
        {
            for (button, action) in overlay {
                out.insert(*button, Binding::Single(action.clone()));
            }
        }
        out
    }

    /// Configured explicit default mode name for `device_key`, if any.
    #[must_use]
    pub fn default_mode(&self, device_key: &str) -> Option<&str> {
        self.devices
            .get(device_key)?
            .default_mode
            .as_deref()
            .and_then(normalize_mode_name)
    }

    /// Base mode name for `device_key` ([`DeviceConfig::base_mode_name`], or
    /// [`BASE_MODE_NAME`] when the device has no config entry yet).
    #[must_use]
    pub fn base_mode_name(&self, device_key: &str) -> &str {
        self.devices
            .get(device_key)
            .map_or(BASE_MODE_NAME, DeviceConfig::base_mode_name)
    }

    /// Whether `device_key` has any manual modes configured.
    #[must_use]
    pub fn device_has_modes(&self, device_key: &str) -> bool {
        self.devices
            .get(device_key)
            .is_some_and(DeviceConfig::has_modes)
    }

    /// Ordered list of selectable mode names for `device_key`.
    #[must_use]
    pub fn available_modes(&self, device_key: &str) -> Vec<String> {
        self.devices.get(device_key).map_or_else(
            || vec![BASE_MODE_NAME.to_owned()],
            DeviceConfig::available_modes,
        )
    }

    /// Every named mode entry stored under `[devices.<key>.modes]` in key order.
    pub fn device_modes(&self, device_key: &str) -> impl Iterator<Item = &str> {
        self.devices
            .get(device_key)
            .into_iter()
            .flat_map(|device| device.modes.keys().map(String::as_str))
    }

    /// The bindings authored directly under mode `mode` for `device_key`, if
    /// that named mode exists.
    #[must_use]
    pub fn mode_bindings(
        &self,
        device_key: &str,
        mode: &str,
    ) -> Option<&BTreeMap<ButtonId, Binding>> {
        Some(&self.devices.get(device_key)?.modes.get(mode)?.bindings)
    }

    /// Set or clear [`DeviceConfig::default_mode`] for `device_key`.
    pub fn set_default_mode(&mut self, device_key: &str, mode: Option<&str>) {
        let normalized = mode.and_then(normalize_mode_name).map(str::to_owned);
        self.devices
            .entry(device_key.to_owned())
            .or_default()
            .default_mode = normalized;
    }

    /// Create an empty named mode under `device_key`. Returns `false` if the
    /// name is empty, matches the base mode name, or already exists.
    pub fn create_mode(&mut self, device_key: &str, mode: &str) -> bool {
        let Some(name) = normalize_mode_name(mode) else {
            return false;
        };
        let device = self.devices.entry(device_key.to_owned()).or_default();
        if name == device.base_mode_name() || device.modes.contains_key(name) {
            return false;
        }
        device.modes.insert(name.to_owned(), ModeConfig::default());
        true
    }

    /// Delete named mode `mode` from `device_key`. Returns `true` if removed.
    /// If `default_mode` pointed at `mode`, clears `default_mode`.
    pub fn remove_mode(&mut self, device_key: &str, mode: &str) -> bool {
        let Some(device) = self.devices.get_mut(device_key) else {
            return false;
        };
        let removed = device.modes.remove(mode).is_some();
        if removed && device.default_mode.as_deref() == Some(mode) {
            device.default_mode = None;
        }
        removed
    }

    /// Rename a named mode under `device_key`. Returns `false` if `old_name`
    /// does not exist, `new_name` is empty, or `new_name` collides with an
    /// existing mode or the base mode name.
    pub fn rename_mode(&mut self, device_key: &str, old_name: &str, new_name: &str) -> bool {
        let Some(new_name) = normalize_mode_name(new_name) else {
            return false;
        };
        let Some(device) = self.devices.get_mut(device_key) else {
            return false;
        };
        if old_name == new_name
            || !device.modes.contains_key(old_name)
            || device.modes.contains_key(new_name)
            || (new_name == device.base_mode_name()
                && device.default_mode.as_deref() != Some(old_name))
        {
            return false;
        }
        if let Some(mode_cfg) = device.modes.remove(old_name) {
            device.modes.insert(new_name.to_owned(), mode_cfg);
            if device.default_mode.as_deref() == Some(old_name) {
                device.default_mode = Some(new_name.to_owned());
            }
            return true;
        }
        false
    }

    /// Set or clear one button binding inside named mode `mode` for
    /// `device_key`. Creates the mode entry when inserting a binding.
    pub fn set_mode_binding(
        &mut self,
        device_key: &str,
        mode: &str,
        button: ButtonId,
        binding: Option<Binding>,
    ) {
        let Some(name) = normalize_mode_name(mode) else {
            return;
        };
        let device = self.devices.entry(device_key.to_owned()).or_default();
        match binding {
            Some(binding) => {
                device
                    .modes
                    .entry(name.to_owned())
                    .or_default()
                    .bindings
                    .insert(button, binding);
            }
            None => {
                if let Some(mode_cfg) = device.modes.get_mut(name) {
                    mode_cfg.bindings.remove(&button);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::{Action, GestureDirection};
    use crate::config::SCHEMA_VERSION;

    fn sample_toml() -> String {
        format!(
            r#"schema_version = {SCHEMA_VERSION}

[devices."unit:01231d37"]
custom_name = "MX Master 3S"
default_mode = "productivity"

[devices."unit:01231d37".bindings]
Back = "BrowserBack"
Forward = "BrowserForward"
MiddleClick = "MissionControl"
DpiToggle = {{ CycleModes = ["productivity", "media", "editing"] }}

[devices."unit:01231d37".modes.media.bindings]
MiddleClick = "PlayPause"
Back = "PrevTrack"
Forward = "NextTrack"
DpiToggle = {{ CycleModes = ["productivity", "media", "editing"] }}

[devices."unit:01231d37".modes.editing.bindings]
MiddleClick = "Undo"
Back = "Redo"
"#
        )
    }

    #[test]
    fn parses_feature_request_toml_and_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let cfg: Config = toml::from_str(&sample_toml())?;
        let key = "unit:01231d37";
        assert_eq!(cfg.default_mode(key), Some("productivity"));
        assert_eq!(cfg.base_mode_name(key), "productivity");
        assert_eq!(
            cfg.available_modes(key),
            vec!["productivity", "editing", "media"]
        );

        let serialized = toml::to_string(&cfg)?;
        let reparsed: Config = toml::from_str(&serialized)?;
        assert_eq!(reparsed.devices[key], cfg.devices[key]);
        Ok(())
    }

    #[test]
    fn active_mode_overlays_base_and_per_app_overlays_active_mode()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut cfg: Config = toml::from_str(&sample_toml())?;
        let key = "unit:01231d37";
        cfg.set_per_app_binding(
            key,
            "com.google.Chrome",
            ButtonId::MiddleClick,
            Some(Action::NewTab),
        );

        // Base mode ("productivity")
        let base = cfg.effective_bindings_for_mode(key, None, None);
        assert_eq!(
            base.get(&ButtonId::MiddleClick),
            Some(&Binding::Single(Action::MissionControl))
        );
        assert_eq!(
            base.get(&ButtonId::Back),
            Some(&Binding::Single(Action::BrowserBack))
        );

        // Editing mode overlays MiddleClick + Back, while Forward and DpiToggle
        // fall through from base bindings.
        let editing = cfg.effective_bindings_for_mode(key, Some("editing"), None);
        assert_eq!(
            editing.get(&ButtonId::MiddleClick),
            Some(&Binding::Single(Action::Undo))
        );
        assert_eq!(
            editing.get(&ButtonId::Back),
            Some(&Binding::Single(Action::Redo))
        );
        assert_eq!(
            editing.get(&ButtonId::Forward),
            Some(&Binding::Single(Action::BrowserForward))
        );
        assert_eq!(
            editing.get(&ButtonId::DpiToggle),
            Some(&Binding::Single(Action::CycleModes(vec![
                "productivity".into(),
                "media".into(),
                "editing".into(),
            ])))
        );

        // Per-app binding overrides the active mode on MiddleClick, while Back
        // still comes from the active editing mode and Forward from base.
        let chrome_editing =
            cfg.effective_bindings_for_mode(key, Some("editing"), Some("com.google.Chrome"));
        assert_eq!(
            chrome_editing.get(&ButtonId::MiddleClick),
            Some(&Binding::Single(Action::NewTab))
        );
        assert_eq!(
            chrome_editing.get(&ButtonId::Back),
            Some(&Binding::Single(Action::Redo))
        );
        assert_eq!(
            chrome_editing.get(&ButtonId::Forward),
            Some(&Binding::Single(Action::BrowserForward))
        );
        Ok(())
    }

    #[test]
    fn cycle_set_and_toggle_mode_transitions() -> Result<(), Box<dyn std::error::Error>> {
        let cfg: Config = toml::from_str(&sample_toml())?;
        let device = &cfg.devices["unit:01231d37"];

        let order = vec![
            "productivity".to_owned(),
            "media".to_owned(),
            "editing".to_owned(),
        ];
        assert_eq!(
            device.resolve_cycle_modes(None, &order),
            Some("media".to_owned())
        );
        assert_eq!(
            device.resolve_cycle_modes(Some("media"), &order),
            Some("editing".to_owned())
        );
        assert_eq!(
            device.resolve_cycle_modes(Some("editing"), &order),
            Some("productivity".to_owned())
        );

        // Empty candidate list cycles all configured modes in canonical order.
        assert_eq!(
            device.resolve_cycle_modes(None, &[]),
            Some("editing".to_owned())
        );
        assert_eq!(
            device.resolve_cycle_modes(Some("editing"), &[]),
            Some("media".to_owned())
        );
        assert_eq!(
            device.resolve_cycle_modes(Some("media"), &[]),
            Some("productivity".to_owned())
        );

        // Unknown entries in explicit list are skipped.
        let with_unknown = vec![
            "productivity".to_owned(),
            "ghost".to_owned(),
            "media".to_owned(),
        ];
        assert_eq!(
            device.resolve_cycle_modes(Some("productivity"), &with_unknown),
            Some("media".to_owned())
        );

        // SetMode accepts base and named modes, rejects unknown.
        assert_eq!(device.resolve_set_mode("media"), Some("media".to_owned()));
        assert_eq!(
            device.resolve_set_mode("productivity"),
            Some("productivity".to_owned())
        );
        assert_eq!(device.resolve_set_mode("unknown"), None);

        // ToggleMode flips between from and to, and enters `to` from a third mode.
        assert_eq!(
            device.resolve_toggle_mode(Some("productivity"), "productivity", "media"),
            Some("media".to_owned())
        );
        assert_eq!(
            device.resolve_toggle_mode(Some("media"), "productivity", "media"),
            Some("productivity".to_owned())
        );
        assert_eq!(
            device.resolve_toggle_mode(Some("editing"), "productivity", "media"),
            Some("media".to_owned())
        );
        Ok(())
    }

    #[test]
    fn mode_crud_and_gesture_bindings_in_modes() {
        let mut cfg = Config::default();
        let key = "mouse";
        assert!(cfg.create_mode(key, "media"));
        assert!(!cfg.create_mode(key, "media"));
        assert!(!cfg.create_mode(key, BASE_MODE_NAME));
        assert!(!cfg.create_mode(key, "   "));

        let mut gesture = BTreeMap::new();
        gesture.insert(GestureDirection::Click, Action::PlayPause);
        gesture.insert(GestureDirection::Right, Action::NextTrack);
        cfg.set_mode_binding(
            key,
            "media",
            ButtonId::GestureButton,
            Some(Binding::Gesture(gesture.clone())),
        );
        assert_eq!(
            cfg.effective_bindings_for_mode(key, Some("media"), None)
                .get(&ButtonId::GestureButton),
            Some(&Binding::Gesture(gesture))
        );

        assert!(cfg.rename_mode(key, "media", "playback"));
        assert!(cfg.mode_bindings(key, "media").is_none());
        assert!(cfg.mode_bindings(key, "playback").is_some());

        cfg.set_mode_binding(key, "playback", ButtonId::GestureButton, None);
        assert!(cfg.mode_bindings(key, "playback").unwrap().is_empty());

        assert!(cfg.remove_mode(key, "playback"));
        assert!(cfg.mode_bindings(key, "playback").is_none());
    }

    #[test]
    fn mode_actions_round_trip_in_toml() -> Result<(), Box<dyn std::error::Error>> {
        let doc = format!(
            r#"schema_version = {SCHEMA_VERSION}

[keyboard.bindings]
"cmd+shift+f1" = {{ SetMode = "media" }}
"cmd+shift+f2" = {{ ToggleMode = {{ from = "productivity", to = "media" }} }}
"cmd+shift+f3" = {{ CycleModes = [] }}
"#
        );
        let cfg: Config = toml::from_str(&doc)?;
        assert_eq!(cfg.keyboard.bindings.len(), 3);
        let values: Vec<&Action> = cfg.keyboard.bindings.values().collect();
        assert!(values.contains(&&Action::SetMode("media".into())));
        assert!(values.contains(&&Action::ToggleMode {
            from: "productivity".into(),
            to: "media".into(),
        }));
        assert!(values.contains(&&Action::CycleModes(Vec::new())));
        Ok(())
    }
}
