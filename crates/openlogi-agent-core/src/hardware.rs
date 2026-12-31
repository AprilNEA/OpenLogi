//! Device reads and writes the agent runs for the IPC server (a setting changed
//! in the GUI), the OS-event hook (a bound button press) and a reconnect.
//!
//! [`DeviceOp`] is the seam they go through: it binds a [`DeviceRoute`] to the
//! agent's capture/inventory channels (built via
//! [`crate::orchestrator::SharedHandles::device`] or
//! [`crate::orchestrator::SharedHandles::keyboard_device`]). Every read and
//! write resolves to a registry-confirmed capture channel or the exact current
//! inventory channel; a registry miss is unavailable, never a fallback to
//! re-enumerating and opening a competing connection. The IPC server awaits its
//! reads and writes, because they must report their result to the GUI; the
//! OS-hook and reconnect paths write in the background, because they must never
//! block their caller.
//!
//! Background writes run on one lazily-started shared worker thread
//! (`openlogi-hw-write`) owning a single Tokio runtime, avoiding per-write OS
//! thread and reactor creation while keeping device I/O off the agent's main
//! runtime.

use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use openlogi_core::config::Lighting;
#[cfg(test)]
use openlogi_hid::DisableKeysMask;
use openlogi_hid::{
    CaptureChannelSlot, ChannelRegistry, DeviceIoGate, DeviceRoute, Dpi, FollowerLink,
    FollowerRelease, HidppOperation, HostOs, HostSwitchError, LeadCookie, ModeMove,
    OsLayoutOutcome, PointerSpeed, ReportRate, ScrollResolution, SharedChannel, SmartShiftStatus,
    WeakSharedChannel, WriteError,
};
use tokio::time::error::Elapsed;
use tracing::{debug, info, warn};

use crate::capture_plan::SharedCapturePlans;
use crate::dpi::DpiBeforeShift;
use crate::pointer_speed::SpeedTarget;
use crate::receiver_access::ReceiverAccess;

mod context;
mod disable_keys;
mod light;
mod rgb_control;
mod write_order;

pub use context::HardwareContext;
pub(crate) use disable_keys::{write_disabled_keys_in_background, write_manual_disable_keys};
pub(crate) use write_order::{WriteOrder, WriteTicket};

/// `hidpp` bounds each request, but not a write that sends several; a write to
/// a live device completes in well under a second.
pub(crate) const WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Slots on one receiver share a HID writer, so they share one turnstile even
/// though their device indices differ.
#[derive(Clone, PartialEq, Eq)]
enum TransportKey {
    Bolt(String),
    Unifying(String),
    Direct(u16, u16),
    RawHid(u16, u16, u16, u16, String),
}

impl From<&DeviceRoute> for TransportKey {
    fn from(route: &DeviceRoute) -> Self {
        match route {
            DeviceRoute::Bolt { receiver_uid, .. } => Self::Bolt(receiver_uid.clone()),
            DeviceRoute::Unifying { receiver_uid, .. } => Self::Unifying(receiver_uid.clone()),
            DeviceRoute::Direct {
                vendor_id,
                product_id,
            } => Self::Direct(*vendor_id, *product_id),
            DeviceRoute::RawHid {
                vendor_id,
                product_id,
                usage_page,
                usage_id,
                identity,
            } => Self::RawHid(
                *vendor_id,
                *product_id,
                *usage_page,
                *usage_id,
                identity.clone(),
            ),
        }
    }
}

type TransportTurn = tokio::sync::Mutex<()>;

struct TransportEntry {
    key: TransportKey,
    turn: Weak<TransportTurn>,
}

/// A caller waits for its turn before its device-response budget starts.
/// Otherwise a slow wheel reconciliation could spend a queued SmartShift or DPI
/// write's whole budget, including the round trip that confirms the device's
/// reply.
#[derive(Clone, Default)]
pub(crate) struct TransportTurns {
    inner: Arc<Mutex<Vec<TransportEntry>>>,
}

impl TransportTurns {
    fn turn_for(&self, route: &DeviceRoute) -> Arc<TransportTurn> {
        let key = TransportKey::from(route);
        let mut entries = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.turn.strong_count() != 0);
        if let Some(turn) = entries
            .iter()
            .find_map(|entry| (entry.key == key).then(|| entry.turn.upgrade()).flatten())
        {
            return turn;
        }
        let turn = Arc::new(TransportTurn::new(()));
        entries.push(TransportEntry {
            key,
            turn: Arc::downgrade(&turn),
        });
        turn
    }
}

async fn after_transport_turn<T>(turn: &TransportTurn, work: impl Future<Output = T>) -> T {
    let _queued = turn.lock().await;
    work.await
}

/// A channel cloned before the wait would pin a connection inventory has
/// already retired.
async fn timed_on_current_channel<T, F, Fut>(
    op: &DeviceOp,
    turn: &TransportTurn,
    write: F,
) -> Result<Result<T, WriteError>, Elapsed>
where
    F: FnOnce(SharedChannel) -> Fut,
    Fut: Future<Output = Result<T, WriteError>>,
{
    after_transport_turn(turn, async move {
        match op.resolve() {
            Ok(shared) => tokio::time::timeout(WRITE_TIMEOUT, write(shared)).await,
            Err(_) => Ok(Err(WriteError::DeviceNotFound)),
        }
    })
    .await
}

/// A write is a handful of requests; the budget only matters when a device
/// stopped answering.
const RGB_SETTLE_BUDGET: Duration = Duration::from_secs(2);

/// One release is two requests; the budget only matters when a device stopped
/// answering.
const RGB_RELEASE_BUDGET: Duration = Duration::from_secs(2);

fn authoritative_channel(
    capture: Option<&CaptureChannelSlot>,
    registry: &ChannelRegistry,
    route: &DeviceRoute,
) -> Result<SharedChannel, WriteError> {
    let capture = capture
        .and_then(|capture| capture.read().ok())
        .and_then(|slot| (*slot).clone())
        .filter(|channel| channel.matches(route));
    choose_authoritative(
        capture,
        |channel| registry.is_current(channel),
        || registry.lookup(route),
    )
    .ok_or(WriteError::DeviceNotFound)
}

/// G HUB and Solaar also hand `0x8071` control back on exit, so the device
/// returns to its onboard effect and another host can take it. New lighting
/// writes are refused first, and the ones already running get
/// [`RGB_SETTLE_BUDGET`] to record their leases, so a write that claims during
/// the exit is still handed back. An absent device or failed release is logged,
/// never allowed to hold up the exit.
pub(crate) async fn release_session_rgb_control(access: &DeviceAccess) {
    let settle = tokio::time::Instant::now() + RGB_SETTLE_BUDGET;
    let jobs: Vec<_> = rgb_control::SESSION
        .close(settle)
        .await
        .into_iter()
        .filter_map(|(route, connection, lease)| {
            match access.op(&route).release_rgb_control(connection, lease) {
                Ok(job) => Some((route, job)),
                Err(error) => {
                    warn!(%route, ?error, "could not start the RGB control release");
                    None
                }
            }
        })
        .collect();
    let deadline = tokio::time::Instant::now() + RGB_RELEASE_BUDGET;
    for (route, job) in jobs {
        match tokio::time::timeout_at(deadline, job.wait()).await {
            Ok(Ok(())) => debug!(%route, "returned RGB control to the firmware"),
            Ok(Err(error)) => debug!(%route, ?error, "RGB control release skipped"),
            Err(_) => warn!(%route, "RGB control release exceeded the exit budget"),
        }
    }
}

/// Receiver access for one lighting transaction.
async fn lighting_lease(
    receiver_access: &ReceiverAccess,
    route: &DeviceRoute,
) -> Result<crate::receiver_access::SessionReceiverLease, WriteError> {
    tokio::time::timeout(WRITE_TIMEOUT, receiver_access.acquire_for_io(route))
        .await
        .map_err(|_| WriteError::RequestTimedOut {
            operation: HidppOperation::Lighting,
        })
}

/// `order`'s turn among the route's lighting writes, and the receiver access
/// to use it, unless a newer write superseded it while it waited for either.
async fn lighting_turn<'a>(
    order: &'a WriteTicket,
    receiver_access: &ReceiverAccess,
    route: &DeviceRoute,
) -> Result<
    (
        tokio::sync::MutexGuard<'a, ()>,
        crate::receiver_access::SessionReceiverLease,
    ),
    WriteError,
> {
    let (turn, lease) = order.acquire(lighting_lease(receiver_access, route)).await;
    let lease = lease?;
    if !order.is_current() {
        return Err(WriteError::WriteSuperseded {
            operation: HidppOperation::Lighting,
        });
    }
    Ok((turn, lease))
}

/// Return `lease` through `connection` while inventory still publishes it.
async fn release_lease(
    access: &DeviceAccess,
    connection: &WeakSharedChannel,
    lease: openlogi_hid::write::RgbControlLease,
) -> Result<(), WriteError> {
    let available = |channel: &SharedChannel| {
        access.device_io.allows_io() && access.registry.is_current(channel)
    };
    let channel = connection
        .upgrade()
        .filter(available)
        .ok_or(WriteError::DeviceNotFound)?;
    openlogi_hid::write::release_rgb_control(&channel, lease, || available(&channel)).await
}

fn choose_authoritative<T>(
    capture: Option<T>,
    capture_is_current: impl FnOnce(&T) -> bool,
    registry_lookup: impl FnOnce() -> Option<T>,
) -> Option<T> {
    match capture {
        Some(capture) if capture_is_current(&capture) => Some(capture),
        _ => registry_lookup(),
    }
}

/// The handles every device read and write goes through: the capture
/// session's channel slot, inventory's channel registry, the receiver lease,
/// the host device-I/O gate, and the per-transport request turns. Cheap to
/// clone; bind it to a device with [`Self::op`].
#[derive(Clone)]
pub struct DeviceAccess {
    /// The capture session's open channel, preferred for as long as inventory
    /// still publishes it.
    pub channel: CaptureChannelSlot,
    /// Exact-route channels owned and published by the inventory enumerator.
    pub registry: ChannelRegistry,
    /// Receiver access shared with HID++ sessions and pairing.
    pub receiver_access: ReceiverAccess,
    /// Host-lifecycle gate shared by every producer of proactive device I/O.
    pub device_io: DeviceIoGate,
    pub(crate) transport_turns: TransportTurns,
}

impl DeviceAccess {
    /// Bind a device operation to `route`.
    #[must_use]
    pub fn op(&self, route: &DeviceRoute) -> DeviceOp {
        DeviceOp {
            access: self.clone(),
            route: route.clone(),
            unit: None,
        }
    }
}

/// The all-zero ID of a device whose HID++ `0x0003` was never read names no
/// device.
pub(crate) fn known_unit(unit: [u8; 4]) -> Option<[u8; 4]> {
    (unit != [0; 4]).then_some(unit)
}

/// One device's HID++ write or read, bound to the agent's capture and
/// inventory channels for `route`. Built via [`DeviceAccess::op`], usually
/// through [`crate::orchestrator::SharedHandles::device`] or
/// [`crate::orchestrator::SharedHandles::keyboard_device`].
pub struct DeviceOp {
    access: DeviceAccess,
    route: DeviceRoute,
    /// The `0x0003` unit ID the device on the route must report; `None` reaches
    /// whichever device is there.
    unit: Option<[u8; 4]>,
}

#[derive(Debug, Clone, Copy)]
enum Unresolved {
    /// The host gate refuses proactive device I/O (sleep, lock, shutdown).
    IoSuspended,
    NoChannel,
    /// Only a write's own preflight confirms the one device the op is bound to (see
    /// [`DeviceOp::confirming`]).
    Unconfirmed,
}

impl fmt::Display for Unresolved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::IoSuspended => "host device I/O suspended",
            Self::NoChannel => "no inventory channel",
            Self::Unconfirmed => "the device on the route is not confirmed",
        })
    }
}

/// A requester sees them all as "nothing to write to".
impl From<Unresolved> for WriteError {
    fn from(_: Unresolved) -> Self {
        Self::DeviceNotFound
    }
}

impl DeviceOp {
    /// The unit ID is read on the channel the write goes through, after the
    /// receiver lease is held: a device paired into a receiver slot after a change
    /// was asked for the one that left it never takes that change. Only
    /// [`Self::run`], [`Self::run_in_turn`], [`Self::run_in_order`] and the manual
    /// Disable Keys write can confirm the device; every other write refuses a bound
    /// op.
    pub(crate) fn confirming(self, unit: Option<[u8; 4]>) -> Self {
        Self { unit, ..self }
    }

