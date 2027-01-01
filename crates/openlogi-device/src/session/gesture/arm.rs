//! Arming for gesture capture: which of one device's controls a session
//! diverts, the firmware state that records, and how it is re-armed and handed
//! back.

use std::collections::BTreeSet;
use std::num::NonZeroU8;
use std::sync::Arc;

use hidpp::feature::{
    CreatableFeature as _,
    gestures2::Gestures2Feature,
    hires_wheel::{self, HiResWheelFeature},
    thumbwheel::{
        ThumbwheelCapabilities, ThumbwheelDirection, ThumbwheelFeature, ThumbwheelInfo,
        ThumbwheelReportingMode, ThumbwheelStatus,
    },
};
use hidpp::protocol::{
    DeviceIndex,
    v20::{FeatureIndex, Hidpp20Error},
};
use hidpp::{channel::HidppChannel, device::Device};
use openlogi_core::binding::ButtonId;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use super::main_wheel::{self, ArmedMainWheel, MainWheelDivert};
use super::spy::{self, ArmedOnboard};
use super::{CaptureRole, CaptureSpec, CapturedControl};
use crate::reprog_controls::{self, CidInfo, ControlId, ReprogControlsV4};
use crate::session::capture::{ReportingChangeStream, open_device, read_until_stopped};
use crate::session::capture_restore::{
    ArmedReporting, CaptureError, CaptureRestorePlan, CaptureSessionFailure, CaptureSessionStop,
    DivertedControls, HiResWheelRestore, PendingCaptureRestore, PointerDivert, ThumbwheelRestore,
    release_change,
};
use crate::session::host_switch::host_channel;
use crate::session::restore::rollback_start;
use crate::thumbwheel::{WheelResolution, status_to_restore};
use crate::{ChannelRegistry, DeviceRoute, SharedChannel};

#[derive(Default)]
pub(super) struct ArmedControls {
    pub(super) reprog: Option<DivertedControls>,
    pub(super) controls: Vec<CapturedControl>,
    pub(super) hires_per_notch: Option<NonZeroU8>,
    pub(super) thumb: Option<ArmedThumb>,
    pub(super) main_wheel: Option<ArmedMainWheel>,
    pub(super) onboard: Option<ArmedOnboard>,
}

/// A device exposes the thumb wheel either through `0x2150` or, without that
/// feature, as Gestures2 gesture 46, so a session owns at most one of the two.
pub(super) enum ArmedThumb {
    Thumbwheel(ArmedThumbwheel),
    /// On devices without `0x2150` such as the MX Master (`wpid` `0x4041`).
    Gesture46(ArmedGestureThumbwheel),
}

impl ArmedThumb {
    pub(super) fn as_thumbwheel(&self) -> Option<&ArmedThumbwheel> {
        match self {
            Self::Thumbwheel(thumb) => Some(thumb),
            Self::Gesture46(_) => None,
        }
    }

    pub(super) fn gesture46_index(&self) -> Option<FeatureIndex> {
        match self {
            Self::Thumbwheel(_) => None,
            Self::Gesture46(gesture) => Some(gesture.feature_index),
        }
    }

    fn restore(&self) -> ThumbwheelRestore {
        match self {
            Self::Thumbwheel(thumb) => ThumbwheelRestore::new(thumb.feature_index, thumb.original),
            Self::Gesture46(_) => ThumbwheelRestore::Gesture46,
        }
    }

    async fn divert(&self) -> Result<(), Hidpp20Error> {
        match self {
            Self::Thumbwheel(thumb) => {
                thumb
                    .feature
                    .set_thumbwheel_reporting(
                        ThumbwheelReportingMode::Diverted,
                        thumb.info.default_direction
                            != ThumbwheelDirection::PositiveWhenRightOrFront,
                    )
                    .await
            }
            Self::Gesture46(gesture) => gesture
                .feature
                .set_thumbwheel_diverted(true)
                .await
                .map(|_| ()),
        }
    }
}

