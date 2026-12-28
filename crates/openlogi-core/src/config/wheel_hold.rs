//! Wheel actions while holding Back or Forward, and the edit that switches them.
//!
//! Like gesture mode, the mode is the binding's shape
//! ([`Binding::WheelHold`]), never a separate flag. Switching it keeps the
//! button's click action, so a press without scrolling does what it did.
use super::Config;
use crate::binding::{Binding, ButtonId, HeldWheel, WheelHoldBinding, default_binding};

impl Config {
    /// Stored wheel action for `button` of `device_key`, if configured.
    #[must_use]
    pub fn wheel_hold(&self, device_key: &str, button: ButtonId) -> Option<HeldWheel> {
        match self.stored_binding(device_key, button) {
            Some(Binding::WheelHold(binding)) => Some(binding.wheel()),
            _ => None,
        }
    }

    /// Set or clear the wheel action for `button` of `device_key`, keeping
    /// the action its press runs.
    ///
    /// On: a button in gesture mode first leaves it through
    /// [`Self::set_gesture_mode`], which stashes its direction map so turning
    /// gestures on again restores it, and keeps its `Click` action. The
    /// resulting click action becomes the wheel-hold press; a long press
    /// keeps its short action and loses its long one, because the same
    /// release cannot decide both.
    ///
    /// Off: demote to a [`Binding::Single`] of the click action.
    ///
    /// A no-op for a button that cannot hold the wheel
    /// ([`ButtonId::supports_wheel_hold`]) and when the action already matches.
    pub fn set_wheel_hold(&mut self, device_key: &str, button: ButtonId, wheel: Option<HeldWheel>) {
        if !button.supports_wheel_hold() || self.wheel_hold(device_key, button) == wheel {
            return;
        }
        if wheel.is_some() && self.is_gesture_mode(device_key, button) {
            self.set_gesture_mode(device_key, button, false);
        }
        let click = self
            .stored_binding(device_key, button)
            .map_or_else(|| default_binding(button), Binding::click_action);
        let binding = if let Some(wheel) = wheel {
            Binding::WheelHold(WheelHoldBinding::new(click, wheel))
        } else {
            Binding::Single(click)
        };
        self.set_binding(device_key, button, binding);
    }

    fn stored_binding(&self, device_key: &str, button: ButtonId) -> Option<&Binding> {
        self.devices
            .get(device_key)
            .and_then(|device| device.bindings.get(&button))
    }
}
