//! Implements the `Root` feature (ID `0x0000`) that every device supports.

use std::sync::Arc;

use super::{CreatableFeature, Feature, FeatureEndpoint, FeatureType};
use crate::{
    channel::HidppChannel,
    protocol::{
        DeviceIndex,
        v20::{FeatureIndex, Hidpp20Error},
    },
};

/// Implements the `Root` / `0x0000` feature.
#[derive(Clone)]
pub struct RootFeature {
    /// The root feature always lives at feature index 0.
    endpoint: FeatureEndpoint,
}

impl CreatableFeature for RootFeature {
    const ID: u16 = 0x0000;
    const STARTING_VERSION: u8 = 0;

    fn new(chan: Arc<HidppChannel>, device_index: DeviceIndex, _: FeatureIndex) -> Self {
        Self {
            endpoint: FeatureEndpoint::new(chan, device_index, FeatureIndex::ROOT),
        }
    }
}

impl Feature for RootFeature {}

impl RootFeature {
    /// `None` when the device does not have the feature.
    pub async fn get_feature(&self, id: u16) -> Result<Option<FeatureInformation>, Hidpp20Error> {
        self.get_feature_with(id, crate::protocol::WriteCompletion::Bounded)
            .await
    }

    /// Drains the native request before its response deadline. The caller must
    /// keep this owned transaction alive.
    pub async fn get_feature_write_through(
        &self,
        id: u16,
    ) -> Result<Option<FeatureInformation>, Hidpp20Error> {
        self.get_feature_with(id, crate::protocol::WriteCompletion::Drain)
            .await
    }

    async fn get_feature_with(
        &self,
        id: u16,
        completion: crate::protocol::WriteCompletion,
    ) -> Result<Option<FeatureInformation>, Hidpp20Error> {
        let [id_hi, id_lo] = id.to_be_bytes();
        let args = [id_hi, id_lo, 0];
        let response = match completion {
            crate::protocol::WriteCompletion::Bounded => self.endpoint.read_fixed(0, args).await,
            crate::protocol::WriteCompletion::Drain => {
                self.endpoint.call_write_through(0, args).await
            }
        }?;
        let payload = response.extend_payload();
        let index = FeatureIndex::new(payload[0]);
        if index == FeatureIndex::ROOT {
            return Ok(None);
        }

        Ok(Some(FeatureInformation {
            index,
            typ: FeatureType::from_bits_retain(payload[1]),
            version: payload[2],
        }))
    }

    /// The device responds with `data` if communication succeeds.
    ///
    /// The underlying function, as described in the protocol specification,
    /// will also look up the protocol version supported by the device.\
    /// This is not implemented here, as the
    /// [`crate::protocol::determine_version`] function does so in a more
    /// general manner.
    pub async fn ping(&self, data: u8) -> Result<u8, Hidpp20Error> {
        let payload = self
            .endpoint
            .call(1, [0x00, 0x00, data])
            .await?
            .extend_payload();
        Ok(payload[2])
    }
}

/// Represents information about a specific feature.
#[derive(Clone, Copy, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct FeatureInformation {
    /// The index used for invocations of functions of the feature.
    pub index: FeatureIndex,

    /// The type of the feature.
    pub typ: FeatureType,

    /// Multi-version features are always backwards compatible as long as the
    /// feature ID does not change, meaning functions implemented for an older
    /// version of the same feature will behave as expected for every later
    /// version.
    ///
    /// Version 1 of the root feature added this field. A device with version 0
    /// answers `0` for every feature.
    pub version: u8,
}
