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
    channel::{ChannelError, MessageListenerGuard, RawReportListenerGuard},
    device::Device,
    feature::{
        CreatableFeature, EmittingFeature,
        root::RootFeature,
        wireless_device_status::{WirelessDeviceStatusEvent, WirelessDeviceStatusFeature},
    },
    protocol::{determine_version, v20},
};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tracing::{debug, info, warn};

#[cfg(test)]
pub(super) use liveness::IDLE_INTERVAL;
use liveness::{CaptureLiveness, ChannelActivity, LivenessDecision, PingOutcome};
use redivert::ReportingChanges;

use super::capture_restore::{
    ArmedReporting, CaptureChannelSlot, CaptureError, CaptureSessionFailure, CaptureSessionOutcome,
    CaptureSessionStop, CaptureStop, PendingCaptureRestore, drop_listener_after,
    restore_after_stop, stop_for_current_publication, stop_for_dead_channel,
    wait_for_channel_change,
};
use super::gesture::CapturedInput;
use super::restore::rollback_start;
use crate::reprog_controls::{CidReportingChangeEcho, ReprogControlsV4};
use crate::{ChannelRegistry, DeviceIoGate, DeviceRoute, SharedChannel};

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
        .map_err(|_| CaptureError::DeviceUnreachable(device_index))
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

/// The event stream does not replay a change made before the subscription.
/// Arming therefore subscribes before its first diversion write: a change to
/// an armed control while arming continues then waits in the stream until
/// [`run_capture`] answers it.
pub(super) fn subscribe_reporting_changes(controls: &ReprogControlsV4) -> ReportingChangeStream {
    Box::pin(controls.reporting_changes())
}

pub(super) async fn rearm_reporting(
    controls: &ReprogControlsV4,
    reporting: &[ArmedReporting],
) -> bool {
    for &reporting in reporting {
        if let Err(error) = controls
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
    true
}

pub(super) trait ArmedCapture {
    const NAME: &'static str;
    const LIVENESS: Liveness;

    fn log_active(&self, device_index: u8, wake_rearm: bool);

    /// The handler runs on the channel's read thread.
    fn report_handler(
        &self,
        device_index: u8,
        sink: mpsc::UnboundedSender<CapturedInput>,
    ) -> impl Fn(&v20::Message) + Send + Sync + 'static;

    /// The handler sees every raw report read from the node, before the
    /// channel decides what protocol it belongs to — the path by which a
    /// session captures vendor PDUs that share the node with HID++ and never
    /// parse as messages. It runs on the channel's read thread.
    fn raw_report_handler(
        &self,
        _device_index: u8,
        _sink: mpsc::UnboundedSender<CapturedInput>,
    ) -> impl Fn(&[u8]) + Send + Sync + 'static {
        |_bytes| {}
    }

    /// Forget input state that a device power-cycle invalidated.
    fn reset_input_state(&self) {}

    /// Return `false` when any control cannot be rearmed. The session restores
    /// its controls and capture arms again from scratch.
    async fn rearm(&self) -> bool;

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
    armed: A,
    host: CaptureHost<'_>,
) -> CaptureSessionOutcome {
    let listeners = CaptureListeners::install(&armed, &shared, &host.sink);
    run_listening(shared, armed, listeners, host).await
}

/// The report listeners of one capture, installed on its channel.
///
/// A session whose arming writes can make the device report — a diverted
/// control pressed, a diverted roller turned, before the diversion's reply
/// arrives — installs these before its first such write
/// ([`Self::install`]) and hands them to [`run_listening`]: a report that
/// arrives while arming continues then reaches the sink instead of a channel
/// with nobody listening. Dropped only after the capture's firmware state is
/// restored ([`drop_listener_after`]).
pub(super) struct CaptureListeners {
    /// What the message listener records, on a [`Liveness::Watched`] session.
    activity: Option<Arc<ChannelActivity>>,
    message: MessageListenerGuard,
    raw: RawReportListenerGuard,
}

impl CaptureListeners {
    /// Listen on `shared`'s channel for `armed`'s reports, sending what they
    /// decode to `sink`.
    pub(super) fn install<A: ArmedCapture>(
        armed: &A,
        shared: &SharedChannel,
        sink: &mpsc::UnboundedSender<CapturedInput>,
    ) -> Self {
        let chan = shared.channel();
        let device_index = shared.device_index();
        let activity = match A::LIVENESS {
            Liveness::Watched => Some(Arc::new(ChannelActivity::default())),
            Liveness::Unwatched => None,
        };
        let message = chan.add_msg_listener_guarded({
            let activity = activity.clone();
            let on_report = armed.report_handler(device_index, sink.clone());
            move |raw, matched| {
                // Every parsed inbound HID++ report proves this channel's
                // read path is alive, including responses matched to another
                // request.
                if let Some(activity) = &activity {
                    activity.record();
                }
                if matched {
                    return;
                }
                on_report(&v20::Message::from(raw));
            }
        });
        // The message listener only ever sees reports that parsed as HID++
        // (and replies, which it filters). Vendor PDUs sharing the node are
        // invisible to it, so a session that captures a vendor protocol
        // registers a raw listener too; the default handler ignores what it
        // is given.
        let raw = chan
            .add_raw_report_listener_guarded(armed.raw_report_handler(device_index, sink.clone()));
        Self {
            activity,
            message,
            raw,
        }
    }
}

