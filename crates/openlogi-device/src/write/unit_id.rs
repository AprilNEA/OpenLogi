//! The unit ID tells apart two devices on one route: two devices paired into one
//! receiver slot in turn, or two units of one model on a direct route.

use hidpp::device::Device;
use openlogi_core::device::UnitId;

use hidpp::feature::CreatableFeature;
use hidpp::feature::device_information::{DeviceInformation, DeviceInformationFeature};

use super::{HidppOperation, WriteError, classify_hidpp_error, find_feature};
use crate::SharedChannel;

pub(crate) async fn unit_id(
    device: &mut Device,
    operation: HidppOperation,
) -> Result<Option<UnitId>, WriteError> {
    let info = device_information(device, operation).await?;
    Ok(info.map(|info| info.unit_id.into()))
}

/// What the device says it is; `None` when it has no `DeviceInformation`
/// feature.
pub(crate) async fn device_information(
    device: &mut Device,
    operation: HidppOperation,
) -> Result<Option<DeviceInformation>, WriteError> {
    let Some(feature) = find_feature::<DeviceInformationFeature>(device).await? else {
        return Ok(None);
    };
    let info = feature
        .get_device_info()
        .await
        .map_err(|error| classify_hidpp_error(error, operation, DeviceInformationFeature::ID))?;
    Ok(Some(info))
}

/// `None` when the device has no `DeviceInformation` feature. A write bound to
/// one device reads this to confirm that device is still the one on the channel.
/// The read is part of `operation`: a timeout is its
/// [`WriteError::RequestTimedOut`].
pub async fn get_unit_id_on(
    shared: &SharedChannel,
    operation: HidppOperation,
) -> Result<Option<UnitId>, WriteError> {
    let mut device = shared.open().await?;
    unit_id(&mut device, operation).await
}
