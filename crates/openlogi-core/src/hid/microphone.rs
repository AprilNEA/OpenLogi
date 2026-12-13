//! A headset's microphone mute state and mute LED — pure data, no I/O.
//!
//! The HID++ reads and writes that carry a [`MicrophoneStatus`] live in
//! `openlogi_device::write::microphone`.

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
