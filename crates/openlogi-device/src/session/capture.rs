//! The channel lifecycle every capture session shares.
//!
//! A capture session arms a device-specific set of controls and then does the
//! same thing whatever those controls are: publish its channel for hardware
//! writes to reuse, listen for diverted reports, re-arm when the device
//! reconnects or another client hands a control back, stop when asked or when
//! inventory replaces the channel, and hand every control back before it
//! stops listening. [`run_capture`] is that sequence. [`ArmedCapture`] is what
//! differs between the gesture and the keyboard session: which controls are
//! armed and what their reports mean.

mod liveness;
mod redivert;

use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_lite::Stream;
use hidpp::{
    channel::ChannelError,
    device::Device,
    feature::{
        CreatableFeature, EmittingFeature,
        root::RootFeature,
        wireless_device_status::{WirelessDeviceStatusEvent, WirelessDeviceStatusFeature},
    },
    protocol::{
        DeviceIndex, determine_version,
        v20::{self, FeatureIndex},
    },
};
use openlogi_core::device::UnitId;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tracing::{debug, info, warn};

#[cfg(test)]
pub(super) use liveness::IDLE_INTERVAL;
use liveness::{CaptureLiveness, ChannelActivity, LivenessDecision, PingOutcome};
use redivert::ReportingChanges;

use super::capture_restore::{
    ArmedReporting, CaptureChannelSlot, CaptureError, CaptureSessionOutcome, CaptureSessionStop,
    CaptureStop, PendingCaptureRestore, drop_listener_after, restore_after_stop,
    stop_for_current_publication, stop_for_dead_channel, wait_for_channel_change,
};
use super::gesture::{ArmedThumbwheel, CapturedInput};
use crate::reprog_controls::{CidReportingChangeEcho, ReprogControlsV4};
use crate::write::hidpp_feature_error_kind;
use crate::{
    ChannelRegistry, DeviceIoGate, DeviceRoute, HidppFeatureErrorKind, HidppOperation,
    SharedChannel, WriteError,
};

#[cfg(test)]
tokio::task_local! {
    /// Receives one message for each idle probe that the session's monitor
    /// finishes, after every request and repair of that probe.
    pub(super) static FINISHED_IDLE_PROBES: mpsc::UnboundedSender<()>;
}

/// The reconnect broadcast arrives the instant the link is back, occasionally
/// before the device accepts feature writes again.
const REARM_SETTLE_DELAY: Duration = Duration::from_millis(200);

/// What the process running a capture session hands it.
pub struct CaptureHost<'a> {
    /// Receives every [`CapturedInput`] the session decodes.
    pub sink: mpsc::UnboundedSender<CapturedInput>,
    /// Resolves, or is dropped, when the session should restore its controls
    /// and return. A session that has not diverted anything yet ends with
    /// [`CaptureError::Stopped`].
    pub shutdown: oneshot::Receiver<CaptureSessionStop>,
    /// Where the session publishes its open channel.
    pub channel_slot: CaptureChannelSlot,
    /// The session stops when the publication it runs on is replaced or removed.
    pub registry: &'a ChannelRegistry,
    /// The session refuses to start while this gate is closed and sends nothing
    /// until it reopens.
    pub device_io: DeviceIoGate,
}

impl CaptureHost<'_> {
    /// A registry miss is not retried here: the caller runs the session again
    /// after a later inventory publication.
    pub(super) fn channel_for(&self, route: &DeviceRoute) -> Result<SharedChannel, CaptureError> {
        let shared = self
            .registry
            .lookup(route)
            .ok_or(CaptureError::DeviceNotFound)?;
        self.device_io.ensure_allowed()?;
        Ok(shared)
    }
}

/// Prove the device behind `shared` answers HID++ before arming anything on
/// it.
pub(super) async fn open_device(shared: &SharedChannel) -> Result<Device, CaptureError> {
    let device_index = shared.device_index();
    Device::new(Arc::clone(shared.channel()), device_index)
        .await
        .map_err(|_| CaptureError::DeviceUnreachable(device_index.get()))
}

