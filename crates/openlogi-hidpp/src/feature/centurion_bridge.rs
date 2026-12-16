//! Implements `CenturionBridge` (feature `0x0003`), a Centurion headset
//! receiver's link to its headset.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// Implements the `CenturionBridge` / `0x0003` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x0003, version = 0)]
pub struct CenturionBridgeFeature {
    endpoint: FeatureEndpoint,
}

impl CenturionBridgeFeature {
    /// How many headsets the bridge reaches. Function 0 replies
    /// `[?, ?, count (2, big-endian), ?]`: `03 e8 00 01 01` while the headset
    /// is on, `03 e8 00 00 01` while it is off or in Bluetooth mode.
    pub async fn linked_headsets(&self) -> Result<u16, Hidpp20Error> {
        let reply = self.endpoint.call(0, [0; 3]).await?;
        let payload = reply.extend_payload();
        Ok(u16::from_be_bytes([payload[2], payload[3]]))
    }
}
