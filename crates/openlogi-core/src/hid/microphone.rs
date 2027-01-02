//! Microphone gain, headphone volume, blend and polar pattern — pure data, no I/O.
//!
//! The HID++ reads and writes that carry them live in
//! `openlogi_device::write::microphone`.

use nutype::nutype;
use serde::{Deserialize, Serialize};

const RAW_MAX: u8 = 100;

/// A USB microphone's input gain, in percent.
///
/// Field 1 of HID++ `0x8370` on a Yeti X runs `0..=100`, where its knob
/// stops (measured on the device; no spec covers the feature), so a value
/// outside that range does not parse.
#[nutype(
    const_fn,
    validate(less_or_equal = RAW_MAX),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        TryFrom,
        Into,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct MicGain(u8);

impl MicGain {
    /// The lowest gain.
    pub const MIN: Self = match Self::try_new(0) {
        Ok(gain) => gain,
        Err(_) => panic!("valid minimum microphone gain"),
    };

    /// The highest gain.
    pub const MAX: Self = match Self::try_new(RAW_MAX) {
        Ok(gain) => gain,
        Err(_) => panic!("valid maximum microphone gain"),
    };

    /// The gain nearest to `raw` inside the range: anything above 100 is
    /// [`Self::MAX`].
    #[must_use]
    pub fn clamped(raw: u8) -> Self {
        let Ok(gain) = Self::try_new(raw.min(RAW_MAX)) else {
            unreachable!("a clamped microphone gain is always valid");
        };
        gain
    }

    /// The gain as a percent.
    #[must_use]
    pub fn percent(self) -> u8 {
        self.into_inner()
    }
}

/// A USB microphone's headphone output level, in percent.
///
/// HID++ `0x8360` on a Yeti X takes `0..=100` and refuses 101 (measured on
/// the device; no spec covers the feature), so a value outside that range
/// does not parse.
#[nutype(
    const_fn,
    validate(less_or_equal = RAW_MAX),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        TryFrom,
        Into,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct HeadphoneVolume(u8);

impl HeadphoneVolume {
    /// The lowest volume.
    pub const MIN: Self = match Self::try_new(0) {
        Ok(volume) => volume,
        Err(_) => panic!("valid minimum headphone volume"),
    };

    /// The highest volume.
    pub const MAX: Self = match Self::try_new(RAW_MAX) {
        Ok(volume) => volume,
        Err(_) => panic!("valid maximum headphone volume"),
    };

    /// The volume nearest to `raw` inside the range: anything above 100 is
    /// [`Self::MAX`].
    #[must_use]
    pub fn clamped(raw: u8) -> Self {
        let Ok(volume) = Self::try_new(raw.min(RAW_MAX)) else {
            unreachable!("a clamped headphone volume is always valid");
        };
        volume
    }

    /// The volume as a percent.
    #[must_use]
    pub fn percent(self) -> u8 {
        self.into_inner()
    }
}

/// What a USB microphone's headphone output plays, in percent: 0 is only the
/// microphone itself and 100 only the computer's sound.
///
/// HID++ `0x8350` on a Yeti X answers values in this range (measured on the
/// device; no spec covers the feature), so a value outside it does not parse.
#[nutype(
    const_fn,
    validate(less_or_equal = RAW_MAX),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        TryFrom,
        Into,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct MicBlend(u8);

impl MicBlend {
    /// The headphones play only the microphone.
    pub const MICROPHONE_ONLY: Self = match Self::try_new(0) {
        Ok(blend) => blend,
        Err(_) => panic!("valid microphone-only blend"),
    };

    /// The headphones play only the computer.
    pub const COMPUTER_ONLY: Self = match Self::try_new(RAW_MAX) {
        Ok(blend) => blend,
        Err(_) => panic!("valid computer-only blend"),
    };

    /// The blend nearest to `raw` inside the range: anything above 100 is
    /// [`Self::COMPUTER_ONLY`].
    #[must_use]
    pub fn clamped(raw: u8) -> Self {
        let Ok(blend) = Self::try_new(raw.min(RAW_MAX)) else {
            unreachable!("a clamped microphone blend is always valid");
        };
        blend
    }

    /// The blend as a percent.
    #[must_use]
    pub fn percent(self) -> u8 {
        self.into_inner()
    }
}

/// A USB microphone's polar pattern: the directions it picks sound up from.
///
/// The four patterns of a Yeti X's HID++ `0x8330`. Variant order is wire
/// format — append only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MicPattern {
    /// Left and right capsules recorded as a stereo pair.
    Stereo,
    /// The front only.
    Cardioid,
    /// The front and the back.
    Bidirectional,
    /// Every direction.
    Omnidirectional,
}

impl MicPattern {
    /// Every pattern, in the order a picker lists them.
    pub const ALL: [Self; 4] = [
        Self::Cardioid,
        Self::Omnidirectional,
        Self::Bidirectional,
        Self::Stereo,
    ];
}

#[cfg(test)]
mod tests {
    use super::{HeadphoneVolume, MicBlend, MicGain};

    #[test]
    fn only_zero_to_one_hundred_parse() {
        assert_eq!(MicGain::try_new(0), Ok(MicGain::MIN));
        assert_eq!(MicGain::try_new(100), Ok(MicGain::MAX));
        assert!(MicGain::try_new(101).is_err(), "101 is above the range");
        assert_eq!(HeadphoneVolume::try_new(100), Ok(HeadphoneVolume::MAX));
        assert!(
            HeadphoneVolume::try_new(101).is_err(),
            "the mic refuses 101"
        );
        assert_eq!(HeadphoneVolume::clamped(250), HeadphoneVolume::MAX);
        assert_eq!(MicBlend::try_new(0), Ok(MicBlend::MICROPHONE_ONLY));
        assert_eq!(MicBlend::try_new(100), Ok(MicBlend::COMPUTER_ONLY));
        assert!(MicBlend::try_new(101).is_err(), "101 is above the range");
    }

    #[derive(Debug, serde::Deserialize)]
    struct Holder {
        gain: MicGain,
    }

    #[test]
    fn deserializing_rejects_an_out_of_range_level() {
        assert!(
            toml::from_str::<Holder>("gain = 101").is_err(),
            "the wire type keeps the range"
        );
        let holder: Holder = toml::from_str("gain = 40").unwrap();
        assert_eq!(holder.gain.percent(), 40);
    }
}