pub(super) struct ArmedThumbwheel {
    feature: ThumbwheelFeature,
    pub(super) feature_index: FeatureIndex,
    /// Read before diverting: a wheel whose info cannot be read stays native.
    info: ThumbwheelInfo,
    original: Option<ThumbwheelStatus>,
}

impl ArmedThumbwheel {
    pub(super) fn resolution(&self) -> WheelResolution {
        WheelResolution {
            native_res: self.info.native_resolution,
            diverted_res: self.info.diverted_resolution,
        }
    }
}

pub(super) struct ArmedGestureThumbwheel {
    feature: Gestures2Feature,
    /// The `0x6501` index reports arrive under.
    feature_index: FeatureIndex,
}

impl ArmedControls {
    /// A requested control the device does not expose, or cannot divert, is
    /// absent — its presses still reach the OS.
    pub(super) fn diverted_buttons(&self) -> BTreeSet<ButtonId> {
        self.controls
            .iter()
            .filter(|control| {
                matches!(
                    control.role,
                    CaptureRole::Gesture | CaptureRole::Press | CaptureRole::WheelHold
                )
            })
            .map(|control| control.button)
            .collect()
    }

    pub(super) fn armed_reporting(&self) -> Option<(&ReprogControlsV4, &[ArmedReporting])> {
        self.reprog.as_ref()?.armed_reporting()
    }

    pub(super) fn take_reporting_changes(&mut self) -> Option<ReportingChangeStream> {
        let reprog = self.reprog.as_mut()?;
        let changes = reprog.take_changes()?;
        reprog.armed_reporting().map(|_| changes)
    }

    pub(super) fn into_pending(self, retired: &SharedChannel) -> Option<PendingCaptureRestore> {
        let Self {
            reprog,
            thumb,
            main_wheel,
            onboard,
            ..
        } = self;
        PendingCaptureRestore::new(
            retired,
            CaptureRestorePlan {
                reprog: reprog.and_then(DivertedControls::into_restore),
                thumb: thumb.as_ref().map(ArmedThumb::restore),
                main_wheel: main_wheel.as_ref().map(|wheel| {
                    HiResWheelRestore::new(wheel.feature_index, wheel.restore_resolution)
                }),
                host: onboard.as_ref().and_then(ArmedOnboard::restore),
                ..Default::default()
            },
        )
    }

    pub(super) async fn rearm(
        &self,
        withdrawn: impl Future<Output = ()>,
    ) -> Result<(), CaptureError> {
        let mut withdrawn = std::pin::pin!(withdrawn);
        if let Some(rc) = self.reprog.as_ref() {
            rc.rearm(withdrawn.as_mut()).await?;
        }
        tokio::select! {
            biased;
            () = withdrawn => Err(CaptureError::DeviceNotFound),
            rearmed = self.rearm_wheels_and_onboard() => rearmed,
        }
    }

    async fn rearm_wheels_and_onboard(&self) -> Result<(), CaptureError> {
        if let Some(thumb) = self.thumb.as_ref() {
            thumb.divert().await?;
        }
        if let Some(wheel) = self.main_wheel.as_ref() {
            wheel.divert().await?;
        }
        // A half-applied host mode mutes buttons with no spy to replace them.
        if let Some(onboard) = self.onboard.as_ref() {
            onboard.rearm().await?;
        }
        Ok(())
    }
}