/// An answer that `read` waits for can be lost for good, and the owner of a
/// stopping session waits for its receiver lease. Before the first divert
/// there is nothing to hand back, so the wait can simply end. `read` must not
/// write to the device: a write dropped on its way could land after the next
/// session's.
pub(super) async fn read_until_stopped<T>(
    shutdown: &mut oneshot::Receiver<CaptureSessionStop>,
    read: impl Future<Output = Result<T, CaptureError>>,
) -> Result<T, CaptureError> {
    tokio::select! {
        biased;
        _ = shutdown => Err(CaptureError::Stopped),
        read = read => read,
    }
}

/// A session's channel is the sole delivery path for every control it
/// diverts, and a channel whose input-report delivery dies (observed on macOS
/// with concurrent opens of one node: writes accepted, replies and events
/// silently routed elsewhere) turns every captured control to dead air with
/// nothing to notice.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Liveness {
    /// Consecutive all-silent pings mean the channel, not the device, is
    /// gone: a sleeping or unreachable device can still send an HID++ error
    /// reply, which proves delivery and resets the count. A transport or
    /// setup error proves neither delivery nor silence, so it stops the
    /// session at once. Stopping lets the manager re-arm on a fresh channel.
    Watched,
    Unwatched,
}

/// `Sync` because the armed capture that holds it is shared across the
/// session's awaits.
pub(super) type ReportingChangeStream =
    Pin<Box<dyn Stream<Item = CidReportingChangeEcho> + Send + Sync>>;

pub(super) trait ArmedCapture {
    const NAME: &'static str;
    const LIVENESS: Liveness;

    fn log_active(&self, device_index: DeviceIndex, wake_rearm: bool);

    /// The handler runs on the channel's read thread.
    fn report_handler(
        &self,
        device_index: DeviceIndex,
        sink: mpsc::UnboundedSender<CapturedInput>,
    ) -> impl Fn(&v20::Message) + Send + Sync + 'static;

    /// The handler sees every raw report read from the node, before the
    /// channel decides what protocol it belongs to — the path by which a
    /// session captures vendor PDUs that share the node with HID++ and never
    /// parse as messages. It runs on the channel's read thread.
    fn raw_report_handler(
        &self,
        _device_index: DeviceIndex,
        _sink: mpsc::UnboundedSender<CapturedInput>,
    ) -> impl Fn(&[u8]) + Send + Sync + 'static {
        |_bytes| {}
    }

    /// The captured `0x2150` wheel, if any.
    fn captured_thumbwheel(&self) -> Option<(&ArmedThumbwheel, RepairTarget)> {
        None
    }

    /// A change to wheel reporting ends a roll, but a button may still be held.
    fn reset_thumbwheel_state(&self) {}

    /// Forget input state that a device power-cycle invalidated.
    fn reset_input_state(&self) {}

    /// Return an error when any control cannot be rearmed. The session restores
    /// its controls and capture arms again from scratch.
    ///
    /// Once `withdrawn` resolves this returns an error without another write,
    /// and without waiting for a reply. The caller must not drop it earlier: a
    /// pointer control's write that the host accepted has to finish before the
    /// session restores that control through another channel.
    async fn rearm(&self, withdrawn: impl Future<Output = ()>) -> Result<(), CaptureError>;

    /// Waiting does not consume the request: it stays pending until
    /// [`Self::retarget`] applies it, so a request that arrives while device
    /// I/O is suspended is applied after resume. Never resolves for a capture
    /// whose controls are fixed for its whole session.
    async fn retarget_requested(&self) {
        std::future::pending::<()>().await;
    }

    /// Writes only the controls that change. An error ends the session through
    /// the normal teardown, which hands back every control this capture still
    /// owns.
    async fn retarget(&mut self) -> Result<(), CaptureError> {
        Ok(())
    }

    /// `None` when this capture armed no `0x1b04` control. The session diverts
    /// one of these again when another client hands it back.
    fn armed_reporting(&self) -> Option<(&ReprogControlsV4, &[ArmedReporting])>;

    /// `None` when this capture can never divert a `0x1b04` control, or once
    /// taken.
    fn take_reporting_changes(&mut self) -> Option<ReportingChangeStream>;

    /// Consuming `self` prevents a session and a restore retry from both
    /// claiming ownership at once.
    fn into_pending(self, retired: &SharedChannel) -> Option<PendingCaptureRestore>;
}

