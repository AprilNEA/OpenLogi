//! RGB lighting effect, zone, and power-timeout types shared across core,
//! device writes, IPC, and the desktop UI.

use serde::{Deserialize, Serialize};

/// Animated or static RGB lighting mode supported by G-series devices.
///
/// Append-only: crosses both `config.toml` and the agent↔GUI IPC boundary.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LightingEffect {
    /// Static single color.
    #[default]
    Solid,
    /// Smooth pulsing / breathing in the selected color.
    Breathing,
    /// Spectrum rainbow color cycle.
    ColorCycle,
    /// Traveling color wave (when advertised by the device, e.g. G915).
    ColorWave,
    /// Reactive ripple on keypress (when advertised by the device, e.g. G915).
    Ripple,
}

impl LightingEffect {
    /// All modes in UI display order.
    pub const ALL: [Self; 5] = [
        Self::Solid,
        Self::Breathing,
        Self::ColorCycle,
        Self::ColorWave,
        Self::Ripple,
    ];
}

/// One physical RGB zone (`0x8070`) or cluster (`0x8071`) reported by a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LightingZoneInfo {
    /// Zero-based firmware zone / cluster index.
    pub index: u8,
    /// Raw HID++ location ID (`1` = Primary, `2` = Logo, …).
    pub location: u16,
    /// Effects this zone advertises.
    pub supported_effects: Vec<LightingEffect>,
}

/// Static capabilities of a device's RGB lighting engine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceLightingCaps {
    /// Zones or clusters reported by `0x8070` / `0x8071`.
    pub zones: Vec<LightingZoneInfo>,
    /// Whether `0x8070` v1+ advertises `BOOT_UP_EFFECT` in non-volatile config.
    pub supports_startup_effect: bool,
    /// Whether `0x8071` supports inactivity dim / off timeouts.
    pub supports_power_timeouts: bool,
}

/// Inactivity lighting timeouts for `0x8071` (`RgbEffects::power_mode_config`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LightingPowerConfig {
    /// Seconds of inactivity before dimming to power-save mode.
    pub dim_after_secs: u16,
    /// Seconds of inactivity before turning all lighting off.
    pub off_after_secs: u16,
}

/// Combined RGB capabilities and current device-side lighting state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceLightingInfo {
    /// Hardware lighting capabilities.
    pub caps: DeviceLightingCaps,
    /// Current `0x8070` startup effect state, when supported.
    pub startup_effect: Option<bool>,
    /// Current `0x8071` inactivity timeout config, when supported.
    pub power_config: Option<LightingPowerConfig>,
}

/// Active M-key profile layer on keyboards exposing `0x8020` (e.g. G915).
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum MKeyLayer {
    /// M1 layer (bit 0).
    #[default]
    M1,
    /// M2 layer (bit 1).
    M2,
    /// M3 layer (bit 2).
    M3,
}

impl MKeyLayer {
    /// All M-key layers in button order.
    pub const ALL: [Self; 3] = [Self::M1, Self::M2, Self::M3];

    /// Firmware bitmask passed to `0x8020` `setMKeyState`.
    #[must_use]
    pub const fn led_mask(self) -> u8 {
        match self {
            Self::M1 => 1 << 0,
            Self::M2 => 1 << 1,
            Self::M3 => 1 << 2,
        }
    }

    /// Key prefix used in `gkey_bindings` (`"m1"`, `"m2"`, `"m3"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::M1 => "m1",
            Self::M2 => "m2",
            Self::M3 => "m3",
        }
    }
}
