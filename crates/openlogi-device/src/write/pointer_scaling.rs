//! [`get_pointer_scaling`] and [`set_pointer_scaling`] take any raw factor, for
//! diagnostics. The agent uses [`get_pointer_speed_on`] and
//! [`set_pointer_speed_on`], which carry a bounded [`PointerSpeed`] only.

pub use hidpp::feature::pointer_motion_scaling::PointerScaling;
use hidpp::{
    feature::CreatableFeature, feature::pointer_motion_scaling::PointerMotionScalingFeature,
};
use openlogi_core::hid::PointerSpeed;
use tracing::debug;

use super::{HidppOperation, WriteError, classify_hidpp_error, with_route};
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;
use crate::{DeviceIndex, SharedChannel};

/// Read the pointer-motion scaling of the device `route` reaches.
pub async fn get_pointer_scaling(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<PointerScaling, WriteError> {
    with_route(backend, route, move |channel| async move {
        let feature = channel
            .open_feature::<PointerMotionScalingFeature>()
            .await?;
        read_scaling(&feature).await
    })
    .await
}

/// The returned read-back is the applied value: the spec lets firmware clip
/// the request, though some devices store any non-zero value unchanged, so a
/// caller exposing this to users must bound `scaling` itself.
pub async fn set_pointer_scaling(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    scaling: PointerScaling,
) -> Result<PointerScaling, WriteError> {
    let index = DeviceIndex::new(route.device_index());
    with_route(backend, route, move |channel| async move {
        let feature = channel
            .open_feature::<PointerMotionScalingFeature>()
            .await?;
        feature
            .set_pointer_scaling(scaling)
            .await
            .map_err(|error| {
                classify_hidpp_error(
                    error,
                    HidppOperation::WritePointerScaling,
                    PointerMotionScalingFeature::ID,
                )
            })?;
        let applied = read_scaling(&feature).await?;
        debug!(
            index = index.get(),
            requested = scaling.raw(),
            applied = applied.raw(),
            "pointer scaling written"
        );
        Ok(applied)
    })
    .await
}

/// The firmware stores any non-zero factor (#1372), so a reading outside
/// [`PointerSpeed`]'s range is clamped into it.
pub async fn get_pointer_speed_on(shared: &SharedChannel) -> Result<PointerSpeed, WriteError> {
    let index = shared.device_index();
    let feature = shared.open_feature::<PointerMotionScalingFeature>().await?;
    let scaling = read_scaling(&feature).await?;
    Ok(speed_of(index, scaling))
}

/// Returns the speed the device reports afterwards. The write was acknowledged
/// when the read-back fails, so the requested speed is returned then, as the DPI
/// and report-rate writes do.
pub async fn set_pointer_speed_on(
    shared: &SharedChannel,
    speed: PointerSpeed,
) -> Result<PointerSpeed, WriteError> {
    let index = shared.device_index();
    let Some(scaling) = PointerScaling::from_raw(speed.into_inner()) else {
        unreachable!("a pointer speed is never zero");
    };
    let feature = shared.open_feature::<PointerMotionScalingFeature>().await?;
    feature
        .set_pointer_scaling(scaling)
        .await
        .map_err(|error| {
            classify_hidpp_error(
                error,
                HidppOperation::WritePointerScaling,
                PointerMotionScalingFeature::ID,
            )
        })?;
    match read_scaling(&feature).await {
        Ok(applied) => {
            debug!(index = index.get(), %speed, applied = applied.raw(), "pointer speed written");
            Ok(speed_of(index, applied))
        }
        Err(error) => {
            debug!(index = index.get(), %speed, %error, "pointer speed written (read-back skipped)");
            Ok(speed)
        }
    }
}

fn speed_of(index: DeviceIndex, scaling: PointerScaling) -> PointerSpeed {
    let speed = PointerSpeed::clamped(scaling.raw());
    if speed.into_inner() != scaling.raw() {
        debug!(
            index = index.get(),
            reported = scaling.raw(),
            %speed,
            "pointer scaling outside the supported range"
        );
    }
    speed
}

async fn read_scaling(feature: &PointerMotionScalingFeature) -> Result<PointerScaling, WriteError> {
    feature.get_pointer_scaling().await.map_err(|error| {
        classify_hidpp_error(
            error,
            HidppOperation::ReadPointerScaling,
            PointerMotionScalingFeature::ID,
        )
    })
}

#[cfg(test)]
mod tests;
