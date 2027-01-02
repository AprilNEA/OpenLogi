//! What capture owes the firmware and when it stops: the restore plan, the
//! stop reasons and the reporting writes shared by mouse and keyboard capture
//! without coupling their manager loops or input semantics. The token that
//! carries an unfinished restore is `session::restore`'s.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use futures_lite::future::poll_once;
use hidpp::channel::{ChannelError, HidppChannel};
use hidpp::device::Device;
use hidpp::feature::CreatableFeature as _;
use hidpp::feature::gaming_g_keys::GamingGKeysFeature;
use hidpp::feature::gestures2::Gestures2Feature;
use hidpp::feature::hires_wheel::{HiResWheelFeature, WheelResolution};
use hidpp::feature::root::RootFeature;
use hidpp::feature::thumbwheel::{ThumbwheelFeature, ThumbwheelStatus};
use hidpp::protocol::{
    DeviceIndex,
    v20::{FeatureIndex, Hidpp20Error},
};
use openlogi_core::device::UnitId;
use thiserror::Error;
use tracing::debug;

use super::capture::ReportingChangeStream;
use super::gesture::HostRestore;
use super::gesture::main_wheel;
use super::restore::{PendingRestore, RestoreOutcome, RestorePlan, SessionFailure};
use crate::backend::BackendError;
use crate::channel::registry::PublicationState;
use crate::reprog_controls::{self, ReprogControlsV4};
use crate::thumbwheel::{self, ThumbwheelReporting};
use crate::{ChannelRegistry, DeviceRoute, HidppOperation, IoSuspended, SharedChannel};

/// Why a capture manager is stopping an active session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureSessionStop {
    /// Capture is no longer wanted, or its controls changed on the same route.
    Shutdown,
    /// The same physical device moved to another route. Restore through that
    /// route before a successor arms.
    Handoff(DeviceRoute),
}

/// Shared slot holding the active capture session's open channel, so bounded
/// hardware writes can reuse it instead of opening a second connection.
pub type CaptureChannelSlot = Arc<RwLock<Option<SharedChannel>>>;

