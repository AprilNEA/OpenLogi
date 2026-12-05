//! Long-press mode: whether holding a button runs an action of its own, and
//! the edit that switches it.
//!
//! Like wheel-hold, the mode is the binding's shape ([`Binding::LongPress`]),
//! never a separate flag. Switching it keeps the button's press action.
use super::Config;
use crate::binding::{Action, Binding, ButtonId, LongPressBinding, default_binding};

impl Config {
    /// The action holding `button` of `device_key` runs, when it is stored as
    /// a long press. No button has one by default.
    #[must_use]
    pub fn long_press_action(&self, device_key: &str, button: ButtonId) -> Option<&Action> {
        match self.stored_binding(device_key, button)? {
            Binding::LongPress(binding) => Some(binding.long()),
            _ => None,
        }
    }

    /// Give `button` of `device_key` the action `long` for holding it, or
    /// with `None` take the hold action away, keeping the action its press
    /// runs either way.
    ///
    /// `Some`: a button in gesture mode first leaves it through
    /// [`Self::set_gesture_mode`], which stashes its direction map, and keeps
    /// its `Click` action. A wheel-hold button stops holding the wheel,
    /// because the same hold cannot do both.
    ///
    /// `None`: demote a long press to a [`Binding::Single`] of its press
    /// action; any other binding is left alone.
    ///
    /// A no-op for a button without a hold action of its own
    /// ([`ButtonId::supports_long_press`]).
    pub fn set_long_press(&mut self, device_key: &str, button: ButtonId, long: Option<Action>) {
        if !button.supports_long_press() {
            return;
        }
        let Some(long) = long else {
            if let Some(Binding::LongPress(binding)) = self.stored_binding(device_key, button) {
                let press = binding.short().clone();
                self.set_binding(device_key, button, Binding::Single(press));
            }
            return;
        };
        if self.is_gesture_mode(device_key, button) {
            self.set_gesture_mode(device_key, button, false);
        }
        let press = self
            .stored_binding(device_key, button)
            .map_or_else(|| default_binding(button), Binding::click_action);
        self.set_binding(
            device_key,
            button,
            Binding::LongPress(LongPressBinding::new(press, long)),
        );
    }
}
