//! HID++ `0x8010 GamingGKeys` and `0x8020 GamingMKeys` helpers.

use std::sync::Arc;

use hidpp::{
    device::Device,
    feature::{CreatableFeature, gaming_g_keys::GamingGKeysFeature, mkeys::MKeysFeature},
};

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature};
use crate::SharedChannel;

/// Set the active M-key LED indicator bitmask on `shared` (`0x8020`).
pub async fn set_mkey_state_on(shared: &SharedChannel, mask: u8) -> Result<(), WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let feature = open_feature::<MKeysFeature>(&mut device).await?;
    feature
        .set_mkey_state(mask)
        .await
        .map_err(|e| classify_hidpp_error(e, HidppOperation::WriteLed, MKeysFeature::ID))
}

/// Enable or disable software G-key press events on `shared` (`0x8010`).
pub async fn enable_gkey_events_on(
    shared: &SharedChannel,
    enabled: bool,
) -> Result<(), WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let feature = open_feature::<GamingGKeysFeature>(&mut device).await?;
    let res = if enabled {
        feature.take_row().await
    } else {
        feature.release_row().await
    };
    res.map_err(|e| {
        classify_hidpp_error(e, HidppOperation::ResolveFeature, GamingGKeysFeature::ID)
    })
}