    /// Acquires no receiver lease. An op bound to one device does not resolve:
    /// only [`Self::reach`] confirms that device.
    fn resolve(&self) -> Result<SharedChannel, Unresolved> {
        if self.unit.is_some() {
            return Err(Unresolved::Unconfirmed);
        }
        self.route_channel()
    }

    fn route_channel(&self) -> Result<SharedChannel, Unresolved> {
        if !self.access.device_io.allows_io() {
            return Err(Unresolved::IoSuspended);
        }
        authoritative_channel(
            Some(&self.access.channel),
            &self.access.registry,
            &self.route,
        )
        .map_err(|_| Unresolved::NoChannel)
    }

    async fn reach(&self, operation: HidppOperation) -> Result<SharedChannel, WriteError> {
        let shared = self.route_channel()?;
        if let Some(unit) = self.unit {
            let found = openlogi_hid::get_unit_id_on(&shared, operation).await?;
            if found != Some(unit) {
                debug!(route = %self.route, ?operation, "another device answers on the route; not writing");
                return Err(WriteError::DeviceNotFound);
            }
        }
        Ok(shared)
    }

    /// Lease-then-turn-then-resolve, not the other way around: both waits are
    /// unbounded, and a channel resolved before them could be retired by the
    /// inventory enumerator while still queued, leaving the write on a stale
    /// handle. The response budget starts only once the turn is held, so a
    /// reply-confirmed SmartShift or DPI write queued behind another slot on the
    /// same receiver still has the whole budget to send its request and check the
    /// device's reply. Lighting uses
    /// [`SharedHandles::set_lighting`](crate::orchestrator::SharedHandles::set_lighting)
    /// so rollback outlives the requester's deadline.
    pub async fn run<F, Fut, T>(self, op: HidppOperation, f: F) -> Result<T, WriteError>
    where
        F: FnOnce(SharedChannel) -> Fut,
        Fut: Future<Output = Result<T, WriteError>>,
    {
        if !self.access.device_io.allows_io() {
            return Err(WriteError::DeviceNotFound);
        }
        let turn = self.access.transport_turns.turn_for(&self.route);
        let _lease = self
            .access
            .receiver_access
            .acquire_for_io(&self.route)
            .await;
        after_transport_turn(&turn, async {
            timed(op, async { f(self.reach(op).await?).await }).await
        })
        .await
    }

    /// For a write ordered by `ticket`, which a newer one supersedes (see
    /// [`WriteTicket::write_or`]).
    ///
    /// The wait for the device's earlier writes is not part of the deadline: a pick
    /// queued behind a reconnect write to a mouse that stopped answering still gets
    /// its full budget once that write gives up. Resolving after the wait keeps
    /// [`Self::run`]'s rule of never queueing on an already-resolved channel.
    pub(crate) async fn run_in_turn<V, W, WriteFut, S, SupersededFut, T>(
        self,
        op: HidppOperation,
        ticket: &WriteTicket<V>,
        write: W,
        superseded: S,
    ) -> Result<T, WriteError>
    where
        W: FnOnce(SharedChannel) -> WriteFut,
        WriteFut: Future<Output = Result<T, WriteError>>,
        S: FnOnce(SharedChannel) -> SupersededFut,
        SupersededFut: Future<Output = Result<T, WriteError>>,
    {
        if !self.access.device_io.allows_io() {
            return Err(WriteError::DeviceNotFound);
        }
        let turn = self.access.transport_turns.turn_for(&self.route);
        let _lease = self
            .access
            .receiver_access
            .acquire_for_io(&self.route)
            .await;
        within_turn(
            ticket,
            &turn,
            || async { write(self.reach(op).await?).await },
            || async { superseded(self.reach(op).await?).await },
        )
        .await
        .map_err(|_| WriteError::RequestTimedOut { operation: op })?
    }

    /// For a write that must land after every earlier write of the same setting
    /// and must not be skipped (see [`WriteTicket::in_order`]).
    ///
    /// The wait for the device's earlier writes comes before the lease. Waiting
    /// while holding it could deadlock: a queued pairing session blocks new leases,
    /// so the earlier write would wait for it, and it would wait for this one.
    pub(crate) async fn run_in_order<W, WriteFut, T>(
        self,
        op: HidppOperation,
        ticket: WriteTicket,
        write: W,
    ) -> Result<T, WriteError>
    where
        W: FnOnce(SharedChannel) -> WriteFut,
        WriteFut: Future<Output = Result<T, WriteError>>,
    {
        if !self.access.device_io.allows_io() {
            return Err(WriteError::DeviceNotFound);
        }
        let turn = self.access.transport_turns.turn_for(&self.route);
        ticket
            .in_order(|| async {
                let _lease = self
                    .access
                    .receiver_access
                    .acquire_for_io(&self.route)
                    .await;
                after_transport_turn(&turn, async {
                    timed(op, async { write(self.reach(op).await?).await }).await
                })
                .await
            })
            .await
    }

    /// Owns the whole lighting transaction outside the requester runtime: the
    /// worker leases and resolves AFTER obtaining its lighting route lock and
    /// retains that lease through any RGB rollback after requester cancellation.
    /// Once [`crate::orchestrator::SharedHandles::release_rgb_control`] has
    /// started, a new write is refused as [`WriteError::DeviceNotFound`].
    ///
    /// `order` is taken when the write is asked for, because workers reach the
    /// route lock in any order: one a newer write has superseded paints nothing.
    ///
    /// `moved` names the mode move the write answers: a connection that did
    /// not make that move is another keyboard, and is not painted.
    pub(crate) fn lighting(
        self,
        lighting: &Lighting,
        order: WriteTicket,
        moved: Option<ModeMove>,
    ) -> Result<openlogi_hid::lighting::LightingJob, WriteError> {
        let ticket = rgb_control::SESSION
            .admit()
            .ok_or(WriteError::DeviceNotFound)?;
        let DeviceAccess {
            channel: capture,
            registry,
            receiver_access,
            device_io,
            ..
        } = self.access;
        let route = self.route.clone();
        let (r, g, b) = lighting_rgb(lighting);
        let write = openlogi_hid::write::LightingWrite {
            method: openlogi_hid::LightingMethod::Auto,
            color: openlogi_core::color::Rgb::new(r, g, b),
        };
        openlogi_hid::lighting::LightingJob::spawn(&self.route, move |cancel| async move {
            let (_turn, _lease) = lighting_turn(&order, &receiver_access, &route).await?;
            if !device_io.allows_io() {
                return Err(WriteError::DeviceNotFound);
            }
            let channel = authoritative_channel(Some(&capture), &registry, &route)?;
            if moved.is_some_and(|moved| !moved.is_through(&channel)) {
                return Err(WriteError::DeviceNotFound);
            }
            let lease = write
                .apply_on(
                    &channel,
                    || cancel.is_cancelled(),
                    || device_io.allows_io() && registry.is_current(&channel),
                )
                .await?;
            if let Some(lease) = lease {
                ticket.record(&route, channel.downgrade(), lease);
            }
            Ok(())
        })
    }

    /// Hand the lighting of this device back to the firmware once every write
    /// before `order` is done, so one of them cannot outlive the hand-back. A
    /// device this session never claimed has nothing to hand back, nor does
    /// one that did not make the mode move `moved`.
    pub(crate) fn hand_back_lighting(
        self,
        order: WriteTicket,
        moved: ModeMove,
    ) -> Result<openlogi_hid::lighting::LightingJob, WriteError> {
        let ticket = rgb_control::SESSION
            .admit()
            .ok_or(WriteError::DeviceNotFound)?;
        let access = self.access;
        let route = self.route.clone();
        openlogi_hid::lighting::LightingJob::spawn(&self.route, move |_| async move {
            let (_turn, _lease) = lighting_turn(&order, &access.receiver_access, &route).await?;
            let Some((connection, lease)) = ticket.held(&route) else {
                return Ok(());
            };
            if !connection
                .upgrade()
                .is_some_and(|channel| moved.is_through(&channel))
            {
                return Err(WriteError::DeviceNotFound);
            }
            release_lease(&access, &connection, lease).await?;
            ticket.forget(&route, &connection);
            Ok(())
        })
    }

    /// A connection that has closed or stopped being the route's publication means
    /// a replug or another device: the lease describes nothing there, so nothing is
    /// sent. Behind an unchanged connection, such as a receiver slot paired to
    /// another device since, the release checks the unit ID its claim recorded.
    fn release_rgb_control(
        self,
        connection: WeakSharedChannel,
        lease: openlogi_hid::write::RgbControlLease,
    ) -> Result<openlogi_hid::lighting::LightingJob, WriteError> {
        let access = self.access;
        let route = self.route.clone();
        openlogi_hid::lighting::LightingJob::spawn(&self.route, move |_| async move {
            let _lease = lighting_lease(&access.receiver_access, &route).await?;
            release_lease(&access, &connection, lease).await
        })
    }