/// A stop on `shutdown` ends arming before the first divert, though never in the
/// middle of a write. After that, the caller hears it once the controls are
/// armed.
pub(super) async fn arm_controls(
    shared: &SharedChannel,
    spec: &CaptureSpec,
    registry: &ChannelRegistry,
    shutdown: &mut oneshot::Receiver<CaptureSessionStop>,
) -> Result<ArmedControls, CaptureSessionFailure> {
    let chan = shared.channel();
    let slot = shared.device_index();
    let mut armed = ArmedControls::default();
    let (device, plan) = read_until_stopped(shutdown, async {
        let device = open_device(shared).await?;
        let plan = plan_diverts(&device, chan, slot, spec, &mut armed).await?;
        Ok((device, plan))
    })
    .await?;
    if spec.release_leaks {
        let answers = match &armed.reprog {
            Some(rc) => {
                release_unarmed_controls(shared.route(), rc.feature(), &plan, shutdown).await?
            }
            None => true,
        };
        if answers {
            release_unarmed_wheels(&device, chan, slot, spec, shutdown).await?;
        }
        // A stop that came during the last release has no later read to end.
        read_until_stopped(shutdown, async { Ok(()) }).await?;
    }
    if let Err(error) = divert_controls(&device, shared, spec, plan, &mut armed).await {
        let pending = armed.into_pending(shared);
        return Err(rollback_start(error, pending, registry).await);
    }
    if armed.controls.is_empty()
        && armed.thumb.is_none()
        && armed.main_wheel.is_none()
        && armed.onboard.is_none()
    {
        debug!(slot = slot.get(), "no capturable controls — idle session");
    }
    Ok(armed)
}

#[derive(Default)]
pub(super) struct DivertPlan {
    controls: Vec<CidInfo>,
    /// In the order they are written.
    diverts: Vec<PlannedDivert>,
}

/// Writes nothing. [`arm_controls`] does everything that can wait on the device
/// before the first divert: this, then [`release_unarmed_controls`]. A session
/// has no listener for diverted input until it is armed, so a slow device costs
/// no press meanwhile, and a stop leaves nothing to hand back.
pub(super) async fn plan_diverts(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: DeviceIndex,
    spec: &CaptureSpec,
    armed: &mut ArmedControls,
) -> Result<DivertPlan, CaptureError> {
    let mut plan = DivertPlan::default();
    if let Some(info) = device
        .root()
        .get_feature(reprog_controls::FEATURE_ID)
        .await?
    {
        let rc = ReprogControlsV4::new(Arc::clone(chan), slot, info.index).drain_writes();
        plan.controls = enumerate_controls(&rc).await?;
        let DivertPlan {
            controls,
            diverts: planned,
        } = &mut plan;
        // Register an accessor before the first divert, so a failure on any
        // divert (including the first) can become a restore capability.
        armed.reprog = Some(DivertedControls::new(rc.clone()));

        let implicit_dpi = reprog_controls::DPI_MODE_SHIFT_CIDS
            .into_iter()
            .filter_map(|cid| {
                let cid = ControlId(cid);
                // A requested DPI gesture without raw XY stays native; a plain
                // fallback would deliver the wrong event kind to its dispatch map.
                (!spec.controls.iter().any(|control| {
                    control.cid == cid
                        && control.role == CaptureRole::Gesture
                        && control.button == ButtonId::DpiToggle
                }))
                .then_some(CapturedControl {
                    cid,
                    button: ButtonId::DpiToggle,
                    role: CaptureRole::Dpi,
                })
            })
            .collect::<Vec<_>>();
        // Replay and restoration depend on this order, independent of how
        // callers arrange controls of different roles in the request.
        for role in [
            CaptureRole::Source,
            CaptureRole::Gesture,
            CaptureRole::Dpi,
            CaptureRole::Press,
            CaptureRole::WheelHold,
        ] {
            for mut requested in spec
                .controls
                .iter()
                .chain(&implicit_dpi)
                .copied()
                .filter(|control| control.role == role)
            {
                if planned
                    .iter()
                    .any(|divert| divert.reporting.cid == requested.cid)
                {
                    continue;
                }
                let Some(&control) = controls
                    .iter()
                    .find(|control| control.cid == requested.cid && control.flags.is_divertable())
                else {
                    continue;
                };
                let divert = match role {
                    CaptureRole::Source | CaptureRole::Gesture
                        if control.flags.supports_raw_xy() =>
                    {
                        PointerDivert::RawXy
                    }
                    CaptureRole::Gesture => continue,
                    CaptureRole::Source => {
                        info!(
                            cid = requested.cid.0,
                            "gesture source reports no raw XY — armed for its click only"
                        );
                        PointerDivert::Plain
                    }
                    CaptureRole::WheelHold if control.flags.supports_raw_wheel() => {
                        PointerDivert::RawWheel
                    }
                    CaptureRole::WheelHold => {
                        debug!(
                            cid = requested.cid.0,
                            "control lacks raw-wheel reporting — wheel-hold armed as a click"
                        );
                        requested.role = CaptureRole::Press;
                        PointerDivert::Plain
                    }
                    CaptureRole::Dpi | CaptureRole::Press => PointerDivert::Plain,
                };
                plan_divert(&rc, control, divert, planned).await?;
                armed.controls.push(requested);
            }
        }
        if armed
            .controls
            .iter()
            .any(|control| control.role == CaptureRole::WheelHold)
        {
            armed.hires_per_notch = read_hires_per_notch(device, chan, slot).await?;
        }
    }
    Ok(plan)
}

