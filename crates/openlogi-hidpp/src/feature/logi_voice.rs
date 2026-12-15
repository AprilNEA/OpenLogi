//! Implements `LogiVoice` (feature `0x0900`): whether a headset's LOGI VOICE
//! microphone processing is on — the switch G HUB labels Blue VO!CE.
//!
//! No spec covers it. The function numbers are reverse-engineered from G HUB
//! (`getState` 0, `setState` 1, `getInfo` 2); the state byte is measured on a
//! G522 (`046d:0b18`): G HUB writes 1 when it switches LOGI VOICE on and 0
//! when it switches it off, and function 1 takes that one byte. The effects
//! it runs are separate features (`0x0901`–`0x0909`), which this does not
//! cover.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// Implements the `LogiVoice` / `0x0900` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0900, version = 0)]
pub struct LogiVoiceFeature {
    endpoint: FeatureEndpoint,
}

impl LogiVoiceFeature {
    /// Reads whether LOGI VOICE is on.
    pub async fn get_enabled(&self) -> Result<bool, Hidpp20Error> {
        match self.endpoint.call(0, [0; 3]).await?.extend_payload()[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Hidpp20Error::UnsupportedResponse),
        }
    }

    /// Switches LOGI VOICE.
    pub async fn set_enabled(&self, enabled: bool) -> Result<(), Hidpp20Error> {
        self.endpoint.call(1, [u8::from(enabled), 0, 0]).await?;
        Ok(())
    }
}
