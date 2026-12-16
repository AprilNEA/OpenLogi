//! A headset's parametric equalizers — pure data, no I/O.
//!
//! The HID++ reads and writes that carry an [`Equalizer`] live in
//! `openlogi_device::write::equalizer`.

use serde::{Deserialize, Serialize};

/// The most a band boosts or cuts, in the band's `gain_x20` units: ±6 dB.
pub const EQUALIZER_GAIN_LIMIT_X20: i16 = 120;

/// One peaking band of a parametric equalizer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EqualizerBand {
    /// Centre frequency, in Hz.
    pub frequency_hz: u16,
    /// Quality factor times 32: `45` is a Q of about 1.4, one octave wide.
    pub q_x32: u8,
    /// Gain in 0.05 dB steps: `20` is +1 dB. Within
    /// ±[`EQUALIZER_GAIN_LIMIT_X20`].
    pub gain_x20: i16,
}

/// A headset's playback equalizer: its bands, lowest frequency first.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Equalizer {
    /// The bands, as many as the headset has.
    pub bands: Vec<EqualizerBand>,
}

/// Which of a headset's equalizers a read or write addresses. Both share
/// one band layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EqualizerKind {
    /// What the headset plays: HID++ `0x020d HeadsetAdvancedParaEQ`.
    Playback,
    /// What the microphone sends, as a LOGI VOICE stage: HID++ `0x0908`.
    Microphone,
}

impl EqualizerKind {
    /// The HID++ feature that carries this equalizer.
    #[must_use]
    pub const fn feature_id(self) -> u16 {
        match self {
            Self::Playback => 0x020d,
            Self::Microphone => 0x0908,
        }
    }
}

/// The equalizer curves OpenLogi offers, on the ten ISO octave bands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EqualizerPreset {
    /// No boost or cut.
    Flat,
    /// Lifts the lows.
    BassBoost,
    /// Lifts the voice range and eases off the lows.
    Vocal,
    /// Lifts the highs.
    TrebleBoost,
}

/// The ten ISO octave centres, in Hz.
const OCTAVE_BANDS_HZ: [u16; 10] = [31, 63, 125, 250, 500, 1000, 2000, 4000, 8000, 16000];

/// One octave wide, so neighbouring octave bands meet.
const OCTAVE_Q_X32: u8 = 45;

impl EqualizerPreset {
    /// Every preset, in the order to offer them.
    pub const ALL: [Self; 4] = [Self::Flat, Self::BassBoost, Self::Vocal, Self::TrebleBoost];

    /// The preset's curve, for a headset with ten bands.
    #[must_use]
    pub fn equalizer(self) -> Equalizer {
        // Gains in 0.25 dB steps, low to high.
        let quarter_db: [i16; 10] = match self {
            Self::Flat => [0; 10],
            Self::BassBoost => [16, 14, 10, 4, 0, 0, 0, 0, 0, 0],
            Self::Vocal => [-4, -4, -2, 0, 4, 8, 10, 6, 0, -2],
            Self::TrebleBoost => [0, 0, 0, 0, 0, 2, 4, 8, 12, 14],
        };
        Equalizer {
            bands: OCTAVE_BANDS_HZ
                .iter()
                .zip(quarter_db)
                .map(|(&frequency_hz, gain)| EqualizerBand {
                    frequency_hz,
                    q_x32: OCTAVE_Q_X32,
                    gain_x20: gain * 5,
                })
                .collect(),
        }
    }

    /// The preset `equalizer` is, or `None` for any other curve.
    #[must_use]
    pub fn matching(equalizer: &Equalizer) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|preset| preset.equalizer() == *equalizer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_preset_stays_within_the_gain_limit_and_is_recognised() {
        for preset in EqualizerPreset::ALL {
            let equalizer = preset.equalizer();
            assert!(
                equalizer
                    .bands
                    .iter()
                    .all(|band| band.gain_x20.abs() <= EQUALIZER_GAIN_LIMIT_X20)
            );
            assert_eq!(EqualizerPreset::matching(&equalizer), Some(preset));
        }
    }
}