pub(super) async fn run_capture<A: ArmedCapture>(
    shared: SharedChannel,
    mut armed: A,
    host: CaptureHost<'_>,
) -> CaptureSessionOutcome {
    let CaptureHost {
        sink,
        shutdown,
        channel_slot,
        registry,
        device_io,
    } = host;
    let chan = Arc::clone(shared.channel());
    let device_index = shared.device_index();

    if let Ok(mut slot) = channel_slot.write() {
        *slot = Some(shared.clone());
    }

    let activity = match A::LIVENESS {
        Liveness::Watched => Some(Arc::new(ChannelActivity::default())),
        Liveness::Unwatched => None,
    };
    let listener = chan.add_msg_listener_guarded({
        let activity = activity.clone();
        let on_report = armed.report_handler(device_index, sink.clone());
        move |raw, matched| {
            // Every parsed inbound HID++ report proves this channel's read
            // path is alive, including responses matched to another request.
            if let Some(activity) = &activity {
                activity.record();
            }
            if matched {
                return;
            }
            on_report(&v20::Message::from(raw));
        }
    });
    let changes = ReportingChanges::new(armed.take_reporting_changes());
    // The message listener only ever sees reports that parsed as HID++ (and
    // replies, which it filters). Vendor PDUs sharing the node are invisible
    // to it, so a session that captures a vendor protocol registers a raw
    // listener too.
    let raw_listener =
        chan.add_raw_report_listener_guarded(armed.raw_report_handler(device_index, sink.clone()));

    // Wireless devices drop their diverted-control state when they
    // power-cycle (idle sleep, power switch, Easy-Switch host change) — the
    // reconnection broadcast on `0x1d4b` is the firmware asking the host to
    // reconfigure. Re-arm on every broadcast, or the captured controls
    // silently revert to their native functions after the first nap.
    let root = RootFeature::new(Arc::clone(&chan), device_index, FeatureIndex::ROOT);
    let mut shutdown = MonitorShutdown {
        receiver: shutdown,
        registry,
        shared: &shared,
    };
    let wake_feature = shutdown
        .read(root.get_feature(WirelessDeviceStatusFeature::ID))
        .await
        .and_then(|found| {
            found.map_err(|error| {
                // Only a successful lookup can establish that wake reports are
                // unsupported. A transient failure must retire this epoch so its
                // supervisor retries discovery before trusting capture again.
                warn!(
                    ?error,
                    index = device_index.get(),
                    capture = A::NAME,
                    "wake feature discovery failed — restarting capture"
                );
                stop_for_current_publication(registry, &shared)
            })
        });
    let stop = match wake_feature {
        Ok(info) => {
            let wireless = info.map(|info| {
                WirelessDeviceStatusFeature::new(Arc::clone(&chan), device_index, info.index)
            });
            armed.log_active(device_index, wireless.is_some());
            monitor(
                CaptureMonitor {
                    armed: &mut armed,
                    device_index,
                    registry,
                    shared: &shared,
                    activity: activity.as_deref(),
                },
                wireless,
                changes,
                &mut shutdown,
                device_io,
            )
            .await
        }
        Err(stop) => stop,
    };

    // The slot is one last-writer-wins cell shared by every session, so a
    // sibling may have published its own channel after ours. Clear it only
    // while it still holds *this* session's channel — evicting the sibling's
    // would silently demote its hardware writes to the fresh-open slow path.
    if let Ok(mut slot) = channel_slot.write()
        && slot
            .as_ref()
            .is_some_and(|published| Arc::ptr_eq(published.channel(), &chan))
    {
        *slot = None;
    }
    // Keep accepting reports until firmware restoration is complete. The
    // agent drains this listener's forwarding task before publishing ordered
    // Done, so this session remains the sole owner of every input captured
    // while its controls could still be diverted. The raw listener follows the
    // same contract — dropped after restoration, never mid-way.
    let pending = armed.into_pending(&shared);
    let outcome = drop_listener_after(
        raw_listener,
        drop_listener_after(listener, restore_after_stop(stop, pending, registry)),
    )
    .await;
    debug!(
        index = device_index.get(),
        capture = A::NAME,
        "capture stopped"
    );
    outcome
}

