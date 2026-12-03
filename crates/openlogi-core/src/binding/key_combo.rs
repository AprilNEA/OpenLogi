//! Platform-neutral keyboard shortcut vocabulary and parser.

use std::str::FromStr;

use nutype::nutype;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use thiserror::Error;

use super::modifiers::Modifiers;

/// USB HID keyboard usage supported by custom shortcuts.
///
/// Persisting a standard HID usage keeps the config independent of macOS
/// virtual keys, Linux evdev codes, and Windows virtual-key codes. Unknown
/// values are rejected during deserialization rather than silently ignored.
#[nutype(
    const_fn,
    validate(with = validate_keyboard_usage, error = KeyboardUsageError),
    derive(Clone, Copy, Debug, PartialEq, Eq, Hash, TryFrom, Into, Serialize, Deserialize),
)]
pub struct KeyboardUsage(u8);

impl KeyboardUsage {
    /// Modifier family of a sided USB modifier key.
    #[must_use]
    pub const fn modifier(self) -> Option<Modifiers> {
        match self.code() {
            0xe0 | 0xe4 => Some(Modifiers::CONTROL),
            0xe1 | 0xe5 => Some(Modifiers::SHIFT),
            0xe2 | 0xe6 => Some(Modifiers::OPTION),
            0xe3 | 0xe7 => Some(Modifiers::SUPER),
            _ => None,
        }
    }

    /// Raw USB HID usage ID for platform injection backends.
    #[must_use]
    pub const fn code(self) -> u8 {
        self.into_inner()
    }

    /// The character this key types without modifiers on a US layout, for
    /// backends that must find the key typing it under the user's layout.
    /// `None` for keys a layout never moves: function, arrow, and editing
    /// keys keep their position.
    #[must_use]
    pub fn ascii_char(self) -> Option<char> {
        let code = self.into_inner();
        match code {
            0x04..=0x1d => Some(char::from(b'a' + code - 0x04)),
            0x1e..=0x26 => Some(char::from(b'1' + code - 0x1e)),
            0x27 => Some('0'),
            0x2d => Some('-'),
            0x2e => Some('='),
            0x2f => Some('['),
            0x30 => Some(']'),
            0x31 => Some('\\'),
            0x33 => Some(';'),
            0x34 => Some('\''),
            0x35 => Some('`'),
            0x36 => Some(','),
            0x37 => Some('.'),
            0x38 => Some('/'),
            _ => None,
        }
    }

    /// Shortcut keys whose positions can change with the typing layout.
    pub fn typing_keys() -> impl Iterator<Item = Self> {
        (0x04..=0x38)
            .filter_map(|code| Self::try_new(code).ok())
            .filter(|key| key.ascii_char().is_some())
    }

    fn label(self) -> String {
        let code = self.into_inner();
        match code {
            0x04..=0x1d => char::from(b'A' + code - 0x04).to_string(),
            0x1e..=0x26 => char::from(b'1' + code - 0x1e).to_string(),
            0x27 => "0".to_string(),
            0x28 => "Enter".to_string(),
            0x29 => "Escape".to_string(),
            0x2a => "Backspace".to_string(),
            0x2b => "Tab".to_string(),
            0x2c => "Space".to_string(),
            0x2d => "-".to_string(),
            0x2e => "=".to_string(),
            0x2f => "[".to_string(),
            0x30 => "]".to_string(),
            0x31 => "\\".to_string(),
            0x33 => ";".to_string(),
            0x34 => "'".to_string(),
            0x35 => "`".to_string(),
            0x36 => ",".to_string(),
            0x37 => ".".to_string(),
            0x38 => "/".to_string(),
            0x3a..=0x45 => format!("F{}", code - 0x3a + 1),
            0x46 => "PrintScreen".to_string(),
            0x49 => "Insert".to_string(),
            0x4a => "Home".to_string(),
            0x4b => "PageUp".to_string(),
            0x4c => "Delete".to_string(),
            0x4d => "End".to_string(),
            0x4e => "PageDown".to_string(),
            0x4f => "Right".to_string(),
            0x50 => "Left".to_string(),
            0x51 => "Down".to_string(),
            0x52 => "Up".to_string(),
            0x54 => "NumpadDivide".to_string(),
            0x55 => "NumpadMultiply".to_string(),
            0x56 => "NumpadMinus".to_string(),
            0x57 => "NumpadPlus".to_string(),
            0x58 => "NumpadEnter".to_string(),
            0x59..=0x61 => format!("Numpad{}", code - 0x58),
            0x62 => "Numpad0".to_string(),
            0x63 => "NumpadDecimal".to_string(),
            0x67 => "NumpadEquals".to_string(),
            0x68..=0x6f => format!("F{}", code - 0x68 + 13),
            0xe0..=0xe7 => SIDED_MODIFIERS[usize::from(code - 0xe0)].to_owned(),
            _ => format!("Usage 0x{code:02X}"),
        }
    }
}

