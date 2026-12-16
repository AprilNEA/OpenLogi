//! A headset's microphone mute state, mute LED and gain — pure data, no I/O.
//!
//! The HID++ reads and writes that carry a [`MicrophoneStatus`] or a
//! [`MicGain`] live in `openlogi_device::write::microphone`.

use serde::{Deserialize, Serialize};

/// What a headset's microphone is doing. Variant order is wire format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum MicrophoneState {
    /// Attached and live.
    Live,
    /// Attached and muted. Only the headset's own control mutes it.
    Muted,
    /// No microphone is attached.
    Detached,
}

/// A headset's microphone, as the headset reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MicrophoneStatus {
    /// Whether the microphone is live, muted or detached.
    pub state: MicrophoneState,
    /// Whether the mute LED lights while the microphone is muted.
    pub mute_led: bool,
}

/// A headset's microphone gain in dB, with the range the headset takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MicGain {
    /// The gain now.
    pub gain: i8,
    /// The lowest gain the headset takes.
    pub min: i8,
    /// The highest gain the headset takes.
    pub max: i8,
}

impl MicGain {
    /// Whether the headset takes `gain`.
    #[must_use]
    pub fn takes(self, gain: i8) -> bool {
        (self.min..=self.max).contains(&gain)
    }
}
