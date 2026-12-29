//! What capture owes the firmware and when it stops: the restore plan, the
//! stop reasons and the reporting writes shared by mouse and keyboard capture
//! without coupling their manager loops or input semantics. The token that
//! carries an unfinished restore is `session::restore`'s.

use std::fmt;
use std::future::Future;
use std::sync::{Arc, RwLock};

use hidpp::channel::HidppChannel;
use hidpp::feature::CreatableFeature as _;
use hidpp::feature::gaming_g_keys::GamingGKeysFeature;
use hidpp::feature::gestures2::Gestures2Feature;
use hidpp::feature::hires_wheel::{HiResWheelFeature, WheelResolution};
use hidpp::feature::multi_roller::{MultiRollerFeature, RollerId, RollerReportingMode};
use hidpp::feature::root::RootFeature;
use hidpp::protocol::v20::Hidpp20Error;
use thiserror::Error;

use super::gesture::HostRestore;
use super::gesture::main_wheel;
use super::restore::{PendingRestore, RestoreOutcome, RestorePlan, SessionFailure};
use crate::backend::BackendError;
use crate::channel::registry::PublicationState;
use crate::reprog_controls::{self, ReprogControlsV4};
use crate::thumbwheel::{self, Thumbwheel, ThumbwheelStatus};
use crate::{ChannelRegistry, DeviceRoute, IoSuspended, SharedChannel};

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

/// One `0x1b04` control whose original reporting state can restore a failed
/// or completed capture transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ArmedReporting {
    pub(crate) cid: u16,
    pub(crate) original: reprog_controls::CidReporting,
    policy: ReprogRestorePolicy,
    /// Hand back the diversion found at arming instead of clearing it: the
    /// host kernel diverted this control and listens to it, see
    /// [`ArmedReporting::kernel_diversion_on`].
    restore_as_found: bool,
}

/// How a capture session diverts one pointer control: what the firmware
/// reports while the control is held, besides its press and release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PointerDivert {
    /// Nothing more: a diverted button.
    Plain,
    /// Raw pointer motion, for a gesture source.
    RawXy,
    /// Raw main-wheel movement instead of scrolling, for a wheel-hold button.
    /// Only a control advertising `RAW_WHEEL` may be armed this way.
    RawWheel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReprogRestorePolicy {
    /// Pointer control armed in the given mode: clear diversion and raw XY,
    /// and raw wheel when the control was armed with it.
    Pointer(PointerDivert),
    /// Keyboard key: clear diversion without touching raw XY.
    Keyboard,
}

impl ArmedReporting {
    /// Capture ownership of a pointer control armed as `divert`, whose
    /// teardown clears diversion and raw XY, and raw wheel when `divert` set
    /// it.
    pub(crate) fn pointer(
        cid: u16,
        original: reprog_controls::CidReporting,
        divert: PointerDivert,
    ) -> Self {
        Self {
            cid,
            original,
            policy: ReprogRestorePolicy::Pointer(divert),
            restore_as_found: false,
        }
    }

    /// Capture ownership of a keyboard key whose teardown clears diversion
    /// without touching raw XY.
    pub(crate) fn keyboard(cid: u16, original: reprog_controls::CidReporting) -> Self {
        Self {
            cid,
            original,
            policy: ReprogRestorePolicy::Keyboard,
            restore_as_found: false,
        }
    }

    /// Compute the `setCidReporting` change that (re)diverts this control the
    /// way it was armed.
    pub(crate) fn divert_change(self) -> reprog_controls::CidReportingChange {
        match self.policy {
            ReprogRestorePolicy::Pointer(divert) => divert_change(self.original, divert),
            ReprogRestorePolicy::Keyboard => divert_keyboard_key(self.original),
        }
    }

    /// Keep a diversion found at arming when the restore writes through
    /// `route` and the host kernel owns the control there. Linux 7.3+
    /// `hid-logitech-hidpp` diverts the Bluetooth Signature M650's
    /// Back/Forward at connect and maps the diverted reports to
    /// `BTN_BACK`/`BTN_FORWARD`, because the native reports have broken
    /// timing. Clearing that diversion would undo the kernel's fix until the
    /// mouse reconnects. Elsewhere a found diversion is a leftover with no
    /// listener, so [`Self::undivert_change`] still clears it.
    ///
    /// `route` is the route the restore writes through, not the one capture
    /// armed on: a handoff restores through the device's new route, where the
    /// kernel may not listen. Keyboard keys are never the kernel's.
    pub(crate) fn kernel_diversion_on(self, route: &DeviceRoute) -> Self {
        Self {
            restore_as_found: self.original.diverted
                && matches!(self.policy, ReprogRestorePolicy::Pointer(_))
                && kernel_diverts(route, self.cid),
            ..self
        }
    }