/// Ownership is recorded before each write: a transport failure cannot prove
/// whether firmware applied that write, so rollback deliberately includes the
/// uncertain current control.
pub(super) async fn divert_controls(
    device: &Device,
    shared: &SharedChannel,
    spec: &CaptureSpec,
    plan: DivertPlan,
    armed: &mut ArmedControls,
) -> Result<(), CaptureError> {
    let chan = shared.channel();
    let slot = shared.device_index();
    if let Some(rc) = armed.reprog.as_mut() {
        for PlannedDivert { reporting, change } in plan.diverts {
            rc.divert(reporting, change).await?;
        }
    }

    if spec.capture_thumbwheel
        && let Some(info) = device.root().get_feature(ThumbwheelFeature::ID).await?
    {
        arm_thumbwheel(chan, slot, info.index, armed).await?;
    } else if spec.capture_thumbwheel {
        arm_gesture_thumbwheel(device, chan, slot, armed).await?;
    }

    if let Some(requested) = spec.divert_main_wheel
        && let Some(info) = device.root().get_feature(HiResWheelFeature::ID).await?
    {
        arm_main_wheel(chan, slot, info.index, requested, armed).await?;
    }
    if let Some(target) = &spec.onboard {
        spy::arm_onboard(device, shared, target, &mut armed.onboard).await?;
    }
    Ok(())
}

/// A wheel whose diversion bit cannot be read stays native and unowned, as in
/// [`arm_thumbwheel`].
async fn arm_gesture_thumbwheel(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: DeviceIndex,
    armed: &mut ArmedControls,
) -> Result<(), CaptureError> {
    let Some(info) = device.root().get_feature(Gestures2Feature::ID).await? else {
        return Ok(());
    };
    let feature = Gestures2Feature::new(Arc::clone(chan), slot, info.index);
    match feature.thumbwheel_diverted().await {
        Ok(Some(_)) => {}
        Ok(None) => return Ok(()),
        Err(error @ Hidpp20Error::Channel(_)) => return Err(error.into()),
        Err(error) => {
            warn!(
                ?error,
                "gesture thumb wheel descriptor read failed — left native"
            );
            return Ok(());
        }
    }
    // Store ownership before the write: a transport error cannot prove
    // whether firmware applied diversion, so rollback must cover it too.
    let gesture = armed
        .thumb
        .insert(ArmedThumb::Gesture46(ArmedGestureThumbwheel {
            feature,
            feature_index: info.index,
        }));
    gesture.divert().await?;
    Ok(())
}

