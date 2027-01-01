//! Implements the `DisableKeysByUsage` feature (ID `0x4522`).

use openlogi_hidpp_derive::Feature;

use crate::{
    feature::FeatureEndpoint,
    protocol::v20::{ErrorType, Hidpp20Error},
};

const USAGES_PER_PACKET: usize = 16;

/// Implements the `DisableKeysByUsage` / `0x4522` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x4522, version = 0)]
pub struct DisableKeysByUsageFeature {
    endpoint: FeatureEndpoint,
}

impl DisableKeysByUsageFeature {
    /// Retrieves the maximum number of usages that can be disabled at once.
    pub async fn get_capabilities(&self) -> Result<u8, Hidpp20Error> {
        Ok(self.endpoint.call(0, [0; 3]).await?.extend_payload()[0])
    }

    /// Disabling is **cumulative**: these 8-bit keyboard HID usages are added to
    /// the disabled set rather than replacing it. A usage of `0` is the list
    /// terminator and cannot itself be disabled. More usages than fit in one
    /// request are sent over several requests, which the device still accumulates.
    pub async fn disable_keys(&self, usages: &[u8]) -> Result<(), Hidpp20Error> {
        validate_usages(usages)?;
        for packet in usage_packets(usages) {
            self.endpoint.call_long(1, packet).await?;
        }
        Ok(())
    }

    /// Enabling a usage that is not disabled is a no-op. A usage of `0` is the
    /// list terminator, so a list that contains it is rejected.
    pub async fn enable_keys(&self, usages: &[u8]) -> Result<(), Hidpp20Error> {
        validate_usages(usages)?;
        for packet in usage_packets(usages) {
            self.endpoint.call_long(2, packet).await?;
        }
        Ok(())
    }

    /// Re-enables every keyboard key.
    pub async fn enable_all_keys(&self) -> Result<(), Hidpp20Error> {
        self.endpoint.call(3, [0; 3]).await?;
        Ok(())
    }
}

fn validate_usages(usages: &[u8]) -> Result<(), Hidpp20Error> {
    if usages.contains(&0) {
        return Err(Hidpp20Error::Feature(ErrorType::InvalidArgument));
    }
    Ok(())
}

/// A packet shorter than the full width is zero-padded, which doubles as the
/// `0x00` end-of-list terminator; a packet filling every byte carries no
/// terminator, as the device treats a full packet as exactly that many usages.
fn usage_packets(usages: &[u8]) -> Vec<[u8; USAGES_PER_PACKET]> {
    usages
        .chunks(USAGES_PER_PACKET)
        .map(|chunk| {
            let mut packet = [0u8; USAGES_PER_PACKET];
            packet[..chunk.len()].copy_from_slice(chunk);
            packet
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use super::{usage_packets, validate_usages};
    use crate::protocol::v20::{ErrorType, Hidpp20Error};

    #[test]
    fn empty_usage_list_sends_no_packets() {
        assert!(usage_packets(&[]).is_empty());
    }

    #[test]
    fn short_list_is_zero_terminated() {
        let packets = usage_packets(&[0x39, 0x3a, 0x3b]);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0][..3], [0x39, 0x3a, 0x3b]);
        assert!(packets[0][3..].iter().all(|&b| b == 0));
    }

    #[test]
    fn rejects_zero_usage_before_packetizing() {
        assert_matches!(
            validate_usages(&[0x39, 0, 0x3a]),
            Err(Hidpp20Error::Feature(ErrorType::InvalidArgument))
        );
    }

    #[test]
    fn full_packet_has_no_terminator() {
        let usages: Vec<u8> = (1..=16).collect();
        let packets = usage_packets(&usages);
        assert_eq!(packets.len(), 1);
        assert_eq!(packets[0], usages.as_slice());
    }

    #[test]
    fn overflow_splits_into_cumulative_packets() {
        let usages: Vec<u8> = (1..=18).collect();
        let packets = usage_packets(&usages);
        assert_eq!(packets.len(), 2);
        assert_eq!(packets[0], (1..=16).collect::<Vec<u8>>().as_slice());
        assert_eq!(packets[1][..2], [17, 18]);
        assert!(packets[1][2..].iter().all(|&b| b == 0));
    }
}
