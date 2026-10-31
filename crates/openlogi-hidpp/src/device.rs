//! Implements peripheral devices connected to HID++ channels.

use std::{any::TypeId, collections::HashMap, sync::Arc, time::Duration};

use futures::{FutureExt, select};
use thiserror::Error;
use tracing::trace;

use crate::{
    channel::{ChannelError, HidppChannel},
    feature::{
        self, CreatableFeature, Feature,
        feature_set::{FeatureInformation, FeatureSetFeature},
        root::RootFeature,
    },
    protocol::{
        self, DeviceIndex, ProtocolVersion,
        v20::{FeatureIndex, Hidpp20Error},
    },
};

/// A HID++ peripheral device, not a receiver, on a [`HidppChannel`].
#[derive(Clone)]
pub struct Device {
    chan: Arc<HidppChannel>,

    /// [`Self::new`] always installs one before returning, so [`Self::root`] can
    /// hand it back directly instead of going through the generic (and fallible)
    /// `features` lookup.
    root: Arc<RootFeature>,

    features: HashMap<TypeId, Arc<dyn Feature>>,

    /// The index of the device on the HID++ channel.
    pub device_index: DeviceIndex,

    /// The supported protocol version reported by the device.
    pub protocol_version: ProtocolVersion,
}

impl Device {
    /// Tries to initialize a device on a HID++ channel.
    pub async fn new(
        chan: Arc<HidppChannel>,
        device_index: DeviceIndex,
    ) -> Result<Self, DeviceError> {
        let version = protocol::determine_version(&chan, device_index).await?;
        Self::from_version(chan, device_index, version)
    }

    /// Initialize in an owned transaction, draining the submitted native ping.
    /// The owner must drive this future to completion after requester cancellation.
    pub async fn new_write_through(
        chan: Arc<HidppChannel>,
        device_index: DeviceIndex,
    ) -> Result<Self, DeviceError> {
        let version = protocol::determine_version_write_through(&chan, device_index).await?;
        Self::from_version(chan, device_index, version)
    }

    fn from_version(
        chan: Arc<HidppChannel>,
        device_index: DeviceIndex,
        version: Option<ProtocolVersion>,
    ) -> Result<Self, DeviceError> {
        let Some(version) = version else {
            return Err(DeviceError::DeviceNotFound);
        };

        if version == ProtocolVersion::V10 {
            return Err(DeviceError::UnsupportedProtocolVersion);
        }

        // Every HID++2.0 device supports the root feature.
        // We implicitly verified that using [`protocol::determine_version`].
        let mut features: HashMap<TypeId, Arc<dyn Feature>> = HashMap::new();
        let root = insert_feature(
            &mut features,
            RootFeature::new(Arc::clone(&chan), device_index, FeatureIndex::ROOT),
        );

        Ok(Self {
            chan,
            root,
            features,
            device_index,
            protocol_version: version,
        })
    }

    /// Obtains the root feature.
    #[must_use]
    pub fn root(&self) -> Arc<RootFeature> {
        Arc::clone(&self.root)
    }

    /// Overrides an existing implementation of the same type. The caller is
    /// responsible for making sure the device actually supports the feature.
    pub fn add_feature_instance<F: Feature>(&mut self, feature: F) -> Arc<F> {
        insert_feature(&mut self.features, feature)
    }

    /// The caller is responsible for making sure the device actually supports
    /// the feature.
    pub fn add_feature<F: CreatableFeature>(&mut self, feature_index: FeatureIndex) -> Arc<F> {
        self.add_feature_instance(F::new(
            Arc::clone(&self.chan),
            self.device_index,
            feature_index,
        ))
    }

    /// Checks whether the device provides a feature implementation.
    #[must_use]
    pub fn provides_feature<F: Feature>(&self) -> bool {
        self.features.contains_key(&TypeId::of::<F>())
    }

    /// Tries to retrieve a feature implementation from the device.
    #[must_use]
    pub fn get_feature<F: Feature>(&self) -> Option<Arc<F>> {
        self.features
            .get(&TypeId::of::<F>())
            .cloned()
            .and_then(|feat| Arc::downcast::<F>(feat).ok())
    }

    /// Adds implementations for all known features the device supports.
    ///
    /// Returns `Ok(None)` if the [`FeatureSetFeature`] feature, which is
    /// required for feature enumeration, is not supported by the device.
    pub async fn enumerate_features(
        &mut self,
    ) -> Result<Option<Vec<FeatureInformation>>, Hidpp20Error> {
        let Some(feature_set_info) = self.root().get_feature(FeatureSetFeature::ID).await? else {
            return Ok(None);
        };

        let feature_set_feature = self.add_feature::<FeatureSetFeature>(feature_set_info.index);

        let count = feature_set_feature.count().await?;
        trace!(
            index = self.device_index.get(),
            count, "enumerating feature table"
        );
        let mut features = Vec::with_capacity(count as usize);
        for i in 1..=count {
            let i = FeatureIndex::new(i);
            let info = read_feature_entry(
                &feature_set_feature,
                feature_set_info.version,
                self.device_index,
                i,
            )
            .await?;
            trace!(
                index = self.device_index.get(),
                slot = i.get(),
                id = format_args!("{:#06x}", info.id),
                version = info.version,
                "feature",
            );
            features.push(info);

            if i == feature_set_info.index {
                continue;
            }

            let Some(impls) = feature::registry::lookup_version(info.id, info.version) else {
                continue;
            };

            for feat_impl in impls {
                let (type_id, instance) =
                    (feat_impl.producer)(Arc::clone(&self.chan), self.device_index, i);

                self.features.insert(type_id, instance);
            }
        }

        Ok(Some(features))
    }
}

