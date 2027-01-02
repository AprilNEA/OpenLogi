//! Keypad LCD key colours: a per-key background tint and an optional glyph
//! colour, persisted as `"#rrggbb"`.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// An sRGB colour, persisted as `"#rrggbb"`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Rgb([u8; 3]);

impl Rgb {
    /// Three sRGB channels, red first.
    #[must_use]
    pub const fn channels(self) -> [u8; 3] {
        self.0
    }

    /// From three sRGB channels, red first.
    #[must_use]
    pub const fn new(channels: [u8; 3]) -> Self {
        Self(channels)
    }

    /// Relative luminance (WCAG 2.x), 0 for black through 1 for white.
    #[must_use]
    pub fn relative_luminance(self) -> f32 {
        fn linear(channel: u8) -> f32 {
            let value = f32::from(channel) / 255.0;
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        }
        let [red, green, blue] = self.0.map(linear);
        0.2126 * red + 0.7152 * green + 0.0722 * blue
    }
}

impl fmt::Display for Rgb {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [red, green, blue] = self.0;
        write!(formatter, "#{red:02x}{green:02x}{blue:02x}")
    }
}

/// Error returned by [`Rgb`]'s `FromStr` impl.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("expected an sRGB colour written as #rrggbb, got `{0}`")]
pub struct ParseRgbError(String);

impl FromStr for Rgb {
    type Err = ParseRgbError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || ParseRgbError(text.to_owned());
        let hex = text.strip_prefix('#').unwrap_or(text);
        if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        let channel = |range: std::ops::Range<usize>| {
            u8::from_str_radix(&hex[range], 16).map_err(|_| invalid())
        };
        Ok(Self([channel(0..2)?, channel(2..4)?, channel(4..6)?]))
    }
}

impl Serialize for Rgb {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Rgb {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// One keypad key's face colours. Absent means the default face: a white glyph
/// on a black tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyColor {
    /// The tile's background colour.
    pub background: Rgb,
    /// The glyph's colour. Absent picks black or white, whichever reads better
    /// on [`Self::background`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreground: Option<Rgb>,
}

impl KeyColor {
    /// The glyph colour to draw: [`Self::foreground`], or black or white for
    /// contrast with the background.
    #[must_use]
    pub fn glyph(self) -> Rgb {
        self.foreground.unwrap_or_else(|| contrast(self.background))
    }
}

/// Black or white, whichever has the higher contrast ratio against `background`.
fn contrast(background: Rgb) -> Rgb {
    const BLACK: Rgb = Rgb([0, 0, 0]);
    const WHITE: Rgb = Rgb([255, 255, 255]);
    let luminance = background.relative_luminance();
    // The crossover where black and white are equally legible.
    if (luminance + 0.05) / 0.05 >= 1.05 / (luminance + 0.05) {
        BLACK
    } else {
        WHITE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colours_parse_and_print_as_hash_prefixed_hex() -> Result<(), Box<dyn std::error::Error>> {
        let colour: Rgb = "#1f6FEB".parse()?;
        assert_eq!(colour.channels(), [0x1f, 0x6f, 0xeb]);
        assert_eq!(colour.to_string(), "#1f6feb");
        assert_eq!("2da44e".parse::<Rgb>()?.to_string(), "#2da44e");
        Ok(())
    }

    #[test]
    fn malformed_colours_are_refused() {
        for text in ["", "#", "#12345", "#1234567", "#gggggg", "#+12345", "red"] {
            assert!(text.parse::<Rgb>().is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn a_missing_foreground_follows_the_background_luminance() {
        let navy = KeyColor {
            background: Rgb([0x1f, 0x6f, 0xeb]),
            foreground: None,
        };
        assert_eq!(navy.glyph(), Rgb([255, 255, 255]));

        let pale = KeyColor {
            background: Rgb([0xf6, 0xf0, 0xe6]),
            foreground: None,
        };
        assert_eq!(pale.glyph(), Rgb([0, 0, 0]));

        let explicit = KeyColor {
            background: Rgb([0x1f, 0x6f, 0xeb]),
            foreground: Some(Rgb([0x00, 0x00, 0x00])),
        };
        assert_eq!(explicit.glyph(), Rgb([0, 0, 0]));
    }

    #[test]
    fn key_colours_round_trip_through_toml() -> Result<(), Box<dyn std::error::Error>> {
        let original = KeyColor {
            background: Rgb([0x2d, 0xa4, 0x4e]),
            foreground: None,
        };
        let text = toml::to_string(&original)?;
        assert!(!text.contains("foreground"), "{text}");
        let back: KeyColor = toml::from_str(&text)?;
        assert_eq!(back, original);
        Ok(())
    }
}
