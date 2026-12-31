//! The mode is a per-button fact read from the binding shape, never a separate
//! flag. Leaving it stashes the button's map in
//! [`DeviceConfig::disabled_gestures`](super::DeviceConfig::disabled_gestures),
//! so entering it again restores what the user had.

use super::Config;
use crate::binding::{
    Action, Binding, ButtonId, GestureDirection, default_binding, default_binding_for,
    default_gesture_binding,
};

impl Config {
    /// A button with no binding yet is seeded from its canonical
    /// [`default_binding_for`] — for [`ButtonId::GestureButton`] that is the full
    /// default direction map (including a [`GestureDirection::Click`]), so the
    /// merged map never persists a gesture binding whose click projection is a
    /// no-op.
    pub fn set_gesture_direction(
        &mut self,
        device_key: &str,
        button: ButtonId,
        direction: GestureDirection,
        action: Action,
    ) {
        if let Binding::Gesture(map) = self.ensure_gesture_binding(device_key, button) {
            map.insert(direction, action);
        }
    }

    /// Shared by [`Self::set_gesture_mode`] and [`Self::set_gesture_direction`] so
    /// the two promote a button into gesture mode identically.
    fn ensure_gesture_binding(&mut self, device_key: &str, button: ButtonId) -> &mut Binding {
        let entry = self
            .devices
            .entry(device_key.to_string())
            .or_default()
            .bindings
            .entry(button)
            .or_insert_with(|| default_binding_for(button));
        entry.upgrade_to_gesture();
        entry
    }

    /// A button with no stored binding answers by its canonical default
    /// ([`default_binding_for`]): the dedicated HID++ gesture button starts in
    /// gesture mode.
    ///
    /// Gesture mode is not exclusive: any number of buttons may gesture at once,
    /// each with its own direction map.
    #[must_use]
    pub fn is_gesture_mode(&self, device_key: &str, button: ButtonId) -> bool {
        self.devices
            .get(device_key)
            .and_then(|d| d.bindings.get(&button))
            .map_or_else(
                || default_binding_for(button).is_gesture(),
                Binding::is_gesture,
            )
    }

    /// Purely config-derived: callers cross it with the device's actual controls (a
    /// model without the dedicated gesture button simply never captures it).
    #[must_use]
    pub fn gesture_mode_buttons(&self, device_key: &str) -> Vec<ButtonId> {
        ButtonId::ALL
            .iter()
            .copied()
            .filter(|b| self.is_gesture_mode(device_key, *b))
            .collect()
    }

    /// Turning it off stashes the live map in [`DeviceConfig::disabled_gestures`],
    /// so an off/on round trip hands back the user's customized arms exactly.
    ///
    /// A map with no explicit `Click` demotes to the button's canonical
    /// [`default_binding`], so a demoted button always keeps a meaningful press. A
    /// button gesturing only by default (no stored binding) is pinned off with an
    /// explicit `Single` at its canonical default.
    ///
    /// [`DeviceConfig::disabled_gestures`]: super::DeviceConfig::disabled_gestures
    pub fn set_gesture_mode(&mut self, device_key: &str, button: ButtonId, enabled: bool) {
        if enabled {
            let device = self.devices.entry(device_key.to_string()).or_default();
            if let Some(map) = device.disabled_gestures.remove(&button) {
                device.bindings.insert(button, Binding::Gesture(map));
            } else {
                self.ensure_gesture_binding(device_key, button)
                    .fill_gesture_defaults();
            }
            return;
        }
        let device = self.devices.entry(device_key.to_string()).or_default();
        match device.bindings.get_mut(&button) {
            Some(binding) => {
                if let Binding::Gesture(map) = binding {
                    device.disabled_gestures.insert(button, map.clone());
                }
                binding.demote_to_single(default_binding(button));
            }
            None => {
                if default_binding_for(button).is_gesture() {
                    device.disabled_gestures.insert(
                        button,
                        GestureDirection::ALL
                            .iter()
                            .copied()
                            .map(|d| (d, default_gesture_binding(d)))
                            .collect(),
                    );
                    device
                        .bindings
                        .insert(button, Binding::Single(default_binding(button)));
                }
            }
        }
    }
}
