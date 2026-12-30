//! G512 X 75 live settings. Validate and encode every tag before writing.
//! No directory, flash, RGB ownership or report rate writes.
use hidpp::{
    device::Device,
    feature::{
        CreatableFeature,
        analog_keys::AnalogKeysFeature,
        control_list::ControlListFeature,
        profile_management::ProfileManagementFeature,
        switch_swapability::{SwitchSwapabilityFeature, SwitchType},
    },
    protocol::v20::Hidpp20Error,
};
use openlogi_core::config::analog::AnalogSettings;
use serde::Serialize;
use std::sync::Arc;

use super::{HidppOperation, WriteError, classify_hidpp_error, open_feature, with_route};
use crate::{DeviceRoute, SharedChannel, backend::HidBackend};

mod names;
mod tags;
#[cfg(test)]
mod tests;

/// One populated physical slot.
#[derive(Debug, Clone, Serialize)]
pub struct Key {
    /// ControlList slot number, also the switch mask bit.
    pub index: u8,
    /// Logitech control identifier.
    pub cid: u16,
    /// Config name for this CID.
    pub name: String,
}

/// Readable state. Live tags are write-only.
#[derive(Debug, Serialize)]
pub struct AnalogInfo {
    /// Maximum travel, in mm.
    pub max_travel_mm: f64,
    /// Active onboard profile, queried without changing mode.
    pub active_slot: Option<std::num::NonZeroU8>,
    /// Physical slots and installed switches.
    #[serde(flatten)]
    pub switches: SwitchInfo,
}

/// Physical keys and the result of the last firmware scan.
#[derive(Debug, Serialize)]
pub struct SwitchInfo {
    /// All ControlList keys in slot order.
    pub keys: Vec<Key>,
    /// Installed TMR switch slots.
    pub analog_slots: Vec<u8>,
}

fn protocol<F: CreatableFeature>(error: Hidpp20Error) -> WriteError {
    tracing::debug!(feature = F::ID, ?error, "analog request failed");
    match error {
        Hidpp20Error::Channel(hidpp::channel::ChannelError::Timeout) => {
            WriteError::RequestTimedOut {
                operation: HidppOperation::Analog,
            }
        }
        other => classify_hidpp_error(other, HidppOperation::Analog, F::ID),
    }
}

/// Feature discovery alone says nothing about the table span or tag
/// format. Only this wired model has a captured 14 × 8 ControlList and
/// the live tag dialect implemented in `tags`.
fn require_g512_adapter(route: &DeviceRoute) -> Result<(), WriteError> {
    if route.is_g512_x_75() {
        Ok(())
    } else {
        Err(WriteError::Hidpp(format!(
            "unsupported analog layout and tag dialect for {route}"
        )))
    }
}

async fn connect(shared: &SharedChannel) -> Result<Device, WriteError> {
    let index = shared.device_index();
    Device::new(Arc::clone(shared.channel()), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })
}

async fn keys(device: &mut Device) -> Result<Vec<Key>, WriteError> {
    let controls = open_feature::<ControlListFeature>(device)
        .await?
        .g512x_controls()
        .await
        .map_err(protocol::<ControlListFeature>)?;
    Ok(controls
        .into_iter()
        .map(|control| Key {
            index: control.index,
            cid: control.cid.0,
            name: names::name(control.cid),
        })
        .collect())
}

async fn read_switches(device: &mut Device) -> Result<SwitchInfo, WriteError> {
    let analog_slots = open_feature::<SwitchSwapabilityFeature>(device)
        .await?
        .switches(SwitchType::Analog)
        .await
        .map_err(protocol::<SwitchSwapabilityFeature>)?
        .indices()
        .collect();
    Ok(SwitchInfo {
        keys: keys(device).await?,
        analog_slots,
    })
}

/// Read the switch mask and names independently of profile management.
pub async fn switches(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
) -> Result<SwitchInfo, WriteError> {
    require_g512_adapter(route)?;
    with_route(backend, route, |channel| async move {
        let mut device = connect(&SharedChannel::new(channel, route.clone())).await?;
        read_switches(&mut device).await
    })
    .await
}

/// Read the capabilities, active slot, physical keys and current TMR mask.
pub async fn show(backend: &dyn HidBackend, route: &DeviceRoute) -> Result<AnalogInfo, WriteError> {
    require_g512_adapter(route)?;
    with_route(backend, route, |channel| async move {
        show_on(&SharedChannel::new(channel, route.clone())).await
    })
    .await
}

