//! Implements the microphone gain (`0x8360`) and microphone settings
//! (`0x8370`) features of Logitech's USB microphones.
//!
//! No public spec covers either feature. The layouts here were worked out on
//! the wire from one Yeti X (`046d:0aaf`), which reports both at version 0:
//!
//! - A read is function 2 with a zero field byte. It answers
//!   `[0, field, kind, value]`.
//! - A write is function 3 with `[0, kind, value]`. It echoes those three
//!   bytes. The mic refuses any other `kind` byte with `InvalidArgument`.
//!
//! Gain moved with the mic's own knob, and mute followed its mute button.
//! The Yeti GX tools document `0x8370` with mute in field 0 too, but with
//! `1` meaning unmuted. On the Yeti X `1` means muted.

#[cfg(test)]
mod tests;

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// The highest gain the Yeti X accepts. It refuses 101 with `InvalidArgument`.
pub const MAX_MIC_GAIN: u8 = 100;

/// The `kind` byte the gain field reads back with and must be written with.
const GAIN_KIND: u8 = 0x02;

/// The `kind` byte the mute field reads back with and must be written with.
const MUTE_KIND: u8 = 0x00;

/// Implements the microphone gain / `0x8360` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x8360, version = 0)]
pub struct MicGainFeature {
    /// The endpoint this feature talks to.
    endpoint: FeatureEndpoint,
}

impl MicGainFeature {
    /// Retrieves the microphone gain, in the `0..=100` range.
    ///
    /// A gain above 100 is an [`Hidpp20Error::UnsupportedResponse`].
    pub async fn get_gain(&self) -> Result<u8, Hidpp20Error> {
        gain(self.endpoint.call(2, [0; 3]).await?.extend_payload()[3])
    }

    /// Sets the microphone gain and returns the gain the device echoes.
    /// The device refuses values above 100.
    pub async fn set_gain(&self, gain_to_set: u8) -> Result<u8, Hidpp20Error> {
        gain(
            self.endpoint
                .call(3, [0, GAIN_KIND, gain_to_set])
                .await?
                .extend_payload()[2],
        )
    }
}

/// Implements the microphone settings / `0x8370` feature. Only its mute
/// field is modeled.
#[derive(Clone, Feature)]
#[creatable(id = 0x8370, version = 0)]
pub struct MicSettingsFeature {
    /// The endpoint this feature talks to.
    endpoint: FeatureEndpoint,
}

impl MicSettingsFeature {
    /// Retrieves whether the microphone is muted.
    ///
    /// Any value other than 0 or 1 is an [`Hidpp20Error::UnsupportedResponse`].
    pub async fn get_mute(&self) -> Result<bool, Hidpp20Error> {
        muted(self.endpoint.call(2, [0; 3]).await?.extend_payload()[3])
    }

    /// Mutes or unmutes the microphone and returns the state the device
    /// echoes.
    pub async fn set_mute(&self, mute: bool) -> Result<bool, Hidpp20Error> {
        muted(
            self.endpoint
                .call(3, [0, MUTE_KIND, u8::from(mute)])
                .await?
                .extend_payload()[2],
        )
    }
}

fn gain(raw: u8) -> Result<u8, Hidpp20Error> {
    if raw > MAX_MIC_GAIN {
        return Err(Hidpp20Error::UnsupportedResponse);
    }
    Ok(raw)
}

fn muted(raw: u8) -> Result<bool, Hidpp20Error> {
    match raw {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(Hidpp20Error::UnsupportedResponse),
    }
}
