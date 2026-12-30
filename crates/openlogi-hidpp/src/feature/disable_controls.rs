//! Game Mode on the G512 X 75, reverse-engineered from USB captures.
//! Function zero replaces the live mask, even when the payload is all zeros.
//! Only the physical button toggles Game Mode.

use num_enum::TryFromPrimitive;
use openlogi_hidpp_derive::Feature;

use crate::{
    feature::{DecodeEvent, EventSource, FeatureEndpoint},
    protocol::v20::Hidpp20Error,
};

/// State reported by the hardware Game Mode button.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Clone, Copy, Debug, Eq, PartialEq, TryFromPrimitive)]
#[repr(u8)]
pub enum GameMode {
    /// Locked keys work normally.
    Off = 0,
    /// The firmware suppresses the configured keys.
    On = 1,
}

impl DecodeEvent for GameMode {
    fn decode(sub_id: u8, payload: &[u8; 16]) -> Option<Self> {
        (sub_id == 0)
            .then(|| Self::try_from(payload[0]).ok())
            .flatten()
    }
}

/// Disable controls by index into the device's control list.
#[derive(Feature)]
#[creatable(id = 0x4523, version = 0)]
pub struct DisableControlsFeature {
    endpoint: FeatureEndpoint,
    events: EventSource<GameMode>,
}

impl DisableControlsFeature {
    /// Replace the volatile Game Mode mask, least significant bit first.
    pub async fn set_mask(&self, mask: [u8; 16]) -> Result<(), Hidpp20Error> {
        self.endpoint.call_long_write_through(0, mask).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_known_button_states_change_game_mode() {
        assert_eq!(GameMode::decode(0, &[1; 16]), Some(GameMode::On));
        assert_eq!(GameMode::decode(0, &[0; 16]), Some(GameMode::Off));
        assert_eq!(GameMode::decode(1, &[1; 16]), None);
        assert_eq!(GameMode::decode(0, &[2; 16]), None);
    }
}