async fn show_on(shared: &SharedChannel) -> Result<AnalogInfo, WriteError> {
    let mut device = connect(shared).await?;
    let analog = open_feature::<AnalogKeysFeature>(&mut device).await?;
    let max_travel_mm = f64::from(
        analog
            .capabilities()
            .await
            .map_err(protocol::<AnalogKeysFeature>)?
            .max_travel,
    ) / 10.0;
    let active_slot = open_feature::<ProfileManagementFeature>(&mut device)
        .await?
        .active_slot()
        .await
        .map_err(protocol::<ProfileManagementFeature>)?;
    Ok(AnalogInfo {
        max_travel_mm,
        active_slot,
        switches: read_switches(&mut device).await?,
    })
}

/// Start the asynchronous firmware scan.
pub async fn scan(backend: &dyn HidBackend, route: &DeviceRoute) -> Result<(), WriteError> {
    require_g512_adapter(route)?;
    with_route(backend, route, |channel| async move {
        scan_on(&SharedChannel::new(channel, route.clone())).await
    })
    .await
}

async fn scan_on(shared: &SharedChannel) -> Result<(), WriteError> {
    require_g512_adapter(shared.route())?;
    let mut device = connect(shared).await?;
    open_feature::<SwitchSwapabilityFeature>(&mut device)
        .await?
        .start_scan()
        .await
        .map_err(protocol::<SwitchSwapabilityFeature>)
}

/// Apply live settings by route for direct diagnostics.
pub async fn apply(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    settings: &AnalogSettings,
) -> Result<(), WriteError> {
    require_g512_adapter(route)?;
    with_route(backend, route, |channel| async move {
        let shared = SharedChannel::new(channel, route.clone());
        apply_on(&shared, settings, &Connection::new(&shared), || true)
            .await
            .map(drop)
    })
    .await
}

/// Immutable analog capabilities and ControlList for one connection.
/// Only a weak binding is retained, so unplugging can retire the channel.
pub struct Connection {
    binding: crate::WeakSharedChannel,
    layout: tokio::sync::OnceCell<(Vec<Key>, u16)>,
}

impl Connection {
    /// Bind an empty cache to this publication.
    #[must_use]
    pub fn new(shared: &SharedChannel) -> Self {
        Self {
            binding: shared.downgrade(),
            layout: tokio::sync::OnceCell::new(),
        }
    }

    /// Whether this publication can reuse the cached layout.
    #[must_use]
    pub fn matches(&self, shared: &SharedChannel) -> bool {
        self.binding == shared.downgrade()
    }
}

/// Apply volatile settings under one transport turn. Drive every started
/// upload through commit or an explicit HID++ error. Each request owns
/// its response deadline. A superseded transaction returns `Ok(false)`
/// at the next tag or toggle boundary.
pub async fn apply_on(
    shared: &SharedChannel,
    settings: &AnalogSettings,
    connection: &Connection,
    current: impl Fn() -> bool,
) -> Result<bool, WriteError> {
    require_g512_adapter(shared.route())?;
    if !connection.matches(shared) {
        return Err(WriteError::DeviceNotFound);
    }
    let mut device = connect(shared).await?;
    let analog = open_feature::<AnalogKeysFeature>(&mut device).await?;
    let profile = open_feature::<ProfileManagementFeature>(&mut device).await?;
    let (keys, max) = connection
        .layout
        .get_or_try_init(|| async {
            let max = analog
                .capabilities()
                .await
                .map_err(protocol::<AnalogKeysFeature>)?
                .max_travel;
            Ok::<_, WriteError>((keys(&mut device).await?, max))
        })
        .await?;
    let tags = tags::encode(keys, settings, *max).map_err(WriteError::Hidpp)?;
    for (tag, data) in tags {
        if !current() {
            return Ok(false);
        }
        profile
            .write_tag(AnalogKeysFeature::ID, tag, &data)
            .await
            .map_err(protocol::<ProfileManagementFeature>)?;
    }
    if !current() {
        return Ok(false);
    }
    analog
        .set_rapid_trigger(settings.rapid_trigger)
        .await
        .map_err(protocol::<AnalogKeysFeature>)?;
    if !current() {
        return Ok(false);
    }
    analog
        .set_key_priority(settings.key_priority_enabled && !settings.key_priority.is_empty())
        .await
        .map_err(protocol::<AnalogKeysFeature>)?;
    Ok(true)
}
