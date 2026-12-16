//! The time each step of a headset setting's I/O may take.
//!
//! A headset setting's write resolves its feature, calls it a few times and
//! reads the result back. Left to the channel, each request may wait five
//! seconds, so one slow reply could spend the agent's whole deadline for the
//! write and report a timeout for a setting the headset did take. Bounding
//! every step keeps the whole write inside [`HEADSET_SETTING_WRITE_BUDGET`].

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use hidpp::channel::HidppChannel;
use hidpp::device::Device;
use hidpp::feature::CreatableFeature;
use hidpp::protocol::v20::Hidpp20Error;

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature};

/// How long resolving a setting's feature may take: a ping, then a root
/// lookup.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);
/// How long one call of a setting's feature may take.
const CALL_TIMEOUT: Duration = Duration::from_millis(750);
/// The most calls any headset setting's write makes after the lookup: the
/// microphone gain reads its range and gain, writes, and reads the gain
/// back.
const MOST_CALLS: u32 = 4;

/// The longest a headset setting's write and its read-back can take.
/// Whoever bounds such a write must give it at least this.
pub const HEADSET_SETTING_WRITE_BUDGET: Duration =
    LOOKUP_TIMEOUT.saturating_add(CALL_TIMEOUT.saturating_mul(MOST_CALLS));

/// Open feature `F` on the headset at `index`, within [`LOOKUP_TIMEOUT`].
pub(super) async fn open<F: CreatableFeature + 'static>(
    channel: &Arc<HidppChannel>,
    index: u8,
) -> Result<Arc<F>, WriteError> {
    let lookup = async {
        let mut device = connect(channel, index).await?;
        open_feature::<F>(&mut device).await
    };
    tokio::time::timeout(LOOKUP_TIMEOUT, lookup)
        .await
        .map_err(|_| WriteError::RequestTimedOut {
            operation: HidppOperation::ResolveFeature,
        })?
}

/// The headset at `index`, within [`LOOKUP_TIMEOUT`], for a caller that
/// looks up several features itself, each lookup a [`call`].
pub(super) async fn device(channel: &Arc<HidppChannel>, index: u8) -> Result<Device, WriteError> {
    tokio::time::timeout(LOOKUP_TIMEOUT, connect(channel, index))
        .await
        .map_err(|_| WriteError::RequestTimedOut {
            operation: HidppOperation::ResolveFeature,
        })?
}

async fn connect(channel: &Arc<HidppChannel>, index: u8) -> Result<Device, WriteError> {
    Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })
}

/// Run one call of feature `F` as part of `operation`, within
/// [`CALL_TIMEOUT`]. A call given up on leaves its reply to the channel,
/// which discards it rather than handing it to a later call.
pub(super) async fn call<F: CreatableFeature, T>(
    operation: HidppOperation,
    request: impl Future<Output = Result<T, Hidpp20Error>>,
) -> Result<T, WriteError> {
    tokio::time::timeout(CALL_TIMEOUT, request)
        .await
        .map_err(|_| WriteError::RequestTimedOut { operation })?
        .map_err(|error| classify_hidpp_error(error, operation, F::ID))
}
