//! Implements `HeadsetTones` (feature `0x060B`): whether a headset plays its
//! own status tones.
//!
//! No spec covers it. The function numbers are reverse-engineered from G HUB
//! (`getToneEnabledState` 0, `setToneEnabledState` 1); the layout is measured
//! on a G522 (`046d:0b18`): function 0 answers 1 or 0, function 1 takes one
//! byte. The feature also selects between tones and voice prompts
//! (functions 2–5), which this does not cover.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// Implements the `HeadsetTones` / `0x060B` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x060b, version = 0)]
pub struct HeadsetTonesFeature {
    endpoint: FeatureEndpoint,
}

impl HeadsetTonesFeature {
    /// Reads whether the headset plays its tones.
    pub async fn get_enabled(&self) -> Result<bool, Hidpp20Error> {
        match self.endpoint.call(0, [0; 3]).await?.extend_payload()[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Hidpp20Error::UnsupportedResponse),
        }
    }

    /// Sets whether the headset plays its tones.
    pub async fn set_enabled(&self, enabled: bool) -> Result<(), Hidpp20Error> {
        self.endpoint.call(1, [u8::from(enabled), 0, 0]).await?;
        Ok(())
    }
}
