//! Analog keys (0x1b08), reverse-engineered from G HUB 39.1.2 on the G512 X 75.

use crate::{
    feature::{DecodeEvent, EventSource, FeatureEndpoint},
    protocol::v20::Hidpp20Error,
};
use openlogi_hidpp_derive::Feature;

/// Switch thresholds are uploaded separately via ProfileManagement.
#[derive(Feature)]
#[creatable(id = 0x1b08, version = 0)]
pub struct AnalogKeysFeature {
    endpoint: FeatureEndpoint,
    events: EventSource<TravelEvent>,
}

/// One key sample, in tenths of a millimetre.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Travel {
    /// ControlList slot.
    pub index: u8,
    /// Travel measured from rest.
    pub tenths: u16,
}

/// A batch of up to five samples in device order.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TravelEvent(pub Vec<Travel>);

impl DecodeEvent for TravelEvent {
    fn min_payload_len(_: u8) -> usize {
        16
    }
    fn decode(function: u8, payload: &[u8; 16]) -> Option<Self> {
        if function != 0 || payload[0] != 0 {
            return None;
        }
        Some(Self(
            payload[1..]
                .as_chunks::<3>()
                .0
                .iter()
                .filter_map(|&[index, hi, lo]| {
                    (index != 0xff).then_some(Travel {
                        index,
                        tenths: u16::from_be_bytes([hi, lo]),
                    })
                })
                .collect(),
        ))
    }
}

/// Capability fields understood on the G512 X 75.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalogCapabilities {
    /// Maximum travel in tenths of a millimetre.
    pub max_travel: u16,
}

impl AnalogKeysFeature {
    /// Read the travel limit. The leading three bytes are still undocumented.
    pub async fn capabilities(&self) -> Result<AnalogCapabilities, Hidpp20Error> {
        let reply = self.endpoint.call_long(0, [0; 16]).await?;
        let [_, _, _, hi, lo, ..] = reply.extend_payload();
        let max_travel = u16::from_be_bytes([hi, lo]);
        if max_travel == 0 {
            return Err(Hidpp20Error::UnsupportedResponse);
        }
        Ok(AnalogCapabilities { max_travel })
    }
    async fn toggle(&self, function: u8, enabled: bool) -> Result<(), Hidpp20Error> {
        let mut args = [0; 16];
        args[0] = enabled.into();
        self.endpoint
            .call_long_write_through(function, args)
            .await?;
        Ok(())
    }
    /// Enable or disable rapid trigger globally.
    pub async fn set_rapid_trigger(&self, enabled: bool) -> Result<(), Hidpp20Error> {
        self.toggle(2, enabled).await
    }
    /// Start or stop travel broadcasts. They continue until explicitly stopped.
    pub async fn set_travel_events(&self, enabled: bool) -> Result<(), Hidpp20Error> {
        self.toggle(3, enabled).await
    }
    /// Enable or disable the uploaded priority pairs.
    pub async fn set_key_priority(&self, enabled: bool) -> Result<(), Hidpp20Error> {
        self.toggle(5, enabled).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn travel_keeps_rest_and_skips_empty_slots() {
        let bytes = [0, 16, 0, 40, 255, 255, 255, 25, 0, 0, 255, 0, 0, 26, 1, 2];
        assert_eq!(
            TravelEvent::decode(0, &bytes).unwrap().0,
            [
                Travel {
                    index: 16,
                    tenths: 40
                },
                Travel {
                    index: 25,
                    tenths: 0
                },
                Travel {
                    index: 26,
                    tenths: 258
                }
            ]
        );
        assert_eq!(TravelEvent::decode(1, &bytes), None);
        assert_eq!(TravelEvent::decode(0, &[1; 16]), None);
    }
}