    /// A registry miss is checked on the calling thread, so a write that already
    /// has no target is never queued. The channel that check returns is dropped
    /// immediately. The write resolves the current channel again only after it
    /// holds the transport turn, so a connection retired while it is queued is not
    /// pinned and not written.
    pub fn detach<F, Fut, T>(self, label: &'static str, f: F)
    where
        F: FnOnce(SharedChannel) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, WriteError>>,
    {
        let index = self.route.device_index();
        self.spawn_write(label, f, move |result| {
            log_outcome(index, label, result, |_| {
                debug!(index, label, "background write completed");
            });
        });
    }

    /// Used directly (bypassing [`Self::detach`]) by any write whose input carries
    /// a value worth logging, so that value stays in the log line instead of
    /// collapsing to the generic `label`-only outcome message.
    fn spawn_write<F, Fut, T>(
        self,
        label: &'static str,
        f: F,
        log: impl FnOnce(Result<Result<T, WriteError>, Elapsed>) + Send + 'static,
    ) where
        F: FnOnce(SharedChannel) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T, WriteError>>,
    {
        let turn = self.access.transport_turns.turn_for(&self.route);
        self.spawn_timed_write(
            label,
            move |op| {
                let turn = Arc::clone(&turn);
                async move { timed_on_current_channel(&op, &turn, f).await }
            },
            log,
        );
    }

    /// For a write of configured values, which stands aside for an exclusive
    /// operation and can then run again (see [`replay`]).
    fn spawn_replay<F, T>(
        self,
        label: &'static str,
        write: F,
        log: impl FnOnce(Result<Result<T, WriteError>, Elapsed>) + Send + 'static,
    ) where
        F: AsyncFn(&DeviceOp) -> Result<Result<T, WriteError>, Elapsed> + Send + 'static,
    {
        self.spawn_leased(
            label,
            move |op| async move { replay(&op, write).await },
            log,
        );
    }

    /// For a write that bounds its own device I/O: one that first waits its turn
    /// behind the device's earlier writes (see [`within_turn`]) must not spend its
    /// deadline on that wait. `f` resolves the channel itself, after that wait, and
    /// must not close over one resolved beforehand.
    fn spawn_timed_write<F, Fut, T>(
        self,
        label: &'static str,
        f: F,
        log: impl FnOnce(Result<Result<T, WriteError>, Elapsed>) + Send + 'static,
    ) where
        F: FnOnce(DeviceOp) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Result<T, WriteError>, Elapsed>>,
    {
        self.spawn_leased(label, |op| leased_after_turn(op, None, f), log);
    }

    fn spawn_timed_write_in_order<F, Fut, T>(
        self,
        label: &'static str,
        ticket: WriteTicket,
        f: F,
        log: impl FnOnce(Result<Result<T, WriteError>, Elapsed>) + Send + 'static,
    ) where
        F: FnOnce(DeviceOp) -> Fut + Send + 'static,
        Fut: Future<Output = Result<Result<T, WriteError>, Elapsed>>,
    {
        self.spawn_leased(label, |op| leased_after_turn(op, Some(ticket), f), log);
    }

    /// `write` leases the receiver itself, and answers `None` when it did not run
    /// because host device I/O was suspended.
    fn spawn_leased<F, Fut, T>(
        self,
        label: &'static str,
        write: F,
        log: impl FnOnce(Result<Result<T, WriteError>, Elapsed>) + Send + 'static,
    ) where
        F: FnOnce(DeviceOp) -> Fut + Send + 'static,
        Fut: Future<Output = Option<Result<Result<T, WriteError>, Elapsed>>>,
    {
        match self.resolve() {
            Ok(shared) => drop(shared),
            Err(reason) => {
                debug!(route = %self.route, label, %reason, "background write skipped");
                return;
            }
        }
        let _ = submit_background_write(label, move || {
            tokio::task::spawn_local(async move {
                if let Some(result) = write(self).await {
                    log(result);
                } else {
                    debug!(
                        label,
                        "host device I/O suspended — background write skipped"
                    );
                }
            });
        });
    }
}

/// A device that left before the write's turn, as after a host switch, is
/// nothing to warn about.
fn log_outcome<T>(
    index: u8,
    what: &str,
    result: Result<Result<T, WriteError>, Elapsed>,
    written: impl FnOnce(T),
) {
    match result {
        Ok(Ok(value)) => written(value),
        Ok(Err(WriteError::DeviceNotFound)) => {
            debug!(index, "{what} skipped: nothing to write to");
        }
        Ok(Err(error)) => warn!(index, ?error, "{what} failed"),
        Err(_) => warn!(index, "{what} timed out (device asleep/unresponsive)"),
    }
}

fn write_failed<T>(result: &Result<Result<T, WriteError>, Elapsed>) -> bool {
    matches!(result, Ok(Err(_)) | Err(_))
}

/// Every ordered write goes through here: neither wait is part of the deadline,
/// and the transport turn is held only while that bounded I/O runs.
async fn within_turn<V, T, W, WriteFut, S, SupersededFut>(
    ticket: &WriteTicket<V>,
    transport: &TransportTurn,
    write: W,
    superseded: S,
) -> Result<T, Elapsed>
where
    W: FnOnce() -> WriteFut,
    WriteFut: Future<Output = T>,
    S: FnOnce() -> SupersededFut,
    SupersededFut: Future<Output = T>,
{
    ticket
        .write_or(
            transport.lock(),
            || async { tokio::time::timeout(WRITE_TIMEOUT, write()).await },
            || async { tokio::time::timeout(WRITE_TIMEOUT, superseded()).await },
        )
        .await
}

type BackgroundWriteJob = Box<dyn FnOnce() + Send + 'static>;

/// Reusing one worker thread and Tokio `LocalSet` eliminates per-write OS
/// thread and reactor creation for button-triggered DPI/SmartShift writes and
/// wake-time volatile re-applies, while keeping device I/O off the agent's
/// main runtime and avoiding `Send` bounds on local HID++ write futures.
fn submit_background_write(label: &str, job: impl FnOnce() + Send + 'static) -> bool {
    static TX: OnceLock<tokio::sync::mpsc::UnboundedSender<BackgroundWriteJob>> = OnceLock::new();
    let tx = if let Some(tx) = TX.get() {
        tx
    } else {
        static INIT: Mutex<()> = Mutex::new(());
        let _guard = INIT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(tx) = TX.get() {
            tx
        } else {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<BackgroundWriteJob>();
            if let Err(error) = openlogi_core::worker::spawn("openlogi-hw-write", move |rt| {
                let local = tokio::task::LocalSet::new();
                rt.block_on(local.run_until(async move {
                    while let Some(job) = rx.recv().await {
                        job();
                    }
                }));
            }) {
                warn!(error = %error, label, "tokio runtime init failed; write skipped");
                return false;
            }
            TX.get_or_init(|| tx)
        }
    };
    if tx.send(Box::new(job)).is_err() {
        warn!(label, "background write worker stopped; write skipped");
        return false;
    }
    true
}

/// Schedule a background write that toggles SmartShift (free ↔ ratchet) on
/// `op`'s device via its current shared channel. Returns immediately; failures
/// (incl. devices that expose neither `0x2111` nor the older `0x2110`
/// SmartShift feature) are logged.
pub fn toggle_smartshift_in_background(op: DeviceOp) {
    let index = op.route.device_index();
    op.spawn_write(
        "SmartShift toggle",
        |c| async move { openlogi_hid::toggle_smartshift_on(&c).await },
        move |result| {
            log_outcome(index, "SmartShift toggle", result, |mode| {
                debug!(index, ?mode, "SmartShift toggled");
            });
        },
    );
}

/// None of the requests is skipped: a device that leaves this computer on the
/// first switch must not have a later request land before it.
///
/// The write is refused when the route's device no longer reports `unit_id`, so
/// a receiver slot re-paired while the request waited is not switched.
pub(crate) fn switch_host_in_background(
    op: DeviceOp,
    ticket: WriteTicket,
    slot: u8,
    unit_id: [u8; 4],
) {
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    op.spawn_timed_write_in_order(
        "Easy-Switch host switch",
        ticket,
        move |op| async move {
            after_transport_turn(&turn, async {
                tokio::time::timeout(WRITE_TIMEOUT, async {
                    let shared = op.resolve()?;
                    Ok(openlogi_hid::switch_host_on_unit(&shared, slot, unit_id).await?)
                })
                .await
            })
            .await
        },
        move |result| {
            log_outcome(index, "Easy-Switch host switch", result, |sent| {
                if sent {
                    info!(index, slot, "Easy-Switch host switch sent");
                } else {
                    debug!(index, slot, "device already on the channel — nothing sent");
                }
            });
        },
    );
}

pub(crate) fn write_fn_lock_in_background(op: DeviceOp, ticket: WriteTicket, on: bool) {
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    op.spawn_replay(
        "Fn-lock write",
        async move |op: &DeviceOp| {
            within_turn(
                &ticket,
                &turn,
                || async {
                    let shared = op.resolve()?;
                    openlogi_hid::set_fn_lock_on(&shared, on).await.map(Some)
                },
                || async { Ok(None) },
            )
            .await
        },
        move |result| {
            log_outcome(index, "Fn-lock write", result, |state| {
                if let Some(state) = state {
                    debug!(
                        index,
                        on,
                        default = state.default_fn_lock,
                        "Fn-lock written"
                    );
                } else {
                    debug!(index, on, "Fn-lock write superseded by a newer one");
                }
            });
        },
    );
}

pub(crate) fn write_force_sensing_in_background(op: DeviceOp, ticket: WriteTicket, force: u16) {
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    op.spawn_replay(
        "press-force write",
        async move |op: &DeviceOp| {
            within_turn(
                &ticket,
                &turn,
                || async {
                    let shared = op.resolve()?;
                    openlogi_hid::set_force_sensing_on(&shared, force)
                        .await
                        .map(Some)
                },
                || async { Ok(None) },
            )
            .await
        },
        move |result| {
            log_outcome(index, "press-force write", result, |info| {
                if let Some(info) = info {
                    debug!(
                        index,
                        force,
                        applied = info.current,
                        min = info.min,
                        max = info.max,
                        "press force written"
                    );
                } else {
                    debug!(index, force, "press-force write superseded by a newer one");
                }
            });
        },
    );
}

/// `on_applied` runs only when the mouse took the write, or when it reports no
/// default DPI to write. `on_failed` means the mouse may not have the target;
/// it does not run when a newer write superseded this one.
pub(crate) fn write_pointer_speed_in_background(
    op: DeviceOp,
    ticket: WriteTicket,
    target: SpeedTarget,
    led: Option<bool>,
    before: Option<DpiBeforeShift>,
    on_applied: impl FnOnce() + Send + 'static,
    on_failed: impl FnOnce() + Send + 'static,
) {
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    op.spawn_replay(
        "pointer-speed write",
        async move |op: &DeviceOp| {
            within_turn(
                &ticket,
                &turn,
                || async {
                    let started = tokio::time::Instant::now();
                    let shared = op.resolve()?;
                    if let Some(before) = &before
                        && before.get().is_none()
                    {
                        before.set(openlogi_hid::get_dpi_info_on(&shared).await?.current);
                    }
                    let landed = match target {
                        SpeedTarget::Scaled(speed) => openlogi_hid::set_pointer_speed_on(&shared, speed)
                            .await
                            .map(Landed::Speed)?,
                        SpeedTarget::Dpi(dpi) => openlogi_hid::set_dpi_target_on(&shared, dpi)
                            .await?
                            .map_or(Landed::NoDefaultDpi, Landed::Dpi),
                    };
                    if let Some(on) = led {
                        show_precision_led(&shared, on, started).await;
                    }
                    Ok(Some(landed))
                },
                || async { Ok(None) },
            )
            .await
        },
        move |result| {
            let failed = write_failed(&result);
            log_outcome(index, "pointer-speed write", result, |landed| match landed {
                Some(Landed::Speed(applied)) => {
                    debug!(index, ?target, %applied, "pointer speed written");
                    on_applied();
                }
                Some(Landed::Dpi(dpi)) => {
                    debug!(index, ?target, %dpi, "pointer-speed DPI written");
                    on_applied();
                }
                Some(Landed::NoDefaultDpi) => {
                    // Nothing to write, so nothing to retry at a reconnect:
                    // the mouse stays at its DPI until one is set.
                    warn!(
                        index,
                        "mouse reports no default DPI — DPI left as it is; set a DPI to leave the lowest one"
                    );
                    on_applied();
                }
                None => debug!(index, ?target, "pointer-speed write superseded by a newer one"),
            });
            if failed {
                on_failed();
            }
        },
    );
}

/// One second less than [`WRITE_TIMEOUT`], which bounds the speed write and the
/// LED write together.
const PRECISION_LED_BUDGET: Duration = WRITE_TIMEOUT.saturating_sub(Duration::from_secs(1));

/// The LED write gives up inside [`WRITE_TIMEOUT`], so a lost LED reply cannot
/// time out the speed write that already landed.
async fn within_led_budget<T>(
    write_started: tokio::time::Instant,
    led: impl Future<Output = T>,
) -> Option<T> {
    tokio::time::timeout_at(write_started + PRECISION_LED_BUDGET, led)
        .await
        .ok()
}

/// A failure or a lost reply is logged only: the LED is a hint, and the speed
/// write it follows has landed.
pub(crate) async fn show_precision_led(
    shared: &openlogi_hid::SharedChannel,
    on: bool,
    write_started: tokio::time::Instant,
) {
    let index = shared.route().device_index();
    match within_led_budget(write_started, openlogi_hid::set_dpi_led_on(shared, on)).await {
        Some(Ok(openlogi_hid::DpiLed::Set)) => {}
        Some(Ok(openlogi_hid::DpiLed::Missing)) => {
            debug!(index, "no DPI LED to show precision mode");
        }
        Some(Err(error)) => debug!(index, on, %error, "DPI LED write failed"),
        None => debug!(index, on, "DPI LED write ran out of time"),
    }
}

enum Landed {
    Speed(PointerSpeed),
    Dpi(Dpi),
    NoDefaultDpi,
}

/// A queued layout write can wait behind pairing or a host switch, so it asks
/// this set when it starts and again just before it writes, and does not land
/// after the user opted out.
#[derive(Debug, Default)]
pub(crate) struct KeptOsLayouts(Mutex<HashSet<String>>);

impl KeptOsLayouts {
    pub(crate) fn keep(&self, key: &str) {
        self.lock().insert(key.to_owned());
    }

    pub(crate) fn retain(&self, still_kept: impl Fn(&str) -> bool) {
        self.lock().retain(|key| still_kept(key));
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        self.lock().contains(key)
    }

    fn lock(&self) -> MutexGuard<'_, HashSet<String>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) fn keep_os_layout_in_background(
    op: DeviceOp,
    host: HostOs,
    kept: Arc<KeptOsLayouts>,
    key: String,
) {
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    op.spawn_replay(
        "OS layout write",
        async move |op: &DeviceOp| {
            timed_on_current_channel(op, &turn, async |shared| {
                openlogi_hid::keep_os_layout_on(&shared, host, || kept.contains(&key)).await
            })
            .await
        },
        move |result| {
            log_outcome(index, "OS layout write", result, |outcome| {
                if let OsLayoutOutcome::Switched { from, to } = outcome {
                    info!(index, ?from, to, "keyboard layout switched to the host OS");
                } else {
                    debug!(index, ?outcome, "keyboard layout left as it is");
                }
            });
        },
    );
}

#[derive(Debug)]
enum CookieOutcome {
    Released(LeadCookie, Result<FollowerRelease, HostSwitchError>),
    Linked(LeadCookie, Result<FollowerLink, HostSwitchError>),
}

/// Clears left when the guard is dropped go to `requeue`: the write failed,
/// timed out, or did not run.
struct UnconfirmedReleases<F: FnOnce(Vec<LeadCookie>)> {
    leads: Vec<LeadCookie>,
    requeue: Option<F>,
}

impl<F: FnOnce(Vec<LeadCookie>)> UnconfirmedReleases<F> {
    fn new(leads: Vec<LeadCookie>, requeue: F) -> Self {
        Self {
            leads,
            requeue: Some(requeue),
        }
    }

