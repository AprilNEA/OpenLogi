//! A Logitech receiver reports its keyboard on the node the hook grabs for its
//! mouse, so Esc and the F-keys pass through here.

use evdev::{EventSummary, InputEvent, KeyCode};
use openlogi_core::config::FunctionKey;

use crate::{KeyEvent, KeyModifiers};

/// Each side its own bit, so releasing one Ctrl while the other stays down
/// keeps Ctrl held.
const MODIFIERS: [KeyCode; 8] = [
    KeyCode::KEY_LEFTSHIFT,
    KeyCode::KEY_RIGHTSHIFT,
    KeyCode::KEY_LEFTCTRL,
    KeyCode::KEY_RIGHTCTRL,
    KeyCode::KEY_LEFTALT,
    KeyCode::KEY_RIGHTALT,
    KeyCode::KEY_LEFTMETA,
    KeyCode::KEY_RIGHTMETA,
];

/// Each device thread owns one: the modifiers it tracks are that device's.
#[derive(Debug, Default)]
pub(super) struct FunctionKeys {
    /// One bit per entry of [`MODIFIERS`].
    modifiers: u8,
    held: Vec<(KeyCode, u16)>,
}

impl FunctionKeys {
    /// Auto-repeat (value 2) is a press, as on the other platforms.
    pub(super) fn key(&mut self, event: &InputEvent) -> Option<KeyEvent> {
        let EventSummary::Key(_, key, value) = event.destructure() else {
            return None;
        };
        let pressed = value != 0;
        if let Some(bit) = MODIFIERS.iter().position(|modifier| *modifier == key) {
            let mask = 1 << bit;
            if pressed {
                self.modifiers |= mask;
            } else {
                self.modifiers &= !mask;
            }
            return None;
        }
        let keycode = function_key(key)?.keycode();
        self.held.retain(|(held, _)| *held != key);
        if pressed {
            self.held.push((key, keycode));
        }
        Some(KeyEvent {
            keycode,
            pressed,
            modifiers: self.modifiers(),
        })
    }

    /// The device is gone or no longer grabbed, so no key-up will come for the held
    /// keys.
    pub(super) fn release_held(&mut self) -> Vec<KeyEvent> {
        let modifiers = self.modifiers();
        self.held
            .drain(..)
            .map(|(_, keycode)| KeyEvent {
                keycode,
                pressed: false,
                modifiers,
            })
            .collect()
    }

    fn modifiers(&self) -> KeyModifiers {
        let held = |pair: u8| self.modifiers & (0b11 << (pair * 2)) != 0;
        KeyModifiers {
            shift: held(0),
            control: held(1),
            option: held(2),
            command: held(3),
        }
    }
}

/// Linux numbers F1–F10, F11–F12 and F13–F24 in three separate runs; a key past
/// F19 maps once `FunctionKey` grows it.
fn function_key(key: KeyCode) -> Option<FunctionKey> {
    let n = match key.0 {
        1 => return Some(FunctionKey::Esc),
        code @ 59..=68 => code - 58,
        code @ 87..=88 => code - 76,
        code @ 183..=194 => code - 170,
        _ => return None,
    };
    FunctionKey::nth_f(n)
}

#[cfg(test)]
mod tests {
    use evdev::EventType;

    use super::*;

    fn key(code: KeyCode, value: i32) -> InputEvent {
        InputEvent::new(EventType::KEY.0, code.0, value)
    }

    #[test]
    fn evdev_keys_map_onto_the_function_row() {
        assert_eq!(function_key(KeyCode::KEY_ESC), Some(FunctionKey::Esc));
        assert_eq!(function_key(KeyCode::KEY_F1), Some(FunctionKey::F1));
        assert_eq!(function_key(KeyCode::KEY_F10), Some(FunctionKey::F10));
        assert_eq!(function_key(KeyCode::KEY_F11), Some(FunctionKey::F11));
        assert_eq!(function_key(KeyCode::KEY_F12), Some(FunctionKey::F12));
        assert_eq!(function_key(KeyCode::KEY_F13), FunctionKey::nth_f(13));
        assert_eq!(function_key(KeyCode::KEY_F24), FunctionKey::nth_f(24));
        assert_eq!(function_key(KeyCode::KEY_A), None);
    }

    #[test]
    fn a_modifier_stays_held_until_both_sides_release() {
        let mut keys = FunctionKeys::default();
        assert_eq!(keys.key(&key(KeyCode::KEY_LEFTCTRL, 1)), None);
        assert_eq!(keys.key(&key(KeyCode::KEY_RIGHTCTRL, 1)), None);
        assert_eq!(keys.key(&key(KeyCode::KEY_LEFTCTRL, 0)), None);
        let f1 = keys
            .key(&key(KeyCode::KEY_F1, 1))
            .expect("F1 is a function key");
        assert!(f1.modifiers.control, "right Ctrl is still down");
        assert_eq!(keys.key(&key(KeyCode::KEY_RIGHTCTRL, 0)), None);
        let f1 = keys
            .key(&key(KeyCode::KEY_F1, 0))
            .expect("F1 is a function key");
        assert!(!f1.pressed && !f1.modifiers.control);
    }

    #[test]
    fn only_keys_still_held_are_released_at_the_end() {
        let mut keys = FunctionKeys::default();
        keys.key(&key(KeyCode::KEY_F1, 1));
        keys.key(&key(KeyCode::KEY_F1, 2));
        keys.key(&key(KeyCode::KEY_F2, 1));
        keys.key(&key(KeyCode::KEY_F2, 0));
        let released = keys.release_held();
        assert_eq!(
            released,
            [KeyEvent {
                keycode: FunctionKey::F1.keycode(),
                pressed: false,
                modifiers: KeyModifiers::default(),
            }],
            "F1 once, despite its repeat; F2 was released"
        );
        assert!(keys.release_held().is_empty());
    }
}
