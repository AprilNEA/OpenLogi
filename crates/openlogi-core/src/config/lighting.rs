//! Firmware lighting and Game Mode settings. Key names identify physical
//! positions, independently of the active keyboard layout.

use std::{collections::BTreeMap, num::NonZeroU16, str::FromStr};

use nutype::nutype;
use serde::{Deserialize, Serialize, de};

use super::Lighting;
use crate::color::Rgb;

impl FromStr for Lighting {
    type Err = toml::de::Error;

    /// Parse a standalone TOML lighting table using the config's validators.
    fn from_str(input: &str) -> Result<Self, Self::Err> {
        toml::from_str(input)
    }
}

/// A USB keyboard usage, or one independently addressable light bar LED.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct LightingKey(Position);

/// A physical position before translating to device-specific zone numbers.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum Position {
    /// USB keyboard usage.
    Key(u8),
    /// One-based LED on the light bar.
    Bar(u8),
}

// Physical names shared with the proposed lighting.keys vocabulary. Unlike
// shortcuts these include individual modifiers and non-injectable keys.
const KEYS: [&str; 98] = [
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "1",
    "2",
    "3",
    "4",
    "5",
    "6",
    "7",
    "8",
    "9",
    "0",
    "Enter",
    "Esc",
    "Backspace",
    "Tab",
    "Space",
    "Minus",
    "Equal",
    "LBracket",
    "RBracket",
    "Backslash",
    "IsoHash",
    "Semicolon",
    "Quote",
    "Grave",
    "Comma",
    "Period",
    "Slash",
    "CapsLock",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "PrintScreen",
    "ScrollLock",
    "Pause",
    "Insert",
    "Home",
    "PageUp",
    "Delete",
    "End",
    "PageDown",
    "Right",
    "Left",
    "Down",
    "Up",
    "NumLock",
    "KpSlash",
    "KpAsterisk",
    "KpMinus",
    "KpPlus",
    "KpEnter",
    "Kp1",
    "Kp2",
    "Kp3",
    "Kp4",
    "Kp5",
    "Kp6",
    "Kp7",
    "Kp8",
    "Kp9",
    "Kp0",
    "KpPeriod",
    "IsoBackslash",
    "Menu",
];
const MODIFIERS: [&str; 8] = [
    "LCtrl", "LShift", "LAlt", "LWin", "RCtrl", "RShift", "RAlt", "RWin",
];

impl LightingKey {
    /// The physical position to illuminate.
    #[must_use]
    pub const fn position(self) -> Position {
        self.0
    }
}

impl Lighting {
    /// Firmware programs own the entire frame. Saved overrides resume when
    /// both clusters return to fixed colours.
    #[must_use]
    pub fn uses_per_key_frame(&self) -> bool {
        !self.keys.is_empty() && self.is_fixed()
    }

    /// Whether every zone shows a fixed colour, so that one per-key frame can
    /// describe the whole keyboard.
    #[must_use]
    pub fn is_fixed(&self) -> bool {
        self.effect == LightingEffect::Fixed
            && self
                .bar
                .is_none_or(|bar| bar.effect == LightingEffect::Fixed)
    }
}

impl Default for StartupAnimation {
    fn default() -> Self {
        Self {
            enabled: true,
            color1: pink(),
            color2: cyan(),
        }
    }
}

impl FromStr for LightingKey {
    type Err = String;
    fn from_str(name: &str) -> Result<Self, String> {
        for (start, names) in [(0x04u8, &KEYS[..]), (0xe0, &MODIFIERS[..])] {
            if let Some((id, _)) = (start..)
                .zip(names)
                .find(|(_, key)| key.eq_ignore_ascii_case(name))
            {
                return Ok(Self(Position::Key(id)));
            }
        }
        if let Some(led @ 1..=33) = name
            .to_ascii_lowercase()
            .strip_prefix("bar")
            .and_then(|n| n.parse::<u8>().ok())
        {
            return Ok(Self(Position::Bar(led)));
        }
        Err(format!("unknown lighting key {name:?}"))
    }
}

impl TryFrom<String> for LightingKey {
    type Error = String;
    fn try_from(value: String) -> Result<Self, String> {
        value.parse()
    }
}

impl From<LightingKey> for String {
    fn from(key: LightingKey) -> Self {
        match key.0 {
            Position::Key(usage @ 0xe0..) => MODIFIERS[usize::from(usage - 0xe0)].into(),
            Position::Bar(led) => format!("Bar{led}"),
            Position::Key(usage) => KEYS[usize::from(usage - 4)].into(),
        }
    }
}

pub(super) fn deserialize_keys<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> Result<BTreeMap<LightingKey, Rgb>, D::Error> {
    let mut keys = BTreeMap::new();
    for (name, value) in BTreeMap::<String, String>::deserialize(d)? {
        let key = name.parse().map_err(de::Error::custom)?;
        let color = super::settings::parse_lighting_color(&value).map_err(de::Error::custom)?;
        if keys.insert(key, color).is_some() {
            return Err(de::Error::custom(format!("duplicate lighting key {name}")));
        }
    }
    Ok(keys)
}

