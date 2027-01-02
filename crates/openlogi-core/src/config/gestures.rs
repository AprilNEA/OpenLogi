//! The mode is a per-button fact read from the binding shape, never a separate
//! flag. Leaving it stashes the button's map in
//! [`DeviceConfig::disabled_gestures`](super::DeviceConfig::disabled_gestures),
//! so entering it again restores what the user had.

use super::DeviceConfig;
use crate::binding::{
    Action, Binding, ButtonId, GamingLayout, GestureDirection, default_binding_for,
    default_binding_on,
};

impl DeviceConfig {
    /// A button with no binding yet is seeded from its canonical
    /// [`default_binding_for`] — for [`ButtonId::GestureButton`] that is the full
    /// default direction map (including a [`GestureDirection::Click`]), so the
    /// merged map never persists a gesture binding whose click projection is a
    /// no-op.
    pub fn set_gesture_direction(
        &mut self,
        button: ButtonId,
        direction: GestureDirection,
        action: Action,
    ) {
        if let Binding::Gesture(map) = self.ensure_gesture_binding(None, button) {
            map.insert(direction, action);
        }
    }

    /// Shared by [`Self::set_gesture_mode_on`] and [`Self::set_gesture_direction`]
    /// so the two promote a button into gesture mode identically.
    fn ensure_gesture_binding(
        &mut self,
        layout: Option<&GamingLayout>,
        button: ButtonId,
    ) -> &mut Binding {
        let entry = self.bindings.entry(button).or_insert_with(|| {
            layout
                .and_then(|layout| layout.stock_action(button))
                .map_or_else(|| default_binding_for(button), Binding::Single)
        });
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
    pub fn is_gesture_mode(&self, button: ButtonId) -> bool {
        self.bindings.get(&button).map_or_else(
            || default_binding_for(button).is_gesture(),
            Binding::is_gesture,
        )
    }

    /// Turning it off stashes the live map in [`DeviceConfig::disabled_gestures`],
    /// so an off/on round trip hands back the user's customized arms exactly.
    ///
    /// A map with no explicit `Click` demotes to the button's canonical
    /// [`default_binding_on`], so a demoted button always keeps a meaningful press.
    /// A button gesturing only by default (no stored binding) is pinned off with an
    /// explicit `Single` at its canonical default.
    ///
    /// [`DeviceConfig::disabled_gestures`]: super::DeviceConfig::disabled_gestures
    pub fn set_gesture_mode(&mut self, button: ButtonId, enabled: bool) {
        self.set_gesture_mode_on(None, button, enabled);
    }

    /// [`Self::set_gesture_mode`] for a G-series mouse, whose `layout` names
    /// the click a G button starts gesturing with and goes back to.
    pub fn set_gesture_mode_on(
        &mut self,
        layout: Option<&GamingLayout>,
        button: ButtonId,
        enabled: bool,
    ) {
        if enabled {
            if let Some(map) = self.disabled_gestures.remove(&button) {
                self.bindings.insert(button, Binding::Gesture(map));
            } else {
                self.ensure_gesture_binding(layout, button)
                    .fill_gesture_defaults();
            }
            return;
        }
        match self.bindings.get_mut(&button) {
            Some(binding) => {
                if let Binding::Gesture(map) = binding {
                    self.disabled_gestures.insert(button, map.clone());
                }
                binding.demote_to_single(default_binding_on(layout, button));
            }
            None => {
                if let Binding::Gesture(map) = default_binding_for(button) {
                    self.disabled_gestures.insert(button, map);
                    self.bindings
                        .insert(button, Binding::Single(default_binding_on(layout, button)));
                }
            }
        }
    }
}
