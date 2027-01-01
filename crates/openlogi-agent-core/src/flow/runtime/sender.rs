//! Handing this host's devices to a peer.
//!
//! One task runs one outgoing transfer in two phases. The hardware phase
//! takes the exclusive receiver lease within [`LEASE_BUDGET`] and prepares
//! each device's switch, so every read happens before the peer hears of the
//! transfer. The negotiation phase sends the request, writes the prepared
//! switches while the accept's write window is open and device I/O is
//! allowed, releases the lease, and then either cancels the transfer (no
//! write started) or waits for the peer's result. Every step has a deadline.
//!
//! A keyboard leaves once its modifiers are up. One that leaves with a modifier
//! down cannot tell this computer when it comes up, and the key stays down here.

use std::future::Future;
use std::hash::{BuildHasher as _, RandomState};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use futures_concurrency::future::Join as _;
use openlogi_flow::frame::{FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::session::TrustedInitialState;
use openlogi_flow::transport::{FlowConnection, message_envelope};
use openlogi_hid::{
    ChannelPool, ChannelRegistry, DeviceIoGate, DeviceRoute, HostSwitchError,
    PrepareHostSwitchError, PreparedHostSwitch, prepare_host_switch, prepare_host_switch_on,
};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use super::clipboard::ClipboardSync;
use super::link::NOTIFY_TIMEOUT;
use super::unix_millis;
use crate::flow::devices::{OutgoingDevice, names_pointing_device};
use crate::flow::follow_up::Validity;
use crate::flow::handoff::{
    AfterSwitch, NETWORK_SLACK, SwitchOutcome, SwitchSchedule, TransferId, after_switch,
};
use crate::flow::pointer::ModifierKeys;
use crate::receiver_access::{ExclusiveAccessReason, ExclusiveReceiverLease, ReceiverAccess};

#[cfg(test)]
mod tests;

const LEASE_BUDGET: Duration = Duration::from_secs(2);
const PREPARE_TIMEOUT: Duration = Duration::from_secs(1);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);
const WRITE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone)]
pub(crate) struct FlowHardware {
    pub(crate) registry: ChannelRegistry,
    pub(crate) channel_pool: ChannelPool,
    /// Orders device I/O with the other receiver users.
    pub(crate) receiver_access: ReceiverAccess,
    /// Closed while the agent suspends device I/O.
    pub(crate) device_io: DeviceIoGate,
}

