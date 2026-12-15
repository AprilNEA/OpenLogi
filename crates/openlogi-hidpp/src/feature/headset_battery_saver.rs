//! Implements `HeadsetBatterySaverMode` (feature `0x0618`): a headset's eco
//! mode, which G HUB shows as battery protection.
//!
//! No spec covers it. The function numbers are reverse-engineered from G HUB
//! (`getEcoModeState` 0, `setEcoModeState` 1), as is the state byte: 1
//! enabled, 0 disabled, anything else invalid. G HUB draws it as charge
//! capping. Measured on a G522 (`046d:0b18`): function 0 answers the state
//! and a second byte that nothing reads (`8a` or `8b`); function 1 takes one
//! byte, answers, and then the headset restarts, staying silent for several
//! seconds.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// Implements the `HeadsetBatterySaverMode` / `0x0618` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0618, version = 0)]
pub struct HeadsetBatterySaverFeature {
    endpoint: FeatureEndpoint,
}

impl HeadsetBatterySaverFeature {
    /// Reads whether eco mode is on.
    pub async fn get_enabled(&self) -> Result<bool, Hidpp20Error> {
        match self.endpoint.call(0, [0; 3]).await?.extend_payload()[0] {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(Hidpp20Error::UnsupportedResponse),
        }
    }

    /// Switches eco mode. The headset restarts after answering, so nothing
    /// can read it back until it returns.
    pub async fn set_enabled(&self, enabled: bool) -> Result<(), Hidpp20Error> {
        self.endpoint.call(1, [u8::from(enabled), 0, 0]).await?;
        Ok(())
    }
}
