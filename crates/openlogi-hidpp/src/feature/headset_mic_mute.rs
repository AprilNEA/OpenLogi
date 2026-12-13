//! Implements `HeadsetMicMute` (feature `0x0601`): a headset's microphone
//! mute state and the LED that shows it.
//!
//! Measured on a G522 (`046d:0b18`), version 2: function 0 reads the state
//! (`1` live, `0` muted), function 1 sets it, function 2 sets the mute LED and
//! function 3 reads it. The headset broadcasts function 0 when its mute
//! button changes the state and function 1 when the LED setting changes.
//! While the microphone is detached, function 0 answers
//! [`ErrorType::Unavailable`]; so does function 1 asked to mute, which only
//! the headset's own button can do.

use openlogi_hidpp_derive::Feature;

use crate::{
    feature::FeatureEndpoint,
    protocol::v20::{ErrorType, Hidpp20Error},
};

/// The microphone's state, as function 0 reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MicMuteState {
    /// The microphone is attached and live.
    Live,
    /// The microphone is attached and muted.
    Muted,
    /// No microphone is attached.
    Detached,
}

/// Implements the `HeadsetMicMute` / `0x0601` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0601, version = 0)]
pub struct HeadsetMicMuteFeature {
    endpoint: FeatureEndpoint,
}

impl HeadsetMicMuteFeature {
    /// Reads whether the microphone is live, muted or detached.
    pub async fn get_state(&self) -> Result<MicMuteState, Hidpp20Error> {
        match self.endpoint.call(0, [0; 3]).await {
            Ok(reply) => match reply.extend_payload()[0] {
                0 => Ok(MicMuteState::Muted),
                1 => Ok(MicMuteState::Live),
                _ => Err(Hidpp20Error::UnsupportedResponse),
            },
            Err(Hidpp20Error::Feature(ErrorType::Unavailable)) => Ok(MicMuteState::Detached),
            Err(error) => Err(error),
        }
    }

    /// Reads whether the mute LED lights while the microphone is muted.
    pub async fn get_mute_led(&self) -> Result<bool, Hidpp20Error> {
        flag(self.endpoint.call(3, [0; 3]).await?.extend_payload()[0])
    }

    /// Sets whether the mute LED lights while the microphone is muted.
    pub async fn set_mute_led(&self, enabled: bool) -> Result<(), Hidpp20Error> {
        self.endpoint.call(2, [u8::from(enabled), 0, 0]).await?;
        Ok(())
    }
}

fn flag(raw: u8) -> Result<bool, Hidpp20Error> {
    match raw {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Hidpp20Error::UnsupportedResponse),
    }
}
