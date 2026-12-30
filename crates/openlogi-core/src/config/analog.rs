//! Per-device analog switch settings, persisted in millimetres.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Exact tenths of a millimetre in the range 1 through MAX.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "f64", into = "f64")]
pub struct Distance<const MAX: u8>(u8);
impl<const MAX: u8> Distance<MAX> {
    /// Distance in 0.1 mm units.
    #[must_use]
    pub const fn tenths(self) -> u8 {
        self.0
    }
}
impl<const MAX: u8> From<Distance<MAX>> for f64 {
    fn from(value: Distance<MAX>) -> Self {
        Self::from(value.0) / 10.0
    }
}
impl<const MAX: u8> TryFrom<f64> for Distance<MAX> {
    type Error = String;
    fn try_from(mm: f64) -> Result<Self, Self::Error> {
        (1..=MAX)
            .map(Self)
            .find(|d| f64::from(*d).to_bits() == mm.to_bits())
            .ok_or_else(|| {
                format!(
                    "expected 0.1 to {:.1} mm in 0.1 mm steps, got {mm}",
                    f64::from(MAX) / 10.0
                )
            })
    }
}

/// Actuation or second action depth.
pub type Actuation = Distance<40>;
/// Distance from the reversal of travel to rapid reactivation.
pub type RapidDistance = Distance<20>;

/// Resolution when both keys are pressed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PriorityMode {
    /// Prefer the deeper press.
    Distance,
    /// Prefer the most recent press.
    Last,
    /// Prefer the first listed key.
    First,
    /// Prefer the second listed key.
    Second,
    /// Suppress both.
    Neutral,
}

/// A pair of physical key names, in priority order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PriorityPair {
    /// Ordered pair of ControlList names.
    pub keys: [String; 2],
    /// Simultaneous key policy.
    pub mode: PriorityMode,
    /// Firmware fully-pressed flag.
    #[serde(default)]
    pub fully_pressed: bool,
}

/// State of the first action beyond the second threshold.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionMode {
    /// Keep the first action held.
    #[default]
    Combined,
    /// Release it and resume on the way up.
    Alternate,
}

/// The first threshold is the key's normal actuation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MultiAction {
    /// Physical trigger key.
    pub key: String,
    /// Second threshold.
    pub p2: Actuation,
    /// HID key or modified key at normal actuation.
    pub first: String,
    /// Optional action at P2.
    pub second: Option<String>,
    /// How to combine the two actions.
    #[serde(default)]
    pub mode: ActionMode,
}

/// Settings applied together on connection and after switch scans.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AnalogSettings {
    /// Actuation for every key without an override.
    pub global_actuation: Actuation,
    /// Per-key actuation, including P1 for multi-action triggers.
    pub actuation: BTreeMap<String, Actuation>,
    /// Enable rapid trigger globally.
    pub rapid_trigger: bool,
    /// Give every key a distance unless individually overridden.
    pub global_rt_distance: Option<RapidDistance>,
    /// Per-key rapid trigger distances.
    pub rt_distance: BTreeMap<String, RapidDistance>,
    /// Apply priority pairs even after reconnecting.
    pub key_priority_enabled: bool,
    /// Pairs in firmware order.
    pub key_priority: Vec<PriorityPair>,
    /// Multi-action keys in firmware order.
    pub multi_action: Vec<MultiAction>,
}
impl Default for AnalogSettings {
    fn default() -> Self {
        Self {
            global_actuation: Distance(20),
            actuation: BTreeMap::new(),
            rapid_trigger: false,
            global_rt_distance: None,
            rt_distance: BTreeMap::new(),
            key_priority_enabled: true,
            key_priority: Vec::new(),
            multi_action: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::DeviceConfig;
    #[test]
    fn analog_roundtrip_and_defaults() {
        let plain = DeviceConfig::default();
        assert!(!toml::to_string(&plain).unwrap().contains("analog"));
        let device: DeviceConfig = toml::from_str(
            r#"
[analog]
actuation = { W = 1.0 }
rt_distance = { W = 0.3 }
rapid_trigger = true
key_priority = [{keys=["A","D"], mode="last"}]
multi_action = [{key="W",p2=3.0,first="W",second="SHIFT_LEFT+B"}]
"#,
        )
        .unwrap();
        let an = device.analog.as_ref().unwrap();
        assert_eq!(an.global_actuation.tenths(), 20);
        assert_eq!(an.actuation["W"].tenths(), 10);
        assert_eq!(an.rt_distance["W"].tenths(), 3);
        assert_eq!(
            toml::from_str::<DeviceConfig>(&toml::to_string(&device).unwrap()).unwrap(),
            device
        );
    }
    #[test]
    fn integer_millimetres_use_the_same_limits() {
        let config: AnalogSettings = toml::from_str(
            r"
global_actuation = 2
actuation = { W = 1 }
global_rt_distance = 1
multi_action = [{ key = 'W', first = 'W', p2 = 3 }]
",
        )
        .unwrap();
        assert_eq!(config.global_actuation.tenths(), 20);
        assert_eq!(config.actuation["W"].tenths(), 10);
        assert_eq!(config.multi_action[0].p2.tenths(), 30);
        assert_eq!(config.global_rt_distance.unwrap().tenths(), 10);
        toml::from_str::<AnalogSettings>("global_rt_distance = 3").unwrap_err();
    }
    #[test]
    fn distances_reject_out_of_range_and_fractional_tenths() {
        for value in [0.0, 0.11, 4.1, f64::NAN] {
            Actuation::try_from(value).unwrap_err();
        }
        RapidDistance::try_from(2.1).unwrap_err();
        assert_eq!(RapidDistance::try_from(2.0).unwrap().tenths(), 20);
        assert_eq!(Actuation::try_from(0.1).unwrap().tenths(), 1);
        assert_eq!(Actuation::try_from(4.0).unwrap().tenths(), 40);
        toml::from_str::<AnalogSettings>("actuation = { W = 4.1 }").unwrap_err();
    }
}