/// Why a capture session could not start (or had to stop).
#[derive(Debug, Error)]
pub enum CaptureError {
    /// HID transport-level failure while enumerating or opening the device.
    #[error("HID transport error")]
    Hid(#[from] BackendError),
    /// No connected device matched the capture route.
    #[error("no connected device matched the capture route")]
    DeviceNotFound,
    /// The device at the target index did not answer HID++.
    #[error("device at index {0:#04x} did not respond to HID++")]
    DeviceUnreachable(u8),
    /// A HID++ feature call returned an error; inner string carries context.
    #[error("HID++ protocol error: {0}")]
    Hidpp(String),
    /// The owner stopped the session before it diverted anything.
    #[error("capture was stopped before it armed")]
    Stopped,
}

impl From<Hidpp20Error> for CaptureError {
    fn from(error: Hidpp20Error) -> Self {
        Self::Hidpp(format!("{error:?}"))
    }
}

impl From<IoSuspended> for CaptureError {
    fn from(error: IoSuspended) -> Self {
        Self::Hid(error.into())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ArmedReporting {
    pub(crate) cid: reprog_controls::ControlId,
    pub(crate) original: reprog_controls::CidReporting,
    policy: ReprogRestorePolicy,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointerDivert {
    Plain,
    RawXy,
    /// Only a control advertising `RAW_WHEEL` may be armed this way.
    RawWheel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReprogRestorePolicy {
    Pointer(PointerDivert),
    Keyboard,
}

impl ArmedReporting {
    pub(crate) fn pointer(
        cid: reprog_controls::ControlId,
        original: reprog_controls::CidReporting,
        divert: PointerDivert,
    ) -> Self {
        Self {
            cid,
            original,
            policy: ReprogRestorePolicy::Pointer(divert),
        }
    }

    pub(crate) fn keyboard(
        cid: reprog_controls::ControlId,
        original: reprog_controls::CidReporting,
    ) -> Self {
        Self {
            cid,
            original,
            policy: ReprogRestorePolicy::Keyboard,
        }
    }

    pub(crate) fn divert_change(self) -> reprog_controls::CidReportingChange {
        match self.policy {
            ReprogRestorePolicy::Pointer(divert) => divert_change(self.original, divert),
            ReprogRestorePolicy::Keyboard => divert_keyboard_key(self.original),
        }
    }

    /// Linux 7.3+ `hid-logitech-hidpp` diverts the Bluetooth Signature M650's
    /// Back/Forward at connect and maps the diverted reports to
    /// `BTN_BACK`/`BTN_FORWARD`, because the native reports have broken
    /// timing. Clearing that diversion would undo the kernel's fix until the
    /// mouse reconnects. Elsewhere a found diversion is a leftover with no
    /// listener, so [`Self::undivert_change`] still clears it.
    ///
    /// `route` is the route the restore writes through, not the one capture
    /// armed on: a handoff restores through the device's new route, where the
    /// kernel may not listen. Keyboard keys are never the kernel's.
    pub(crate) fn undivert_change(
        self,
        route: &DeviceRoute,
    ) -> reprog_controls::CidReportingChange {
        if self.original.diverted
            && matches!(self.policy, ReprogRestorePolicy::Pointer(_))
            && kernel_diverts(route, self.cid)
        {
            return reprog_controls::CidReportingChange {
                diverted: Some(true),
                raw_xy: Some(self.original.raw_xy),
                raw_wheel: (self.policy == ReprogRestorePolicy::Pointer(PointerDivert::RawWheel))
                    .then_some(self.original.raw_wheel),
                remap: self.original.remap,
                ..Default::default()
            };
        }
        match self.policy {
            ReprogRestorePolicy::Pointer(PointerDivert::Plain | PointerDivert::RawXy) => {
                undivert_change(self.original)
            }
            ReprogRestorePolicy::Pointer(PointerDivert::RawWheel) => {
                undivert_raw_wheel_change(self.original)
            }
            ReprogRestorePolicy::Keyboard => undivert_keyboard_key(self.original),
        }
    }

    /// The change leaves the remap alone (`remap: None`, which the device
    /// reads as "keep the current remap"). Capture does not own the remap,
    /// and another client may set it again between the read of `current` and
    /// this write; writing the remap read in `current` would undo that. The
    /// original state stays the one that teardown restores.
    pub(crate) fn redivert_change(
        self,
        current: reprog_controls::CidReporting,
    ) -> Option<reprog_controls::CidReportingChange> {
        let change = reprog_controls::CidReportingChange {
            remap: None,
            ..self.divert_change()
        };
        (!holds(change, current)).then_some(change)
    }
}

/// The Bluetooth Signature M650's Back/Forward under
/// `HIDPP_QUIRK_HIDPP_REPROG_CONTROLS_BTNS` (Linux 7.3+).
fn kernel_diverts(route: &DeviceRoute, cid: reprog_controls::ControlId) -> bool {
    cfg!(target_os = "linux")
        && *route
            == (DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb02a,
            })
        // The classic Back/Forward CIDs, the first of each family.
        && [reprog_controls::BACK_CIDS[0], reprog_controls::FORWARD_CIDS[0]].contains(&cid.0)
}

/// The remap is not compared: [`ArmedReporting::redivert_change`] does not
/// write it.
fn holds(
    change: reprog_controls::CidReportingChange,
    current: reprog_controls::CidReporting,
) -> bool {
    let holds = |wanted: Option<bool>, now: bool| wanted.is_none_or(|wanted| wanted == now);
    holds(change.diverted, current.diverted)
        && holds(change.persistently_diverted, current.persistently_diverted)
        && holds(change.raw_xy, current.raw_xy)
        && holds(change.force_raw_xy, current.force_raw_xy)
        && holds(change.analytics_key_events, current.analytics_key_events)
        && holds(change.raw_wheel, current.raw_wheel)
}

pub(crate) struct ReprogRestore {
    feature_index: FeatureIndex,
    controls: Vec<ArmedReporting>,
}

impl ReprogRestore {
    pub(crate) fn new(feature_index: FeatureIndex, controls: Vec<ArmedReporting>) -> Option<Self> {
        (!controls.is_empty()).then_some(Self {
            feature_index,
            controls,
        })
    }
}

/// Owns every `0x1b04` write a capture session may need to undo.
pub(crate) struct DivertedControls {
    controls: ReprogControlsV4,
    reporting: Vec<ArmedReporting>,
    changes: Option<ReportingChangeStream>,
}

impl DivertedControls {
    /// Subscribe before the first write so changes during arming are not lost.
    pub(crate) fn new(controls: ReprogControlsV4) -> Self {
        let changes = Some(Box::pin(controls.reporting_changes()) as ReportingChangeStream);
        Self {
            controls,
            reporting: Vec::new(),
            changes,
        }
    }

    pub(crate) fn feature(&self) -> &ReprogControlsV4 {
        &self.controls
    }

    pub(crate) fn armed_reporting(&self) -> Option<(&ReprogControlsV4, &[ArmedReporting])> {
        (!self.reporting.is_empty()).then_some((&self.controls, &self.reporting))
    }

    pub(crate) fn take_changes(&mut self) -> Option<ReportingChangeStream> {
        self.changes.take()
    }

    /// A lost reply cannot prove a write failed, so record ownership first.
    pub(crate) async fn divert(
        &mut self,
        reporting: ArmedReporting,
        change: reprog_controls::CidReportingChange,
    ) -> Result<(), Hidpp20Error> {
        self.reporting.push(reporting);
        self.controls
            .set_cid_reporting(reporting.cid, change)
            .await?;
        Ok(())
    }

    /// Keep ownership until the firmware confirms the handback.
    pub(crate) async fn hand_back(
        &mut self,
        cid: reprog_controls::ControlId,
        route: &DeviceRoute,
    ) -> Result<(), Hidpp20Error> {
        if let Some(position) = self
            .reporting
            .iter()
            .position(|reporting| reporting.cid == cid)
        {
            let reporting = self.reporting[position];
            self.controls
                .set_cid_reporting(cid, reporting.undivert_change(route))
                .await?;
            self.reporting.remove(position);
        }
        Ok(())
    }

    /// A withdrawal ends this with an error before the next write.
    pub(crate) async fn rearm(
        &self,
        mut withdrawn: Pin<&mut impl Future<Output = ()>>,
    ) -> Result<(), Hidpp20Error> {
        for reporting in &self.reporting {
            if poll_once(withdrawn.as_mut()).await.is_some() {
                return Err(ChannelError::Timeout.into());
            }
            self.controls
                .set_cid_reporting_until(
                    reporting.cid,
                    reporting.divert_change(),
                    withdrawn.as_mut(),
                )
                .await?;
        }
        Ok(())
    }

    pub(crate) fn into_restore(self) -> Option<ReprogRestore> {
        ReprogRestore::new(self.controls.feature_index(), self.reporting)
    }
}

/// The [`OwedControls::unit`] to arm `device` with. Read before the first
/// divert: a control diverted with no record of its device could not be handed
/// back on another route.
pub(crate) async fn unit_to_restore(device: &mut Device) -> Result<Option<UnitId>, CaptureError> {
    crate::write::unit_id(device, HidppOperation::ResolveFeature)
        .await
        .map_err(|error| CaptureError::Hidpp(error.to_string()))
}

/// The index of feature `id` on the device behind `root` now, or `None` when
/// it lists no such feature.
pub(crate) async fn listed_index(
    root: &RootFeature,
    id: u16,
) -> Result<Option<FeatureIndex>, Hidpp20Error> {
    Ok(root.get_feature(id).await?.map(|info| info.index))
}

/// The `0x2150` wheel's mode and rotation sign, or the diversion bit of
/// Gestures2 gesture 46 on devices without `0x2150`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThumbwheelRestore {
    Thumbwheel {
        feature_index: FeatureIndex,
        status: ThumbwheelReporting,
    },
    /// Teardown selects native reporting, like the main wheel. A diversion bit
    /// found set at arming belongs to a session that never tore down, so
    /// restoring it would leave the wheel diverted indefinitely.
    ///
    /// Gesture 46 is looked up again at teardown, not kept from arming: a
    /// feature table that changed in between (firmware update) must not turn
    /// the write into one aimed at another feature.
    Gesture46,
}

impl ThumbwheelRestore {
    pub(crate) fn new(feature_index: FeatureIndex, original: Option<ThumbwheelStatus>) -> Self {
        Self::Thumbwheel {
            feature_index,
            status: thumbwheel::status_to_restore(original),
        }
    }
}

/// A device that no longer reports `0x6501` has nothing to restore.
async fn restore_gesture46(
    channel: Arc<HidppChannel>,
    device_index: DeviceIndex,
) -> Result<(), Hidpp20Error> {
    let root = RootFeature::new(Arc::clone(&channel), device_index, FeatureIndex::ROOT);
    let Some(info) = root.get_feature(Gestures2Feature::ID).await? else {
        return Ok(());
    };
    Gestures2Feature::new(channel, device_index, info.index)
        .set_thumbwheel_diverted(false)
        .await
        .map(|_| ())
}

/// Teardown always selects native reporting, like a `0x1b04` control found
/// diverted before arming: a diverted wheel then is left over from a session
/// that never tore down, and handing it back keeps the wheel scrolling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HiResWheelRestore {
    feature_index: FeatureIndex,
    /// The native resolution to put back, when the divert changed it.
    resolution: Option<WheelResolution>,
}

impl HiResWheelRestore {
    pub(crate) fn new(feature_index: FeatureIndex, resolution: Option<WheelResolution>) -> Self {
        Self {
            feature_index,
            resolution,
        }
    }
}

/// Teardown hands the whole row back: the `0x8010` feature has no per-key
/// state to restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GKeysRestore {
    feature_index: FeatureIndex,
}

impl GKeysRestore {
    pub(crate) fn new(feature_index: FeatureIndex) -> Self {
        Self { feature_index }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CaptureStop {
    Shutdown,
    ChannelChanged,
    /// The paired slot went offline while its USB receiver remains current.
    ReceiverSlotGone,
    Handoff(DeviceRoute),
}

/// What a capture session writes to hand its controls back.
///
/// One untimed attempt per control; a failed one leaves the whole plan owed.
#[derive(Debug, Default)]
pub struct CaptureRestorePlan {
    /// `None` for a [detached](PendingCaptureRestore::detached) token, which
    /// has nothing to write.
    armed: Option<ArmedRestore>,
}

#[derive(Debug)]
struct ArmedRestore {
    /// The route capture armed on. The feature indexes in `controls` are that
    /// route's: a device can list its features at other indexes on another
    /// transport.
    route: DeviceRoute,
    controls: OwedControls,
}

/// The controls a capture session diverted, and the device it took them from.
#[derive(Default)]
pub(crate) struct OwedControls {
    /// The `0x0003` unit ID of the device capture armed on, or `None` for a
    /// device without that feature.
    pub(crate) unit: Option<UnitId>,
    pub(crate) reprog: Option<ReprogRestore>,
    pub(crate) thumb: Option<ThumbwheelRestore>,
    pub(crate) main_wheel: Option<HiResWheelRestore>,
    pub(crate) host: Option<HostRestore>,
    pub(crate) g_keys: Option<GKeysRestore>,
}

impl fmt::Debug for OwedControls {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OwedControls")
            .field("has_unit", &self.unit.is_some())
            .field(
                "reporting_count",
                &self
                    .reprog
                    .as_ref()
                    .map_or(0, |reprog| reprog.controls.len()),
            )
            .field("has_thumbwheel", &self.thumb.is_some())
            .field("has_main_wheel", &self.main_wheel.is_some())
            .field("host_mode", &self.host.is_some())
            .field("g_key_row", &self.g_keys.is_some())
            .finish()
    }
}

impl OwedControls {
    /// These controls with every feature index looked up on `current`. A feature
    /// that `current` does not list leaves nothing to restore there.
    async fn relocated(&self, current: &SharedChannel) -> Result<Self, Hidpp20Error> {
        let root = RootFeature::new(
            Arc::clone(current.channel()),
            current.device_index(),
            FeatureIndex::ROOT,
        );
        let reprog = match &self.reprog {
            Some(reprog) => listed_index(&root, reprog_controls::FEATURE_ID)
                .await?
                .and_then(|index| ReprogRestore::new(index, reprog.controls.clone())),
            None => None,
        };
        let thumb = match self.thumb {
            Some(ThumbwheelRestore::Thumbwheel { status, .. }) => {
                listed_index(&root, ThumbwheelFeature::ID)
                    .await?
                    .map(|feature_index| ThumbwheelRestore::Thumbwheel {
                        feature_index,
                        status,
                    })
            }
            thumb @ (Some(ThumbwheelRestore::Gesture46) | None) => thumb,
        };
        let main_wheel = match self.main_wheel {
            Some(wheel) => listed_index(&root, HiResWheelFeature::ID)
                .await?
                .map(|index| HiResWheelRestore::new(index, wheel.resolution)),
            None => None,
        };
        let host = match &self.host {
            Some(host) => host.relocated(&root).await?,
            None => None,
        };
        let g_keys = match self.g_keys {
            Some(_) => listed_index(&root, GamingGKeysFeature::ID)
                .await?
                .map(GKeysRestore::new),
            None => None,
        };
        Ok(Self {
            unit: self.unit,
            reprog,
            thumb,
            main_wheel,
            host,
            g_keys,
        })
    }

