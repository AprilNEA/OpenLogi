//! A headset's LOGI VOICE effects — pure data, no I/O.
//!
//! The HID++ reads and writes that carry [`LogiVoiceEffects`] live in
//! `openlogi_device::write::logi_voice_effects`.

use serde::{Deserialize, Serialize};

/// One stage of LOGI VOICE microphone processing. Each is its own HID++
/// feature, `0x0901`–`0x0907`; a headset has only some of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum LogiVoiceEffect {
    /// `0x0901`.
    NoiseReduction,
    /// `0x0902`.
    NoiseGate,
    /// `0x0903`.
    Compressor,
    /// `0x0904`.
    DeEsser,
    /// `0x0905`.
    DePopper,
    /// `0x0906`.
    Limiter,
    /// `0x0907`.
    HighPassFilter,
}

impl LogiVoiceEffect {
    /// Every effect, in feature-id order.
    pub const ALL: [Self; 7] = [
        Self::NoiseReduction,
        Self::NoiseGate,
        Self::Compressor,
        Self::DeEsser,
        Self::DePopper,
        Self::Limiter,
        Self::HighPassFilter,
    ];

    /// The HID++ feature that runs this effect.
    #[must_use]
    pub const fn feature_id(self) -> u16 {
        match self {
            Self::NoiseReduction => 0x0901,
            Self::NoiseGate => 0x0902,
            Self::Compressor => 0x0903,
            Self::DeEsser => 0x0904,
            Self::DePopper => 0x0905,
            Self::Limiter => 0x0906,
            Self::HighPassFilter => 0x0907,
        }
    }

    /// This effect's place in [`Self::ALL`].
    #[must_use]
    pub const fn slot(self) -> usize {
        self as usize
    }
}

/// Which LOGI VOICE effects a headset has, and whether each is on, in
/// [`LogiVoiceEffect::ALL`] order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LogiVoiceEffects {
    /// The headset's effects and their switches.
    pub effects: Vec<(LogiVoiceEffect, bool)>,
}

impl LogiVoiceEffects {
    /// Whether `effect` is on; `None` when the headset lacks it.
    #[must_use]
    pub fn enabled(&self, effect: LogiVoiceEffect) -> Option<bool> {
        self.effects
            .iter()
            .find(|(candidate, _)| *candidate == effect)
            .map(|(_, enabled)| *enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feature_ids_follow_the_order_of_all() {
        let ids: Vec<u16> = LogiVoiceEffect::ALL
            .iter()
            .map(|e| e.feature_id())
            .collect();
        assert_eq!(ids, (0x0901..=0x0907).collect::<Vec<_>>());
    }

    #[test]
    fn each_slot_is_the_place_in_all() {
        for (slot, effect) in LogiVoiceEffect::ALL.iter().enumerate() {
            assert_eq!(effect.slot(), slot);
        }
    }
}
