//! Implements `LogiVoice` (feature `0x0900`): whether a headset's LOGI VOICE
//! microphone processing is on — the switch G HUB labels Blue VO!CE.
//!
//! No spec covers it. The function numbers are reverse-engineered from G HUB
//! (`getState` 0, `setState` 1, `getInfo` 2); the state byte is measured on a
//! G522 (`046d:0b18`): G HUB writes 1 when it switches LOGI VOICE on and 0
//! when it switches it off, and function 1 takes that one byte. The effects
//! it runs are separate features, `0x0901`–`0x0909`; [`LogiVoiceEffectFeature`]
//! switches those up to `0x0907` on and off.

use openlogi_hidpp_derive::Feature;

use std::sync::Arc;

use crate::{
    channel::HidppChannel,
    feature::{CreatableFeature, Feature, FeatureEndpoint},
    protocol::v20::Hidpp20Error,
};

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

/// One LOGI VOICE effect, the feature `ID` (`0x0901` noise reduction through
/// `0x0907` high-pass filter). They share a layout, reverse-engineered from
/// G HUB (`setState` 0, `getState` 1, `setParameters` 2, `getParameters` 3,
/// `getInfo` 4) — the reverse of `0x0900`'s order. Measured on a G522: G HUB's
/// Broadcaster 1 preset turns noise reduction, the gate and the high-pass
/// filter off (`getState` answers 0) and the compressor, de-esser and
/// de-popper on (1); `setState` takes that one byte. The parameters are not
/// covered.
#[derive(Clone)]
pub struct LogiVoiceEffectFeature<const ID: u16> {
    endpoint: FeatureEndpoint,
}

impl<const ID: u16> CreatableFeature for LogiVoiceEffectFeature<ID> {
    const ID: u16 = ID;
    const STARTING_VERSION: u8 = 0;

    fn new(chan: Arc<HidppChannel>, device_index: u8, feature_index: u8) -> Self {
        Self {
            endpoint: FeatureEndpoint::new(chan, device_index, feature_index),
        }
    }
}

impl<const ID: u16> Feature for LogiVoiceEffectFeature<ID> {}

impl<const ID: u16> LogiVoiceEffectFeature<ID> {
    /// Reads whether the effect is on.
    pub async fn get_enabled(&self) -> Result<bool, Hidpp20Error> {
        match self.endpoint.call(1, [0; 3]).await?.extend_payload()[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Hidpp20Error::UnsupportedResponse),
        }
    }

    /// Switches the effect.
    pub async fn set_enabled(&self, enabled: bool) -> Result<(), Hidpp20Error> {
        self.endpoint.call(0, [u8::from(enabled), 0, 0]).await?;
        Ok(())
    }
}