struct MonitorShutdown<'a> {
    receiver: oneshot::Receiver<CaptureSessionStop>,
    registry: &'a ChannelRegistry,
    shared: &'a SharedChannel,
}

impl MonitorShutdown<'_> {
    // Shutdown and inventory replacement can become ready on the same turn.
    // Prefer the typed channel transition so teardown never writes through
    // an obsolete transport. A handoff already names the successor route.
    async fn requested(&mut self) -> CaptureStop {
        match (&mut self.receiver).await {
            Ok(CaptureSessionStop::Handoff(route)) => CaptureStop::Handoff(route),
            Ok(CaptureSessionStop::Shutdown) | Err(_) => {
                stop_for_current_publication(self.registry, self.shared)
            }
        }
    }

    // Only reads can be abandoned. A repair write must finish before cleanup
    // or it can re-divert a control after the session has restored it.
    async fn read<T>(&mut self, read: impl Future<Output = T>) -> Result<T, CaptureStop> {
        let (registry, shared) = (self.registry, self.shared);
        tokio::select! {
            biased;
            stop = self.requested() => Err(stop),
            stop = wait_for_channel_change(registry, shared) => Err(stop),
            result = read => Ok(result),
        }
    }

    // Ends a repair's wait for a reply, never its native write.
    fn withdrawn(&self) -> impl Future<Output = ()> {
        self.registry.wait_until_withdrawn(self.shared)
    }
}

struct CaptureMonitor<'a, A> {
    armed: &'a mut A,
    device_index: DeviceIndex,
    registry: &'a ChannelRegistry,
    shared: &'a SharedChannel,
    /// Only on a [`Liveness::Watched`] session.
    activity: Option<&'a ChannelActivity>,
}

struct Watchdog<'a> {
    activity: &'a ChannelActivity,
    liveness: CaptureLiveness,
}

impl<'a> Watchdog<'a> {
    fn new(activity: &'a ChannelActivity) -> Self {
        Self {
            activity,
            liveness: CaptureLiveness::new(Instant::now(), activity.seq()),
        }
    }

    fn restart(&mut self) {
        self.liveness
            .record_activity(Instant::now(), self.activity.seq());
    }
}

/// Never resolves on an unwatched channel.
async fn next_activity(watchdog: Option<&Watchdog<'_>>) -> u64 {
    match watchdog {
        Some(watchdog) => {
            watchdog
                .activity
                .changed_after(watchdog.liveness.activity_seq())
                .await
        }
        None => std::future::pending().await,
    }
}

/// Inventory can withdraw the route while the first write is waiting for
/// its reply. The session already owes a restore for every control, even if
/// that write reached the device.
async fn rearm_after_wake<A: ArmedCapture>(
    context: &CaptureMonitor<'_, A>,
    device_io: &DeviceIoGate,
) -> Result<(), CaptureStop> {
    context.armed.reset_input_state();
    tokio::time::sleep(REARM_SETTLE_DELAY).await;
    if !device_io.allows_io() {
        return Ok(());
    }
    let result = context
        .armed
        .rearm(context.registry.wait_until_withdrawn(context.shared))
        .await;
    if !context.registry.is_current(context.shared) {
        return Err(stop_for_current_publication(
            context.registry,
            context.shared,
        ));
    }
    let Err(error) = result else {
        return Ok(());
    };
    warn!(
        %error,
        index = context.device_index.get(),
        capture = A::NAME,
        "re-arm after wake failed — restarting session and requesting settings replay"
    );
    context.registry.report_failed_wake();
    Err(stop_for_current_publication(
        context.registry,
        context.shared,
    ))
}

