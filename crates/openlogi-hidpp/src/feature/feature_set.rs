//! Implements the `FeatureSet` feature (ID `0x0001`).

use openlogi_hidpp_derive::Feature;

use crate::{
    channel::AbandonedReply,
    feature::{FeatureEndpoint, FeatureType},
    protocol::v20::{FeatureIndex, Hidpp20Error},
};

/// Implements the `FeatureSet` / `0x0001` feature.
///
/// The table is fixed for the life of the connection: no write changes what
/// either function answers. Both therefore adopt a reply still owed to an
/// abandoned identical ask ([`AbandonedReply::AdoptIdentical`]), so a walk
/// that re-asks for an entry the link dropped is not held for the channel's
/// stale-reply grace on every retry — the one place that trade is sound.
#[derive(Clone, Feature)]
#[creatable(id = 0x0001, version = 0)]
pub struct FeatureSetFeature {
    endpoint: FeatureEndpoint,
}

impl FeatureSetFeature {
    /// Does not include the root feature.
    pub async fn count(&self) -> Result<u8, Hidpp20Error> {
        Ok(self
            .endpoint
            .call_with(0, [0; 3], AbandonedReply::AdoptIdentical)
            .await?
            .extend_payload()[0])
    }

    /// Feature index `0` for the root feature is not allowed.
    ///
    /// `feature_set_version` is the version the root feature reports for
    /// FeatureSet itself. A version `0` reply has no version field, so
    /// [`FeatureInformation::version`] reads as `0` whatever that byte holds.
    /// The Yeti X answers as version `0` and leaves stale report data there
    /// (#786).
    pub async fn get_feature(
        &self,
        index: FeatureIndex,
        feature_set_version: u8,
    ) -> Result<FeatureInformation, Hidpp20Error> {
        let payload = self
            .endpoint
            .call_with(1, [index.get(), 0x00, 0x00], AbandonedReply::AdoptIdentical)
            .await?
            .extend_payload();

        Ok(FeatureInformation {
            id: u16::from(payload[0]) << 8 | u16::from(payload[1]),
            typ: FeatureType::from_bits_retain(payload[2]),
            version: if feature_set_version == 0 {
                0
            } else {
                payload[3]
            },
        })
    }
}

/// Information about one feature, from [`FeatureSetFeature::get_feature`].
#[derive(Clone, Copy, Hash, Debug)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
#[non_exhaustive]
pub struct FeatureInformation {
    /// The protocol ID of the feature.
    pub id: u16,

    /// The type of the feature.
    pub typ: FeatureType,

    /// Multi-version features are always backwards compatible as long as the
    /// feature ID does not change, meaning functions implemented for an older
    /// version of the same feature will behave as expected for every later
    /// version.
    ///
    /// This field was added in feature version 1 and will be `0` for all older
    /// versions.
    pub version: u8,
}
