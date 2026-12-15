//! Implements `HeadsetMicGain` (feature `0x0611`): a headset's microphone
//! gain.
//!
//! No spec covers it. The function numbers are reverse-engineered from G HUB
//! (`getInfo` 0, `getMicGain` 1, `setMicGain` 2); the layout is measured on a
//! G522 (`046d:0b18`): function 0 answers the lowest and highest gain as
//! signed bytes (`f4 0f`, −12 to 15), function 1 the gain as a signed byte,
//! and function 2 takes one. A G522 does not answer a gain outside its range.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// Implements the `HeadsetMicGain` / `0x0611` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0611, version = 0)]
pub struct HeadsetMicGainFeature {
    endpoint: FeatureEndpoint,
}

impl HeadsetMicGainFeature {
    /// Reads the lowest and highest gain the microphone takes.
    pub async fn get_range(&self) -> Result<(i8, i8), Hidpp20Error> {
        let payload = self.endpoint.call(0, [0; 3]).await?.extend_payload();
        let (min, max) = (signed(payload[0]), signed(payload[1]));
        if min > max {
            return Err(Hidpp20Error::UnsupportedResponse);
        }
        Ok((min, max))
    }

    /// Reads the microphone's gain.
    pub async fn get_gain(&self) -> Result<i8, Hidpp20Error> {
        Ok(signed(
            self.endpoint.call(1, [0; 3]).await?.extend_payload()[0],
        ))
    }

    /// Sets the microphone's gain. The caller keeps it inside
    /// [`Self::get_range`]: a G522 does not answer a gain outside it.
    pub async fn set_gain(&self, gain: i8) -> Result<(), Hidpp20Error> {
        self.endpoint.call(2, [gain.to_be_bytes()[0], 0, 0]).await?;
        Ok(())
    }
}

fn signed(raw: u8) -> i8 {
    i8::from_be_bytes([raw])
}