/// The wheel's diverted reports cannot be read without `getThumbwheelInfo`:
/// `default_dir` gives their sign and the two resolutions their scale. A
/// wheel that answers the info read with an error is left native and
/// unowned, and the rest of the session arms anyway, as for a main wheel that
/// refuses. A transport failure still fails arming, so the session retries
/// instead of diverting the wheel blind.
async fn arm_thumbwheel(
    channel: &Arc<HidppChannel>,
    slot: DeviceIndex,
    feature_index: FeatureIndex,
    armed: &mut ArmedControls,
) -> Result<(), CaptureError> {
    let feature = ThumbwheelFeature::new(Arc::clone(channel), slot, feature_index);
    let info = match feature.get_thumbwheel_info().await {
        Ok(info) => info,
        Err(error @ Hidpp20Error::Channel(_)) => return Err(error.into()),
        Err(error) => {
            warn!(?error, "thumb wheel getInfo failed — left native");
            return Ok(());
        }
    };
    // Divert whenever capture was requested: rotation rebinds and the
    // sensitivity multiplier need the diverted event stream even on wheels
    // that report no single-tap capability (e.g. MX Master 4) — lacking the
    // tap only means a bound click can never fire.
    if !info
        .capabilities
        .contains(ThumbwheelCapabilities::SINGLE_TAP)
    {
        debug!("thumb wheel reports no single tap — click not capturable");
    }
    // Read before the first divert: teardown hands back the sign found here.
    let original = match feature.get_thumbwheel_status().await {
        Ok(status) => Some(status),
        Err(e) => {
            warn!(error = ?e, "thumb wheel getStatus failed; restore will select native reporting");
            None
        }
    };
    if original.is_some_and(|status| status.reporting_mode == ThumbwheelReportingMode::Diverted) {
        debug!("thumb wheel was already diverted before arming; restore will select native");
    }
    // Store ownership before the write: a transport error cannot prove
    // whether firmware applied diversion, so rollback must cover it too.
    let thumb = armed.thumb.insert(ArmedThumb::Thumbwheel(ArmedThumbwheel {
        feature,
        feature_index,
        info,
        original,
    }));
    thumb.divert().await?;
    Ok(())
}

/// A wheel that refuses — a feature error, or an echo showing another mode —
/// is handed back to native reporting and the rest of the session arms
/// anyway, so only smoothing is lost rather than every capture on the
/// device. A transport failure still fails arming, which rolls the wheel
/// back with everything else.
async fn arm_main_wheel(
    chan: &Arc<HidppChannel>,
    slot: DeviceIndex,
    feature_index: FeatureIndex,
    requested: MainWheelDivert,
    armed: &mut ArmedControls,
) -> Result<(), CaptureError> {
    let wheel = match ArmedMainWheel::open(chan, slot, feature_index, requested).await {
        Ok(wheel) => wheel,
        Err(error @ Hidpp20Error::Channel(_)) => return Err(error.into()),
        Err(error) => {
            warn!(?error, "main wheel unreadable — left native");
            return Ok(());
        }
    };
    // Same ownership rule as the thumb wheel: recorded before the write,
    // which a transport error leaves uncertain.
    let wheel = armed.main_wheel.insert(wheel);
    match wheel.divert().await {
        Ok(()) => Ok(()),
        Err(error @ Hidpp20Error::Channel(_)) => Err(error.into()),
        Err(error) => {
            // A refused write may still have moved the target, and an echo
            // mismatch says it did something else: hand the wheel back.
            warn!(?error, "main wheel refused the divert — handing it back");
            main_wheel::undivert(&wheel.feature, wheel.restore_resolution).await?;
            armed.main_wheel = None;
            Ok(())
        }
    }
}

struct PlannedDivert {
    reporting: ArmedReporting,
    change: reprog_controls::CidReportingChange,
}

async fn plan_divert(
    rc: &ReprogControlsV4,
    control: CidInfo,
    divert: PointerDivert,
    planned: &mut Vec<PlannedDivert>,
) -> Result<(), CaptureError> {
    let cid = control.cid;
    let original = rc.get_cid_reporting(cid).await?;
    if original.diverted {
        // Left over from a session that never tore down (agent killed, or
        // another Logitech app). Worth a line: replaying this state on restore
        // would leave the button dead.
        debug!(cid = cid.0, "control was already diverted before arming");
    }
    let reporting = ArmedReporting::pointer(cid, original, divert);
    let change = reprog_controls::CidReportingChange {
        // Nothing in OpenLogi sets force raw-XY, the bit that takes the
        // pointer with the diversion: a set bit is another process's leak,
        // cleared here where the control advertises the capability. Firmware
        // without it must never see the valid bit.
        force_raw_xy: (original.force_raw_xy && control.flags.supports_force_raw_xy())
            .then_some(false),
        ..reporting.divert_change()
    };
    planned.push(PlannedDivert { reporting, change });
    Ok(())
}