/// Side of a modifier key shown on a shortcut keycap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeySide {
    /// Left-hand modifier.
    Left,
    /// Right-hand modifier.
    Right,
}

impl KeySide {
    /// Catalog template taking the modifier name as `key`.
    #[must_use]
    pub const fn translation_key(self) -> &'static str {
        match self {
            Self::Left => "keyboard.left_key",
            Self::Right => "keyboard.right_key",
        }
    }
}

/// Unsupported USB HID usage found in a shortcut payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("unsupported keyboard usage: {0:#04x}")]
pub struct KeyboardUsageError(pub u8);

// USB Keyboard/Keypad usages E0–E7, in usage order.
const SIDED_MODIFIERS: [&str; 8] = [
    "left_ctrl",
    "left_shift",
    "left_option",
    "left_super",
    "right_ctrl",
    "right_shift",
    "right_option",
    "right_super",
];

#[expect(
    clippy::trivially_copy_pass_by_ref,
    reason = "nutype custom validators receive a reference to the wrapped value"
)]
const fn validate_keyboard_usage(value: &u8) -> Result<(), KeyboardUsageError> {
    if matches!(
        value,
        0x04..=0x31 | 0x33..=0x38 | 0x3a..=0x46 | 0x49..=0x52 | 0x54..=0x63 | 0x67..=0x6f | 0xe0..=0xe7
    ) {
        Ok(())
    } else {
        Err(KeyboardUsageError(*value))
    }
}

/// A platform-neutral keyboard chord.
///
/// Human-readable formats store the canonical text chord; binary IPC stores
/// validated modifier bits and a USB HID usage.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct KeyCombo {
    modifiers: Modifiers,
    key: KeyboardUsage,
}

#[derive(Serialize, Deserialize)]
struct KeyComboWire {
    modifiers: u8,
    key: KeyboardUsage,
}

impl TryFrom<KeyComboWire> for KeyCombo {
    type Error = KeyComboParseError;

    fn try_from(value: KeyComboWire) -> Result<Self, Self::Error> {
        let modifiers = Modifiers::from_bits(value.modifiers)
            .ok_or(KeyComboParseError::InvalidModifiers(value.modifiers))?;
        Ok(Self {
            modifiers,
            key: value.key,
        })
    }
}

impl From<KeyCombo> for KeyComboWire {
    fn from(value: KeyCombo) -> Self {
        Self {
            modifiers: value.modifiers.bits(),
            key: value.key,
        }
    }
}

impl Serialize for KeyCombo {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            serializer.serialize_str(&self.rendered_label())
        } else {
            KeyComboWire {
                modifiers: self.modifiers.bits(),
                key: self.key,
            }
            .serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for KeyCombo {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            String::deserialize(deserializer)?
                .parse()
                .map_err(de::Error::custom)
        } else {
            Self::try_from(KeyComboWire::deserialize(deserializer)?).map_err(de::Error::custom)
        }
    }
}

impl KeyCombo {
    /// Build a chord from the physical trigger and the modifier families held at press.
    #[must_use]
    pub(super) const fn from_keys(modifiers: Modifiers, key: KeyboardUsage) -> Self {
        Self { modifiers, key }
    }

    /// The physical chord this host plays. Use this for comparing bindings on
    /// this machine; keep the original chord when saving portable config.
    #[must_use]
    pub const fn physical_keys(&self) -> Self {
        Self::from_keys(self.modifiers.resolve_primary(), self.key)
    }

