//! Implements the `GamingMKeys` feature (ID `0x8020`) for profile mode keys
//! (such as M1, M2, M3 on the G915).
//!
//! Verified against a live G915 (`046d:c541`):
//! - fn 0 (`getCount`): returns the number of M-keys in byte 0 (`3` on G915).
//! - fn 1 (`setMKeyState`): sets the active M-key LED bitmask (bit 0 = M1,
//!   bit 1 = M2, bit 2 = M3).
//! - fn 2 is absent (`InvalidFunctionId`) on G915 v0.

use openlogi_hidpp_derive::Feature;

use crate::{feature::FeatureEndpoint, protocol::v20::Hidpp20Error};

/// Implements the `GamingMKeys` / `0x8020` feature.
#[derive(Clone, Feature)]
#[creatable(id = 0x8020, version = 0)]
pub struct MKeysFeature {
    /// The endpoint this feature talks to.
    endpoint: FeatureEndpoint,
}

impl MKeysFeature {
    /// Returns the number of M-keys reported by the device.
    pub async fn get_count(&self) -> Result<u8, Hidpp20Error> {
        let payload = self.endpoint.call(0, [0; 3]).await?.extend_payload();
        Ok(payload[0])
    }

    /// Sets the M-key LED indicator bitmask (bit 0 = M1, bit 1 = M2, bit 2 = M3).
    pub async fn set_mkey_state(&self, mask: u8) -> Result<(), Hidpp20Error> {
        self.endpoint.call(1, [mask, 0, 0]).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::MKeysFeature;
    use crate::feature::CreatableFeature;

    #[test]
    fn mkeys_uses_feature_id_8020() {
        assert_eq!(MKeysFeature::ID, 0x8020);
        assert_eq!(MKeysFeature::STARTING_VERSION, 0);
    }
}