    /// Compute the `setCidReporting` change that restores this control.
    pub(crate) fn undivert_change(self) -> reprog_controls::CidReportingChange {
        if self.restore_as_found {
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

    /// The `setCidReporting` change that diverts this control again the way
    /// it was armed, given its `current` reporting, or `None` when `current`
    /// still has every setting that arming wrote.
    ///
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

/// Whether the host kernel diverts `cid` on `route` itself and turns its
/// diverted reports into input events: the Bluetooth Signature M650's
/// Back/Forward under `HIDPP_QUIRK_HIDPP_REPROG_CONTROLS_BTNS` (Linux 7.3+).
fn kernel_diverts(route: &DeviceRoute, cid: u16) -> bool {
    cfg!(target_os = "linux")
        && *route
            == (DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb02a,
            })
        // The classic Back/Forward CIDs, the first of each family.
        && [reprog_controls::BACK_CIDS[0], reprog_controls::FORWARD_CIDS[0]].contains(&cid)
}

/// Whether `current` already has every flag that `change` writes. The remap
/// is not compared: [`ArmedReporting::redivert_change`] does not write it.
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

/// A non-empty set of `0x1b04` controls owned through one feature index.
pub(crate) struct ReprogRestore {
    feature_index: u8,
    controls: Vec<ArmedReporting>,
}

impl ReprogRestore {
    pub(crate) fn new(feature_index: u8, controls: Vec<ArmedReporting>) -> Option<Self> {
        (!controls.is_empty()).then_some(Self {
            feature_index,
            controls,
        })
    }
}

/// The thumb wheel a capture session diverted, and the reporting state to
/// hand back: the `0x2150` wheel's mode and rotation sign, or the diversion
/// bit of Gestures2 gesture 46 on devices without `0x2150`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThumbwheelRestore {
    Thumbwheel {
        feature_index: u8,
        status: ThumbwheelStatus,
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
    /// Teardown writes the reporting mode and rotation sign
    /// [`thumbwheel::status_to_restore`] derives from the status read before
    /// arming.
    pub(crate) fn new(feature_index: u8, original: Option<ThumbwheelStatus>) -> Self {
        Self::Thumbwheel {
            feature_index,
            status: thumbwheel::status_to_restore(original),
        }
    }
}

/// Select native reporting for Gestures2 gesture 46. The feature is resolved
/// through the root now. A device that no longer reports `0x6501` has nothing
/// to restore.
async fn restore_gesture46(
    channel: Arc<HidppChannel>,
    device_index: u8,
) -> Result<(), Hidpp20Error> {
    let root = RootFeature::new(Arc::clone(&channel), device_index, 0);
    let Some(info) = root.get_feature(Gestures2Feature::ID).await? else {
        return Ok(());
    };
    Gestures2Feature::new(channel, device_index, info.index)
        .set_thumbwheel_diverted(false)
        .await
        .map(|_| ())
}

/// The main wheel a capture session diverted over `0x2121`. Teardown always
/// selects native reporting, like a `0x1b04` control found diverted before
/// arming: a diverted wheel then is left over from a session that never tore
/// down, and handing it back keeps the wheel scrolling.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HiResWheelRestore {
    feature_index: u8,
    /// The native resolution to put back, when the divert changed it.
    resolution: Option<WheelResolution>,
}

impl HiResWheelRestore {
    pub(crate) fn new(feature_index: u8, resolution: Option<WheelResolution>) -> Self {
        Self {
            feature_index,
            resolution,
        }
    }
}

/// The G-key row a keyboard session took from its onboard actions over
/// `0x8010`. Teardown hands the whole row back: the feature has no per-key
/// state to restore.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GKeysRestore {
    feature_index: u8,
}

impl GKeysRestore {
    pub(crate) fn new(feature_index: u8) -> Self {
        Self { feature_index }
    }
}

/// The `0x4610` rollers a capture session diverted. Teardown selects native
/// reporting for each, like a `0x1b04` control: a roller found diverted
/// before arming is left over from a session that never tore down (or
/// another host app), and handing it back keeps it working natively.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RollerRestore {
    feature_index: u8,
    rollers: Vec<RollerId>,
}