    /// Format a shortcut for this host, translating sided keycaps through the
    /// supplied catalog lookup. Stored chords always use portable key names.
    pub fn custom_shortcut_label(&self, sided_key: impl FnOnce(KeySide, &str) -> String) -> String {
        let key = if let Some(modifier) = self.key.modifier() {
            let name = match modifier {
                Modifiers::CONTROL => "Ctrl",
                Modifiers::SHIFT => "Shift",
                Modifiers::OPTION if cfg!(target_os = "macos") => "Option",
                Modifiers::OPTION => "Alt",
                _ if cfg!(target_os = "macos") => "Command",
                _ if cfg!(target_os = "windows") => "Windows",
                _ => "Super",
            };
            sided_key(
                if self.key.code() < 0xe4 {
                    KeySide::Left
                } else {
                    KeySide::Right
                },
                name,
            )
        } else {
            self.rendered_key()
        };
        if cfg!(target_os = "macos") {
            self.physical_keys().format_custom_shortcut("Command", key)
        } else {
            self.format_custom_shortcut("Super", key)
        }
    }

    fn portable_custom_shortcut_label(&self) -> String {
        self.format_custom_shortcut("Super", self.rendered_key())
    }

    fn format_custom_shortcut(&self, logo_name: &str, key: String) -> String {
        let prefix = self.modifiers.difference(Modifiers::SUPER).rendered_label();
        match (prefix, self.has_super()) {
            (Some(prefix), true) => format!("{prefix}+{logo_name}+{key}"),
            (Some(prefix), false) => format!("{prefix}+{key}"),
            (None, true) => format!("{logo_name}+{key}"),
            (None, false) => key,
        }
    }

    pub(super) fn serialize_custom_shortcut<S: Serializer>(
        &self,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&self.portable_custom_shortcut_label())
        } else {
            self.serialize(serializer)
        }
    }

    /// Whether a custom shortcut recorder accepts this trigger on its own.
    #[must_use]
    pub fn valid_recorded_trigger(&self) -> bool {
        !self.modifiers.is_empty()
            || self.key.modifier().is_some()
            || matches!(self.key.code(), 0x29 | 0x3a..=0x45 | 0x68..=0x6f)
    }

    /// USB HID keyboard usage for the ordinary key.
    #[must_use]
    pub const fn key(&self) -> KeyboardUsage {
        self.key
    }

    /// Whether the chord includes Command, the cross-platform primary modifier:
    /// Command on macOS, Control on Linux and Windows.
    #[must_use]
    pub const fn has_command(&self) -> bool {
        self.modifiers.contains(Modifiers::COMMAND)
    }

    /// Whether the chord includes Shift.
    #[must_use]
    pub const fn has_shift(&self) -> bool {
        self.modifiers.contains(Modifiers::SHIFT)
    }

    /// Whether the chord includes Control.
    #[must_use]
    pub const fn has_control(&self) -> bool {
        self.modifiers.contains(Modifiers::CONTROL)
    }

    /// Whether the chord includes Option/Alt.
    #[must_use]
    pub const fn has_option(&self) -> bool {
        self.modifiers.contains(Modifiers::OPTION)
    }

    /// Whether the chord includes the logo key, written `Super`, `Win`, or
    /// `Meta`: Command on macOS, the Windows key, `KEY_LEFTMETA` on Linux.
    /// Unlike [`Self::has_command`], it never becomes Control.
    #[must_use]
    pub const fn has_super(&self) -> bool {
        self.modifiers.contains(Modifiers::SUPER)
    }

    /// The chord's modifiers, empty when it carries none.
    #[must_use]
    pub const fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// Canonical user-facing chord label.
    #[must_use]
    pub fn rendered_label(&self) -> String {
        match self.rendered_modifiers() {
            Some(modifiers) => format!("{modifiers}+{}", self.rendered_key()),
            None => self.rendered_key(),
        }
    }

    /// Canonical label for the chord's modifiers alone, or `None` when it
    /// carries none. An action that holds the modifiers while tapping the
    /// ordinary key separately labels the two halves separately too.
    #[must_use]
    pub fn rendered_modifiers(&self) -> Option<String> {
        self.modifiers.rendered_label()
    }

    /// Canonical label for the chord's ordinary key alone.
    #[must_use]
    pub fn rendered_key(&self) -> String {
        self.key.label()
    }
}

