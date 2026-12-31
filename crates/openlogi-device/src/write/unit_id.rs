//! The unit ID tells apart two devices on one route: two devices paired into one
//! receiver slot in turn, or two units of one model on a direct route.

use std::sync::Arc;

use hidpp::device::Device;
use hidpp::feature::CreatableFeature;
use hidpp::feature::device_information::DeviceInformationFeature;

use super::{HidppOperation, WriteError, classify_hidpp_error, find_feature};
use crate::SharedChannel;

pub(crate) async fn unit_id(
    device: &mut Device,
    operation: HidppOperation,
) -> Result<Option<[u8; 4]>, WriteError> {
    let Some(feature) = find_feature::<DeviceInformationFeature>(device).await? else {
        return Ok(None);
    };
    let info = feature
        .get_device_info()
        .await
        .map_err(|error| classify_hidpp_error(error, operation, DeviceInformationFeature::ID))?;
    Ok(Some(info.unit_id))
}

/// `None` when the device has no `DeviceInformation` feature. A write bound to
/// one device reads this to confirm that device is still the one on the channel.
/// The read is part of `operation`: a timeout is its
/// [`WriteError::RequestTimedOut`].
pub async fn get_unit_id_on(
    shared: &SharedChannel,
    operation: HidppOperation,
) -> Result<Option<[u8; 4]>, WriteError> {
    let index = shared.device_index();
    let mut device = Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    unit_id(&mut device, operation).await
}
