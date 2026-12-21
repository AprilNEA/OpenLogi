//! Headset hardware equalizer & mic noise reduction — pure data, no I/O.
//!
//! The HID++ reads and writes that carry an [`EqualizerState`] live in
//! `openlogi_device::write::equalizer`.

use serde::{Deserialize, Serialize};

/// One frequency band in a headset's hardware equalizer (`0x8310`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EqualizerBand {
    /// Center frequency in hertz (for example `80`, `240`, `750`, `2200`, `6600`).
    pub freq_hz: u16,
    /// Active gain in decibels, bounded by [`EqualizerState::db_min`] and
    /// [`EqualizerState::db_max`].
    pub gain_db: i8,
}

/// Complete state of a headset's HID++ `0x8310` Equalizer feature.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EqualizerState {
    /// Frequency bands reported by the DAC, ordered by index.
    pub bands: Vec<EqualizerBand>,
    /// Minimum allowed gain in decibels (typically `-12`).
    pub db_min: i8,
    /// Maximum allowed gain in decibels (typically `+12`).
    pub db_max: i8,
    /// Hardware microphone noise reduction state, or `None` when the device's
    /// `0x8310` version does not expose functions 4/5.
    pub mic_noise_reduction: Option<bool>,
}

impl EqualizerState {
    /// Extract the signed gain slice in band order.
    #[must_use]
    pub fn gains(&self) -> Vec<i8> {
        self.bands.iter().map(|band| band.gain_db).collect()
    }

    /// Clamp a signed gain in decibels to this device's reported range.
    #[must_use]
    pub fn clamp_gain(&self, gain_db: i8) -> i8 {
        gain_db.clamp(self.db_min, self.db_max)
    }

    /// Format a copy with each band replaced from `gains`, clamped to
    /// [`Self::db_min`]..=[`Self::db_max`].
    #[must_use]
    pub fn with_gains(&self, gains: &[i8]) -> Self {
        let bands = self
            .bands
            .iter()
            .enumerate()
            .map(|(i, band)| EqualizerBand {
                freq_hz: band.freq_hz,
                gain_db: gains
                    .get(i)
                    .copied()
                    .map_or(band.gain_db, |g| self.clamp_gain(g)),
            })
            .collect();
        Self {
            bands,
            db_min: self.db_min,
            db_max: self.db_max,
            mic_noise_reduction: self.mic_noise_reduction,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EqualizerBand, EqualizerState};

    #[test]
    fn with_gains_clamps_to_device_range() {
        let state = EqualizerState {
            bands: vec![
                EqualizerBand {
                    freq_hz: 80,
                    gain_db: 0,
                },
                EqualizerBand {
                    freq_hz: 240,
                    gain_db: 0,
                },
            ],
            db_min: -12,
            db_max: 12,
            mic_noise_reduction: Some(false),
        };
        let next = state.with_gains(&[-20, 15]);
        assert_eq!(next.gains(), vec![-12, 12]);
    }
}
