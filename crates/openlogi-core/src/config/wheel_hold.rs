//! Like gesture mode, the mode is the binding's shape ([`Binding::WheelHold`]),
//! never a separate flag. Switching it keeps the button's click action, so a
//! press without scrolling does what it did.
use super::DeviceConfig;
use crate::binding::{Binding, ButtonId, WheelHoldBinding, default_binding};

impl DeviceConfig {
    /// No button holds the wheel by default.
    #[must_use]
    pub fn is_wheel_hold(&self, button: ButtonId) -> bool {
        self.bindings
            .get(&button)
            .is_some_and(Binding::is_wheel_hold)
    }

    /// A button in gesture mode first leaves it through [`Self::set_gesture_mode`],
    /// which stashes its direction map so turning gestures on again restores it. A
    /// long press keeps its short action and loses its long one, because the same
    /// release cannot decide both.
    ///
    /// A no-op for a button that cannot hold the wheel
    /// ([`ButtonId::supports_wheel_hold`]).
    pub fn set_wheel_hold(&mut self, button: ButtonId, enabled: bool) {
        if !button.supports_wheel_hold() || self.is_wheel_hold(button) == enabled {
            return;
        }
        if enabled && self.is_gesture_mode(button) {
            self.set_gesture_mode(button, false);
        }
        let click = self
            .bindings
            .get(&button)
            .map_or_else(|| default_binding(button), Binding::click_action);
        let binding = if enabled {
            Binding::WheelHold(WheelHoldBinding::horizontal_scroll(click))
        } else {
            Binding::Single(click)
        };
        self.bindings.insert(button, binding);
    }
}
