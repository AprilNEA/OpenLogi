//! Arming for gesture capture: which of one device's controls a session
//! diverts, the firmware state that records, and how it is re-armed and handed
//! back.

use std::collections::BTreeSet;
use std::num::NonZeroU8;
use std::sync::Arc;

use hidpp::feature::{
    CreatableFeature as _, gestures2::Gestures2Feature, hires_wheel::HiResWheelFeature,
};
use hidpp::protocol::v20::Hidpp20Error;
use hidpp::{channel::HidppChannel, device::Device};
use openlogi_core::binding::ButtonId;
use tokio::sync::oneshot;
use tracing::{debug, info, warn};

use super::CaptureSpec;
use super::main_wheel::{self, ArmedMainWheel, MainWheelDivert};
use super::spy::{self, ArmedOnboard};
use crate::reprog_controls::{self, ReprogControlsV4};
use crate::session::capture::{
    ReportingChangeStream, open_device, read_until_stopped, subscribe_reporting_changes,
};
use crate::session::capture_restore::{
    ArmedReporting, CaptureError, CaptureSessionFailure, CaptureSessionStop, HiResWheelRestore,
    PendingCaptureRestore, PointerDivert, ReprogRestore, ThumbwheelRestore, release_change,
};
use crate::session::host_switch::host_channel;
use crate::session::restore::rollback_start;
use crate::thumbwheel::{
    self, ReportingMode, Thumbwheel, ThumbwheelInfo, WheelDirection, WheelResolution,
};
use crate::{ChannelRegistry, DeviceRoute, SharedChannel};

/// The set of controls a session has diverted, kept so they can be handed back
/// to the firmware on teardown.
#[derive(Default)]
pub(super) struct ArmedControls {
    /// `0x1b04` accessor, present when the device exposes it.
    pub(super) reprog: Option<ReprogControlsV4>,
    /// The gesture-source CIDs armed for gesture mode: the
    /// `spec.divert_gesture_sources` members the device exposes and can
    /// divert. Each is diverted with raw-XY reporting when the control offers
    /// it, and plainly otherwise, so a source that cannot report a swipe
    /// still delivers its click.
    pub(super) gesture_cids: Vec<u16>,
    /// Raw-XY-capable additional CIDs diverted as gesture sources (side
    /// buttons on supported desktops and a gesture-mode DPI/ModeShift button).
    pub(super) gesture_button_cids: Vec<(u16, ButtonId)>,
    /// DPI/ModeShift CIDs diverted as plain buttons when gesture mode is off.
    pub(super) dpi_cids: Vec<u16>,
    /// Standard-button CIDs diverted per the session's [`CaptureSpec`], with
    /// the [`ButtonId`] each dispatches as.
    pub(super) button_cids: Vec<(u16, ButtonId)>,
    /// Wheel-hold CIDs diverted with raw-wheel reporting, with the
    /// [`ButtonId`] each dispatches as. A wheel-hold control without raw-wheel
    /// support is plain-diverted into `button_cids` instead.
    pub(super) wheel_button_cids: Vec<(u16, ButtonId)>,
    /// The main wheel's high-resolution multiplier, read from `0x2121` when a
    /// wheel-hold control is armed; `None` on a wheel without that feature,
    /// which cannot report in high resolution.
    pub(super) hires_per_notch: Option<NonZeroU8>,
    /// Original reporting state for every diverted `0x1b04` control.
    reporting: Vec<ArmedReporting>,
    /// The reporting changes that other clients make on `reprog`, subscribed
    /// before the first diversion write; [`Self::take_reporting_changes`]
    /// hands it to the running session.
    reporting_changes: Option<ReportingChangeStream>,
    /// The thumb wheel, present when it is diverted.
    pub(super) thumb: Option<ArmedThumb>,
    /// `0x2121` main wheel, present when its movement reports are diverted.
    pub(super) main_wheel: Option<ArmedMainWheel>,
    pub(super) onboard: Option<ArmedOnboard>,
}

/// The thumb wheel a capture session diverted. A device exposes it either
/// through `0x2150` or, without that feature, as Gestures2 gesture 46, so a
/// session owns at most one of the two.
pub(super) enum ArmedThumb {
    /// The `0x2150` wheel.
    Thumbwheel(ArmedThumbwheel),
    /// Gestures2 gesture 46, on devices without `0x2150` such as the MX
    /// Master (`wpid` `0x4041`).
    Gesture46(ArmedGestureThumbwheel),
}