async fn retarget<A: ArmedCapture>(context: &mut CaptureMonitor<'_, A>) -> Result<(), CaptureStop> {
    context.armed.retarget().await.map_err(|error| {
        warn!(
            ?error,
            index = context.device_index.get(),
            capture = A::NAME,
            "changing the diverted controls failed — restarting capture"
        );
        stop_for_current_publication(context.registry, context.shared)
    })
}

/// Never resolves on an unwatched channel.
async fn idle_deadline(watchdog: Option<&Watchdog<'_>>) {
    match watchdog {
        Some(watchdog) => tokio::time::sleep_until(watchdog.liveness.idle_deadline()).await,
        None => std::future::pending().await,
    }
}

async fn monitor<A: ArmedCapture>(
    mut context: CaptureMonitor<'_, A>,
    wireless: Option<WirelessDeviceStatusFeature>,
    mut changes: ReportingChanges,
    shutdown: &mut MonitorShutdown<'_>,
    mut device_io: DeviceIoGate,
) -> CaptureStop {
    let mut wake_events = wireless.as_ref().map(EmittingFeature::listen);
    let mut watchdog = context.activity.map(Watchdog::new);
    let mut probe = if context.armed.captured_thumbwheel().is_some() {
        IdleProbe::WheelStatus
    } else {
        IdleProbe::LivenessOnly
    };
    loop {
        if !device_io.allows_io() {
            if !device_io.wait_until_allowed().await {
                return stop_for_current_publication(context.registry, context.shared);
            }
            // Time asleep is not channel idleness. Give the transport a full
            // quiet interval after visible resume and clear any pre-sleep
            // strike before considering a liveness ping.
            if let Some(watchdog) = &mut watchdog {
                watchdog.restart();
            }
        }
        tokio::select! {
            biased;

            allowed = device_io.changed() => {
                match allowed {
                    Some(true) => {
                        if let Some(watchdog) = &mut watchdog {
                            watchdog.restart();
                        }
                    }
                    Some(false) => {}
                    None => return stop_for_current_publication(context.registry, context.shared),
                }
            }
            transition = wait_for_channel_change(
                context.registry,
                context.shared,
            ) => {
                info!(index = context.device_index.get(), capture = A::NAME, "inventory replaced or removed capture channel — restarting session");
                return transition;
            }
            stop = shutdown.requested() => return stop,
            event = async {
                match wake_events.as_ref() {
                    Some(events) => events.recv().await.ok(),
                    None => std::future::pending().await,
                }
            } => {
                let Some(WirelessDeviceStatusEvent::StatusBroadcast(broadcast)) = event else {
                    wake_events = None;
                    continue;
                };
                info!(?broadcast, capture = A::NAME, "device reconnected — re-arming capture");
                if let Err(stop) = rearm_after_wake(&context, &device_io).await {
                    return stop;
                }
            }
            echo = changes.next() => {
                if device_io.allows_io()
                    && let Err(stop) = changes.answer(&*context.armed, echo, shutdown).await
                {
                    return stop;
                }
            }
            () = context.armed.retarget_requested() => {
                // While I/O is suspended the request stays pending, and the
                // gate at the top of the loop holds it until visible resume.
                if device_io.allows_io() && let Err(stop) = retarget(&mut context).await {
                    return stop;
                }
            }
            seq = next_activity(watchdog.as_ref()) => {
                if let Some(watchdog) = &mut watchdog {
                    watchdog.liveness.record_activity(Instant::now(), seq);
                }
            }
            () = idle_deadline(watchdog.as_ref()) => {
                let Some(watchdog) = &mut watchdog else {
                    continue;
                };
                if !watchdog
                    .liveness
                    .ping_due(Instant::now(), watchdog.activity.seq())
                {
                    continue;
                }
                let outcome = match probe_capture(&context, &mut changes, &device_io, &mut probe, shutdown).await {
                    Ok(outcome) => outcome,
                    Err(stop) => return stop,
                };
                if watchdog.liveness.finish_ping(
                    Instant::now(),
                    watchdog.activity.seq(),
                    outcome,
                ) == LivenessDecision::Restart {
                    warn!(index = context.device_index.get(), capture = A::NAME, "capture channel stopped delivering — restarting session on a fresh channel");
                    return stop_for_dead_channel(context.registry, context.shared);
                }
                #[cfg(test)]
                let _ = FINISHED_IDLE_PROBES.try_with(|finished| finished.send(()));
            }
        }
    }
}