/// Arm `armed` with its listeners already installed: install them, then
/// apply the owner's first request ([`ArmedCapture::retarget`]), the change
/// from no control captured to the wanted set. Every report the device sends
/// while that runs reaches `sink`.
///
/// A failure hands back whatever arming may have written, listening until
/// it has, as [`run_capture`]'s teardown does; an incomplete hand-back rides
/// the returned failure for the manager to retry.
pub(super) async fn arm_listening<A: ArmedCapture>(
    mut armed: A,
    shared: &SharedChannel,
    sink: &mpsc::UnboundedSender<CapturedInput>,
    registry: &ChannelRegistry,
) -> Result<(A, CaptureListeners), CaptureSessionFailure> {
    let listeners = CaptureListeners::install(&armed, shared, sink);
    if let Err(error) = armed.retarget().await {
        let pending = armed.into_pending(shared);
        return Err(drop_listener_after(listeners, rollback_start(error, pending, registry)).await);
    }
    Ok((armed, listeners))
}

/// [`run_capture`] for a capture whose listeners were installed before it
/// armed (see [`CaptureListeners`]).
pub(super) async fn run_listening<A: ArmedCapture>(
    shared: SharedChannel,
    mut armed: A,
    listeners: CaptureListeners,
    host: CaptureHost<'_>,
) -> CaptureSessionOutcome {
    let CaptureHost {
        sink: _,
        mut shutdown,
        channel_slot,
        registry,
        device_io,
    } = host;
    let CaptureListeners {
        activity,
        message: listener,
        raw: raw_listener,
    } = listeners;
    let chan = Arc::clone(shared.channel());
    let device_index = shared.device_index();

    if let Ok(mut slot) = channel_slot.write() {
        *slot = Some(shared.clone());
    }

    let changes = ReportingChanges::new(armed.take_reporting_changes());

    // Wireless devices drop their diverted-control state when they
    // power-cycle (idle sleep, power switch, Easy-Switch host change) — the
    // reconnection broadcast on `0x1d4b` is the firmware asking the host to
    // reconfigure. Re-arm on every broadcast, or the captured controls
    // silently revert to their native functions after the first nap.
    let root = RootFeature::new(Arc::clone(&chan), device_index, 0);
    let wake_feature = tokio::select! {
        biased;
        requested = &mut shutdown => Err(stop_as_requested(requested, registry, &shared)),
        found = root.get_feature(WirelessDeviceStatusFeature::ID) => found.map_err(|error| {
            // Only a successful lookup can establish that wake reports are
            // unsupported. A transient failure must retire this epoch so its
            // supervisor retries discovery before trusting capture again.
            warn!(
                ?error,
                index = device_index,
                capture = A::NAME,
                "wake feature discovery failed — restarting capture"
            );
            stop_for_current_publication(registry, &shared)
        }),
    };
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
                shutdown,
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
    debug!(index = device_index, capture = A::NAME, "capture stopped");
    outcome
}

/// Shutdown and inventory replacement can become ready on the same turn. Prefer
/// the typed channel transition so teardown never blindly writes through a
/// transport already known to be obsolete. A handoff already names the
/// successor route, so it must not fall back onto the transport the device
/// left.
fn stop_as_requested(
    requested: Result<CaptureSessionStop, oneshot::error::RecvError>,
    registry: &ChannelRegistry,
    shared: &SharedChannel,
) -> CaptureStop {
    match requested {
        Ok(CaptureSessionStop::Handoff(route)) => CaptureStop::Handoff(route),
        Ok(CaptureSessionStop::Shutdown) | Err(_) => stop_for_current_publication(registry, shared),
    }
}

struct CaptureMonitor<'a, A> {
    armed: &'a mut A,
    device_index: u8,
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
    let active = tokio::select! {
        biased;
        stop = wait_for_channel_change(context.registry, context.shared) => return Err(stop),
        active = context.armed.rearm() => active,
    };
    if active {
        return Ok(());
    }
    warn!(
        index = context.device_index,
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
            index = context.device_index,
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
    shutdown: oneshot::Receiver<CaptureSessionStop>,
    mut device_io: DeviceIoGate,
) -> CaptureStop {
    let mut wake_events = wireless.as_ref().map(EmittingFeature::listen);
    let mut shutdown = std::pin::pin!(shutdown);
    let mut watchdog = context.activity.map(Watchdog::new);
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
                info!(index = context.device_index, capture = A::NAME, "inventory replaced or removed capture channel — restarting session");
                return transition;
            }
            requested = &mut shutdown => {
                return stop_as_requested(requested, context.registry, context.shared);
            }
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
                if device_io.allows_io() {
                    changes.answer(&*context.armed, echo).await;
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
                let outcome = tokio::select! {
                    biased;
                    requested = &mut shutdown => {
                        return stop_as_requested(requested, context.registry, context.shared);
                    }
                    outcome = ping_outcome(context.shared) => outcome,
                };
                if watchdog.liveness.finish_ping(
                    Instant::now(),
                    watchdog.activity.seq(),
                    outcome,
                ) == LivenessDecision::Restart {
                    warn!(index = context.device_index, capture = A::NAME, "capture channel stopped delivering — restarting session on a fresh channel");
                    return stop_for_dead_channel(context.registry, context.shared);
                }
            }
        }
    }
}

/// A stop can cancel this ping, and an abandoned request holds back a different
/// one with the same header. So this is the probe that opening a device sends,
/// which may go out at once.
async fn ping_outcome(shared: &SharedChannel) -> PingOutcome {
    match determine_version(shared.channel(), shared.device_index()).await {
        Err(ChannelError::Timeout | ChannelError::NoResponse) => PingOutcome::AllSilent,
        // A pong and an error reply both prove that this channel still
        // receives device replies.
        Ok(_) => PingOutcome::Delivered,
        Err(_) => PingOutcome::ChannelFailed,
    }
}
