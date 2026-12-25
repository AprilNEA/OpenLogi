//! Implements the Centurion headsets' lighting feature `0x0621`.
//!
//! Measured on a G522 (`046d:0b18`), version 1: function 2 reads a zone's
//! effect and function 3 sets it, both as a big-endian zone number, an
//! effect id and seven bytes of effect data. Zone 0 is the whole headset.
//! Effect `0` is a fixed colour, `RR GG BB` in the first three data bytes;
//! it ignores the brightness byte the animated effects carry last. G HUB's
//! default look is effect `4`, two colours and a brightness.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// The effect id of a fixed colour.
pub const FIXED_COLOR_EFFECT: u8 = 0;

/// Implements the `0x0621` headset lighting feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0621, version = 0)]
pub struct HeadsetLightingFeature {
    endpoint: FeatureEndpoint,
}

impl HeadsetLightingFeature {
    /// Lights `zone` in the fixed colour `rgb`.
    pub async fn set_fixed_color(&self, zone: u16, rgb: [u8; 3]) -> Result<(), Hidpp20Error> {
        let mut args = [0; 16];
        args[..2].copy_from_slice(&zone.to_be_bytes());
        args[2] = FIXED_COLOR_EFFECT;
        args[3..6].copy_from_slice(&rgb);
        self.endpoint.call_long(3, args).await?;
        Ok(())
    }
}