/// Inventory can keep the same channel published across a receiver slot swap.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RepairTarget {
    Direct,
    Receiver(UnitId),
}

impl RepairTarget {
    /// `None` when idle repair cannot tell this mouse from another one in its
    /// slot. A lookup that fails for another reason than a definitive refusal
    /// must let the supervisor retry before diversion.
    pub(super) async fn at_arming(shared: &SharedChannel) -> Result<Option<Self>, CaptureError> {
        match Self::identify(shared).await {
            Err(error) if unsupported_identity(&error) => {
                warn!(
                    index = shared.device_index().get(),
                    %error,
                    "receiver unit ID unsupported, capturing without idle repair"
                );
                Ok(None)
            }
            found => found
                .map_err(|error| CaptureError::Hidpp(format!("reading receiver unit ID: {error}"))),
        }
    }

    async fn identify(shared: &SharedChannel) -> Result<Option<Self>, WriteError> {
        match shared.route() {
            DeviceRoute::Direct { .. } => Ok(Some(Self::Direct)),
            DeviceRoute::Bolt { .. } | DeviceRoute::Unifying { .. } => {
                let unit = crate::get_unit_id_on(shared, HidppOperation::ResolveFeature).await?;
                Ok(unit.and_then(UnitId::known).map(Self::Receiver))
            }
            DeviceRoute::RawHid { .. } => Ok(None),
        }
    }
}

struct RepairGuard<'a> {
    /// `None` once the mouse refuses to identify itself: no later write can
    /// be validated either.
    target: Option<RepairTarget>,
    shared: &'a SharedChannel,
    registry: &'a ChannelRegistry,
    device_io: &'a DeviceIoGate,
}

impl RepairGuard<'_> {
    fn current(&self) -> bool {
        self.target.is_some() && self.device_io.allows_io() && self.registry.is_current(self.shared)
    }

    // A receiver slot can change during a button read or between repairs.
    // Recheck publication after each identity read.
    async fn can_write(&mut self, shutdown: &mut MonitorShutdown<'_>) -> Result<bool, CaptureStop> {
        if !self.current() {
            return Ok(false);
        }
        let found = shutdown.read(RepairTarget::identify(self.shared)).await?;
        if let Err(error) = &found
            && unsupported_identity(error)
        {
            warn!(
                index = self.shared.device_index().get(),
                %error,
                "receiver unit ID unsupported, idle repair stops for this session"
            );
            self.target = None;
        }
        Ok(found.is_ok_and(|found| found == self.target) && self.current())
    }
}

/// A definitive refusal applies to this operation for this capture session.
/// [`UnsupportedResponse`] refuses nothing: the reply was malformed, or it
/// answered another request, so the operation can succeed next time.
///
/// [`UnsupportedResponse`]: v20::Hidpp20Error::UnsupportedResponse
pub(super) fn unsupported_operation(error: &v20::Hidpp20Error) -> bool {
    matches!(
        error,
        v20::Hidpp20Error::Feature(kind) if definitive_refusal(hidpp_feature_error_kind(*kind))
    )
}

/// [`unsupported_operation`] for the unit ID read, which the write layer has
/// already classified.
fn unsupported_identity(error: &WriteError) -> bool {
    matches!(error, WriteError::HidppFeature { kind, .. } if definitive_refusal(*kind))
}

fn definitive_refusal(kind: HidppFeatureErrorKind) -> bool {
    matches!(
        kind,
        HidppFeatureErrorKind::InvalidArgument
            | HidppFeatureErrorKind::LogitechInternal
            | HidppFeatureErrorKind::OutOfRange
            | HidppFeatureErrorKind::InvalidFeatureIndex
            | HidppFeatureErrorKind::InvalidFunctionId
            | HidppFeatureErrorKind::Unsupported
    )
}