impl ArmedThumb {
    /// The `0x2150` wheel, when that is what the session diverted.
    pub(super) fn as_thumbwheel(&self) -> Option<&ArmedThumbwheel> {
        match self {
            Self::Thumbwheel(thumb) => Some(thumb),
            Self::Gesture46(_) => None,
        }
    }

    /// The `0x6501` index gesture-46 reports arrive under, when the session
    /// diverted gesture 46.
    pub(super) fn gesture46_index(&self) -> Option<u8> {
        match self {
            Self::Thumbwheel(_) => None,
            Self::Gesture46(gesture) => Some(gesture.feature_index),
        }
    }

    /// The reporting state teardown hands back.
    fn restore(&self) -> ThumbwheelRestore {
        match self {
            Self::Thumbwheel(thumb) => thumb.restore,
            Self::Gesture46(_) => ThumbwheelRestore::Gesture46,
        }
    }

    /// Divert the wheel's reports to HID++, when arming and again after a wake.
    async fn divert(&self) -> Result<(), Hidpp20Error> {
        match self {
            Self::Thumbwheel(thumb) => thumb.wheel.divert(thumb.direction()).await,
            Self::Gesture46(gesture) => gesture
                .feature
                .set_thumbwheel_diverted(true)
                .await
                .map(|_| ()),
        }
    }
}

pub(super) struct ArmedThumbwheel {
    pub(super) wheel: Thumbwheel,
    /// Read before diverting: a wheel whose info cannot be read stays native.
    info: ThumbwheelInfo,
    restore: ThumbwheelRestore,
}

impl ArmedThumbwheel {
    pub(super) fn resolution(&self) -> WheelResolution {
        self.info.resolution
    }

    fn direction(&self) -> WheelDirection {
        if self.info.positive_is_forward() {
            WheelDirection::Default
        } else {
            WheelDirection::Inverted
        }
    }
}

/// The Gestures2 thumb wheel (gesture 46) a capture session diverted.
pub(super) struct ArmedGestureThumbwheel {
    feature: Gestures2Feature,
    /// The `0x6501` index reports arrive under.
    feature_index: u8,
}

impl ArmedControls {
    /// Every button whose presses this session now reports, each once: the
    /// plain, wheel-hold, and raw-XY button diversions arming actually wrote.
    /// A requested control the device does not expose, or cannot divert, is
    /// absent — its presses still reach the OS.
    pub(super) fn diverted_buttons(&self) -> BTreeSet<ButtonId> {
        self.button_cids
            .iter()
            .chain(&self.wheel_button_cids)
            .chain(&self.gesture_button_cids)
            .map(|&(_, button)| button)
            .collect()
    }

    /// The `0x1b04` accessor and every control armed through it, or `None`
    /// when the session armed no `0x1b04` control.
    pub(super) fn armed_reporting(&self) -> Option<(&ReprogControlsV4, &[ArmedReporting])> {
        let reprog = self.reprog.as_ref()?;
        (!self.reporting.is_empty()).then_some((reprog, self.reporting.as_slice()))
    }

    /// Take the subscription to other clients' reporting changes, or `None`
    /// when the session armed no `0x1b04` control or the subscription was
    /// already taken.
    pub(super) fn take_reporting_changes(&mut self) -> Option<ReportingChangeStream> {
        let changes = self.reporting_changes.take()?;
        (!self.reporting.is_empty()).then_some(changes)
    }

    /// Convert all armed firmware state into the one capability that can
    /// release it. Consuming `self` prevents a session and a restore retry from
    /// both claiming ownership at once.
    pub(super) fn into_pending(self, retired: &SharedChannel) -> Option<PendingCaptureRestore> {
        let Self {
            reprog,
            reporting,
            thumb,
            main_wheel,
            onboard,
            ..
        } = self;
        let reprog =
            reprog.and_then(|controls| ReprogRestore::new(controls.feature_index(), reporting));
        PendingCaptureRestore::new(
            retired,
            reprog,
            thumb.as_ref().map(ArmedThumb::restore),
            main_wheel
                .as_ref()
                .map(|wheel| HiResWheelRestore::new(wheel.feature_index, wheel.restore_resolution)),
            onboard.as_ref().and_then(ArmedOnboard::restore),
            None,
            None,
        )
    }

