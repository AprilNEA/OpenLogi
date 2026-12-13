//! Switch scans (0x1b20), reverse-engineered from G HUB on the G512 X 75.
use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};
use num_enum::IntoPrimitive;
use openlogi_hidpp_derive::Feature;

/// Firmware switch detection.
#[derive(Feature)]
#[creatable(id = 0x1b20, version = 0)]
pub struct SwitchSwapabilityFeature {
    endpoint: FeatureEndpoint,
}

/// The three observed mask selectors. Only selector zero has a known meaning.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Clone, Copy, Debug, IntoPrimitive)]
#[repr(u8)]
pub enum SwitchType {
    /// Installed TMR switches.
    Analog = 0,
    /// Raw selector one.
    Type1 = 1,
    /// Raw selector two.
    Type2 = 2,
}

/// A bit per ControlList slot, low bit first.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchMask([u8; 16]);
impl SwitchMask {
    /// All set slot indices, including slots unknown to the host.
    pub fn indices(self) -> impl Iterator<Item = u8> {
        (0..128).filter(move |&i| self.0[usize::from(i / 8)] & (1 << (i % 8)) != 0)
    }
}

/// The scan reports a change before its firmware animation ends.
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwitchScan {
    /// 0x1b20 reported a changed configuration.
    Changed,
    /// 0x8071 reported the end of the scan animation.
    Finished,
}
impl SwitchScan {
    /// Decode an unsolicited SwitchSwapability report.
    #[must_use]
    pub fn configuration(function: u8, _payload: &[u8; 16]) -> Option<Self> {
        (function == 0).then_some(Self::Changed)
    }
    /// Decode an unsolicited RGBEffects report on a switch-swappable device.
    #[must_use]
    pub fn animation(function: u8, payload: &[u8; 16]) -> Option<Self> {
        (function == 3 && payload[..3] == [2, 0, 0x80]).then_some(Self::Finished)
    }
}
impl SwitchSwapabilityFeature {
    /// Start a scan. The reply acknowledges the start only.
    pub async fn start_scan(&self) -> Result<(), Hidpp20Error> {
        self.endpoint.call_long(1, [0; 16]).await?;
        Ok(())
    }
    /// Read installed switches without starting a scan.
    pub async fn switches(&self, kind: SwitchType) -> Result<SwitchMask, Hidpp20Error> {
        let mut args = [0; 16];
        args[0] = kind.into();
        let reply = self.endpoint.call_long(2, args).await?;
        if reply.payload_len() != 16 {
            return Err(Hidpp20Error::UnsupportedResponse);
        }
        Ok(SwitchMask(reply.extend_payload()))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn change_is_identified_by_function_only() {
        for status in [0, 15, 255] {
            assert_eq!(
                SwitchScan::configuration(0, &[status; 16]),
                Some(SwitchScan::Changed)
            );
        }
        assert_eq!(SwitchScan::configuration(1, &[15; 16]), None);
    }
    #[test]
    fn mask_is_little_bit_first() {
        let mut bytes = [0; 16];
        bytes[2] = 1;
        bytes[15] = 128;
        assert_eq!(SwitchMask(bytes).indices().collect::<Vec<_>>(), [16, 127]);
    }
}