enum IdleProbe {
    WheelStatus,
    /// The wheel refused a read or a repair. Buttons can still be repaired.
    Root,
    /// Nothing can be repaired, so only check that the channel is alive.
    LivenessOnly,
}

/// A mouse can still answer pings after losing its volatile settings without
/// a reconnect broadcast. Use the wheel status as the idle probe when possible.
async fn probe_capture<A: ArmedCapture>(
    context: &CaptureMonitor<'_, A>,
    changes: &mut ReportingChanges,
    device_io: &DeviceIoGate,
    probe: &mut IdleProbe,
    shutdown: &mut MonitorShutdown<'_>,
) -> Result<PingOutcome, CaptureStop> {
    let captured = match probe {
        IdleProbe::LivenessOnly => None,
        IdleProbe::WheelStatus | IdleProbe::Root => context.armed.captured_thumbwheel(),
    };
    let wheel_reset = if let Some((wheel, _)) = captured
        && matches!(probe, IdleProbe::WheelStatus)
    {
        match shutdown.read(wheel.is_native()).await? {
            Ok(native) => native,
            Err(error) => {
                if unsupported_operation(&error) {
                    *probe = IdleProbe::Root;
                    warn!(
                        ?error,
                        "thumb wheel status unsupported, switching to root pings"
                    );
                }
                return Ok(probe_error(&error));
            }
        }
    } else {
        let outcome = shutdown.read(ping_outcome(context.shared)).await?;
        if outcome != PingOutcome::Delivered {
            return Ok(outcome);
        }
        // A pending button retry still needs a turn after a wheel refusal.
        false
    };
    let Some((wheel, target)) = captured else {
        return Ok(PingOutcome::Delivered);
    };
    let mut guard = RepairGuard {
        target: Some(target),
        shared: context.shared,
        registry: context.registry,
        device_io,
    };
    // Only the wheel reveals a silent reset, so repair it before the buttons.
    // Another reset during the button repairs then leaves the wheel native,
    // and the next idle check finds it.
    if wheel_reset && guard.can_write(shutdown).await? {
        warn!(
            index = context.device_index.get(),
            "thumb wheel reverted to native reporting, restoring capture"
        );
        context.armed.reset_thumbwheel_state();
        if let Err(error) = wheel.repair(shutdown.withdrawn()).await {
            if unsupported_operation(&error) {
                *probe = IdleProbe::Root;
                warn!(
                    ?error,
                    "thumb wheel repair unsupported, switching to root pings"
                );
            } else {
                warn!(
                    ?error,
                    "thumb wheel repair failed, will check again on idle"
                );
            }
        }
    }
    // Call this even when repairs are blocked. The wheel may read diverted at
    // the next idle check, so each unverified button must record its retry.
    changes
        .verify_after_reset(&*context.armed, wheel_reset, &mut guard, shutdown)
        .await?;
    if guard.target.is_none() {
        *probe = IdleProbe::LivenessOnly;
    }
    Ok(PingOutcome::Delivered)
}

/// A stop can cancel this ping, and an abandoned request holds back a different
/// one with the same header. So this is the probe that opening a device sends,
/// which may go out at once.
async fn ping_outcome(shared: &SharedChannel) -> PingOutcome {
    match determine_version(shared.channel(), shared.device_index()).await {
        // A pong and an error reply both prove that this channel still
        // receives device replies.
        Ok(_) => PingOutcome::Delivered,
        Err(error) => probe_error(&v20::Hidpp20Error::Channel(error)),
    }
}

/// A failed status read counts the same way as a failed root ping.
fn probe_error(error: &v20::Hidpp20Error) -> PingOutcome {
    match error {
        v20::Hidpp20Error::Channel(ChannelError::Timeout | ChannelError::NoResponse) => {
            PingOutcome::AllSilent
        }
        // A feature error or unsupported response still proves delivery.
        v20::Hidpp20Error::Feature(_) | v20::Hidpp20Error::UnsupportedResponse => {
            PingOutcome::Delivered
        }
        _ => PingOutcome::ChannelFailed,
    }
}