impl RollerRestore {
    pub(crate) fn new(feature_index: u8, rollers: Vec<RollerId>) -> Option<Self> {
        (!rollers.is_empty()).then_some(Self {
            feature_index,
            rollers,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum CaptureStop {
    /// The owner deliberately requested teardown.
    Shutdown,
    /// Inventory removed or replaced the channel that armed capture.
    ChannelChanged,
    /// The paired slot went offline while its USB receiver remains current.
    ReceiverSlotGone,
    /// The same physical device moved. Restore through the successor route
    /// instead of the transport it left.
    Handoff(DeviceRoute),
}

/// What a capture session writes to hand its controls back: every diverted
/// `0x1b04` control's reporting, the thumb wheel's, the main wheel's, host
/// mode, a keyboard's G-key row, and a dialpad's `0x4610` rollers.
///
/// One untimed attempt per control; a failed one leaves the whole plan owed.
pub struct CaptureRestorePlan {
    reprog: Option<ReprogRestore>,
    thumb: Option<ThumbwheelRestore>,
    main_wheel: Option<HiResWheelRestore>,
    host: Option<HostRestore>,
    g_keys: Option<GKeysRestore>,
    rollers: Option<RollerRestore>,
}

impl fmt::Debug for CaptureRestorePlan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CaptureRestorePlan")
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
            .field(
                "roller_count",
                &self.rollers.as_ref().map_or(0, |r| r.rollers.len()),
            )
            .finish()
    }
}

impl RestorePlan for CaptureRestorePlan {
    async fn restore_on(&self, current: &SharedChannel) -> bool {
        let channel = Arc::clone(current.channel());
        let device_index = current.device_index();
        let mut restored = true;
        if let Some(reprog) = &self.reprog {
            let controls =
                ReprogControlsV4::new(channel.clone(), device_index, reprog.feature_index);
            for &reporting in &reprog.controls {
                let reporting = reporting.kernel_diversion_on(current.route());
                restored &= restore_reporting(&controls, reporting, "captured control").await;
            }
        }
        if let Some(wheel) = self.main_wheel {
            let feature =
                HiResWheelFeature::new(channel.clone(), device_index, wheel.feature_index);
            restored &= restore_result(
                main_wheel::undivert(&feature, wheel.resolution).await,
                "main wheel",
            );
        }
        if let Some(thumb) = self.thumb {
            let result = match thumb {
                ThumbwheelRestore::Thumbwheel {
                    feature_index,
                    status,
                } => {
                    Thumbwheel::new(channel.clone(), device_index, feature_index)
                        .restore(status)
                        .await
                }
                ThumbwheelRestore::Gesture46 => {
                    restore_gesture46(channel.clone(), device_index).await
                }
            };
            restored &= restore_result(result, "thumb wheel");
        }
        if let Some(host) = &self.host {
            restored &= host.restore_on(&channel, device_index).await;
        }
        if let Some(rollers) = &self.rollers {
            let feature =
                MultiRollerFeature::new(channel.clone(), device_index, rollers.feature_index);
            for &roller in &rollers.rollers {
                restored &= restore_result(
                    feature.set_mode(roller, RollerReportingMode::Native).await,
                    "dialpad roller",
                );
            }
        }
        if let Some(g_keys) = self.g_keys {
            let feature = GamingGKeysFeature::new(channel, device_index, g_keys.feature_index);
            restored &= restore_result(feature.release_row().await, "G-key row");
        }
        restored
    }
}

/// Firmware ownership a capture session could not release, to retry on the
/// channel inventory publishes next.
pub type PendingCaptureRestore = PendingRestore<CaptureRestorePlan>;

/// How a capture session completed its firmware teardown.
pub type CaptureSessionOutcome = RestoreOutcome<CaptureRestorePlan>;

/// A capture setup failure plus any firmware ownership its rollback could not
/// release.
pub type CaptureSessionFailure = SessionFailure<CaptureError, CaptureRestorePlan>;

impl PendingCaptureRestore {
    /// Token aimed at `route` whose retry writes nothing and completes once that route is current.
    #[must_use]
    pub fn detached(route: DeviceRoute) -> Self {
        Self::without_channel(
            route,
            CaptureRestorePlan {
                reprog: None,
                thumb: None,
                main_wheel: None,
                host: None,
                g_keys: None,
                rollers: None,
            },
        )
    }

    /// The restore owed for `reprog`, the two wheels, host mode, the G-key
    /// row and a dialpad's rollers, or `None` when the session diverted
    /// nothing.
    pub(crate) fn new(
        retired: &SharedChannel,
        reprog: Option<ReprogRestore>,
        thumb: Option<ThumbwheelRestore>,
        main_wheel: Option<HiResWheelRestore>,
        host: Option<HostRestore>,
        g_keys: Option<GKeysRestore>,
        rollers: Option<RollerRestore>,
    ) -> Option<Self> {
        if reprog.is_none()
            && thumb.is_none()
            && main_wheel.is_none()
            && host.is_none()
            && g_keys.is_none()
            && rollers.is_none()
        {
            return None;
        }
        Some(Self::owing(
            retired,
            CaptureRestorePlan {
                reprog,
                thumb,
                main_wheel,
                host,
                g_keys,
                rollers,
            },
        ))
    }
}

/// Release firmware ownership after an active session stops.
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

/// Stop a session whose liveness ping found its channel dead, and report the
/// channel so inventory replaces it. Otherwise inventory keeps publishing it
/// until its own probes fail twice, and the restarted session would arm on
/// the same dead channel (#2020).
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

/// Wait until inventory removes or replaces the channel on which capture was
/// armed. The returned reason never carries a cached replacement across an
/// await; restoration performs a fresh registry lookup instead.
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

/// The `setCidReporting` write that lands a control on native reporting, or
/// `None` when `current` holds nothing leaked on `route`.
///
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
    info: reprog_controls::CtrlIdInfo,
    current: reprog_controls::CidReporting,
) -> Option<reprog_controls::CidReportingChange> {
    let kernels = kernel_diverts(route, info.cid);
    let clear_force_raw_xy = current.force_raw_xy && info.supports_force_raw_xy();
    let leaked = (current.diverted && !kernels) || current.raw_xy || clear_force_raw_xy;
    leaked.then(|| reprog_controls::CidReportingChange {
        diverted: (!kernels).then_some(false),
        raw_xy: Some(false),
        force_raw_xy: clear_force_raw_xy.then_some(false),
        ..Default::default()
    })
}

/// Land a divertable control the session did not arm on native reporting.
///
/// The half of arming that heals what a process that never tore down left in
/// device RAM — the state that used to leave a button, or with raw-XY the
/// pointer, dead until the device power-cycled. Reading first keeps this a
/// no-op on the common, already-native control.
///
/// An error does not say what the control's reporting is now: the read may
/// have failed, or only the reply to an applied write.
pub(crate) async fn release_unarmed_control(
    route: &DeviceRoute,
    controls: &ReprogControlsV4,
    control: reprog_controls::CtrlIdInfo,
) -> Result<(), Hidpp20Error> {
    let cid = control.cid;
    let current = controls.get_cid_reporting(cid).await?;
    let Some(change) = release_change(route, control, current) else {
        return Ok(());
    };
    tracing::info!(
        cid = format_args!("{cid:#06x}"),
        diverted = current.diverted,
        raw_xy = current.raw_xy,
        force_raw_xy = current.force_raw_xy,
        "releasing a diversion no session owns"
    );
    controls.set_cid_reporting_full(cid, change).await?;
    Ok(())
}

/// Divert a control in the requested mode while preserving its remap target.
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

/// Divert a keyboard control without touching raw XY (keyboards do not support raw XY).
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

/// Restore one captured reporting record, preserving its remap target and
/// touching only the diversion bits capture owns.
pub(crate) async fn restore_reporting(
    controls: &ReprogControlsV4,
    reporting: ArmedReporting,
    what: &str,
) -> bool {
    let result = controls
        .set_cid_reporting_full(reporting.cid, reporting.undivert_change())
        .await
        .map(|_| ());
    restore_result(result, what)
}

pub(crate) fn restore_result<E: fmt::Display>(result: Result<(), E>, what: &str) -> bool {
    if let Err(error) = result {
        tracing::warn!(%error, control = what, "failed to restore control mapping");
        false
    } else {
        true
    }
}

/// Clear diversion and raw XY while preserving the control's original remap target.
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

/// [`undivert_change`] for a control armed with raw wheel: also hand the
/// wheel back, so it scrolls natively again.
pub(crate) fn undivert_raw_wheel_change(
    reporting: reprog_controls::CidReporting,
) -> reprog_controls::CidReportingChange {
    reprog_controls::CidReportingChange {
        raw_wheel: Some(false),
        ..undivert_change(reporting)
    }
}

/// Clear keyboard diversion without touching raw XY while preserving remap.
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