    fn confirm(&mut self, lead: LeadCookie) {
        self.leads.retain(|pending| *pending != lead);
    }
}

impl<F: FnOnce(Vec<LeadCookie>)> Drop for UnconfirmedReleases<F> {
    fn drop(&mut self) {
        if self.leads.is_empty() {
            return;
        }
        if let Some(requeue) = self.requeue.take() {
            requeue(std::mem::take(&mut self.leads));
        }
    }
}

/// The wait comes before the lease. A write that waited while it held the
/// lease would block a queued pairing session, and the pairing session would
/// block the earlier write that this one waits for.
async fn leased_after_turn<F, Fut>(
    op: DeviceOp,
    ticket: Option<WriteTicket>,
    f: F,
) -> Option<Fut::Output>
where
    F: FnOnce(DeviceOp) -> Fut,
    Fut: Future,
{
    let leased = || async move {
        let _lease = op.access.receiver_access.acquire_for_io(&op.route).await;
        if !op.access.device_io.allows_io() {
            return None;
        }
        Some(f(op).await)
    };
    match ticket {
        Some(ticket) => ticket.in_order(leased).await,
        None => leased().await,
    }
}

/// `write` stands aside for an exclusive operation that wants the device: it
/// stops where it is, even while it waits for an answer, and starts over once
/// the operation ends. An answer lost while the link came up would otherwise
/// hold the lease for the whole [`WRITE_TIMEOUT`], longer than a Flow crossing
/// waits. `write` must therefore be safe to repeat: setting a value is, and
/// toggling one is not.
async fn replay<T>(op: &DeviceOp, write: impl AsyncFn(&DeviceOp) -> T) -> Option<T> {
    let receiver_access = &op.access.receiver_access;
    loop {
        let _lease = receiver_access.acquire_for_io(&op.route).await;
        if !op.access.device_io.allows_io() {
            return None;
        }
        tokio::select! {
            biased;
            () = receiver_access.requested_for(&op.route) => {
                debug!(route = %op.route, "settings write stands aside for an exclusive operation");
            }
            written = write(op) => return Some(written),
        }
    }
}

/// `requeue` keeps a clear that did not land for the next time the device is
/// online.
pub(crate) fn write_follower_cookies_in_background(
    op: DeviceOp,
    ticket: WriteTicket,
    release: Vec<LeadCookie>,
    link: Vec<LeadCookie>,
    requeue: impl FnOnce(Vec<LeadCookie>) + Send + 'static,
) {
    let index = op.route.device_index();
    let mut unconfirmed = UnconfirmedReleases::new(release.clone(), requeue);
    let turn = op.access.transport_turns.turn_for(&op.route);
    op.spawn_timed_write_in_order(
        "linked device cookie write",
        ticket,
        move |op| async move {
            after_transport_turn(&turn, async {
                tokio::time::timeout(WRITE_TIMEOUT, async {
                    let shared = op.resolve()?;
                    let mut outcomes = Vec::with_capacity(release.len() + link.len());
                    for lead in release {
                        let outcome =
                            openlogi_hid::release_follower_cookies_on(&shared, lead).await;
                        outcomes.push(CookieOutcome::Released(lead, outcome));
                    }
                    for lead in link {
                        let outcome = openlogi_hid::link_follower_cookies_on(&shared, lead).await;
                        outcomes.push(CookieOutcome::Linked(lead, outcome));
                    }
                    Ok(outcomes)
                })
                .await
            })
            .await
        },
        move |result| {
            log_outcome(index, "linked device cookie write", result, |outcomes| {
                for outcome in outcomes {
                    if let CookieOutcome::Released(lead, Ok(_)) = &outcome {
                        unconfirmed.confirm(*lead);
                    }
                    log_cookie_outcome(index, outcome);
                }
            });
        },
    );
}

fn log_cookie_outcome(index: u8, outcome: CookieOutcome) {
    match outcome {
        CookieOutcome::Released(lead, Ok(FollowerRelease::Released { slots })) => info!(
            index,
            cookie = lead.get(),
            slots,
            "linked device cookies no longer name the keyboard"
        ),
        CookieOutcome::Linked(lead, Ok(FollowerLink::Linked { slots })) => info!(
            index,
            cookie = lead.get(),
            slots,
            "linked device cookies now name the keyboard"
        ),
        CookieOutcome::Linked(
            lead,
            Ok(FollowerLink::LinkedToAnotherKeyboard { cookie: other }),
        ) => {
            info!(
                index,
                cookie = lead.get(),
                other,
                "linked device cookies name another keyboard; left as they are"
            );
        }
        CookieOutcome::Released(lead, Ok(outcome)) => debug!(
            index,
            cookie = lead.get(),
            ?outcome,
            "linked device cookies left as they are"
        ),
        CookieOutcome::Linked(lead, Ok(outcome)) => debug!(
            index,
            cookie = lead.get(),
            ?outcome,
            "linked device cookies left as they are"
        ),
        CookieOutcome::Released(lead, Err(error)) => {
            warn!(index, cookie = lead.get(), %error, "linked device cookie clear failed");
        }
        CookieOutcome::Linked(lead, Err(error)) => {
            warn!(index, cookie = lead.get(), %error, "linked device cookie write failed");
        }
    }
}

/// The settings a mouse forgets when it power-cycles. `None` leaves that
/// setting alone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct VolatileMouseSettings {
    /// Native HiResWheel resolution and inversion.
    pub wheel: Option<WheelModeChange>,
    /// Sensor DPI.
    pub dpi: Option<Dpi>,
    /// Written only when the device lists it, and skipped when the device already
    /// reports at it.
    pub report_rate: Option<ReportRate>,
    /// SmartShift mode and thresholds.
    pub smartshift: Option<SmartShiftStatus>,
}

impl VolatileMouseSettings {
    /// Whether there is nothing to push.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// This deliberately does NOT decompose into one [`DeviceOp::detach`] call per
/// setting. Concurrent opens of the same Bolt/Unifying node share the OS input
/// stream while correlating responses only by software id — they cross-talk and
/// produce the intermittent SmartShift `InvalidArgument` seen in #485. So the
/// lease is held for the whole sequence. Each write resolves the current
/// channel only after it holds the transport turn, so a connection retired
/// while the sequence is queued is not pinned.
///
/// The report rate is the one setting here the GUI also writes on its own, so
/// its write is numbered in `report_rate_order` now, as the reapply is
/// scheduled: a pick the user makes before the reapply reaches the mouse is
/// newer, and the reapply then leaves the rate to it rather than writing the
/// configured one over it.
pub(crate) fn reapply_mouse_volatile_in_background(
    op: &DeviceOp,
    settings: VolatileMouseSettings,
    report_rate_order: &WriteOrder,
    wheel_order: &WriteOrder,
    capture_plans: &SharedCapturePlans,
) {
    match op.resolve() {
        Ok(shared) => drop(shared),
        Err(reason) => {
            debug!(route = %op.route, %reason, "volatile reapply skipped");
            return;
        }
    }
    let VolatileMouseSettings {
        wheel,
        dpi,
        report_rate,
        smartshift,
    } = settings;
    // Numbered only once the reapply will run: a ticket that never writes
    // would still supersede a pick already waiting for its turn.
    let report_rate = report_rate.map(|rate| (rate, report_rate_order.request(&op.route)));
    // The wheel mode is numbered with every other wheel write to this mouse,
    // so one queued after this reapply — a receiver's vote moving — wins.
    let wheel = wheel.map(|change| (change, wheel_order.request(&op.route)));
    let op = DeviceOp {
        access: op.access.clone(),
        route: op.route.clone(),
        unit: None,
    };
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    let capture_plans = capture_plans.clone();
    let _ = submit_background_write("volatile reapply", move || {
        tokio::task::spawn_local(async move {
            let reapplied = replay(&op, async |op: &DeviceOp| {
                if let Some((change, ticket)) = &wheel {
                    let result = within_turn(
                        ticket,
                        &turn,
                        || async {
                            let shared = op.resolve()?;
                            reapply_native_wheel(*change, shared, &capture_plans, &op.access).await
                        },
                        || async { Ok(NativeWheelWrite::Superseded) },
                    )
                    .await;
                    log_wheel_result(index, *change, result);
                }
                if let Some(dpi) = dpi {
                    let result = timed_on_current_channel(op, &turn, |shared| async move {
                        openlogi_hid::set_dpi_on(&shared, dpi).await
                    })
                    .await;
                    log_outcome(index, "DPI write", result, |()| {
                        debug!(index, %dpi, "DPI written to device");
                    });
                }
                if let Some((rate, ticket)) = &report_rate {
                    let result = within_turn(
                        ticket,
                        &turn,
                        || async {
                            let shared = op.resolve()?;
                            openlogi_hid::set_report_rate_on(&shared, *rate)
                                .await
                                .map(Some)
                        },
                        || async { Ok(None) },
                    )
                    .await;
                    log_outcome(index, "report-rate write", result, |info| {
                        if let Some(info) = info {
                            debug!(index, rate = %info.current, "report rate written to device");
                        } else {
                            debug!(index, %rate, "report-rate reapply superseded by a newer write");
                        }
                    });
                }
                if let Some(ss) = smartshift {
                    let result = timed_on_current_channel(op, &turn, |shared| async move {
                        openlogi_hid::set_smartshift_on(&shared, ss).await
                    })
                    .await;
                    log_outcome(index, "SmartShift write", result, |()| {
                        debug!(index, status = ?ss, "SmartShift config written");
                    });
                }
            })
            .await;
            if reapplied.is_none() {
                debug!(
                    index,
                    "host device I/O suspended — volatile reapply skipped"
                );
            }
        });
    });
}

/// What a variant leaves out keeps the device's current value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WheelModeChange {
    /// Set the resolution and preserve the inversion bit.
    Resolution(ScrollResolution),
    /// Set the inversion bit and preserve the resolution.
    Inversion(bool),
    /// Set both.
    ResolutionAndInversion {
        /// The resolution to set.
        resolution: ScrollResolution,
        /// The inversion bit to set.
        inverted: bool,
    },
}

impl WheelModeChange {
    /// `None` when neither is configured and the wheel stays unmanaged.
    #[must_use]
    pub fn new(resolution: Option<ScrollResolution>, inverted: Option<bool>) -> Option<Self> {
        match (resolution, inverted) {
            (Some(resolution), Some(inverted)) => Some(Self::ResolutionAndInversion {
                resolution,
                inverted,
            }),
            (Some(resolution), None) => Some(Self::Resolution(resolution)),
            (None, Some(inverted)) => Some(Self::Inversion(inverted)),
            (None, None) => None,
        }
    }

    /// # Errors
    ///
    /// Whatever the HiResWheel write reports, including
    /// [`WriteError::FeatureUnsupported`] on a wheel without the feature.
    pub async fn apply_on(self, shared: &SharedChannel) -> Result<(), WriteError> {
        match self {
            Self::ResolutionAndInversion {
                resolution,
                inverted,
            } => openlogi_hid::set_scroll_wheel_mode_on(shared, resolution, inverted)
                .await
                .map(|_| ()),
            Self::Resolution(resolution) => {
                openlogi_hid::set_scroll_resolution_on(shared, resolution)
                    .await
                    .map(|_| ())
            }
            Self::Inversion(inverted) => {
                openlogi_hid::set_scroll_inversion_on(shared, inverted).await
            }
        }
    }
}

fn log_wheel_result(
    index: u8,
    change: WheelModeChange,
    result: Result<Result<NativeWheelWrite, WriteError>, Elapsed>,
) {
    if let Ok(Ok(NativeWheelWrite::StoodDown)) = &result {
        debug!(
            index,
            ?change,
            "native wheel mode not written: a capture session owns the wheel"
        );
        return;
    }
    if let Ok(Ok(NativeWheelWrite::Superseded)) = &result {
        debug!(
            index,
            ?change,
            "native wheel mode not written: superseded by a newer wheel write"
        );
        return;
    }
    // Plenty of mice have no HiResWheel or no inversion bit, so that refusal
    // is expected and stays out of the warnings every other write earns.
    if let Ok(Err(WriteError::FeatureUnsupported { feature_hex })) = &result {
        debug!(
            index,
            ?change,
            feature = format_args!("{feature_hex:#06x}"),
            "native wheel mode unsupported"
        );
        return;
    }
    log_outcome(index, "wheel mode write", result, |_written| {
        debug!(index, ?change, "native wheel mode written");
    });
}