    /// Write every recorded control back through these feature indexes.
    async fn write_on(&self, current: &SharedChannel, registry: &ChannelRegistry) -> bool {
        let channel = Arc::clone(current.channel());
        let device_index = current.device_index();
        let mut restored = true;
        if let Some(reprog) = &self.reprog {
            let bounded =
                ReprogControlsV4::new(channel.clone(), device_index, reprog.feature_index);
            let draining = bounded.clone().drain_writes();
            for &reporting in &reprog.controls {
                if !registry.is_current(current) {
                    return false;
                }
                let controls = match reporting.policy {
                    ReprogRestorePolicy::Pointer(_) => &draining,
                    ReprogRestorePolicy::Keyboard => &bounded,
                };
                let result = controls
                    .set_cid_reporting_until(
                        reporting.cid,
                        reporting.undivert_change(current.route()),
                        registry.wait_until_withdrawn(current),
                    )
                    .await;
                restored &= restore_result(result.map(|_| ()), "captured control");
            }
        }
        if !registry.is_current(current) {
            return false;
        }
        if let Some(wheel) = self.main_wheel {
            let feature =
                HiResWheelFeature::new(channel.clone(), device_index, wheel.feature_index);
            restored &= restore_result(
                main_wheel::undivert(&feature, wheel.resolution).await,
                "main wheel",
            );
        }
        if !registry.is_current(current) {
            return false;
        }
        if let Some(thumb) = self.thumb {
            let result = match thumb {
                ThumbwheelRestore::Thumbwheel {
                    feature_index,
                    status,
                } => {
                    ThumbwheelFeature::new(channel.clone(), device_index, feature_index)
                        .set_thumbwheel_reporting(status.mode, status.invert_direction)
                        .await
                }
                ThumbwheelRestore::Gesture46 => {
                    restore_gesture46(channel.clone(), device_index).await
                }
            };
            restored &= restore_result(result, "thumb wheel");
        }
        if !registry.is_current(current) {
            return false;
        }
        if let Some(host) = &self.host {
            restored &= host.restore_on(&channel, device_index).await;
        }
        if !registry.is_current(current) {
            return false;
        }
        if let Some(g_keys) = self.g_keys {
            let feature = GamingGKeysFeature::new(channel, device_index, g_keys.feature_index);
            restored &= restore_result(feature.release_row().await, "G-key row");
        }
        restored
    }
}

impl RestorePlan for CaptureRestorePlan {
    async fn restore_on(&self, current: &SharedChannel, registry: &ChannelRegistry) -> bool {
        // Boxed: every session future holds this one, and a second plan and
        // its lookups would make each of them that much larger.
        Box::pin(async {
            let Some(ArmedRestore { route, controls }) = &self.armed else {
                return true;
            };
            if route == current.route() {
                return controls.write_on(current, registry).await;
            }
            // The route was elected for the device that owes this restore, but
            // another one can take a receiver slot before inventory sees it.
            // Its features would be found just as well.
            match crate::get_unit_id_on(current, HidppOperation::ResolveFeature).await {
                Ok(unit) if unit == controls.unit => {}
                Ok(_) => {
                    debug!(route = %current.route(), "another device answers on the route; not restoring");
                    return false;
                }
                Err(error) => return restore_result(Err(error), "unit ID read"),
            }
            match controls.relocated(current).await {
                Ok(controls) => controls.write_on(current, registry).await,
                Err(error) => restore_result(Err(error), "feature lookup"),
            }
        })
        .await
    }
}

/// Firmware ownership a capture session could not release.
pub type PendingCaptureRestore = PendingRestore<CaptureRestorePlan>;

/// How a capture session completed its firmware teardown.
pub type CaptureSessionOutcome = RestoreOutcome<CaptureRestorePlan>;

/// A capture setup failure plus any ownership its rollback could not release.
pub type CaptureSessionFailure = SessionFailure<CaptureError, CaptureRestorePlan>;

impl PendingCaptureRestore {
    /// Token aimed at `route` whose retry writes nothing and completes once that route is current.
    #[must_use]
    pub fn detached(route: DeviceRoute) -> Self {
        Self::without_channel(route, CaptureRestorePlan::default())
    }