/// Why a user-entered keyboard shortcut could not be parsed.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum KeyComboParseError {
    /// The shortcut field was blank.
    #[error("keyboard shortcut must not be empty")]
    Empty,
    /// The shortcut contains modifiers but no ordinary key.
    #[error("keyboard shortcut must contain a key")]
    MissingKey,
    /// More than one non-modifier key was entered.
    #[error("keyboard shortcut must contain exactly one key")]
    MultipleKeys,
    /// A modifier or key name is not supported.
    #[error("unsupported shortcut token: {0}")]
    UnknownToken(String),
    /// Serialized modifier bits contain an unknown flag.
    #[error("unsupported shortcut modifier bits: {0:#04x}")]
    InvalidModifiers(u8),
}

impl FromStr for KeyCombo {
    type Err = KeyComboParseError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let input = input.trim();
        if input.is_empty() {
            return Err(KeyComboParseError::Empty);
        }

        let mut modifiers = Modifiers::empty();
        let mut key = None;
        for raw in input.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                return Err(KeyComboParseError::UnknownToken(raw.to_string()));
            }
            if let Some(modifier) = Modifiers::from_token(token) {
                modifiers |= modifier;
                continue;
            }
            if key.is_some() {
                return Err(KeyComboParseError::MultipleKeys);
            }
            key = Some(parse_key(token)?);
        }
        let Some(key) = key else {
            return Err(KeyComboParseError::MissingKey);
        };
        Ok(Self { modifiers, key })
    }
}