pub(crate) fn restore_dpi_in_background(
    op: DeviceOp,
    ticket: WriteTicket,
    before: DpiBeforeShift,
    led: Option<bool>,
    restore: impl FnOnce() -> Option<Dpi> + Send + 'static,
    on_restored: impl FnOnce() + Send + 'static,
    on_failed: impl FnOnce() + Send + 'static,
) {
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    op.spawn_timed_write(
        "DPI restore",
        move |op| async move {
            within_turn(
                &ticket,
                &turn,
                || async move {
                    let Some(dpi) = restore() else {
                        return Ok(Some(None));
                    };
                    let started = tokio::time::Instant::now();
                    let shared = op.resolve()?;
                    openlogi_hid::set_dpi_on(&shared, dpi).await?;
                    if let Some(on) = led {
                        show_precision_led(&shared, on, started).await;
                    }
                    before.clear();
                    Ok(Some(Some(dpi)))
                },
                || async { Ok(None) },
            )
            .await
        },
        move |result| {
            let failed = write_failed(&result);
            log_outcome(index, "DPI restore", result, |restored| match restored {
                Some(Some(dpi)) => {
                    debug!(index, %dpi, "DPI restored");
                    on_restored();
                }
                Some(None) => debug!(index, "no DPI to restore"),
                None => debug!(index, "DPI restore superseded by a newer write"),
            });
            if failed {
                on_failed();
            }
        },
    );
}

/// For a preset step on a mouse whose DPI OpenLogi never set. `on_failed` gets
/// the DPI `step` picked.
pub(crate) fn step_dpi_in_background(
    op: DeviceOp,
    ticket: WriteTicket,
    led: Option<bool>,
    step: impl FnOnce(Dpi) -> Option<Dpi> + Send + 'static,
    on_applied: impl FnOnce() + Send + 'static,
    on_failed: impl FnOnce(Dpi) + Send + 'static,
) {
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    let picked = Arc::new(Mutex::new(None));
    let picked_by_step = Arc::clone(&picked);
    op.spawn_timed_write(
        "DPI step",
        move |op| async move {
            let recheck = ticket.clone();
            within_turn(
                &ticket,
                &turn,
                || async move {
                    let started = tokio::time::Instant::now();
                    let shared = op.resolve()?;
                    let reading = openlogi_hid::get_dpi_info_on(&shared).await?.current;
                    // A write requested during the read holds the newer DPI;
                    // `step` must not overwrite what it cached.
                    if !recheck.is_current() {
                        return Ok(None);
                    }
                    let Some(dpi) = step(reading) else {
                        return Ok(Some(None));
                    };
                    *picked_by_step
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) = Some(dpi);
                    openlogi_hid::set_dpi_on(&shared, dpi).await?;
                    if let Some(on) = led {
                        show_precision_led(&shared, on, started).await;
                    }
                    Ok(Some(Some((reading, dpi))))
                },
                || async { Ok(None) },
            )
            .await
        },
        move |result| {
            let failed = write_failed(&result);
            log_outcome(index, "DPI step", result, |stepped| match stepped {
                Some(Some((reading, dpi))) => {
                    debug!(index, %reading, %dpi, "DPI stepped from the mouse's reading");
                    on_applied();
                }
                Some(None) => debug!(index, "no DPI preset to step to"),
                None => debug!(index, "DPI step superseded by a newer write"),
            });
            let picked = *picked.lock().unwrap_or_else(PoisonError::into_inner);
            if failed && let Some(dpi) = picked {
                on_failed(dpi);
            }
        },
    );
}