    /// Reapply volatile diversion after a wireless reconnect broadcast.
    pub(super) async fn rearm(&self) -> bool {
        if let Some(rc) = self.reprog.as_ref() {
            for &reporting in &self.reporting {
                if let Err(error) = rc
                    .set_cid_reporting_full(reporting.cid, reporting.divert_change())
                    .await
                {
                    warn!(
                        cid = format_args!("{:#06x}", reporting.cid),
                        ?error,
                        "re-divert after wake failed"
                    );
                    return false;
                }
            }
        }
        if let Some(thumb) = self.thumb.as_ref()
            && let Err(error) = thumb.divert().await
        {
            warn!(?error, "thumb-wheel re-divert after wake failed");
            return false;
        }
        if let Some(wheel) = self.main_wheel.as_ref()
            && let Err(error) = wheel.divert().await
        {
            warn!(?error, "main-wheel re-divert after wake failed");
            return false;
        }
        // A half-applied host mode mutes buttons with no spy to replace them.
        match self.onboard.as_ref() {
            Some(onboard) => onboard.rearm().await,
            None => true,
        }
    }
}

/// Resolve features off the device's root and divert the controls `spec`
/// selects: the gesture sources (raw-XY where offered), DPI/ModeShift buttons
/// and rebindable standard buttons over `0x1b04`, and the thumb wheel over
/// `0x2150` (or Gestures2 gesture 46 without it). The root-feature lookup
/// mirrors `write::open_feature`, since hidpp 0.2's registry doesn't carry the
/// features OpenLogi reimplements.
///
/// A failure mid-way tries to hand every possibly-diverted control back to the
/// firmware. If compensation is incomplete, the returned failure carries an
/// opaque restore capability for the manager to retain and retry.
///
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
    if spec.release_leaks
        && let Some(rc) = &armed.reprog
    {
        release_unarmed_controls(shared.route(), rc, &plan, shutdown).await?;
        // A stop that came during the last release has no later read to end.
        read_until_stopped(shutdown, async { Ok(()) }).await?;
    }
    if let Err(error) = divert_controls(&device, chan, slot, spec, plan, &mut armed).await {
        let pending = armed.into_pending(shared);
        return Err(rollback_start(error, pending, registry).await);
    }
    if armed.gesture_cids.is_empty()
        && armed.gesture_button_cids.is_empty()
        && armed.dpi_cids.is_empty()
        && armed.button_cids.is_empty()
        && armed.wheel_button_cids.is_empty()
        && armed.thumb.is_none()
        && armed.main_wheel.is_none()
        && armed.onboard.is_none()
    {
        debug!(slot, "no capturable controls — idle session");
    }
    Ok(armed)
}

/// What arming has read of a device's `0x1b04` controls before it writes any.
#[derive(Default)]
pub(super) struct DivertPlan {
    /// Every control the device lists.
    controls: Vec<reprog_controls::CtrlIdInfo>,
    /// The diverts `spec` asks for, in the order they are written.
    diverts: Vec<PlannedDivert>,
}