    pub(crate) fn new(retired: &SharedChannel, controls: OwedControls) -> Option<Self> {
        if controls.reprog.is_none()
            && controls.thumb.is_none()
            && controls.main_wheel.is_none()
            && controls.host.is_none()
            && controls.g_keys.is_none()
        {
            return None;
        }
        let route = retired.route().clone();
        let armed = Some(ArmedRestore { route, controls });
        Some(Self::owing(retired, CaptureRestorePlan { armed }))
    }
}

pub(crate) async fn restore_after_stop(
    stop: CaptureStop,
    pending: Option<PendingCaptureRestore>,
    registry: &ChannelRegistry,
) -> CaptureSessionOutcome {
    let Some(pending) = pending else {
        return CaptureSessionOutcome::Restored;
    };
    match stop {
        // An offline slot can return without the receiver being unplugged.
        // Its exact route must be published again before restoration writes.
        CaptureStop::ReceiverSlotGone => {
            CaptureSessionOutcome::RestorePending(pending.allow_current_channel())
        }
        CaptureStop::Shutdown => pending.allow_current_channel().retry(registry).await,
        CaptureStop::ChannelChanged => pending.retry(registry).await,
        CaptureStop::Handoff(route) => pending.retry_via(route, registry).await,
    }
}

/// Re-check inventory at shutdown so a simultaneously ready stop request does
/// not win over publication replacement and write through a retired channel.
pub(crate) fn stop_for_current_publication(
    registry: &ChannelRegistry,
    retired: &SharedChannel,
) -> CaptureStop {
    match registry.publication(retired) {
        PublicationState::Current => CaptureStop::Shutdown,
        PublicationState::SlotOffline => CaptureStop::ReceiverSlotGone,
        PublicationState::Retired => CaptureStop::ChannelChanged,
    }
}

/// Report the channel so inventory replaces it. Otherwise inventory keeps
/// publishing it until its own probes fail twice, and the restarted session
/// would arm on the same dead channel (#2020).
///
/// An accepted report stops as a channel change: inventory retires the
/// channel on its next pass, so the restore waits for the replacement. Writing
/// it through the silent channel would hold that channel open, one write
/// timeout per control, while inventory tries to reopen the device.
pub(crate) fn stop_for_dead_channel(
    registry: &ChannelRegistry,
    dead: &SharedChannel,
) -> CaptureStop {
    if registry.report_dead(dead) {
        return CaptureStop::ChannelChanged;
    }
    stop_for_current_publication(registry, dead)
}

/// The returned reason never carries a cached replacement across an await;
/// restoration performs a fresh registry lookup instead.
pub(crate) async fn wait_for_channel_change(
    registry: &ChannelRegistry,
    retired: &SharedChannel,
) -> CaptureStop {
    registry.wait_until_withdrawn(retired).await;
    stop_for_current_publication(registry, retired)
}

/// Keep accepting diverted reports until firmware teardown has completed.
pub(crate) async fn drop_listener_after<T, R>(listener: T, teardown: impl Future<Output = R>) -> R {
    let result = teardown.await;
    drop(listener);
    result
}

/// This is how arming heals what a previous process left in device RAM
/// instead of trusting it: a diversion from a killed agent, an older version,
/// or another Logitech client. Only `diverted`, `raw_xy`, and `force_raw_xy`
/// are compared and cleared. Nothing in OpenLogi turns `force_raw_xy` on, so
/// a set bit is always someone else's leak, but it is cleared only where the
/// control advertises the capability: firmware without it never sees the
/// valid bit. A diversion the host kernel made on `route` is not a leak and
/// stays; raw XY on top of it is one.
///
/// Every other setting is left unchanged. That includes the remap
/// (`remap: None`, which the device reads as "keep the current remap"):
/// writing back the remap read in `current` would undo one that another
/// client sets between that read and this write.
pub(crate) fn release_change(
    route: &DeviceRoute,
    cid: reprog_controls::ControlId,
    flags: reprog_controls::CidFlags,
    current: reprog_controls::CidReporting,
) -> Option<reprog_controls::CidReportingChange> {
    let kernels = kernel_diverts(route, cid);
    let clear_force_raw_xy = current.force_raw_xy && flags.supports_force_raw_xy();
    let leaked = (current.diverted && !kernels) || current.raw_xy || clear_force_raw_xy;
    leaked.then(|| reprog_controls::CidReportingChange {
        diverted: (!kernels).then_some(false),
        raw_xy: Some(false),
        force_raw_xy: clear_force_raw_xy.then_some(false),
        ..Default::default()
    })
}

pub(crate) fn divert_change(
    reporting: reprog_controls::CidReporting,
    divert: PointerDivert,
) -> reprog_controls::CidReportingChange {
    reprog_controls::CidReportingChange {
        diverted: Some(true),
        raw_xy: Some(divert == PointerDivert::RawXy),
        // Left untouched unless requested: a control without `RAW_WHEEL` has
        // no raw-wheel state to write.
        raw_wheel: (divert == PointerDivert::RawWheel).then_some(true),
        remap: reporting.remap,
        ..Default::default()
    }
}

/// Keyboards do not support raw XY.
pub(crate) fn divert_keyboard_key(
    reporting: reprog_controls::CidReporting,
) -> reprog_controls::CidReportingChange {
    reprog_controls::CidReportingChange {
        diverted: Some(true),
        raw_xy: None,
        remap: reporting.remap,
        ..Default::default()
    }
}

pub(crate) fn restore_result<E: fmt::Display>(result: Result<(), E>, what: &str) -> bool {
    if let Err(error) = result {
        tracing::warn!(%error, control = what, "failed to restore control mapping");
        false
    } else {
        true
    }
}

pub(crate) fn undivert_change(
    reporting: reprog_controls::CidReporting,
) -> reprog_controls::CidReportingChange {
    reprog_controls::CidReportingChange {
        diverted: Some(false),
        raw_xy: Some(false),
        remap: reporting.remap,
        ..Default::default()
    }
}

pub(crate) fn undivert_raw_wheel_change(
    reporting: reprog_controls::CidReporting,
) -> reprog_controls::CidReportingChange {
    reprog_controls::CidReportingChange {
        raw_wheel: Some(false),
        ..undivert_change(reporting)
    }
}

pub(crate) fn undivert_keyboard_key(
    reporting: reprog_controls::CidReporting,
) -> reprog_controls::CidReportingChange {
    reprog_controls::CidReportingChange {
        diverted: Some(false),
        raw_xy: None,
        remap: reporting.remap,
        ..Default::default()
    }
}