/// Reconcile the configured native HiResWheel mode for `op`'s device in the
/// background. Unsupported devices are expected and only logged at debug
/// level. The write stands down if, by its turn, `capture_plans` hands
/// the wheel to a capture session (see `write_native_wheel_mode`).
///
/// `ticket` numbers it among the mouse's wheel writes, so a write requested
/// later stands it down instead of landing before it.
pub(crate) fn write_scroll_wheel_mode_in_background(
    op: DeviceOp,
    ticket: WriteTicket,
    change: WheelModeChange,
    capture_plans: SharedCapturePlans,
) {
    let index = op.route.device_index();
    let turn = op.access.transport_turns.turn_for(&op.route);
    op.spawn_replay(
        "wheel mode write",
        async move |op: &DeviceOp| {
            within_turn(
                &ticket,
                &turn,
                || async {
                    let shared = op.resolve()?;
                    write_native_wheel_mode(change, &shared, &capture_plans, &op.route).await
                },
                || async { Ok(NativeWheelWrite::Superseded) },
            )
            .await
        },
        move |result| log_wheel_result(index, change, result),
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NativeWheelWrite {
    Written,
    /// A capture session now owns the wheel, so nothing was written.
    StoodDown,
    /// A newer wheel write to the mouse was requested, so this one was not.
    Superseded,
}

/// A mouse can accept ordinary wheel input while its first HID++ transaction
/// is still unanswered. Recover within the original transport turn and its
/// five-second budget. Each attempt reads the device mode before writing, so
/// an applied write whose reply was lost is verified without repeating it.
async fn reapply_native_wheel(
    change: WheelModeChange,
    shared: SharedChannel,
    plans: &SharedCapturePlans,
    access: &DeviceAccess,
) -> Result<NativeWheelWrite, WriteError> {
    let apply = || write_native_wheel_mode(change, &shared, plans, shared.route());
    let result = tokio::time::timeout(Duration::from_secs(1), apply())
        .await
        .unwrap_or(Err(WriteError::RequestTimedOut {
            operation: HidppOperation::WriteWheelMode,
        }));
    if matches!(
        result,
        Err(WriteError::RequestTimedOut { .. }
            | WriteError::DeviceUnreachable { .. }
            | WriteError::HidppFeature {
                kind: openlogi_hid::HidppFeatureErrorKind::Busy,
                ..
            })
    ) && access.device_io.allows_io()
        && access.registry.is_current(&shared)
    {
        debug!(
            index = shared.route().device_index(),
            "checking wheel mode again after an unanswered reconnect operation"
        );
        return apply().await;
    }
    result
}

/// Every resolution or inversion write also selects native reporting, so a
/// write queued before a plan diverted the wheel would hand it back to the OS
/// and leave the session's eased scrolling silently off until it re-arms. The
/// orchestrator queues no such write while the wheel is diverted; this check,
/// made once the write holds its turn, retires the ones queued before.
async fn write_native_wheel_mode(
    change: WheelModeChange,
    shared: &SharedChannel,
    capture_plans: &SharedCapturePlans,
    route: &DeviceRoute,
) -> Result<NativeWheelWrite, WriteError> {
    if capture_plans.borrow().diverts_main_wheel(route) {
        return Ok(NativeWheelWrite::StoodDown);
    }
    change.apply_on(shared).await?;
    if capture_plans.borrow().diverts_main_wheel(route) {
        // The plan diverted the wheel while this write was on the wire, so it
        // may have landed after the session's divert.
        warn!(
            %route,
            ?change,
            "native wheel mode written as capture took the wheel; smooth \
             scrolling may stay off until the session re-arms"
        );
    }
    Ok(NativeWheelWrite::Written)
}

/// Apply `lighting` to the keyboard at `op`'s device on a background thread.
///
/// Resolves the configured colour (scaled by brightness, or black when the
/// lighting is off) and writes every key over HID++ via
/// [`openlogi_hid::set_keyboard_color_on`]. A registry miss and write
/// failures are logged, not surfaced.
pub(crate) fn set_lighting_in_background(
    op: DeviceOp,
    lighting: &Lighting,
    order: WriteTicket,
    moved: Option<ModeMove>,
) {
    match op.lighting(lighting, order, moved) {
        Ok(job) => job.detach(),
        Err(error) => warn!(?error, "could not start background lighting"),
    }
}

/// [`DeviceOp::hand_back_lighting`] on a background thread; the outcome is
/// logged.
pub(crate) fn hand_back_lighting_in_background(op: DeviceOp, order: WriteTicket, moved: ModeMove) {
    match op.hand_back_lighting(order, moved) {
        Ok(job) => job.detach(),
        Err(error) => warn!(?error, "could not start the lighting hand-back"),
    }
}

/// Resolve a [`Lighting`] config to an `(r, g, b)` triple: the configured
/// colour scaled by brightness, or black when lighting is off.
#[must_use]
pub fn lighting_rgb(lighting: &Lighting) -> (u8, u8, u8) {
    if !lighting.enabled {
        return (0, 0, 0);
    }
    let (r, g, b) = lighting.color.components();
    let scale =
        |c: u8| u8::try_from(u16::from(c) * u16::from(lighting.brightness) / 100).unwrap_or(c);
    (scale(r), scale(g), scale(b))
}

/// An asleep / unresponsive device must not hang the awaiting IPC handler
/// indefinitely.
async fn timed<T>(
    operation: HidppOperation,
    fut: impl Future<Output = Result<T, WriteError>>,
) -> Result<T, WriteError> {
    tokio::time::timeout(WRITE_TIMEOUT, fut)
        .await
        .map_err(|_| WriteError::RequestTimedOut { operation })?
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::sync::RwLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;
    use crate::capture_plan::CapturePublication;
    use crate::test_support::bounded;
    use openlogi_hid::device_io_channel;

    fn device_op(
        capture: &CaptureChannelSlot,
        registry: &ChannelRegistry,
        receiver_access: &ReceiverAccess,
        device_io: &DeviceIoGate,
        route: &DeviceRoute,
    ) -> DeviceOp {
        DeviceAccess {
            channel: capture.clone(),
            registry: registry.clone(),
            receiver_access: receiver_access.clone(),
            device_io: device_io.clone(),
            transport_turns: TransportTurns::default(),
        }
        .op(route)
    }

    fn lead(unit: u32) -> LeadCookie {
        LeadCookie::for_unit_id(unit.to_be_bytes()).expect("a nonzero unit ID")
    }

    const HOST_WHITE: Lighting = Lighting {
        enabled: true,
        color: openlogi_core::color::Rgb::WHITE,
        brightness: 100,
    };

    /// A lighting test's device: what it was sent, and its operation.
    async fn rgb_keyboard(
        receiver_uid: &str,
        before_paint: impl Fn() + Send + Sync + 'static,
    ) -> (
        Arc<Mutex<Vec<crate::test_support::RgbWrite>>>,
        DeviceOp,
        ReceiverAccess,
        openlogi_hid::DeviceIoSignal,
    ) {
        // The lighting locks and leases are process-wide, so each test has a
        // route of its own.
        let route = DeviceRoute::Bolt {
            receiver_uid: receiver_uid.to_owned(),
            slot: 1,
        };
        let registry = ChannelRegistry::default();
        let keyboard =
            crate::test_support::publish_rgb_keyboard(&registry, route.clone(), before_paint);
        let writes = bounded("publishing the keyboard", keyboard).await;
        let receivers = ReceiverAccess::default();
        let (signal, device_io) = device_io_channel();
        let op = device_op(
            &CaptureChannelSlot::default(),
            &registry,
            &receivers,
            &device_io,
            &route,
        );
        (writes, op, receivers, signal)
    }

    /// A move of the keyboard published at `op`'s route to `mode`.
    fn moved(op: &DeviceOp, mode: openlogi_core::hid::OnboardMode) -> ModeMove {
        let keyboard = op.access.registry.lookup(&op.route);
        ModeMove::through(&keyboard.expect("the keyboard is published"), mode)
    }

    /// The keyboard that moved can be replaced while its repaint or hand-back
    /// waits. The replacement did not move, so nothing is written to it, and
    /// its own lighting stays claimed.
    #[tokio::test]
    async fn a_mode_move_writes_nothing_to_a_replacement() {
        use crate::test_support::RgbWrite;
        use openlogi_core::hid::OnboardMode;
        let (gone, op, _receivers, _signal) = rgb_keyboard("move-replaced", || {}).await;
        let to_host = moved(&op, OnboardMode::Host);
        let to_onboard = moved(&op, OnboardMode::Onboard);
        let replacement =
            crate::test_support::publish_rgb_keyboard(&op.access.registry, op.route.clone(), || {});
        let replacement = bounded("publishing the replacement", replacement).await;
        let order = WriteOrder::default();
        let lighting = |moved| {
            let order = order.request(&op.route);
            let keyboard = op.access.op(&op.route);
            keyboard.lighting(&HOST_WHITE, order, moved).unwrap()
        };
        let not_found = Err(WriteError::DeviceNotFound);
        let repaint = lighting(Some(to_host)).finish();
        assert_eq!(bounded("the stale repaint", repaint).await, not_found);
        assert_eq!(*replacement.lock().unwrap(), []);

        bounded("the replacement's own paint", lighting(None).finish())
            .await
            .unwrap();
        let painted = [RgbWrite::Claim, RgbWrite::Paint([255, 255, 255])];
        assert_eq!(*replacement.lock().unwrap(), painted);
        let hand_back = op
            .access
            .op(&op.route)
            .hand_back_lighting(order.request(&op.route), to_onboard)
            .unwrap();
        assert_eq!(
            bounded("the stale hand-back", hand_back.finish()).await,
            not_found
        );
        assert_eq!(*replacement.lock().unwrap(), painted);
        assert_eq!(*gone.lock().unwrap(), []);
    }

    /// The repaint of a keyboard entering host mode still waits when the
    /// keyboard is back in onboard mode: it must not paint over the effect.
    #[tokio::test]
    async fn host_repaint_cannot_outlive_release() {
        let (writes, op, receivers, _signal) = rgb_keyboard("repaint-waits", || {}).await;
        let order = WriteOrder::default();
        let exclusive =
            receivers.acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing);
        let held = bounded("holding the receiver", exclusive).await;
        let repaint = op
            .access
            .op(&op.route)
            .lighting(&HOST_WHITE, order.request(&op.route), None)
            .unwrap();
        let hand_back = op
            .access
            .op(&op.route)
            .hand_back_lighting(
                order.request(&op.route),
                moved(&op, openlogi_core::hid::OnboardMode::Onboard),
            )
            .unwrap();
        drop(held);
        assert_eq!(
            bounded("the superseded repaint", repaint.finish()).await,
            Err(WriteError::WriteSuperseded {
                operation: HidppOperation::Lighting
            })
        );
        bounded("the hand-back", hand_back.finish()).await.unwrap();
        assert_eq!(*writes.lock().unwrap(), []);
    }

    /// A repaint already writing when the keyboard left host mode finishes
    /// first, and the hand-back then takes its colour off the effect.
    #[tokio::test]
    async fn a_host_repaint_that_was_faster_is_handed_back() {
        use crate::test_support::RgbWrite;
        let (painting, started) = std::sync::mpsc::channel();
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let gate = Mutex::new(gate);
        let (writes, op, _receivers, _signal) = rgb_keyboard("repaint-writes", move || {
            painting.send(()).unwrap();
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .expect("the test lets the paint go");
        })
        .await;
        let order = WriteOrder::default();
        let repaint = op
            .access
            .op(&op.route)
            .lighting(&HOST_WHITE, order.request(&op.route), None)
            .unwrap();
        tokio::task::spawn_blocking(move || started.recv_timeout(Duration::from_secs(10)))
            .await
            .unwrap()
            .expect("the repaint starts writing");
        let hand_back = op
            .access
            .op(&op.route)
            .hand_back_lighting(
                order.request(&op.route),
                moved(&op, openlogi_core::hid::OnboardMode::Onboard),
            )
            .unwrap();
        go.send(()).unwrap();
        bounded("the repaint", repaint.finish()).await.unwrap();
        bounded("the hand-back", hand_back.finish()).await.unwrap();
        assert_eq!(
            *writes.lock().unwrap(),
            [
                RgbWrite::Claim,
                RgbWrite::Paint([255, 255, 255]),
                RgbWrite::Release
            ]
        );
    }

    #[test]
    fn unconfirmed_clears_are_requeued_when_the_guard_drops() {
        let requeued = Cell::new(None);
        let mut unconfirmed =
            UnconfirmedReleases::new(vec![lead(1), lead(2)], |leads| requeued.set(Some(leads)));
        unconfirmed.confirm(lead(1));
        drop(unconfirmed);
        assert_eq!(requeued.take(), Some(vec![lead(2)]));
    }

    #[test]
    fn confirmed_clears_are_not_requeued() {
        let requeued = Cell::new(false);
        let mut unconfirmed = UnconfirmedReleases::new(vec![lead(1)], |_| requeued.set(true));
        unconfirmed.confirm(lead(1));
        drop(unconfirmed);
        assert!(!requeued.get(), "a confirmed clear is done");
    }

    #[test]
    fn a_cookie_write_that_cannot_run_requeues_its_clears() {
        let capture: CaptureChannelSlot = std::sync::Arc::new(RwLock::new(None));
        let registry = ChannelRegistry::default();
        let receiver_access = ReceiverAccess::default();
        let (_device_io_signal, device_io) = device_io_channel();
        let route = unresolvable_route();
        let requeued = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let requeued_by_write = std::sync::Arc::clone(&requeued);
        write_follower_cookies_in_background(
            device_op(&capture, &registry, &receiver_access, &device_io, &route),
            WriteOrder::default().request(&route),
            vec![lead(7)],
            vec![lead(9)],
            move |leads| {
                requeued_by_write
                    .lock()
                    .expect("not poisoned")
                    .extend(leads);
            },
        );
        assert_eq!(
            *requeued.lock().expect("not poisoned"),
            vec![lead(7)],
            "the clear waits for the device; the link runs again on reconnect"
        );
    }

    #[test]
    fn current_capture_wins_without_consulting_the_registry_again() {
        let looked_up = Cell::new(false);
        let selected = choose_authoritative(
            Some("capture"),
            |_| true,
            || {
                looked_up.set(true);
                Some("registry")
            },
        );

        assert_eq!(selected, Some("capture"));
        assert!(!looked_up.get());
    }

    #[test]
    fn stale_capture_falls_through_to_the_registry_winner() {
        let selected = choose_authoritative(Some("stale"), |_| false, || Some("registry-current"));

        assert_eq!(selected, Some("registry-current"));
    }

    #[test]
    fn registry_miss_has_no_route_open_fallback() {
        let selected = choose_authoritative(Some("stale"), |_| false, || None);

        assert_eq!(selected, None);
    }

    fn unresolvable_route() -> DeviceRoute {
        // A route no capture/registry in this test ever publishes — every
        // resolve attempt against it takes the registry-miss path.
        DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc52b,
        }
    }

    /// A route that can't be resolved has no channel to hand `f`, so running the
    /// caller's write would be a bug, not a no-op.
    #[tokio::test]
    async fn run_on_a_registry_miss_returns_device_not_found_without_calling_f() {
        let capture: CaptureChannelSlot = std::sync::Arc::new(RwLock::new(None));
        let registry = ChannelRegistry::default();
        let receiver_access = ReceiverAccess::default();
        let (_device_io_signal, device_io) = device_io_channel();
        let route = unresolvable_route();
        let called = std::sync::Arc::new(AtomicBool::new(false));
        let called_for_closure = std::sync::Arc::clone(&called);

        let result = device_op(&capture, &registry, &receiver_access, &device_io, &route)
            .run(HidppOperation::WriteDpi, move |_shared| {
                called_for_closure.store(true, Ordering::SeqCst);
                async move { Ok::<(), WriteError>(()) }
            })
            .await;

        assert!(matches!(result, Err(WriteError::DeviceNotFound)));
        assert!(
            !called.load(Ordering::SeqCst),
            "f must not run when the route can't be resolved"
        );
    }

    #[tokio::test]
    async fn run_while_device_io_is_suspended_does_not_wait_for_a_receiver_or_call_f() {
        let capture: CaptureChannelSlot = std::sync::Arc::new(RwLock::new(None));
        let registry = ChannelRegistry::default();
        let receiver_access = ReceiverAccess::default();
        let (device_io_signal, device_io) = device_io_channel();
        let route = unresolvable_route();
        let called = std::sync::Arc::new(AtomicBool::new(false));
        let called_for_closure = std::sync::Arc::clone(&called);
        let _exclusive = receiver_access
            .acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing)
            .await;
        assert!(device_io_signal.suspend());

        let result = tokio::time::timeout(
            Duration::from_millis(10),
            device_op(&capture, &registry, &receiver_access, &device_io, &route).run(
                HidppOperation::WriteDpi,
                move |_shared| {
                    called_for_closure.store(true, Ordering::SeqCst);
                    async move { Ok::<(), WriteError>(()) }
                },
            ),
        )
        .await
        .expect("a suspended operation must fail before waiting for receiver access");

        assert!(matches!(result, Err(WriteError::DeviceNotFound)));
        assert!(
            !called.load(Ordering::SeqCst),
            "the write closure must not run while host device I/O is suspended",
        );
    }

    /// `Some(false)` is a configured inversion, not an absent one.
    #[test]
    fn a_wheel_mode_change_sets_exactly_what_is_configured() {
        let low = ScrollResolution::Low;

        assert_eq!(WheelModeChange::new(None, None), None);
        assert_eq!(
            WheelModeChange::new(Some(low), None),
            Some(WheelModeChange::Resolution(low))
        );
        assert_eq!(
            WheelModeChange::new(None, Some(false)),
            Some(WheelModeChange::Inversion(false))
        );
        assert_eq!(
            WheelModeChange::new(Some(low), Some(true)),
            Some(WheelModeChange::ResolutionAndInversion {
                resolution: low,
                inverted: true,
            })
        );
    }

    #[tokio::test]
    async fn detach_on_a_registry_miss_never_calls_f() {
        let capture: CaptureChannelSlot = std::sync::Arc::new(RwLock::new(None));
        let registry = ChannelRegistry::default();
        let receiver_access = ReceiverAccess::default();
        let (_device_io_signal, device_io) = device_io_channel();
        let route = unresolvable_route();
        let called = std::sync::Arc::new(AtomicBool::new(false));
        let called_for_closure = std::sync::Arc::clone(&called);

        device_op(&capture, &registry, &receiver_access, &device_io, &route).detach(
            "test write",
            move |_shared| {
                called_for_closure.store(true, Ordering::SeqCst);
                async move { Ok::<(), WriteError>(()) }
            },
        );

        assert!(
            !called.load(Ordering::SeqCst),
            "f must not run when the route can't be resolved"
        );
    }

    /// A ticket that never writes would still make a pick already waiting for its
    /// turn read the mouse instead of writing the user's rate.
    #[tokio::test]
    async fn a_reapply_that_cannot_resolve_leaves_a_waiting_pick_its_turn() {
        let capture: CaptureChannelSlot = std::sync::Arc::new(RwLock::new(None));
        let registry = ChannelRegistry::default();
        let receiver_access = ReceiverAccess::default();
        let (_device_io_signal, device_io) = device_io_channel();
        let route = unresolvable_route();
        let rates = WriteOrder::default();
        let pick = rates.request(&route);

        reapply_mouse_volatile_in_background(
            &device_op(&capture, &registry, &receiver_access, &device_io, &route),
            VolatileMouseSettings {
                report_rate: Some(ReportRate::new(1000)),
                ..VolatileMouseSettings::default()
            },
            &rates,
            &WriteOrder::default(),
            &no_capture_plans(),
        );

        assert!(
            pick.write_or(
                std::future::ready(()),
                || async { true },
                || async { false }
            )
            .await,
            "the pick is still the newest report-rate write"
        );
    }

    #[tokio::test]
    async fn an_in_order_write_that_cannot_resolve_passes_its_turn_on() {
        let capture: CaptureChannelSlot = std::sync::Arc::new(RwLock::new(None));
        let registry = ChannelRegistry::default();
        let receiver_access = ReceiverAccess::default();
        let (_device_io_signal, device_io) = device_io_channel();
        let route = unresolvable_route();
        let backlight = WriteOrder::default();
        let first = backlight.request(&route);
        let next = backlight.request(&route);
        let failed = device_op(&capture, &registry, &receiver_access, &device_io, &route)
            .run_in_order(HidppOperation::WriteBacklight, first, |_| async {
                Ok::<_, WriteError>(())
            })
            .await;
        assert!(matches!(failed, Err(WriteError::DeviceNotFound)));
        let ran =
            tokio::time::timeout(Duration::from_secs(1), next.in_order(|| async { true })).await;
        assert_eq!(ran.ok(), Some(true), "the next change gets its turn");
    }

    /// A pairing session queued meanwhile must still get the receiver.
    #[tokio::test]
    async fn an_ordered_background_write_waits_for_its_turn_before_the_lease() {
        let capture: CaptureChannelSlot = std::sync::Arc::new(RwLock::new(None));
        let registry = ChannelRegistry::default();
        let receiver_access = ReceiverAccess::default();
        let (_device_io_signal, device_io) = device_io_channel();
        let route = unresolvable_route();
        let cookies = WriteOrder::default();
        let earlier = cookies.request(&route);
        let later = cookies.request(&route);
        let op = device_op(&capture, &registry, &receiver_access, &device_io, &route);
        let waiting = tokio::spawn(leased_after_turn(op, Some(later), |_| async { "written" }));
        tokio::time::sleep(Duration::from_millis(20)).await;
        let pairing = tokio::time::timeout(
            Duration::from_secs(1),
            receiver_access
                .acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing),
        )
        .await
        .expect("pairing is not blocked by a write that waits for its turn");
        drop(pairing);
        drop(earlier);
        let ran = tokio::time::timeout(Duration::from_secs(1), waiting)
            .await
            .expect("the waiting write runs after the earlier one")
            .expect("the waiting write did not panic");
        assert_eq!(ran, Some("written"));
    }

    #[tokio::test]
    async fn a_policy_retired_while_waiting_for_transport_never_writes() {
        let route = unresolvable_route();
        let policies = WriteOrder::<Option<DisableKeysMask>>::default();
        policies.sync_policy(&route, Some(DisableKeysMask::default()));
        let (_, ticket) = policies.policy(&route).expect("configured intent");
        let transport = TransportTurns::default().turn_for(&route);
        let held = transport.lock().await;
        let mut queued = std::pin::pin!(within_turn(
            &ticket,
            &transport,
            || async { panic!("a retired intent must not resolve a channel or write") },
            || async { "superseded" },
        ));
        assert!(futures_lite::future::poll_once(&mut queued).await.is_none());
        // Opt-out and physical route replacement both retire the old intent.
        policies.retire(&route);
        drop(held);
        assert_eq!(queued.await.expect("no I/O timeout"), "superseded");
    }

    /// A reconnect write to a mouse that stopped answering holds the turn until its
    /// deadline.
    #[tokio::test(start_paused = true)]
    async fn a_write_queued_behind_a_stalled_one_keeps_its_whole_deadline() {
        let rates = WriteOrder::default();
        let route = unresolvable_route();
        let stalled = rates.request(&route);
        let (started, has_started) = tokio::sync::oneshot::channel();
        let transport = TransportTurns::default().turn_for(&route);
        let stalled_transport = Arc::clone(&transport);
        let reapply = tokio::spawn(async move {
            within_turn(
                &stalled,
                &stalled_transport,
                || async move {
                    let _ = started.send(());
                    std::future::pending::<()>().await;
                },
                || async {},
            )
            .await
        });
        has_started.await.expect("the stalled write holds the turn");

        let pick = rates.request(&route);
        let picked = within_turn(
            &pick,
            &transport,
            || async {
                tokio::time::sleep(WRITE_TIMEOUT / 2).await;
                2000
            },
            || async { 0 },
        )
        .await;

        assert_eq!(picked.ok(), Some(2000));
        assert!(
            reapply.await.expect("reapply joins").is_err(),
            "the stalled write gave up at its own deadline"
        );
    }

    /// A reply-confirmed SmartShift or DPI write checks the device's echo inside
    /// the same response budget as the request. Slots on one receiver share a
    /// writer, so a confirmed write queued behind the other slot must not spend
    /// that budget while it waits.
    #[tokio::test(start_paused = true)]
    async fn queued_reply_confirmed_write_keeps_its_whole_response_budget() {
        let turns = TransportTurns::default();
        let blocking = turns.turn_for(&DeviceRoute::Bolt {
            receiver_uid: "receiver".into(),
            slot: 1,
        });
        let held = blocking.lock().await;

        let started = Arc::new(AtomicBool::new(false));
        let write_started = Arc::clone(&started);
        let queued_turns = turns.clone();
        let queued = tokio::spawn(async move {
            let turn = queued_turns.turn_for(&DeviceRoute::Bolt {
                receiver_uid: "receiver".into(),
                slot: 2,
            });
            after_transport_turn(&turn, async move {
                tokio::time::timeout(WRITE_TIMEOUT, async move {
                    write_started.store(true, Ordering::SeqCst);
                    tokio::time::sleep(
                        WRITE_TIMEOUT
                            .checked_sub(Duration::from_millis(1))
                            .expect("response budget is longer than one millisecond"),
                    )
                    .await;
                    Ok::<(), WriteError>(())
                })
                .await
            })
            .await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(WRITE_TIMEOUT + Duration::from_millis(1)).await;
        assert!(
            !queued.is_finished(),
            "queue time must not consume the reply-confirmed response budget"
        );
        assert!(
            !started.load(Ordering::SeqCst),
            "the write and its echo check wait until the transport is free"
        );

        let direct = after_transport_turn(
            &turns.turn_for(&DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb034,
            }),
            async { true },
        )
        .await;
        assert!(
            direct,
            "a different transport is not queued behind the receiver"
        );

        drop(held);
        for _ in 0..8 {
            if started.load(Ordering::SeqCst) {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            started.load(Ordering::SeqCst),
            "the confirmed write starts once its transport turn is held"
        );
        tokio::time::advance(
            WRITE_TIMEOUT
                .checked_sub(Duration::from_millis(1))
                .expect("response budget is longer than one millisecond"),
        )
        .await;

        queued
            .await
            .expect("confirmed write must not panic")
            .expect("queue wait must not spend the response budget")
            .expect("the echo check still fits in the budget that started after the queue");
    }

    /// Inventory reopens a node only after every other owner drops it, and the
    /// write has to use the channel published once the turn is actually held.
    #[tokio::test]
    async fn queued_background_write_resolves_the_channel_after_the_turn() {
        let published = publish_direct_mouse().await;
        let turns = TransportTurns::default();
        let access = DeviceAccess {
            channel: std::sync::Arc::new(RwLock::new(None)),
            registry: published.registry.clone(),
            receiver_access: ReceiverAccess::default(),
            device_io: published.device_io.clone(),
            transport_turns: turns.clone(),
        };
        let turn = turns.turn_for(&published.route);
        let held = turn.lock().await;
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        access.op(&published.route).spawn_write(
            "queued write",
            move |shared| {
                let _ = seen_tx.send(shared.downgrade());
                async move { Ok::<(), WriteError>(()) }
            },
            |_| {},
        );

        published.retire_original().await;
        assert!(
            published.retired.upgrade().is_none(),
            "a queued worker must not keep the retired connection alive"
        );
        assert!(
            published.registry.lookup(&published.route).is_none(),
            "inventory drops the retired publication before the replacement opens"
        );

        published.publish_replacement().await;
        let replacement = published
            .registry
            .lookup(&published.route)
            .expect("the replacement connection is current")
            .downgrade();
        assert!(
            published.retired.upgrade().is_none(),
            "opening the replacement must not resurrect the retired connection"
        );

        drop(held);
        let seen = tokio::time::timeout(Duration::from_secs(2), seen_rx)
            .await
            .expect("the queued write must run once the turn is free")
            .expect("the write records the channel it resolved");
        assert!(
            seen == replacement,
            "the write must use the channel resolved after the turn"
        );
        assert!(
            published.retired.upgrade().is_none(),
            "the finished write must not have revived the retired connection"
        );
    }

    /// A reload queued behind another slot must not pin a node inventory is trying
    /// to reopen.
    #[tokio::test]
    async fn queued_volatile_reapply_drops_the_connection_it_checked() {
        let published = publish_direct_mouse().await;
        let turns = TransportTurns::default();
        let receiver_access = ReceiverAccess::default();
        let access = DeviceAccess {
            channel: std::sync::Arc::new(RwLock::new(None)),
            registry: published.registry.clone(),
            receiver_access: receiver_access.clone(),
            device_io: published.device_io.clone(),
            transport_turns: turns.clone(),
        };
        let turn = turns.turn_for(&published.route);
        let held = turn.lock().await;
        reapply_mouse_volatile_in_background(
            &access.op(&published.route),
            VolatileMouseSettings {
                dpi: Some(Dpi::new(800)),
                ..VolatileMouseSettings::default()
            },
            &WriteOrder::default(),
            &WriteOrder::default(),
            &no_capture_plans(),
        );
        wait_for_worker_lease(&receiver_access, &published.route, true).await;

        published.retire_original().await;
        assert!(
            published.retired.upgrade().is_none(),
            "reapply must not pin the retired connection while it waits for the transport"
        );

        drop(held);
        wait_for_worker_lease(&receiver_access, &published.route, false).await;
        assert!(published.retired.upgrade().is_none());
    }

    fn no_capture_plans() -> SharedCapturePlans {
        tokio::sync::watch::channel(Arc::default()).1
    }

    fn wheel_publication(route: &DeviceRoute, divert: bool) -> Arc<CapturePublication> {
        let mut plan = crate::capture_plan::plan_for_device(
            &openlogi_core::config::Config::default(),
            crate::capture_plan::PlanDevice {
                physical_key: openlogi_core::device_order::PhysicalDeviceKey::parse(
                    "unit:00000001",
                )
                .expect("fixture is a physical key"),
                config_key: "mouse",
                route: route.clone(),
                layout: None,
            },
            None,
            0,
            true,
        );
        plan.target.spec.divert_main_wheel =
            divert.then(openlogi_hid::session::gesture::MainWheelDivert::default);
        Arc::new(CapturePublication::from_plans(vec![plan]))
    }

    #[derive(Debug, Clone, Copy)]
    enum WheelWritePath {
        Reload,
        Reapply,
    }

    async fn reports_from_a_queued_wheel_write(
        path: WheelWritePath,
        divert_while_queued: bool,
    ) -> usize {
        let published = publish_direct_mouse().await;
        let turns = TransportTurns::default();
        let receiver_access = ReceiverAccess::default();
        let access = DeviceAccess {
            channel: std::sync::Arc::new(RwLock::new(None)),
            registry: published.registry.clone(),
            receiver_access: receiver_access.clone(),
            device_io: published.device_io.clone(),
            transport_turns: turns.clone(),
        };
        let (publish, plans) =
            tokio::sync::watch::channel(wheel_publication(&published.route, false));
        let turn = turns.turn_for(&published.route);
        let held = turn.lock().await;
        let change = WheelModeChange::Resolution(ScrollResolution::Low);
        let wheel_order = WriteOrder::default();
        match path {
            WheelWritePath::Reload => {
                write_scroll_wheel_mode_in_background(
                    access.op(&published.route),
                    wheel_order.request(&published.route),
                    change,
                    plans.clone(),
                );
            }
            WheelWritePath::Reapply => reapply_mouse_volatile_in_background(
                &access.op(&published.route),
                VolatileMouseSettings {
                    wheel: Some(change),
                    ..VolatileMouseSettings::default()
                },
                &WriteOrder::default(),
                &wheel_order,
                &plans,
            ),
        }
        wait_for_worker_lease(&receiver_access, &published.route, true).await;
        publish.send_replace(wheel_publication(&published.route, divert_while_queued));
        let written = || {
            published
                .backend
                .channel_completion(ORIGINAL_CHANNEL)
                .expect("known channel")
                .written_reports
                .len()
        };
        let before = written();
        drop(held);
        wait_for_worker_lease(&receiver_access, &published.route, false).await;
        written() - before
    }

    /// Writing a native mode would select native reporting under the session.
    #[tokio::test]
    async fn a_queued_wheel_write_stands_down_once_capture_owns_the_wheel() {
        for path in [WheelWritePath::Reload, WheelWritePath::Reapply] {
            assert_eq!(
                reports_from_a_queued_wheel_write(path, true).await,
                0,
                "{path:?}: the diverted wheel is left to its session"
            );
            assert!(
                reports_from_a_queued_wheel_write(path, false).await > 0,
                "{path:?}: a native wheel still gets the configured mode"
            );
        }
    }

    /// A reconnect reapply's wheel write held behind the transport turn while
    /// a receiver-vote push queues a newer wheel mode for the same mouse is
    /// superseded: the mouse gets the newer write alone, never the older one
    /// landing after it.
    #[tokio::test]
    async fn wheel_vote_writes_keep_request_order() {
        let one_write = reports_from_a_queued_wheel_write(WheelWritePath::Reload, false).await;
        assert!(one_write > 0, "a lone wheel write reaches the mouse");

        let published = publish_direct_mouse().await;
        let turns = TransportTurns::default();
        let receiver_access = ReceiverAccess::default();
        let access = DeviceAccess {
            channel: std::sync::Arc::new(RwLock::new(None)),
            registry: published.registry.clone(),
            receiver_access: receiver_access.clone(),
            device_io: published.device_io.clone(),
            transport_turns: turns.clone(),
        };
        let plans = no_capture_plans();
        let wheel_order = WriteOrder::default();
        let change = WheelModeChange::Resolution(ScrollResolution::Low);
        let turn = turns.turn_for(&published.route);
        let held = turn.lock().await;
        reapply_mouse_volatile_in_background(
            &access.op(&published.route),
            VolatileMouseSettings {
                wheel: Some(change),
                ..VolatileMouseSettings::default()
            },
            &WriteOrder::default(),
            &wheel_order,
            &plans,
        );
        wait_for_worker_lease(&receiver_access, &published.route, true).await;
        write_scroll_wheel_mode_in_background(
            access.op(&published.route),
            wheel_order.request(&published.route),
            change,
            plans.clone(),
        );
        let written = || {
            published
                .backend
                .channel_completion(ORIGINAL_CHANNEL)
                .expect("known channel")
                .written_reports
                .len()
        };
        let before = written();
        drop(held);
        // Both writes are numbered and queued; whichever runs first lands at
        // once. A second would follow within the settle time: the reapply's
        // write waits out its one-second reply timeout on this replay mouse
        // before it retries.
        tokio::time::timeout(Duration::from_secs(2), async {
            while written() - before < one_write {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("a queued wheel write reaches the mouse");
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            written() - before,
            one_write,
            "only the newer wheel write reaches the mouse"
        );
    }

    #[tokio::test]
    async fn wheel_reapply_verifies_an_applied_write_whose_reply_was_lost() {
        use std::sync::atomic::{AtomicU8, Ordering};

        let registry = ChannelRegistry::default();
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb035,
        };
        let mode = AtomicU8::new(0);
        let (shared, handle) = openlogi_device::test_support::publish_scripted_channel(
            &registry,
            "wheel-ack-loss",
            route,
            move |r| {
                let data = match (r[2], r[3] >> 4) {
                    (0, 1) => [4, 0, 0],
                    (0, 0) if r[4..6] == [0x21, 0x21] => [7, 0, 0],
                    (7, 0) => [8, 0b1100, 24],
                    (7, 1) => [mode.load(Ordering::SeqCst), 0, 0],
                    (7, 2) => {
                        mode.store(r[4], Ordering::SeqCst);
                        return None;
                    }
                    _ => return None,
                };
                let mut reply = r[..4].to_vec();
                reply.extend(data);
                Some(reply)
            },
        )
        .await;
        let (_io, gate) = openlogi_hid::device_io_channel();
        let access = DeviceAccess {
            channel: Arc::new(RwLock::new(None)),
            registry,
            receiver_access: ReceiverAccess::default(),
            device_io: gate,
            transport_turns: TransportTurns::default(),
        };
        let result = tokio::time::timeout(
            WRITE_TIMEOUT,
            reapply_native_wheel(
                WheelModeChange::Inversion(true),
                shared,
                &no_capture_plans(),
                &access,
            ),
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(result, NativeWheelWrite::Written);
        assert_eq!(
            handle
                .written_reports()
                .iter()
                .filter(|report| report[2] == 7 && report[3] >> 4 == 2)
                .count(),
            1
        );
    }

    struct PublishedMouse {
        backend: std::sync::Arc<openlogi_hid::replay::ReplayBackend>,
        registry: ChannelRegistry,
        device_io: DeviceIoGate,
        route: DeviceRoute,
        original: openlogi_hid::NodeId,
        replacement_node: openlogi_hid::NodeId,
        retired: openlogi_hid::WeakSharedChannel,
    }

    impl PublishedMouse {
        async fn retire_original(&self) {
            self.backend
                .set_node_presence(&self.original, openlogi_hid::replay::NodePresence::Absent)
                .expect("known node");
            self.backend
                .set_channel_connection(
                    ORIGINAL_CHANNEL,
                    openlogi_hid::replay::ChannelConnection::Disconnected,
                )
                .expect("known channel");
            self.enumerate().await;
        }

        async fn publish_replacement(&self) {
            self.backend
                .set_node_presence(
                    &self.replacement_node,
                    openlogi_hid::replay::NodePresence::Present,
                )
                .expect("known node");
            self.enumerate().await;
        }

        async fn enumerate(&self) {
            openlogi_hid::Enumerator::with_backend(self.backend.clone())
                .with_registry(self.registry.clone())
                .enumerate()
                .await
                .expect("replay enumeration");
        }
    }

    const ORIGINAL_CHANNEL: &str = "retired-mouse";
    const REPLACEMENT_CHANNEL: &str = "replacement-mouse";

    async fn publish_direct_mouse() -> PublishedMouse {
        use openlogi_fixture::{FIXTURE_SCHEMA_VERSION, HidCassette, ReportSupport};
        use openlogi_hid::replay::{
            ChannelConnection, NodePresence, OpenOutcome, RawWriterAvailability, ReplayBackend,
            ReplayChannel, ReplayNode, ReplayTopology,
        };
        use openlogi_hid::{NodeId, NodeInfo};

        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb35b,
        };
        let original = NodeId::from("retired-mouse-node".to_string());
        let replacement_node = NodeId::from("replacement-mouse-node".to_string());
        let node = |id: NodeId, presence: NodePresence, channel: &str| ReplayNode {
            info: NodeInfo {
                id,
                vendor_id: 0x046d,
                product_id: 0xb35b,
                usage_page: 0xff00,
                usage_id: 0x0002,
                name: "Replay Mouse".to_string(),
                manufacturer: Some("Logitech".to_string()),
                serial_number: None,
            },
            presence,
            open_outcome: OpenOutcome::Hidpp,
            channel: Some(channel.to_string()),
            raw_writer: RawWriterAvailability::Unavailable,
            receiver_slots: Vec::new(),
        };
        let cassette = |channel: &str| HidCassette {
            schema_version: FIXTURE_SCHEMA_VERSION,
            name: channel.to_string(),
            channel: channel.to_string(),
            report_support: ReportSupport::ShortAndLong,
            exchanges: direct_probe_exchanges(),
        };
        let backend = std::sync::Arc::new(
            ReplayBackend::new(
                ReplayTopology {
                    nodes: vec![
                        node(original.clone(), NodePresence::Present, ORIGINAL_CHANNEL),
                        node(
                            replacement_node.clone(),
                            NodePresence::Absent,
                            REPLACEMENT_CHANNEL,
                        ),
                    ],
                    channels: vec![
                        ReplayChannel {
                            id: ORIGINAL_CHANNEL.to_string(),
                            connection: ChannelConnection::Connected,
                            report_support: ReportSupport::ShortAndLong,
                        },
                        ReplayChannel {
                            id: REPLACEMENT_CHANNEL.to_string(),
                            connection: ChannelConnection::Connected,
                            report_support: ReportSupport::ShortAndLong,
                        },
                    ],
                },
                vec![cassette(ORIGINAL_CHANNEL), cassette(REPLACEMENT_CHANNEL)],
            )
            .expect("valid replay topology"),
        );
        let (_device_io_signal, device_io) = device_io_channel();
        let registry = ChannelRegistry::default();
        openlogi_hid::Enumerator::with_backend(backend.clone())
            .with_registry(registry.clone())
            .enumerate()
            .await
            .expect("the original mouse publishes");
        let retired = registry
            .lookup(&route)
            .expect("inventory publishes the original connection")
            .downgrade();
        PublishedMouse {
            backend,
            registry,
            device_io,
            route,
            original,
            replacement_node,
            retired,
        }
    }

    fn direct_probe_exchanges() -> Vec<openlogi_fixture::CassetteExchange> {
        use openlogi_fixture::{CassetteExchange, RequestMatch};

        let h20 = |request: Vec<u8>, response: Vec<u8>| CassetteExchange {
            request_match: RequestMatch::Hidpp20,
            request,
            response: Some(response),
            required: true,
        };
        let short = |device: u8, feature: u8, function: u8, payload: [u8; 3]| {
            vec![
                0x10, device, feature, function, payload[0], payload[1], payload[2],
            ]
        };
        vec![
            h20(
                short(0xff, 0x00, 0x10, [0, 0, 0]),
                short(0xff, 0x00, 0x10, [4, 0, 0]),
            ),
            h20(
                short(0xff, 0x00, 0x00, [0x00, 0x01, 0]),
                short(0xff, 0x00, 0x00, [0x01, 0, 0]),
            ),
            h20(
                short(0xff, 0x01, 0x00, [0, 0, 0]),
                short(0xff, 0x01, 0x00, [2, 0, 0]),
            ),
            h20(
                short(0xff, 0x01, 0x10, [1, 0, 0]),
                short(0xff, 0x01, 0x10, [0x00, 0x01, 0]),
            ),
            h20(
                short(0xff, 0x01, 0x10, [2, 0, 0]),
                short(0xff, 0x01, 0x10, [0x22, 0x01, 0]),
            ),
        ]
    }

    async fn wait_for_worker_lease(access: &ReceiverAccess, route: &DeviceRoute, held: bool) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while access.is_shared(route) != held {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the background write leases the receiver and finishes in time");
    }

    /// Uses a paused clock so the test doesn't spend `WRITE_TIMEOUT` (5s) of real
    /// wall-clock time.
    #[tokio::test(start_paused = true)]
    async fn timed_maps_an_elapsed_deadline_to_request_timed_out() {
        let handle = tokio::spawn(timed(
            HidppOperation::WriteDpi,
            std::future::pending::<Result<(), WriteError>>(),
        ));
        // Let the spawned task run up to its first await point so the
        // underlying sleep is armed before we fast-forward the clock past it.
        tokio::task::yield_now().await;
        tokio::time::advance(WRITE_TIMEOUT + Duration::from_millis(1)).await;

        let result = handle.await.expect("timed task must not panic");

        assert!(matches!(
            result,
            Err(WriteError::RequestTimedOut {
                operation: HidppOperation::WriteDpi
            })
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_led_reply_gives_up_before_the_speed_write_times_out() {
        let outcome = tokio::time::timeout(WRITE_TIMEOUT, async {
            let started = tokio::time::Instant::now();
            // The speed write used most of the turn before the LED write.
            tokio::time::sleep(Duration::from_secs(3)).await;
            let led = within_led_budget(started, std::future::pending::<()>()).await;
            (led, started.elapsed())
        })
        .await;

        let (led, elapsed) = outcome.expect("the speed result outlives a lost LED reply");
        assert_eq!(led, None);
        assert!(elapsed < WRITE_TIMEOUT, "gave up after {elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_led_write_that_answers_in_time_keeps_its_result() {
        let started = tokio::time::Instant::now();

        assert_eq!(within_led_budget(started, async { 7 }).await, Some(7));
    }

    #[tokio::test]
    async fn background_writes_reuse_one_worker_thread_and_run_concurrently() {
        let (first_started_tx, first_started_rx) = tokio::sync::oneshot::channel();
        let (release_first_tx, release_first_rx) = tokio::sync::oneshot::channel::<()>();
        let (first_id_tx, first_id_rx) = tokio::sync::oneshot::channel();
        let (second_id_tx, second_id_rx) = tokio::sync::oneshot::channel();

        assert!(submit_background_write("test first", move || {
            tokio::task::spawn_local(async move {
                let id = (
                    std::thread::current().id(),
                    std::thread::current().name().map(str::to_owned),
                );
                let _ = first_started_tx.send(());
                let _ = release_first_rx.await;
                let _ = first_id_tx.send(id);
            });
        }));

        tokio::time::timeout(Duration::from_secs(2), first_started_rx)
            .await
            .expect("first task should start promptly")
            .expect("first task should signal start");

        // While the first task is awaiting on the shared LocalSet, a second
        // write must still start and complete on the exact same worker thread.
        assert!(submit_background_write("test second", move || {
            tokio::task::spawn_local(async move {
                let _ = second_id_tx.send((
                    std::thread::current().id(),
                    std::thread::current().name().map(str::to_owned),
                ));
            });
        }));

        let second = tokio::time::timeout(Duration::from_secs(2), second_id_rx)
            .await
            .expect("second task should not block behind the first")
            .expect("second task should report its thread");
        let _ = release_first_tx.send(());
        let first = tokio::time::timeout(Duration::from_secs(2), first_id_rx)
            .await
            .expect("first task should finish once released")
            .expect("first task should report its thread");

        assert_eq!(
            first.0, second.0,
            "both writes must share one worker thread"
        );
        assert_eq!(first.1.as_deref(), Some("openlogi-hw-write"));
        assert_eq!(second.1.as_deref(), Some("openlogi-hw-write"));
    }
}
