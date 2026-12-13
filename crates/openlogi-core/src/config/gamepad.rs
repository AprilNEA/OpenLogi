//! A mouse's virtual gamepad: the opt-in controller OpenLogi creates to stand
//! for a mouse with a haptic motor, so a game or browser can rumble the mouse
//! as it would a controller.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::Config;
use super::button_map::deserialize_button_map;
use super::device::{default_true, is_false, is_true};
use crate::binding::{ButtonId, GamepadButton, VIRTUAL_GAMEPAD_SUPPORTED};

/// One mouse's virtual gamepad settings, kept under the mouse's own
/// `[devices."<key>".gamepad]` table so turning the pad off and on again
/// keeps its button map.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GamepadConfig {
    /// Whether the agent creates the pad.
    #[serde(default, skip_serializing_if = "is_false")]
    pub enabled: bool,
    /// Whether a game's rumble plays on the mouse's haptic motor.
    #[serde(default = "default_true", skip_serializing_if = "is_true")]
    pub rumble: bool,
    /// The mouse buttons that press a gamepad button instead of running their
    /// binding while the pad is on.
    #[serde(
        default,
        deserialize_with = "deserialize_button_map",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub buttons: BTreeMap<ButtonId, GamepadButton>,
}

impl Default for GamepadConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            rumble: true,
            buttons: BTreeMap::new(),
        }
    }
}

impl GamepadConfig {
    /// Whether a gamepad button may take `button` over. The main clicks never
    /// do, so the pointer stays usable whatever the pad maps.
    #[must_use]
    pub const fn can_map(button: ButtonId) -> bool {
        !matches!(button, ButtonId::LeftClick | ButtonId::RightClick)
    }

    /// The mouse buttons the pad takes over, and the gamepad button each
    /// presses. A main click a hand-edited config maps is left out.
    pub fn mapped_buttons(&self) -> impl Iterator<Item = (ButtonId, GamepadButton)> + '_ {
        self.buttons
            .iter()
            .filter(|(button, _)| Self::can_map(**button))
            .map(|(button, gamepad)| (*button, *gamepad))
    }

    /// `skip_serializing_if` helper: an untouched pad stays out of
    /// `config.toml`.
    pub(super) fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl Config {
    /// `device_key`'s virtual gamepad, when it is switched on and this
    /// platform can create one.
    #[must_use]
    pub fn virtual_gamepad(&self, device_key: &str) -> Option<&GamepadConfig> {
        self.devices
            .get(device_key)
            .map(|device| &device.gamepad)
            .filter(|pad| VIRTUAL_GAMEPAD_SUPPORTED && pad.enabled)
    }

    /// Every device with a virtual gamepad switched on, by device key.
    pub fn virtual_gamepads(&self) -> impl Iterator<Item = (&str, &GamepadConfig)> {
        self.devices
            .keys()
            .filter_map(|key| Some((key.as_str(), self.virtual_gamepad(key)?)))
    }

    /// `device_key`'s gamepad settings as stored, whether or not it is on.
    #[must_use]
    pub fn gamepad_settings(&self, device_key: &str) -> GamepadConfig {
        self.devices
            .get(device_key)
            .map_or_else(GamepadConfig::default, |device| device.gamepad.clone())
    }

    /// Switch `device_key`'s virtual gamepad on or off.
    pub fn set_virtual_gamepad(&mut self, device_key: &str, enabled: bool) {
        self.devices
            .entry(device_key.to_string())
            .or_default()
            .gamepad
            .enabled = enabled;
    }

    /// Let a game's rumble reach `device_key`'s haptic motor, or not.
    pub fn set_gamepad_rumble(&mut self, device_key: &str, rumble: bool) {
        self.devices
            .entry(device_key.to_string())
            .or_default()
            .gamepad
            .rumble = rumble;
    }

    /// Map `button` on `device_key` to a gamepad button, or with `None` give
    /// it back its own binding. A button [`GamepadConfig::can_map`] refuses
    /// stays unmapped.
    pub fn set_gamepad_button(
        &mut self,
        device_key: &str,
        button: ButtonId,
        gamepad: Option<GamepadButton>,
    ) {
        let buttons = &mut self
            .devices
            .entry(device_key.to_string())
            .or_default()
            .gamepad
            .buttons;
        match gamepad {
            Some(gamepad) if GamepadConfig::can_map(button) => buttons.insert(button, gamepad),
            Some(_) => None,
            None => buttons.remove(&button),
        };
    }
}