#[derive(Debug, PartialEq)]
pub(super) enum SendReport {
    NotStarted(&'static str),
    /// The follow-up paused or ended before any request was sent.
    Withdrawn,
    Rejected(proto::HandoffRejectReason),
    /// No write started; the peer was told to disarm.
    Cancelled(proto::HandoffCancelReason),
    Finished(proto::HandoffResult),
    /// A write started, and no result arrived before the deadline or the
    /// runtime stopped.
    NoResult,
}

/// How a transfer ended on this computer.
#[derive(Debug)]
pub(super) struct Sent {
    pub(super) report: SendReport,
    /// The devices whose own write never started, of a transfer that moved others.
    pub(super) missed: Vec<proto::DeviceIdentity>,
}

impl From<SendReport> for Sent {
    fn from(report: SendReport) -> Self {
        Self {
            report,
            missed: Vec::new(),
        }
    }
}

pub(super) trait Switch: Send {
    fn apply(self) -> impl Future<Output = Result<bool, HostSwitchError>> + Send;
}

impl Switch for PreparedHostSwitch {
    fn apply(self) -> impl Future<Output = Result<bool, HostSwitchError>> + Send {
        PreparedHostSwitch::apply(self)
    }
}

pub(super) struct Negotiation<S> {
    pub(super) connection: Arc<FlowConnection>,
    pub(super) transfer_id: TransferId,
    pub(super) entry: proto::EntryPoint,
    /// In request order.
    pub(super) switches: Vec<(proto::DeviceIdentity, S)>,
    pub(super) result: oneshot::Receiver<proto::HandoffResult>,
    /// Set when the devices only follow an earlier crossing. No write starts
    /// once that plan no longer stands.
    pub(super) follows: Option<Validity>,
    /// Goes along when the pointer crosses with the devices.
    pub(super) clipboard: ClipboardSync,
    pub(super) state: watch::Receiver<TrustedInitialState>,
    pub(super) keyboard: KeyboardHold,
    pub(super) stop: watch::Receiver<bool>,
    pub(super) device_io: DeviceIoGate,
}

/// Keeps a keyboard here while one of its modifiers is down.
pub(super) struct KeyboardHold {
    pub(super) modifiers: ModifierKeys,
    /// True once a peer sends devices here.
    pub(super) recalled: watch::Receiver<bool>,
}

impl KeyboardHold {
    /// Returns whether the keyboard may leave. It stays when the devices come
    /// back or Flow stops meanwhile, and leaves with a modifier that is still down
    /// at `until`.
    async fn lets_go(&mut self, until: Instant, stop: &mut watch::Receiver<bool>) -> bool {
        tokio::select! {
            biased;
            _ = stop.wait_for(|stopping| *stopping) => false,
            _ = self.recalled.wait_for(|recalled| *recalled) => false,
            released = tokio::time::timeout_at(until, self.modifiers.released()) => {
                if released.is_err() {
                    debug!("a modifier is still held at the end of the wait");
                }
                true
            }
        }
    }
}

/// The lease is held until the writes are done.
pub(super) async fn acquire_and_prepare(
    hardware: &FlowHardware,
    devices: &[OutgoingDevice],
) -> Result<
    (
        ExclusiveReceiverLease,
        Vec<(proto::DeviceIdentity, PreparedHostSwitch)>,
    ),
    SendReport,
> {
    let started = Instant::now();
    let routes = devices.iter().map(|device| device.route.clone()).collect();
    let lease = acquire(&hardware.receiver_access, routes)
        .await
        .ok_or(SendReport::NotStarted("the receivers stayed busy"))?;
    if !hardware.device_io.allows_io() {
        return Err(SendReport::NotStarted("device I/O is suspended"));
    }
    debug!(
        elapsed_ms = started.elapsed().as_millis(),
        "Flow receiver lease acquired"
    );
    let switches = prepare_all(devices, |device| async move {
        let started = Instant::now();
        let switch = if let Some(shared) = hardware.registry.lookup(&device.route) {
            prepare_host_switch_on(&shared, device.slot.into(), PREPARE_TIMEOUT).await?
        } else {
            prepare_host_switch(
                &hardware.channel_pool,
                &device.route,
                device.slot.into(),
                PREPARE_TIMEOUT,
            )
            .await?
        };
        debug!(
            elapsed_ms = started.elapsed().as_millis(),
            "Flow device switch prepared"
        );
        Ok(switch.is_required().then_some(switch))
    })
    .await?;
    Ok((lease, switches))
}

/// `prepare` answers `None` for a device already on the peer's slot.
///
/// A device that cannot switch keeps the whole transfer here: the request
/// would list only the others, so the peer would report a complete transfer
/// while a keyboard stayed behind its mouse. A claimed device that does not
/// answer in time is left out instead: that is what tells that it is away.
async fn prepare_all<'a, S, Prepare, Prepared>(
    devices: &'a [OutgoingDevice],
    prepare: Prepare,
) -> Result<Vec<(proto::DeviceIdentity, S)>, SendReport>
where
    Prepare: Fn(&'a OutgoingDevice) -> Prepared,
    Prepared: Future<Output = Result<Option<S>, PrepareHostSwitchError>>,
{
    // Device-addressed reads can overlap across receiver slots. The channel
    // serializes identical headers; writes still wait for every check and
    // follow the configured pointing-device-first handoff order.
    let reads: Vec<_> = devices.iter().map(prepare).collect();
    let mut switches = Vec::with_capacity(devices.len());
    for (device, result) in devices.iter().zip(reads.join().await) {
        match result {
            Err(PrepareHostSwitchError::NoAnswer(_)) if device.claimed => {
                debug!(route = %device.route, "a device a Flow peer holds does not answer here");
            }
            Ok(Some(switch)) => switches.push((device.identity.clone(), switch)),
            Ok(None) => debug!(route = %device.route, "device already on the peer's slot"),
            Err(error) => {
                warn!(%error, route = %device.route, "cannot prepare the Flow switch; no device moves");
                return Err(SendReport::NotStarted("a device could not be prepared"));
            }
        }
    }
    if switches.is_empty() {
        return Err(SendReport::NotStarted("no device here has to switch"));
    }
    Ok(switches)
}

async fn acquire(
    access: &ReceiverAccess,
    routes: Vec<DeviceRoute>,
) -> Option<ExclusiveReceiverLease> {
    tokio::time::timeout(
        LEASE_BUDGET,
        access.acquire_exclusive(ExclusiveAccessReason::HostTransition(routes)),
    )
    .await
    .ok()
}

/// `lease` is released as soon as the writes end.
pub(super) async fn negotiate<S: Switch>(negotiation: Negotiation<S>, lease: impl Send) -> Sent {
    let mut missed = Vec::new();
    let report = switch_devices(negotiation, lease, &mut missed).await;
    if matches!(report, SendReport::Cancelled(_)) {
        // Nothing moved, and the same request would most likely end the same way.
        missed.clear();
    }
    Sent { report, missed }
}

async fn switch_devices<S: Switch>(
    negotiation: Negotiation<S>,
    lease: impl Send,
    missed: &mut Vec<proto::DeviceIdentity>,
) -> SendReport {
    let Negotiation {
        connection,
        transfer_id,
        entry,
        switches,
        result,
        follows,
        clipboard,
        state,
        mut keyboard,
        mut stop,
        device_io,
    } = negotiation;
    let withdrawn = || follows.as_ref().is_some_and(|plan| !plan.stands());
    if withdrawn() {
        return SendReport::Withdrawn;
    }
    let mut request = proto::HandoffRequest {
        transfer_id: transfer_id.get(),
        devices: switches
            .iter()
            .map(|(identity, _)| identity.clone())
            .collect(),
        sent_at_ms: unix_millis(),
        state_revision: Some(state.borrow().peer_state.revision),
        ..Default::default()
    };
    *request.entry.get_or_insert_default() = entry;
    let requested_at = Instant::now();
    let accept = match call(&connection, &request).await {
        Ok(Answer::Accept(accept)) if accept.transfer_id == transfer_id.get() => accept,
        Ok(Answer::Reject(reason)) => return SendReport::Rejected(reason),
        Ok(Answer::Accept(_)) | Err(()) => {
            // The peer may have armed; no write started.
            let reason = proto::HandoffCancelReason::SwitchFailed;
            cancel(&connection, transfer_id, reason).await;
            return SendReport::Cancelled(reason);
        }
    };
    let accepted_at = Instant::now();
    if accept.arm_timeout_ms == 0 {
        // A replay: the peer finished this transfer already and resent the
        // result.
        drop(lease);
        return await_result(result, accepted_at + NETWORK_SLACK, stop).await;
    }

    debug!(
        elapsed_ms = requested_at.elapsed().as_millis(),
        "Flow peer accepted transfer"
    );
    if follows.is_none() {
        clipboard.offer(&connection);
    }
    let schedule = SwitchSchedule::new(requested_at, accepted_at, &accept);
    let mut outcomes = Vec::with_capacity(switches.len());
    let mut unwritten = proto::HandoffCancelReason::SwitchFailed;
    let unwritten_devices = (1..=switches.len()).rev();
    for ((identity, switch), left) in switches.into_iter().zip(unwritten_devices) {
        let leaves = names_pointing_device(&identity)
            || keyboard.lets_go(schedule.wait_until(left), &mut stop).await;
        if *stop.borrow_and_update() {
            unwritten = proto::HandoffCancelReason::Shutdown;
        } else if !leaves || withdrawn() {
            unwritten = proto::HandoffCancelReason::Superseded;
        }
        // The request's round trip can outlast an open gate. The transport
        // would refuse the write, but a refused write counts as started and
        // leaves the peer waiting out its window instead of disarming.
        if unwritten != proto::HandoffCancelReason::SwitchFailed
            || !device_io.allows_io()
            || !schedule.may_write(Instant::now())
        {
            outcomes.push(SwitchOutcome::NotWritten);
            missed.push(identity);
            continue;
        }
        outcomes.push(write(switch, transfer_id).await);
    }
    debug!(
        elapsed_ms = accepted_at.elapsed().as_millis(),
        "Flow switch writes finished"
    );
    drop(lease);

    match after_switch(&outcomes, unwritten) {
        AfterSwitch::Cancel(reason) => {
            cancel(&connection, transfer_id, reason).await;
            SendReport::Cancelled(reason)
        }
        // Shutting down: nobody is left to act on the result.
        AfterSwitch::AwaitResult if unwritten == proto::HandoffCancelReason::Shutdown => {
            SendReport::NoResult
        }
        AfterSwitch::AwaitResult => await_result(result, schedule.give_up(), stop).await,
    }
}

async fn write(switch: impl Switch, transfer_id: TransferId) -> SwitchOutcome {
    match tokio::time::timeout(WRITE_TIMEOUT, switch.apply()).await {
        Ok(Ok(_)) => SwitchOutcome::Written,
        Ok(Err(error)) => {
            warn!(%error, transfer = transfer_id.get(), "Flow switch write failed");
            SwitchOutcome::Failed
        }
        Err(_) => {
            warn!(transfer = transfer_id.get(), "Flow switch write timed out");
            SwitchOutcome::Failed
        }
    }
}

enum Answer {
    Accept(proto::HandoffAccept),
    Reject(proto::HandoffRejectReason),
}

async fn call(connection: &FlowConnection, request: &proto::HandoffRequest) -> Result<Answer, ()> {
    let envelope = message_envelope(FrameKind::HandoffRequest, request).map_err(|error| {
        warn!(%error, "could not encode a Flow handoff request");
    })?;
    let response = crate::flow::within(REQUEST_TIMEOUT, connection.call(envelope))
        .await
        .map_err(|error| debug!(%error, "Flow handoff request failed"))?;
    match response.kind {
        FrameKind::HandoffAccept => response
            .decode::<proto::HandoffAccept>(InboundRole::Notification)
            .map(Answer::Accept)
            .map_err(|_| debug!("malformed Flow handoff accept")),
        FrameKind::HandoffReject => {
            let reject = response
                .decode::<proto::HandoffReject>(InboundRole::Notification)
                .map_err(|_| debug!("malformed Flow handoff reject"))?;
            let reason = reject
                .reason
                .as_known()
                .unwrap_or(proto::HandoffRejectReason::Unspecified);
            Ok(Answer::Reject(reason))
        }
        kind => {
            debug!(?kind, "unexpected answer to a Flow handoff request");
            Err(())
        }
    }
}

async fn cancel(
    connection: &FlowConnection,
    transfer_id: TransferId,
    reason: proto::HandoffCancelReason,
) {
    let cancel = proto::HandoffCancel {
        transfer_id: transfer_id.get(),
        reason: reason.into(),
        ..Default::default()
    };
    let delivered = crate::flow::within(NOTIFY_TIMEOUT, async {
        connection
            .notify(message_envelope(FrameKind::HandoffCancel, &cancel)?)
            .await
    })
    .await;
    if let Err(error) = delivered {
        debug!(%error, transfer = transfer_id.get(), "Flow handoff cancel not delivered");
    }
}

async fn await_result(
    result: oneshot::Receiver<proto::HandoffResult>,
    give_up: Instant,
    mut stop: watch::Receiver<bool>,
) -> SendReport {
    tokio::select! {
        biased;
        _ = stop.wait_for(|stopping| *stopping) => SendReport::NoResult,
        result = result => result.map_or(SendReport::NoResult, SendReport::Finished),
        () = tokio::time::sleep_until(give_up) => SendReport::NoResult,
    }
}

/// Ids must be unique, not secret: `RandomState` keys are random per process,
/// and each id hashes a counter and the clock.
pub(super) fn new_transfer_id() -> TransferId {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    loop {
        let id = RandomState::new()
            .hash_one((COUNTER.fetch_add(1, Ordering::Relaxed), SystemTime::now()));
        if let Some(id) = TransferId::new(id) {
            return id;
        }
    }
}