fn parse_key(token: &str) -> Result<KeyboardUsage, KeyComboParseError> {
    let lowercase = token.to_ascii_lowercase();
    let usage = if let Some((code, _)) = (0xe0..=0xe7)
        .zip(SIDED_MODIFIERS)
        .find(|(_, name)| *name == lowercase)
    {
        code
    } else if lowercase.len() == 1 {
        let character = lowercase.chars().next().unwrap_or_default();
        match character {
            'a'..='z' => 0x04 + u8::try_from(character as u32 - 'a' as u32).unwrap_or_default(),
            '1'..='9' => 0x1e + u8::try_from(character as u32 - '1' as u32).unwrap_or_default(),
            '0' => 0x27,
            '-' => 0x2d,
            '=' => 0x2e,
            '[' => 0x2f,
            ']' => 0x30,
            '\\' => 0x31,
            ';' => 0x33,
            '\'' => 0x34,
            '`' => 0x35,
            ',' => 0x36,
            '.' => 0x37,
            '/' => 0x38,
            _ => return Err(KeyComboParseError::UnknownToken(token.to_string())),
        }
    } else if let Some(number) = lowercase
        .strip_prefix('f')
        .and_then(|number| number.parse::<u8>().ok())
    {
        match number {
            1..=12 => 0x3a + number - 1,
            13..=20 => 0x68 + number - 13,
            _ => return Err(KeyComboParseError::UnknownToken(token.to_string())),
        }
    } else if let Some(keypad) = lowercase.strip_prefix("numpad") {
        // Keypad keys are named, not typed: `+` separates chord tokens, and
        // a keypad digit is a different key from the top-row one.
        match keypad {
            "divide" => 0x54,
            "multiply" => 0x55,
            "minus" => 0x56,
            "plus" => 0x57,
            "enter" => 0x58,
            "0" => 0x62,
            "decimal" => 0x63,
            "equals" => 0x67,
            digit => match digit.parse::<u8>() {
                Ok(n @ 1..=9) if digit.len() == 1 => 0x58 + n,
                _ => return Err(KeyComboParseError::UnknownToken(token.to_string())),
            },
        }
    } else {
        match lowercase.as_str() {
            "enter" | "return" => 0x28,
            "escape" | "esc" => 0x29,
            "backspace" => 0x2a,
            "tab" => 0x2b,
            "space" => 0x2c,
            "printscreen" | "print-screen" | "print" | "prtsc" | "prtscn" | "prtscr" => 0x46,
            "insert" | "ins" => 0x49,
            "home" => 0x4a,
            "pageup" | "page-up" | "pgup" => 0x4b,
            "delete" | "del" => 0x4c,
            "end" => 0x4d,
            "pagedown" | "page-down" | "pgdn" => 0x4e,
            "right" => 0x4f,
            "left" => 0x50,
            "down" => 0x51,
            "up" => 0x52,
            _ => return Err(KeyComboParseError::UnknownToken(token.to_string())),
        }
    };
    KeyboardUsage::try_from(usage).map_err(|_| KeyComboParseError::UnknownToken(token.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn physical_keys_preserve_sides_and_other_modifiers() {
        let keys = |text: &str| text.parse::<KeyCombo>().unwrap().physical_keys();
        let (primary, other) = if cfg!(target_os = "macos") {
            ("Super", "Ctrl")
        } else {
            ("Ctrl", "Super")
        };
        assert_eq!(keys("Cmd+Shift+K"), keys(&format!("Cmd+{primary}+Shift+K")));
        assert_ne!(keys("Cmd+K"), keys(&format!("{other}+K")));
        assert_ne!(keys("Cmd+K"), keys("Cmd+Shift+K"));
        assert_ne!(keys("Cmd+K"), keys("Cmd+L"));
        assert_ne!(keys("left_super"), keys("right_super"));
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn custom_shortcuts_show_command_keycaps_and_keep_portable_config() {
        use crate::binding::Action;

        for (stored, display) in [
            ("left_super", "Left Command"),
            ("right_super", "Right Command"),
            ("Super+K", "Command+K"),
            ("Shift+Super+K", "Shift+Command+K"),
            ("Cmd+K", "Command+K"),
            ("Cmd+Super+K", "Command+K"),
            ("Ctrl+K", "Ctrl+K"),
        ] {
            let action = Action::CustomShortcut(stored.parse().unwrap());
            assert_eq!(action.label(), display, "{stored}");
            let config = toml::Value::try_from(&action).unwrap();
            assert_eq!(config["CustomShortcut"].as_str(), Some(stored));
            assert_eq!(config.try_into::<Action>().unwrap(), action);
        }
    }

    #[test]
    fn only_custom_shortcuts_store_the_logo_modifier_last() {
        use crate::binding::Action;

        let chord: KeyCombo = "Super+Shift+Alt+Ctrl+K".parse().unwrap();
        for (name, action, expected) in [
            (
                "CustomShortcut",
                Action::CustomShortcut(chord.clone()),
                "Ctrl+Alt+Shift+Super+K",
            ),
            (
                "HoldShortcut",
                Action::HoldShortcut(chord),
                "Super+Ctrl+Alt+Shift+K",
            ),
        ] {
            let value = toml::Value::try_from(&action).unwrap();
            assert_eq!(value[name].as_str(), Some(expected));
            assert_eq!(value.try_into::<Action>().unwrap(), action);
        }
    }

    #[test]
    fn ascii_char_names_the_character_a_layout_can_move() {
        let key = |text: &str| text.parse::<KeyCombo>().expect("valid shortcut").key();
        assert_eq!(key("Cmd+S").ascii_char(), Some('s'));
        assert_eq!(key("Cmd+3").ascii_char(), Some('3'));
        assert_eq!(key("Cmd+[").ascii_char(), Some('['));
        for fixed in ["F5", "Left", "Enter", "Escape", "Tab"] {
            assert_eq!(key(fixed).ascii_char(), None, "{fixed}");
        }
    }

    #[test]
    fn parses_super_as_its_own_modifier() {
        let combo = "Super+End"
            .parse::<KeyCombo>()
            .expect("valid shortcut failed");
        assert!(combo.has_super());
        assert!(!combo.has_command());
        assert_eq!(combo.key().code(), 0x4d);
        assert_eq!(combo.rendered_label(), "Super+End");

        // `Win` and `Meta` name the same logo key (#893), not Command.
        for token in ["Win", "Meta"] {
            let combo = format!("{token}+L")
                .parse::<KeyCombo>()
                .expect("valid shortcut failed");
            assert!(combo.has_super(), "{token}");
            assert!(!combo.has_command(), "{token}");
        }

        let combo = "Super+Shift+Right"
            .parse::<KeyCombo>()
            .expect("valid shortcut failed");
        assert_eq!(combo.rendered_label(), "Super+Shift+Right");
    }

    #[test]
    fn parses_modifiers_letters_and_navigation_keys() {
        let combo = "Cmd+Shift+P"
            .parse::<KeyCombo>()
            .expect("valid shortcut failed");
        assert!(combo.has_command());
        assert!(combo.has_shift());
        assert_eq!(combo.key().code(), 0x13);
        assert_eq!(combo.rendered_label(), "Cmd+Shift+P");

        let combo = "Ctrl+Alt+Left"
            .parse::<KeyCombo>()
            .expect("valid shortcut failed");
        assert!(combo.has_control());
        assert!(combo.has_option());
        assert_eq!(combo.key().code(), 0x50);
        assert_eq!(combo.rendered_label(), "Ctrl+Alt+Left");
    }

    #[test]
    fn a_uses_its_platform_neutral_hid_usage() {
        let combo = "Cmd+A".parse::<KeyCombo>().expect("valid shortcut failed");
        assert_eq!(combo.key().code(), 0x04);
        assert_eq!(combo.rendered_label(), "Cmd+A");
    }

    /// The six keys of the editing cluster bind alone or in a chord, under
    /// their full names and the abbreviations printed on keycaps (#2085).
    #[test]
    fn parses_the_editing_cluster_and_its_keycap_abbreviations() {
        for (names, code, label) in [
            (&["Insert", "Ins"][..], 0x49, "Insert"),
            (&["Delete", "Del"][..], 0x4c, "Delete"),
            (&["Home"][..], 0x4a, "Home"),
            (&["End"][..], 0x4d, "End"),
            (&["PageUp", "Page-Up", "PgUp"][..], 0x4b, "PageUp"),
            (&["PageDown", "Page-Down", "PgDn"][..], 0x4e, "PageDown"),
        ] {
            for name in names {
                let combo = name.parse::<KeyCombo>().expect("editing key must parse");
                assert_eq!(combo.key().code(), code, "{name}");
                assert_eq!(combo.rendered_label(), label, "{name}");
                assert_eq!(combo.key().ascii_char(), None, "{name}");
            }
        }
        let combo = "Shift+Ins"
            .parse::<KeyCombo>()
            .expect("valid shortcut failed");
        assert_eq!(combo.rendered_label(), "Shift+Insert");
    }

    /// Print Screen binds alone or in a chord, under its full name, the X11
    /// keysym name, and the abbreviations printed on keycaps (#1641).
    #[test]
    fn parses_print_screen_and_its_keycap_abbreviations() {
        for name in [
            "PrintScreen",
            "Print-Screen",
            "Print",
            "PrtSc",
            "PrtScn",
            "PrtScr",
        ] {
            let combo = name.parse::<KeyCombo>().expect("Print Screen must parse");
            assert_eq!(combo.key().code(), 0x46, "{name}");
            assert_eq!(combo.rendered_label(), "PrintScreen", "{name}");
            assert_eq!(combo.key().ascii_char(), None, "{name}");
        }
        let combo = "Alt+PrtSc"
            .parse::<KeyCombo>()
            .expect("valid shortcut failed");
        assert!(combo.has_option());
        assert_eq!(combo.rendered_label(), "Alt+PrintScreen");
    }

    /// Every usage the validator accepts renders a label the parser reads
    /// back, so a key added to one of the three tables cannot be saved under
    /// a name the config then fails to load.
    #[test]
    fn every_supported_usage_label_parses_back() {
        for code in 0..=u8::MAX {
            let Ok(key) = KeyboardUsage::try_new(code) else {
                continue;
            };
            let label = key.label();
            assert_eq!(
                label.parse::<KeyCombo>().map(|combo| combo.key()),
                Ok(key),
                "usage {code:#04x} label {label:?}"
            );
        }
    }

    #[test]
    fn rejects_missing_multiple_and_unknown_keys() {
        assert_eq!(
            "Cmd+Shift".parse::<KeyCombo>(),
            Err(KeyComboParseError::MissingKey)
        );
        assert_eq!(
            "Cmd+P+K".parse::<KeyCombo>(),
            Err(KeyComboParseError::MultipleKeys)
        );
        assert!(matches!(
            "Cmd+Hyper".parse::<KeyCombo>(),
            Err(KeyComboParseError::UnknownToken(_))
        ));
    }

    #[test]
    fn keypad_tokens_round_trip_through_their_labels() {
        let tokens = [
            ("NumpadDivide", 0x54),
            ("NumpadMultiply", 0x55),
            ("NumpadMinus", 0x56),
            ("NumpadPlus", 0x57),
            ("NumpadEnter", 0x58),
            ("Numpad1", 0x59),
            ("Numpad2", 0x5a),
            ("Numpad3", 0x5b),
            ("Numpad4", 0x5c),
            ("Numpad5", 0x5d),
            ("Numpad6", 0x5e),
            ("Numpad7", 0x5f),
            ("Numpad8", 0x60),
            ("Numpad9", 0x61),
            ("Numpad0", 0x62),
            ("NumpadDecimal", 0x63),
            ("NumpadEquals", 0x67),
        ];
        for (token, usage) in tokens {
            let combo = format!("Ctrl+Alt+Shift+{token}")
                .parse::<KeyCombo>()
                .expect("valid keypad shortcut");
            assert_eq!(combo.key().code(), usage, "{token}");
            assert_eq!(combo.key().ascii_char(), None, "{token}");
            assert_eq!(combo.rendered_label(), format!("Ctrl+Alt+Shift+{token}"));
        }
        assert_eq!(
            "numpadminus".parse::<KeyCombo>().map(|c| c.key().code()),
            Ok(0x56)
        );
        for code in (0x54..=0x63).chain([0x67]) {
            let usage = KeyboardUsage::try_new(code).expect("keypad usage is valid");
            let label = usage.label();
            assert_eq!(
                label.parse::<KeyCombo>().map(|c| c.key()),
                Ok(usage),
                "{label}"
            );
        }
        for unknown in ["Numpad", "Numpad10", "Numpad01", "NumpadClear", "NumLock"] {
            assert!(
                matches!(
                    unknown.parse::<KeyCombo>(),
                    Err(KeyComboParseError::UnknownToken(_))
                ),
                "{unknown}"
            );
        }
        // Num Lock / Clear (0x53), Keypad Clear (0xd8), and the unsupported
        // 0x64..=0x66 stay rejected.
        for code in [0x53, 0x64, 0x65, 0x66, 0xd8] {
            assert!(KeyboardUsage::try_new(code).is_err(), "{code:#04x}");
        }
    }

    #[test]
    fn rejects_unknown_serialized_usage_and_modifier_bits() {
        // A bare `255` is not a TOML document, so the usage has to arrive in a
        // wire field — otherwise the parse fails on syntax before reaching the
        // usage guard.
        let Err(error) = toml::from_str::<KeyComboWire>("modifiers = 0\nkey = 255") else {
            panic!("usage 255 is not a supported HID keyboard usage and must be rejected")
        };
        assert!(
            error
                .to_string()
                .contains(&KeyboardUsageError(255).to_string()),
            "expected the usage guard to reject 255, got: {error}"
        );
        assert_eq!(
            KeyCombo::try_from(KeyComboWire {
                modifiers: 128,
                key: KeyboardUsage::try_from(0x04).expect("0x04 is a valid keyboard usage"),
            }),
            Err(KeyComboParseError::InvalidModifiers(128))
        );
    }

    #[test]
    fn toml_uses_the_canonical_text_chord() {
        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        struct Wrapper {
            shortcut: KeyCombo,
        }

        for label in ["Cmd+Shift+P".to_string()]
            .into_iter()
            .chain((0x54..=0x63).chain([0x67]).map(|code| {
                let key = KeyboardUsage::try_new(code).expect("keypad usage");
                format!("Ctrl+Alt+Shift+{}", key.label())
            }))
        {
            let combo = label.parse::<KeyCombo>().expect("valid shortcut failed");
            let wrapper = Wrapper { shortcut: combo };
            let encoded = toml::to_string(&wrapper).expect("shortcut serialization failed");
            assert_eq!(encoded, format!("shortcut = \"{label}\"\n"));
            assert_eq!(toml::from_str::<Wrapper>(&encoded), Ok(wrapper));
        }
    }

    #[test]
    fn a_chord_exposes_its_modifiers_and_an_empty_set_without_any() {
        let chord = "Shift+Ctrl+A".parse::<KeyCombo>().expect("valid chord");
        assert_eq!(chord.modifiers(), Modifiers::CONTROL | Modifiers::SHIFT);

        let bare = "A".parse::<KeyCombo>().expect("valid chord");
        assert_eq!(bare.modifiers(), Modifiers::empty());
    }
}
