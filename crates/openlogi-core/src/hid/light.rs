//! Semantic standalone-light commands.

use nutype::nutype;
use serde::{Deserialize, Serialize};

use crate::config::LightSettings;
use crate::device::LightCapabilities;

const MAX_PERCENT: u8 = 100;

/// Normalized brightness from zero to one hundred, encoded as one integer.
#[nutype(
    const_fn,
    validate(less_or_equal = MAX_PERCENT),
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
        FromStr,
        Serialize,
        Deserialize
    )
)]
pub struct Percent(u8);

impl Percent {
    /// The lowest brightness.
    pub const ZERO: Self = match Self::try_new(0) {
        Ok(value) => value,
        Err(_) => panic!("zero is a valid percentage"),
    };

    /// The highest brightness.
    pub const MAX: Self = match Self::try_new(MAX_PERCENT) {
        Ok(value) => value,
        Err(_) => panic!("one hundred is a valid percentage"),
    };

    /// Bound a control value to the percentage range.
    #[must_use]
    pub const fn clamped(value: u8) -> Self {
        let value = if value > Self::MAX.into_inner() {
            Self::MAX.into_inner()
        } else {
            value
        };
        match Self::try_new(value) {
            Ok(value) => value,
            Err(_) => unreachable!(),
        }
    }
}

/// A semantic command accepted by the standalone-light layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LightCommand {
    /// Turn the light on or off.
    Power(bool),
    /// Set normalized brightness from 0 to 100 percent.
    BrightnessPercent(Percent),
    /// Set colour temperature in Kelvin.
    TemperatureKelvin(u16),
    /// Set brightness in the native unit advertised by the selected model;
    /// persisted settings remain normalized percentages.
    BrightnessNative(u16),
}

/// Controls a standalone light does not advertise are omitted rather than sent
/// speculatively, which keeps power-only and brightness-only drivers usable.
#[must_use]
pub fn commands_for_light_settings(
    settings: LightSettings,
    capabilities: LightCapabilities,
) -> Vec<LightCommand> {
    let mut commands = Vec::new();
    if capabilities.power {
        commands.push(LightCommand::Power(settings.enabled));
    }
    if capabilities.brightness.is_some() {
        commands.push(LightCommand::BrightnessPercent(settings.brightness_percent));
    }
    if capabilities.temperature.is_some()
        && let Some(kelvin) = settings.temperature_kelvin
    {
        commands.push(LightCommand::TemperatureKelvin(kelvin));
    }
    commands
}

#[cfg(test)]
mod tests {
    use super::{LightCommand, Percent, commands_for_light_settings};
    use crate::config::LightSettings;
    use crate::device::{LightCapabilities, LightValueRange, LightValueUnit};

    #[test]
    fn light_settings_expand_only_to_advertised_controls() {
        let Ok(brightness) = LightValueRange::new(0, 100, 1, LightValueUnit::Percent) else {
            panic!("valid brightness fixture");
        };
        let settings = LightSettings::new(false, 37, Some(4600));
        let commands = commands_for_light_settings(
            settings,
            LightCapabilities {
                brightness: Some(brightness),
                ..LightCapabilities::default()
            },
        );

        assert_eq!(
            commands,
            vec![LightCommand::BrightnessPercent(Percent::clamped(37))]
        );
    }

    #[test]
    fn percentages_enforce_the_range_at_construction() {
        assert_eq!(Percent::try_new(0), Ok(Percent::ZERO));
        assert_eq!(Percent::try_new(100), Ok(Percent::MAX));
        Percent::try_new(101).expect_err("one hundred and one exceeds the percentage range");
        assert_eq!(Percent::clamped(255), Percent::MAX);
    }
}