/// Read the device and plan the `0x1b04` diverts `spec` asks for. Writes
/// nothing.
///
/// [`arm_controls`] does everything that can wait on the device before the first
/// divert: this, then [`release_unarmed_controls`]. A session has no listener
/// for diverted input until it is armed, so a slow device costs no press
/// meanwhile, and a stop leaves nothing to hand back.
pub(super) async fn plan_diverts(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: u8,
    spec: &CaptureSpec,
    armed: &mut ArmedControls,
) -> Result<DivertPlan, CaptureError> {
    let mut plan = DivertPlan::default();
    if let Some(info) = device
        .root()
        .get_feature(reprog_controls::FEATURE_ID)
        .await?
    {
        let rc = ReprogControlsV4::new(Arc::clone(chan), slot, info.index);
        plan.controls = enumerate_controls(&rc).await?;
        let DivertPlan {
            controls,
            diverts: planned,
        } = &mut plan;
        // Register an accessor before the first divert, so a failure on any
        // divert (including the first) can become a restore capability.
        armed.reprog = Some(rc.clone());
        armed.reporting_changes = Some(subscribe_reporting_changes(&rc));

        // Divert each gesture-mode source; a source not listed stays native
        // (an idle HID++ control must not be captured-and-dropped).
        for &cid in &spec.divert_gesture_sources {
            let Some(control) = controls.iter().find(|c| c.cid == cid && c.is_divertable()) else {
                continue;
            };
            // A source without raw XY (the first-generation MX Master's
            // gesture button) cannot report a swipe. Left native, its
            // firmware runs its own action in place of the configured click,
            // so divert it plainly: its press and release still reach the
            // accumulator as a hold, which ends as the map's `Click`.
            let divert = if control.supports_raw_xy() {
                PointerDivert::RawXy
            } else {
                info!(
                    cid = format_args!("{cid:#06x}"),
                    "gesture source reports no raw XY — armed for its click only"
                );
                PointerDivert::Plain
            };
            plan_divert(&rc, *control, divert, planned).await?;
            armed.gesture_cids.push(cid);
        }
        for &(cid, button) in &spec.divert_gesture_buttons {
            if let Some(control) = controls.iter().find(|c| c.cid == cid)
                && control.is_divertable()
                && control.supports_raw_xy()
            {
                plan_divert(&rc, *control, PointerDivert::RawXy, planned).await?;
                armed.gesture_button_cids.push((cid, button));
            }
        }
        for &cid in &reprog_controls::DPI_MODE_SHIFT_CIDS {
            let gesture_requested = spec
                .divert_gesture_buttons
                .iter()
                .any(|&(gesture_cid, button)| gesture_cid == cid && button == ButtonId::DpiToggle);
            if gesture_requested {
                // The raw-XY loop above owns a supported control. An
                // unsupported one must stay native: plain-diverting it while
                // dispatch still expects gesture events would swallow both
                // the configured click and the firmware action.
                continue;
            }
            if let Some(&control) = controls.iter().find(|c| c.cid == cid && c.is_divertable()) {
                plan_divert(&rc, control, PointerDivert::Plain, planned).await?;
                armed.dpi_cids.push(cid);
            }
        }
        for &(cid, button) in &spec.divert_buttons {
            // The plan never lists a raw-XY-diverted gesture source, but
            // guard anyway: a plain (divert, no raw-XY) write here would strip
            // the raw-XY reporting planned above.
            if armed.gesture_cids.contains(&cid)
                || armed
                    .gesture_button_cids
                    .iter()
                    .any(|&(gesture_cid, _)| gesture_cid == cid)
            {
                continue;
            }
            if let Some(&control) = controls.iter().find(|c| c.cid == cid && c.is_divertable()) {
                plan_divert(&rc, control, PointerDivert::Plain, planned).await?;
                armed.button_cids.push((cid, button));
            }
        }
        plan_wheel_hold_diverts(&rc, controls, spec, armed, planned).await?;
        if !armed.wheel_button_cids.is_empty() {
            armed.hires_per_notch = read_hires_per_notch(device, chan, slot).await?;
        }
    }
    Ok(plan)
}

/// Write the diverts of `plan`, then arm the wheels and the onboard profile
/// `spec` asks for. Ownership is recorded before each write: a transport
/// failure cannot prove whether firmware applied that write, so rollback
/// deliberately includes the uncertain current control.
pub(super) async fn divert_controls(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: u8,
    spec: &CaptureSpec,
    plan: DivertPlan,
    armed: &mut ArmedControls,
) -> Result<(), CaptureError> {
    if let Some(rc) = armed.reprog.clone() {
        for PlannedDivert { reporting, change } in plan.diverts {
            // Record ownership before the write: a transport error does not
            // prove the firmware rejected the command, so rollback must cover
            // this CID too.
            armed.reporting.push(reporting);
            rc.set_cid_reporting_full(reporting.cid, change).await?;
        }
    }

    if spec.capture_thumbwheel
        && let Some(info) = device.root().get_feature(thumbwheel::FEATURE_ID).await?
    {
        arm_thumbwheel(Thumbwheel::new(Arc::clone(chan), slot, info.index), armed).await?;
    } else if spec.capture_thumbwheel {
        arm_gesture_thumbwheel(device, chan, slot, armed).await?;
    }

    if let Some(requested) = spec.divert_main_wheel
        && let Some(info) = device.root().get_feature(HiResWheelFeature::ID).await?
    {
        arm_main_wheel(chan, slot, info.index, requested, armed).await?;
    }
    if let Some(target) = &spec.onboard {
        spy::arm_onboard(device, chan, slot, target, &mut armed.onboard).await?;
    }
    Ok(())
}

