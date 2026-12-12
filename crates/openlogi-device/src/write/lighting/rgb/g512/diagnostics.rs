//! Standalone G512 X 75 diagnostics (hardware Game Mode via `0x8101`/`0x4523`,
//! plus re-export of generic `0x8071` onboard slot enumeration).
//!
//! An empty `0x4523 fn0` payload would clear all locks, so the read path uses
//! the stored profile exclusively.

use super::super::effects;
use super::{
    CreatableFeature, DeviceRoute, DisableControlsFeature, Duration, EmittingFeature, HidBackend,
    Hidpp20Error, HidppOperation, ProfileManagementFeature, WriteError, check_route,
    classify_hidpp_error, device, open_feature, profile_error, with_route,
};
pub use effects::StoredEffect;
pub use hidpp::feature::disable_controls::GameMode;
use openlogi_core::config::lighting::ControlIndex;
use std::collections::BTreeSet;

pub(super) fn game_error(error: Hidpp20Error) -> WriteError {
    classify_hidpp_error(error, HidppOperation::Lighting, DisableControlsFeature::ID)
}

pub(super) fn encode_mask(keys: &BTreeSet<ControlIndex>) -> [u8; 16] {
    let mut mask = [0; 16];
    for key in keys {
        let bit = key.into_inner();
        mask[usize::from(bit / 8)] |= 1 << (bit % 8);
    }
    mask
}

pub(super) fn decode_mask(mask: [u8; 16]) -> BTreeSet<ControlIndex> {
    (0u8..128)
        .filter(|&bit| mask[usize::from(bit / 8)] & (1 << (bit % 8)) != 0)
        .filter_map(|bit| ControlIndex::try_new(bit).ok())
        .collect()
}

/// Read the active onboard profile's mask. A live override can differ.
pub async fn game_mode_mask(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<BTreeSet<ControlIndex>, WriteError> {
    check_route(route)?;
    with_route(backend, route, |channel| async move {
        let mut device = device(&channel, route.device_index()).await?;
        let profile = open_feature::<ProfileManagementFeature>(&mut device).await?;
        profile
            .stored_game_mask()
            .await
            .map(decode_mask)
            .map_err(profile_error)
    })
    .await
}

/// Replace the live Game Mode mask without toggling Game Mode.
pub async fn write_game_mode_mask(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    keys: &BTreeSet<ControlIndex>,
) -> Result<(), WriteError> {
    check_route(route)?;
    with_route(backend, route, |channel| async move {
        let mut device = device(&channel, route.device_index()).await?;
        let controls = open_feature::<DisableControlsFeature>(&mut device).await?;
        controls
            .set_mask(encode_mask(keys))
            .await
            .map_err(game_error)
    })
    .await
}

/// Report each physical button transition until disconnection.
pub async fn watch_game_mode(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    mut observe: impl FnMut(GameMode),
) -> Result<(), WriteError> {
    check_route(route)?;
    with_route(backend, route, |channel| async move {
        let mut device = device(&channel, route.device_index()).await?;
        let controls = open_feature::<DisableControlsFeature>(&mut device).await?;
        let events = controls.listen();
        while channel.is_connected() {
            tokio::select! {
                state = events.recv() => observe(state.map_err(|_| WriteError::DeviceNotFound)?),
                () = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
        }
        Ok(())
    })
    .await
}

/// Enumerate the named synchronized programs in slot order.
///
/// Delegates to the generic `0x8071` enumerator in
/// [`crate::write::stored_rgb_effects`].
pub async fn stored_effects(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<Vec<StoredEffect>, WriteError> {
    effects::stored_effects(backend, route).await
}
