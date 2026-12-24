//! A mouse's virtual gamepad: the option on the mouse that creates it, and
//! the settings its own device page edits. Both live in the mouse's config
//! entry ([`openlogi_core::config::GamepadConfig`]); the agent creates the pad.

use openlogi_core::binding::{ButtonId, GamepadButton};
use openlogi_core::config::GamepadConfig;

use super::events::StateEvents;
use super::{AppState, DeviceRecord, StateEvent};

/// The selected record's virtual gamepad, as its page shows it.
pub(crate) struct CurrentGamepad<'a> {
    /// The mouse the pad stands for, while it is listed.
    pub mouse: Option<&'a DeviceRecord>,
    pub settings: GamepadConfig,
}

impl AppState {
    /// Whether the selected device can stand for a virtual gamepad, and
    /// whether its gamepad is on: `None` for a device without a haptic motor
    /// to play a game's rumble on.
    #[must_use]
    pub(crate) fn current_virtual_gamepad_option(&self) -> Option<bool> {
        let record = self.current_record()?;
        let key = record.persistent_config_key()?;
        record
            .capabilities_or_presumed()
            .haptic_feedback
            .then(|| self.config.gamepad_settings(key).enabled)
    }

    /// Switch the selected mouse's virtual gamepad on or off. Its card
    /// appears or goes with the next inventory refresh.
    pub fn commit_virtual_gamepad(&mut self, enabled: bool) -> StateEvents {
        let Some(record) = self.current_record() else {
            return StateEvents::none();
        };
        let device = record.device_key();
        let Some(key) = record.persistent_config_key().map(str::to_owned) else {
            return StateEvents::none();
        };
        self.config
            .edit(|config| config.set_virtual_gamepad(&key, enabled));
        self.persist_and_reload("virtual gamepad");
        StateEvent::DeviceConfigChanged(device).into()
    }

    /// The selected record's virtual gamepad, when it is one.
    #[must_use]
    pub(crate) fn current_gamepad(&self) -> Option<CurrentGamepad<'_>> {
        let mouse_key = self.current_record()?.virtual_gamepad_of()?;
        Some(CurrentGamepad {
            mouse: self.gamepad_mouse(mouse_key),
            settings: self.config.gamepad_settings(mouse_key),
        })
    }

    /// Let a game's rumble reach the selected pad's mouse, or not.
    pub fn commit_gamepad_rumble(&mut self, rumble: bool) -> StateEvents {
        self.edit_current_gamepad("gamepad rumble", |config, key| {
            config.set_gamepad_rumble(key, rumble);
        })
    }

    /// Map `button` on the selected pad's mouse to `gamepad`, or with `None`
    /// give it back its own binding.
    pub fn commit_gamepad_button(
        &mut self,
        button: ButtonId,
        gamepad: Option<GamepadButton>,
    ) -> StateEvents {
        self.edit_current_gamepad("gamepad button", |config, key| {
            config.set_gamepad_button(key, button, gamepad);
        })
    }

    fn edit_current_gamepad(
        &mut self,
        what: &str,
        edit: impl FnOnce(&mut openlogi_core::config::Config, &str),
    ) -> StateEvents {
        let Some(record) = self.current_record() else {
            return StateEvents::none();
        };
        let pad = record.device_key();
        let Some(mouse_key) = record.virtual_gamepad_of().map(str::to_owned) else {
            return StateEvents::none();
        };
        self.config.edit(|config| edit(config, &mouse_key));
        self.persist_and_reload(what);
        // The mouse's page shows a mapped button's new binding.
        let mouse = self
            .gamepad_mouse(&mouse_key)
            .map(|mouse| StateEvent::BindingsChanged(mouse.device_key()));
        StateEvents::from(StateEvent::DeviceConfigChanged(pad)).and(mouse)
    }

    /// The listed mouse whose config key is `mouse_key`.
    fn gamepad_mouse(&self, mouse_key: &str) -> Option<&DeviceRecord> {
        self.devices
            .records
            .iter()
            .find(|record| record.config_key == mouse_key)
    }
}