/// Building the `Arc<F>` once and coercing a clone to `Arc<dyn Feature>` for
/// storage avoids an erase-then-downcast round trip through the map, so the
/// returned handle can never fail to be `F`.
fn insert_feature<F: Feature>(
    features: &mut HashMap<TypeId, Arc<dyn Feature>>,
    feature: F,
) -> Arc<F> {
    let feat_rc = Arc::new(feature);
    features.insert(TypeId::of::<F>(), Arc::clone(&feat_rc) as Arc<dyn Feature>);
    feat_rc
}

/// The channel's default [`crate::channel::SEND_RESPONSE_TIMEOUT`] (5s) is
/// longer than the budget most callers give the whole walk, so with it one
/// dropped report would consume the caller's entire probe budget and abort
/// enumeration. A HID++ round trip that is going to answer answers in tens of
/// milliseconds; past this the report is lost, and re-asking beats waiting.
const FEATURE_READ_TIMEOUT: Duration = Duration::from_millis(700);

/// Bluetooth-direct links drop individual reports while the table itself stays
/// stable, so a lost entry is worth re-asking for rather than discarding a walk
/// that may already be thirty entries deep.
const FEATURE_READ_ATTEMPTS: u8 = 4;

/// Lets the link drain before re-asking.
const FEATURE_READ_BACKOFF: Duration = Duration::from_millis(120);

/// A feature-level refusal ([`Hidpp20Error::Feature`]) or an unsupported
/// response returns immediately: the device answered, so re-asking cannot
/// change the answer. Only transport failures are retried.
async fn read_feature_entry(
    feature_set: &FeatureSetFeature,
    feature_set_version: u8,
    device_index: DeviceIndex,
    index: FeatureIndex,
) -> Result<FeatureInformation, Hidpp20Error> {
    let mut last_error = None;
    for attempt in 1..=FEATURE_READ_ATTEMPTS {
        let mut read = std::pin::pin!(feature_set.get_feature(index, feature_set_version).fuse());
        let outcome = select! {
            result = read => Some(result),
            () = futures_timer::Delay::new(FEATURE_READ_TIMEOUT).fuse() => None,
        };
        match outcome {
            Some(Ok(info)) => return Ok(info),
            Some(Err(e @ (Hidpp20Error::Feature(_) | Hidpp20Error::UnsupportedResponse))) => {
                return Err(e);
            }
            Some(Err(e)) => last_error = Some(e),
            None => trace!(
                index = device_index.get(),
                slot = index.get(),
                attempt,
                "feature-table read timed out — re-asking"
            ),
        }
        if attempt < FEATURE_READ_ATTEMPTS {
            futures_timer::Delay::new(FEATURE_READ_BACKOFF).await;
        }
    }
    Err(last_error.unwrap_or(Hidpp20Error::Channel(ChannelError::Timeout)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::{
        channel::mock::{MockRawHidChannel, channel_with_reader},
        feature::{CreatableFeature as _, feature_set::FeatureSetFeature},
        protocol::{
            DeviceIndex,
            v20::{FeatureIndex, Hidpp20Error},
        },
    };

    use super::{FEATURE_READ_ATTEMPTS, read_feature_entry};

    /// Aborting on the first lost report is what made Bluetooth-direct enumeration
    /// give up mid-table, which callers then misread as "not a peripheral".
    #[test]
    fn lost_feature_entry_is_retried_before_giving_up() {
        futures::executor::block_on(async {
            let (raw, handle) = MockRawHidChannel::new();
            let channel = Arc::new(channel_with_reader(raw).await);
            // The mock answers nothing, so every attempt runs to its deadline.
            let feature_set = FeatureSetFeature::new(
                Arc::clone(&channel),
                DeviceIndex::DIRECT,
                FeatureIndex::new(0x01),
            );

            let err =
                read_feature_entry(&feature_set, 1, DeviceIndex::DIRECT, FeatureIndex::new(1))
                    .await
                    .unwrap_err();

            assert!(
                matches!(err, Hidpp20Error::Channel(_)),
                "an unanswered entry surfaces as a transport failure, got {err:?}"
            );
            assert_eq!(
                handle.written_reports().len(),
                usize::from(FEATURE_READ_ATTEMPTS),
                "every attempt should reach the wire"
            );
        });
    }
}

/// Represents a device-specific error.
#[derive(Debug, Error)]
#[non_exhaustive]
pub enum DeviceError {
    /// Indicates that the underlying [`HidppChannel`] returned an error.
    #[error("the HID++ channel returned an error")]
    Channel(#[from] ChannelError),

    /// Indicates that the specified device index points to no device.
    #[error("there is no device with the specified device index")]
    DeviceNotFound,

    /// Indicates that the addressed device does only support HID++1.0.
    #[error("the device does not support HID++2.0 or newer")]
    UnsupportedProtocolVersion,
}