/// The host keys are left out: the host-switch session arms them. A leaked
/// diversion on any other control — a button the user has since unbound, one
/// another OpenLogi version or another client diverted, one OpenLogi never
/// models — would otherwise outlive every process that could clear it, and
/// leave the control, or with raw XY the pointer, dead until the device
/// power-cycles. Reading first keeps this a no-op on the common, already-native
/// control.
///
/// None of these controls are the session's, so a failure costs it nothing it
/// does own. The first request the device does not answer ends the pass, so a
/// silent device delays arming by one timeout, not one per control.
///
/// A stop on `shutdown` ends the pass at the next read, never during a write:
/// another session may divert the control once this one is over, and a release
/// still on its way could then land after that.
async fn release_unarmed_controls(
    route: &DeviceRoute,
    rc: &ReprogControlsV4,
    plan: &DivertPlan,
    shutdown: &mut oneshot::Receiver<CaptureSessionStop>,
) -> Result<bool, CaptureError> {
    let unarmed = plan.controls.iter().filter(|control| {
        !plan
            .diverts
            .iter()
            .any(|divert| divert.reporting.cid == control.cid)
    });
    release_controls(route, rc, unarmed, shutdown).await
}

/// See [`release_unarmed_controls`] for what ends the pass. Returns whether the
/// device still answers.
pub(crate) async fn release_controls(
    route: &DeviceRoute,
    rc: &ReprogControlsV4,
    controls: impl Iterator<Item = &CidInfo>,
    shutdown: &mut oneshot::Receiver<CaptureSessionStop>,
) -> Result<bool, CaptureError> {
    for &control in controls {
        let cid = control.cid;
        if !control.flags.is_divertable() || host_channel(control).is_some() {
            continue;
        }
        let found = read_until_stopped(shutdown, async { Ok(rc.get_cid_reporting(cid).await) });
        let released = match found.await? {
            Ok(current) => match release_change(route, control.cid, control.flags, current) {
                Some(change) => {
                    info!(
                        cid = format_args!("{:#06x}", cid.0),
                        diverted = current.diverted,
                        raw_xy = current.raw_xy,
                        force_raw_xy = current.force_raw_xy,
                        "releasing a diversion no session owns"
                    );
                    rc.set_cid_reporting(cid, change).await.map(drop)
                }
                None => Ok(()),
            },
            Err(error) => Err(error),
        };
        // An error does not say what the reporting is now: the read may have
        // failed, or only the reply to an applied write.
        if let Err(error) = released {
            warn!(
                cid = format_args!("{:#06x}", cid.0),
                ?error,
                "release not confirmed — the control may still be diverted"
            );
            if matches!(error, Hidpp20Error::Channel(_)) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// The wheels' counterpart of [`release_unarmed_controls`]: a wheel this session
/// does not divert may still be diverted by one that never handed it back, and
/// would then not scroll. As there, a failure costs the session nothing, a
/// device that does not answer ends the pass, and a stop ends it at a read.
async fn release_unarmed_wheels(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: DeviceIndex,
    spec: &CaptureSpec,
    shutdown: &mut oneshot::Receiver<CaptureSessionStop>,
) -> Result<(), CaptureError> {
    if !spec.capture_thumbwheel {
        let found = read_until_stopped(shutdown, async {
            Ok(LeakedWheel::find_thumbwheel(device, chan, slot).await)
        });
        if !release_wheel(found.await?).await {
            return Ok(());
        }
    }
    if spec.divert_main_wheel.is_none() {
        let found = read_until_stopped(shutdown, async {
            Ok(LeakedWheel::find_main_wheel(device, chan, slot).await)
        });
        release_wheel(found.await?).await;
    }
    Ok(())
}

/// A wheel found diverted that the arming session does not divert.
enum LeakedWheel {
    Thumbwheel(ThumbwheelFeature),
    Gesture46(Gestures2Feature),
    Main {
        feature: HiResWheelFeature,
        native: hires_wheel::WheelResolution,
    },
}

impl LeakedWheel {
    async fn find_thumbwheel(
        device: &Device,
        chan: &Arc<HidppChannel>,
        slot: DeviceIndex,
    ) -> Result<Option<Self>, Hidpp20Error> {
        if let Some(info) = device.root().get_feature(ThumbwheelFeature::ID).await? {
            let feature = ThumbwheelFeature::new(Arc::clone(chan), slot, info.index);
            let status = feature.get_thumbwheel_status().await?;
            return Ok((status.reporting_mode == ThumbwheelReportingMode::Diverted)
                .then_some(Self::Thumbwheel(feature)));
        }
        let Some(info) = device.root().get_feature(Gestures2Feature::ID).await? else {
            return Ok(None);
        };
        let feature = Gestures2Feature::new(Arc::clone(chan), slot, info.index);
        let diverted = feature.thumbwheel_diverted().await?;
        Ok((diverted == Some(true)).then_some(Self::Gesture46(feature)))
    }

    async fn find_main_wheel(
        device: &Device,
        chan: &Arc<HidppChannel>,
        slot: DeviceIndex,
    ) -> Result<Option<Self>, Hidpp20Error> {
        let Some(info) = device.root().get_feature(HiResWheelFeature::ID).await? else {
            return Ok(None);
        };
        let feature = HiResWheelFeature::new(Arc::clone(chan), slot, info.index);
        let mode = feature.get_wheel_mode().await?;
        Ok(
            (mode.target == hires_wheel::WheelEventTarget::Diverted).then(|| Self::Main {
                feature,
                native: main_wheel::native_resolution(mode),
            }),
        )
    }

    async fn release(&self) -> Result<(), Hidpp20Error> {
        match self {
            Self::Thumbwheel(feature) => {
                let native = status_to_restore(None);
                feature
                    .set_thumbwheel_reporting(native.mode, native.invert_direction)
                    .await
            }
            Self::Gesture46(feature) => feature.set_thumbwheel_diverted(false).await.map(drop),
            Self::Main { feature, native } => main_wheel::undivert(feature, Some(*native)).await,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::Thumbwheel(_) | Self::Gesture46(_) => "thumb wheel",
            Self::Main { .. } => "main wheel",
        }
    }
}

/// Whether the device still answers.
async fn release_wheel(found: Result<Option<LeakedWheel>, Hidpp20Error>) -> bool {
    let released = match found {
        Ok(None) => return true,
        Ok(Some(wheel)) => {
            info!(
                wheel = wheel.name(),
                "releasing a diversion no session owns"
            );
            wheel.release().await
        }
        Err(error) => Err(error),
    };
    let Err(error) = released else {
        return true;
    };
    warn!(
        ?error,
        "release not confirmed — the wheel may still be diverted"
    );
    !matches!(error, Hidpp20Error::Channel(_))
}

/// Units a high-resolution report carries per notch. `None` when the device has
/// no `0x2121`, so its wheel cannot report in high resolution, or reports a
/// multiplier of zero.
async fn read_hires_per_notch(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: DeviceIndex,
) -> Result<Option<NonZeroU8>, CaptureError> {
    let Some(info) = device.root().get_feature(HiResWheelFeature::ID).await? else {
        return Ok(None);
    };
    let wheel = HiResWheelFeature::new(Arc::clone(chan), slot, info.index);
    let capabilities = wheel.get_wheel_capabilities().await?;
    Ok(NonZeroU8::new(capabilities.multiplier))
}

/// Read in one pass, so we can test several CIDs without rescanning per
/// control.
pub(crate) async fn enumerate_controls(
    rc: &ReprogControlsV4,
) -> Result<Vec<CidInfo>, CaptureError> {
    let count = rc.get_count().await?;
    let mut controls = Vec::with_capacity(usize::from(count));
    for index in 0..count {
        controls.push(rc.get_cid_info(index).await?);
    }
    Ok(controls)
}
