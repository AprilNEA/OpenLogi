//! Microphone gain — pure data, no I/O.
//!
//! The HID++ reads and writes that carry a [`MicGain`] live in
//! `openlogi_device::write::microphone`.

use nutype::nutype;

const RAW_MAX: u8 = 100;

/// A USB microphone's input gain, in percent.
///
/// HID++ `0x8360` gain on a Yeti X takes `0..=100` and refuses anything
/// above (measured on the device; no spec covers the feature), so a value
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

#[cfg(test)]
mod tests {
    use super::MicGain;

    #[test]
    fn only_zero_to_one_hundred_parse() {
        assert_eq!(MicGain::try_new(0), Ok(MicGain::MIN));
        assert_eq!(MicGain::try_new(100), Ok(MicGain::MAX));
        assert!(MicGain::try_new(101).is_err(), "101 is above the range");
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