/// A bit position in the keyboard's 128-bit `ControlList` mask.
#[nutype(
    validate(less = 128),
    derive(
        Clone,
        Copy,
        Debug,
        Eq,
        PartialEq,
        Ord,
        PartialOrd,
        Serialize,
        Deserialize,
        FromStr
    )
)]
pub struct ControlIndex(u8);

/// Ripple step interval in milliseconds.
#[nutype(
    validate(greater_or_equal = 2, less_or_equal = 200),
    derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)
)]
pub struct RippleRate(u8);

/// An effect stored in one of eight device slots.
#[nutype(
    validate(less = 8),
    derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)
)]
pub struct EffectSlot(u8);

/// Direction of the firmware wave.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum WaveDirection {
    /// Left to right.
    Horizontal = 1,
    /// Top to bottom.
    Vertical,
    /// From the centre.
    CenterOut,
    /// Inwards.
    Inward,
    /// Outwards.
    Outward,
    /// Right to left.
    ReverseHorizontal,
    /// Bottom to top.
    ReverseVertical,
    /// Toward the centre.
    CenterIn,
}

/// Named signature programs.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub enum Signature {
    /// Pink and cyan.
    Pulsar,
    /// Red and black.
    RemindsMeOf,
    /// Pink and black.
    Neon,
    /// Yellow and black.
    Space,
}

fn period() -> NonZeroU16 {
    NonZeroU16::new(3000).unwrap_or(NonZeroU16::MIN)
}
fn saturated() -> bool {
    true
}
fn full() -> u8 {
    255
}

/// The effect on the primary cluster, or across all clusters when synchronized.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum LightingEffect {
    /// Solid base colour.
    #[default]
    Fixed,
    /// Unlit cluster.
    Off,
    /// Fade the base colour.
    Breathing {
        /// Full period in milliseconds.
        #[serde(default = "period")]
        period_ms: NonZeroU16,
    },
    /// Cycle through hues.
    Cycle {
        /// Full period in milliseconds.
        #[serde(default = "period")]
        period_ms: NonZeroU16,
        /// Full colour saturation.
        #[serde(default = "saturated")]
        saturated: bool,
    },
    /// Firmware colour wave.
    Wave {
        /// Full period in milliseconds.
        #[serde(default = "period")]
        period_ms: NonZeroU16,
        /// Full colour saturation.
        #[serde(default = "saturated")]
        saturated: bool,
        /// Wave movement.
        direction: WaveDirection,
    },
    /// Key-triggered ripple.
    Ripple {
        /// Time per step, default 20 ms.
        rate_ms: Option<RippleRate>,
        /// Saturation in the range 0–255.
        #[serde(default = "full")]
        saturation: u8,
    },
    /// Firmware signature with optional palette overrides.
    Signature {
        /// Named program.
        preset: Signature,
        /// First colour, defaulting to the preset palette.
        #[serde(default, deserialize_with = "optional_color")]
        color1: Option<Rgb>,
        /// Second colour.
        #[serde(default, deserialize_with = "optional_color")]
        color2: Option<Rgb>,
        /// Full period in milliseconds.
        #[serde(default = "period")]
        period_ms: NonZeroU16,
    },
    /// Play a stored effect across all clusters.
    OnDevice(EffectSlot),
}

/// Independent secondary cluster settings (such as a light bar or logo).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LightingZone {
    /// Base colour, inherited from the primary cluster when omitted.
    #[serde(default, deserialize_with = "optional_color")]
    pub color: Option<Rgb>,
    /// Secondary cluster effect.
    #[serde(default)]
    pub effect: LightingEffect,
}

/// Firmware boot animation, independent of the live effect.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartupAnimation {
    /// Whether to animate at power-on.
    pub enabled: bool,
    /// First colour.
    #[serde(
        default = "pink",
        deserialize_with = "super::settings::deserialize_lighting_color"
    )]
    pub color1: Rgb,
    /// Second colour.
    #[serde(
        default = "cyan",
        deserialize_with = "super::settings::deserialize_lighting_color"
    )]
    pub color2: Rgb,
}

fn optional_color<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Rgb>, D::Error> {
    Option::<String>::deserialize(deserializer)?
        .as_deref()
        .map(super::settings::parse_lighting_color)
        .transpose()
        .map_err(de::Error::custom)
}

fn pink() -> Rgb {
    Rgb::new(255, 0, 171)
}
fn cyan() -> Rgb {
    Rgb::new(0, 184, 252)
}

impl Signature {
    /// Default palette for the program.
    #[must_use]
    pub fn colors(self) -> (Rgb, Rgb) {
        let black = Rgb::new(0, 0, 0);
        match self {
            Self::Pulsar => (pink(), cyan()),
            Self::RemindsMeOf => (Rgb::new(255, 0, 0), black),
            Self::Neon => (pink(), black),
            Self::Space => (Rgb::new(255, 255, 100), black),
        }
    }
}

/// Host-managed inactivity policy (G512 X 75). Zero disables the corresponding
/// transition.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerSaving {
    /// Inactivity before the firmware announces idle.
    pub idle_seconds: u16,
    /// Delay from the idle event until the host turns off all clusters.
    pub off_seconds: u16,
}

impl PowerSaving {
    /// Sleep is timed from idle, so disabling idle disables both transitions.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.idle_seconds != 0
    }
}