/// Divert the Gestures2 thumb wheel (gesture 46) for capture on a device
/// without `0x2150`. A wheel whose diversion bit cannot be read stays native
/// and unowned, as in [`arm_thumbwheel`]; teardown selects native reporting.
async fn arm_gesture_thumbwheel(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: u8,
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

/// Divert the thumb wheel for capture.
///
/// Its diverted reports cannot be read without `getThumbwheelInfo`:
/// `default_dir` gives their sign and the two resolutions their scale. A
/// wheel that answers the info read with an error is left native and
/// unowned, and the rest of the session arms anyway, as for a main wheel that
/// refuses. A transport failure still fails arming, so the session retries
/// instead of diverting the wheel blind.
async fn arm_thumbwheel(tw: Thumbwheel, armed: &mut ArmedControls) -> Result<(), CaptureError> {
    let info = match tw.get_info().await {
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
    if !info.supports_single_tap {
        debug!("thumb wheel reports no single tap — click not capturable");
    }
    // Read before the first divert: teardown hands back the reporting
    // state found here (see `ThumbwheelRestore::new`).
    let original = match tw.get_status().await {
        Ok(status) => Some(status),
        Err(e) => {
            warn!(error = ?e, "thumb wheel getStatus failed; restore will select native reporting");
            None
        }
    };
    if original.is_some_and(|status| status.mode == ReportingMode::Diverted) {
        debug!("thumb wheel was already diverted before arming; restore will keep it diverted");
    }
    // Store ownership before the write: a transport error cannot prove
    // whether firmware applied diversion, so rollback must cover it too.
    let thumb = armed.thumb.insert(ArmedThumb::Thumbwheel(ArmedThumbwheel {
        restore: ThumbwheelRestore::new(tw.feature_index(), original),
        wheel: tw,
        info,
    }));
    thumb.divert().await?;
    Ok(())
}

/// Divert the main wheel for smooth scrolling.
///
/// A wheel that refuses — a feature error, or an echo showing another mode —
/// is handed back to native reporting and the rest of the session arms
/// anyway, so only smoothing is lost rather than every capture on the
/// device. A transport failure still fails arming, which rolls the wheel
/// back with everything else.
async fn arm_main_wheel(
    chan: &Arc<HidppChannel>,
    slot: u8,
    feature_index: u8,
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

/// One `0x1b04` divert that arming has read the control for and not written
/// yet.
struct PlannedDivert {
    /// What teardown needs once the divert is written.
    reporting: ArmedReporting,
    change: reprog_controls::CidReportingChange,
}

/// Read `control`'s reporting and plan its divert in the requested mode.
async fn plan_divert(
    rc: &ReprogControlsV4,
    control: reprog_controls::CtrlIdInfo,
    divert: PointerDivert,
    planned: &mut Vec<PlannedDivert>,
) -> Result<(), CaptureError> {
    let cid = control.cid;
    let original = rc.get_cid_reporting(cid).await?;
    if original.diverted {
        // Left over from a session that never tore down (agent killed, or
        // another Logitech app). Worth a line: replaying this state on restore
        // would leave the button dead.
        debug!(cid, "control was already diverted before arming");
    }
    let reporting = ArmedReporting::pointer(cid, original, divert);
    let change = reprog_controls::CidReportingChange {
        // Nothing in OpenLogi sets force raw-XY, the bit that takes the
        // pointer with the diversion: a set bit is another process's leak,
        // cleared here where the control advertises the capability. Firmware
        // without it must never see the valid bit.
        force_raw_xy: (original.force_raw_xy && control.supports_force_raw_xy()).then_some(false),
        ..reporting.divert_change()
    };
    planned.push(PlannedDivert { reporting, change });
    Ok(())
}

/// Hand every divertable `0x1b04` control the session will not divert back to
/// the firmware, best effort, except the host keys, which the host-switch
/// session arms. The release itself keeps a diversion the host kernel made on
/// `route`. A leaked diversion on any other control — a button the user has
/// since unbound, one another OpenLogi version or another client diverted, one
/// OpenLogi never models — would otherwise outlive every process that could
/// clear it, and leave the control, or with raw XY the pointer, dead until the
/// device power-cycles. Reading first keeps this a no-op on the common,
/// already-native control.
///
/// None of these controls are the session's, so a failure costs it nothing it
/// does own. A control the device refuses is skipped. The first request the
/// device does not answer ends the pass, so a silent device delays arming by
/// one timeout, not one per control.
///
/// A stop on `shutdown` ends the pass at the next read, never during a write:
/// another session may divert the control once this one is over, and a release
/// still on its way could then land after that.
async fn release_unarmed_controls(
    route: &DeviceRoute,
    rc: &ReprogControlsV4,
    plan: &DivertPlan,
    shutdown: &mut oneshot::Receiver<CaptureSessionStop>,
) -> Result<(), CaptureError> {
    for &control in &plan.controls {
        let cid = control.cid;
        let owned = plan
            .diverts
            .iter()
            .any(|divert| divert.reporting.cid == cid)
            || host_channel(control).is_some();
        if !control.is_divertable() || owned {
            continue;
        }
        let found = read_until_stopped(shutdown, async { Ok(rc.get_cid_reporting(cid).await) });
        let released = match found.await? {
            Ok(current) => match release_change(route, control, current) {
                Some(change) => {
                    info!(
                        cid = format_args!("{cid:#06x}"),
                        diverted = current.diverted,
                        raw_xy = current.raw_xy,
                        force_raw_xy = current.force_raw_xy,
                        "releasing a diversion no session owns"
                    );
                    rc.set_cid_reporting_full(cid, change).await.map(drop)
                }
                None => Ok(()),
            },
            Err(error) => Err(error),
        };
        // An error does not say what the reporting is now: the read may have
        // failed, or only the reply to an applied write.
        if let Err(error) = released {
            warn!(
                cid = format_args!("{cid:#06x}"),
                ?error,
                "release not confirmed — the control may still be diverted"
            );
            if matches!(error, Hidpp20Error::Channel(_)) {
                break;
            }
        }
    }
    Ok(())
}

/// Plan the diverts of the wheel-hold buttons `spec` lists, with raw-wheel
/// reporting where the control offers it.
async fn plan_wheel_hold_diverts(
    rc: &ReprogControlsV4,
    controls: &[reprog_controls::CtrlIdInfo],
    spec: &CaptureSpec,
    armed: &mut ArmedControls,
    planned: &mut Vec<PlannedDivert>,
) -> Result<(), CaptureError> {
    for &(cid, button) in &spec.divert_wheel_buttons {
        // A control planned earlier already has an owner; diverting it twice
        // would record a second restore for the same CID.
        if planned.iter().any(|divert| divert.reporting.cid == cid) {
            continue;
        }
        let Some(control) = controls.iter().find(|c| c.cid == cid && c.is_divertable()) else {
            continue;
        };
        if control.supports_raw_wheel() {
            plan_divert(rc, *control, PointerDivert::RawWheel, planned).await?;
            armed.wheel_button_cids.push((cid, button));
        } else {
            // Without raw-wheel reporting the button cannot scroll, but its
            // click is still the user's: deliver it as a plain press.
            debug!(
                cid,
                "control lacks raw-wheel reporting — wheel-hold armed as a click"
            );
            plan_divert(rc, *control, PointerDivert::Plain, planned).await?;
            armed.button_cids.push((cid, button));
        }
    }
    Ok(())
}

/// The main wheel's high-resolution multiplier: how many units a
/// high-resolution report carries per notch. `None` when the device has no
/// `0x2121`, so its wheel cannot report in high resolution, or reports a
/// multiplier of zero.
async fn read_hires_per_notch(
    device: &Device,
    chan: &Arc<HidppChannel>,
    slot: u8,
) -> Result<Option<NonZeroU8>, CaptureError> {
    let Some(info) = device.root().get_feature(HiResWheelFeature::ID).await? else {
        return Ok(None);
    };
    let wheel = HiResWheelFeature::new(Arc::clone(chan), slot, info.index);
    let capabilities = wheel.get_wheel_capabilities().await?;
    Ok(NonZeroU8::new(capabilities.multiplier))
}

/// Read the device's full reprogrammable-control table in one pass, so we can
/// test several CIDs without rescanning per control.
pub(crate) async fn enumerate_controls(
    rc: &ReprogControlsV4,
) -> Result<Vec<reprog_controls::CtrlIdInfo>, CaptureError> {
    let count = rc.get_count().await?;
    let mut controls = Vec::with_capacity(usize::from(count));
    for index in 0..count {
        controls.push(rc.get_ctrl_id_info(index).await?);
    }
    Ok(controls)
}
