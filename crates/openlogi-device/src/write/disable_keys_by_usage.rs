//! HID++ `0x4522 DisableKeysByUsage` writes (Game Mode on G-series keyboards).

use std::sync::Arc;

use hidpp::{
    device::Device,
    feature::{CreatableFeature, disable_keys_by_usage::DisableKeysByUsageFeature},
};

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature};
use crate::SharedChannel;

/// Replace the set of disabled HID keyboard usages on `shared`.
///
/// `0x4522` is cumulative on write and does not expose a read-back function, so
/// applying a desired list clears all keys first with `enable_all_keys` and
/// then disables the non-zero usages in `usages`.
pub async fn set_disabled_usages_on(
    shared: &SharedChannel,
    usages: &[u8],
) -> Result<(), WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let feature = open_feature::<DisableKeysByUsageFeature>(&mut device).await?;
    let err = |e| {
        classify_hidpp_error(
            e,
            HidppOperation::WriteDisableKeys,
            DisableKeysByUsageFeature::ID,
        )
    };
    feature.enable_all_keys().await.map_err(err)?;
    let filtered: Vec<u8> = usages.iter().copied().filter(|&u| u != 0).collect();
    if !filtered.is_empty() {
        feature.disable_keys(&filtered).await.map_err(err)?;
    }
    Ok(())
}
