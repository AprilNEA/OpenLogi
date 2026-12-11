//! The agent connection as the loop sees it: one typestate, each phase owning
//! the facts that are true only in that phase.
//!
//! While up, [`LiveConnection`] owns the [`Observer`], its monotonic connection
//! generation, and the `JoinSet` of in-flight RPCs started on that connection —
//! so dropping it cancels the observer and aborts every orphaned job, and
//! [`ConnectionOwner::accept_reply`] discards any reply whose generation is no
//! longer current before it can publish to the GUI or tear down a replacement
//! link. [`Down`] owns the outage clock and what the GUI has already been told
//! about it, so a fresh outage starts with a clean slate by construction rather
//! than by resetting flags at every reconnect site.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use openlogi_ipc::client::{ConnectError, Observer, ProtocolSkew};
use openlogi_ipc::{AgentClient, AgentSnapshot, Observation};
use tarpc::client::RpcError;
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, warn};

use super::request::{Command, PendingDelivery, UpdateSender};
use super::{Effects, GuiUpdate};

/// How long the client may go without a usable connection before the GUI is
/// told the agent is genuinely unreachable rather than still starting (agent
/// start plus a worst-case first enumeration is ~6 s).
const UNREACHABLE_AFTER: Duration = Duration::from_secs(15);

/// What woke the loop from an active [`LiveConnection`].
pub(super) enum ConnectionEvent {
    /// The observe call answered, or its connection dropped. The snapshot is
    /// boxed so the other wakes do not carry its size.
    Observed(Result<Option<Box<AgentSnapshot>>, RpcError>),
    /// A concurrently spawned device command finished.
    CommandFinished(Result<CommandCompletion, tokio::task::JoinError>),
}

/// Keep the write's completion sender alive until the loop accepts its reply
/// or retires the link, so a failed RPC cannot start the next write on it.
pub(super) type CommandCompletion = (u64, PendingDelivery, Option<oneshot::Sender<()>>);

/// Whether a completed in-flight reply belonged to the current connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReplyVerdict {
    /// Accepted and delivered while the connection remained up.
    Delivered,
    /// Accepted, delivered as unavailable, and retired the active connection.
    DeliveredAndLostLink,
    /// Originated from a retired connection generation; discarded without
    /// publishing or modifying the current connection state.
    DiscardedStale,
}

/// A live, version-matched connection owning its observer, monotonic
/// generation, and concurrent in-flight jobs. Dropping this retires every
/// in-flight task started on that connection.
pub(super) struct LiveConnection {
    generation: u64,
    observer: Observer<Observation>,
    in_flight: tokio::task::JoinSet<CommandCompletion>,
    write_tails: BTreeMap<String, oneshot::Receiver<()>>,
}

/// The connection to the agent, or the outage in its place.
pub(super) enum ConnectionState {
    Down(Down),
    /// A declared, version-matched connection with its observe call and
    /// concurrent in-flight requests bound to one generation.
    Up(LiveConnection),
}

/// Single transition authority over [`ConnectionState`]: allocates generations,
/// retires old in-flight jobs on disconnect, and gates reply publication on the
/// active generation.
pub(super) struct ConnectionOwner {
    state: ConnectionState,
    next_generation: u64,
}

/// Why there is no connection. The two differ in who else might act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outage {
    /// No connection has ever existed — down since process start — or the
    /// user asked to try again. Nobody else is coming, so the spawn reflex
    /// fires at once.
    Cold,
    /// An established connection dropped. Launchd's respawn, the agent's
    /// self-exec, and the tray-Quit deep link all announce themselves within
    /// [`super::reflex::SPAWN_AFTER_LOSS`], so the reflex waits them out.
    Lost,
}

/// A stretch without a usable connection.
pub(super) struct Down {
    pub(super) since: Instant,
    pub(super) outage: Outage,
    /// The last attempt found a live agent *newer* than this GUI. Spawning
    /// cannot help — kickstart is a no-op on a running service and a fresh copy
    /// exits as a duplicate — only a GUI relaunch does.
    pub(super) agent_is_newer: bool,
    /// The last notice the GUI got about this outage. Each goes out when it
    /// becomes true and again only after the other has superseded it, so the
    /// window always shows the current reason and never a stale one.
    told: Option<Notice>,
}

/// What the GUI can be told about an outage; see [`GuiUpdate::Reconnecting`],
/// [`GuiUpdate::Unreachable`] and [`GuiUpdate::OutdatedGui`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Notice {
    Reconnecting,
    Unreachable,
    Outdated,
}

impl Down {
    pub(super) fn new(outage: Outage, since: Instant) -> Self {
        Self {
            since,
            outage,
            agent_is_newer: false,
            told: None,
        }
    }

    /// Fold a failed connect attempt in, and say what the GUI is owed for it.
    ///
    /// A newer agent is a fact about this process, told once; the retry that
    /// finds it every quarter second would otherwise spam both the log and the
    /// window.
    pub(super) fn connect_failed(&mut self, error: &ConnectError) -> Option<GuiUpdate> {
        match error {
            ConnectError::Skew(skew @ ProtocolSkew::AgentNewer { .. }) => {
                self.agent_is_newer = true;
                if self.told == Some(Notice::Outdated) {
                    debug!(%skew, "still the stale side");
                    return None;
                }
                warn!(%skew, "this GUI is the stale side — only a relaunch helps");
                self.told = Some(Notice::Outdated);
                Some(GuiUpdate::OutdatedGui)
            }
            error => {
                debug!(%error, "no usable agent");
                self.agent_is_newer = false;
                None
            }
        }
    }

    /// What the GUI is owed about this outage at `now`. A lost connection is
    /// announced at once, so the window stops presenting its last snapshot as
    /// live; the unreachable notice follows after [`UNREACHABLE_AFTER`].
    /// Before that the agent may simply be starting — and a newer agent is
    /// not unreachable at all, so the relaunch notice stands while it is live.
    pub(super) fn notice(&mut self, now: Instant) -> Option<GuiUpdate> {
        if self.agent_is_newer {
            return None;
        }
        if now.saturating_duration_since(self.since) >= UNREACHABLE_AFTER {
            if self.told == Some(Notice::Unreachable) {
                return None;
            }
            self.told = Some(Notice::Unreachable);
            return Some(GuiUpdate::Unreachable);
        }
        if self.outage == Outage::Lost && self.told.is_none() {
            self.told = Some(Notice::Reconnecting);
            return Some(GuiUpdate::Reconnecting);
        }
        None
    }
}

impl ConnectionOwner {
    /// Down since process start.
    pub(super) fn cold(now: Instant) -> Self {
        Self {
            state: ConnectionState::Down(Down::new(Outage::Cold, now)),
            next_generation: 1,
        }
    }

    /// Start a fresh cold outage when currently down (used on explicit user
    /// reconnect). A no-op while already up.
    pub(super) fn reset_cold(&mut self, now: Instant) {
        if self.is_down() {
            self.state = ConnectionState::Down(Down::new(Outage::Cold, now));
        }
    }

    pub(super) const fn state(&self) -> &ConnectionState {
        &self.state
    }

    /// Transition from up to down, cancelling the active observer, aborting
    /// every in-flight job owned by the retired generation, and settling each
    /// unanswered job as unavailable without publishing any stale success.
    /// A no-op while already down: the original outage keeps its start.
    pub(super) async fn lose(&mut self, now: Instant, updates: &UpdateSender) {
        if matches!(self.state, ConnectionState::Up(_)) {
            let previous = std::mem::replace(
                &mut self.state,
                ConnectionState::Down(Down::new(Outage::Lost, now)),
            );
            if let ConnectionState::Up(mut live) = previous {
                drop(live.observer);
                live.in_flight.abort_all();
                while let Some(finished) = live.in_flight.join_next().await {
                    if let Ok((_generation, delivery, _write_finished)) = finished {
                        delivery.settle_retired(updates);
                    }
                }
            }
        }
    }

    pub(super) const fn is_down(&self) -> bool {
        matches!(self.state, ConnectionState::Down(_))
    }

    /// The generation of the active connection, or `None` while down.
    pub(super) const fn active_generation(&self) -> Option<u64> {
        match &self.state {
            ConnectionState::Up(live) => Some(live.generation),
            ConnectionState::Down(_) => None,
        }
    }

    /// Discard an observation begun before a pairing command. Its buffered
    /// phase must not overwrite the command's completion or newly started flow.
    pub(super) fn refresh_state(&mut self) {
        if let ConnectionState::Up(live) = &mut self.state {
            live.observer = Observer::state(live.observer.client().clone());
        }
    }

    pub(super) fn down_mut(&mut self) -> Option<&mut Down> {
        match &mut self.state {
            ConnectionState::Down(down) => Some(down),
            ConnectionState::Up(_) => None,
        }
    }

    /// The live client, if any.
    pub(super) fn client(&self) -> Option<&AgentClient> {
        match &self.state {
            ConnectionState::Up(live) => Some(live.observer.client()),
            ConnectionState::Down(_) => None,
        }
    }

    fn connect_client(&mut self, client: AgentClient) {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        self.state = ConnectionState::Up(LiveConnection {
            generation,
            observer: Observer::state(client),
            in_flight: tokio::task::JoinSet::new(),
            write_tails: BTreeMap::new(),
        });
    }

    /// Ensure a connection, connecting on demand. `None` when the attempt
    /// failed — the GUI has then been told whatever that failure means for it.
    pub(super) async fn ensure(
        &mut self,
        effects: &mut impl Effects,
        updates: &mpsc::UnboundedSender<GuiUpdate>,
    ) -> Option<&AgentClient> {
        if let ConnectionState::Down(down) = &mut self.state {
            match effects.connect().await {
                Ok(client) => {
                    debug!("connected to agent IPC socket");
                    self.connect_client(client);
                }
                Err(error) => {
                    if let Some(notice) = down.connect_failed(&error) {
                        let _ = updates.send(notice);
                    }
                    return None;
                }
            }
        }
        self.client()
    }

    /// Spawn `cmd` against the active connection generation. Returns `Err(cmd)`
    /// when currently down so the caller can answer it as unavailable.
    pub(super) fn spawn_command(
        &mut self,
        cmd: Command,
        updates: &UpdateSender,
    ) -> Result<(), Command> {
        let ConnectionState::Up(live) = &mut self.state else {
            return Err(cmd);
        };
        let generation = live.generation;
        let client = live.observer.client().clone();
        // Link writes in dequeue order, before their tasks can be polled out of order.
        let (previous_write, write_finished) = if let Some(key) = cmd.device_write_key() {
            live.write_tails
                .retain(|_, tail| tail.try_recv() == Err(oneshot::error::TryRecvError::Empty));
            let (finished, tail) = oneshot::channel();
            let previous = live.write_tails.insert(key.to_owned(), tail);
            (previous, Some(finished))
        } else {
            (None, None)
        };
        // Build the request future eagerly so its cancellation guard is live
        // even if `lose` aborts this task before Tokio polls it once.
        let future = cmd.execute(client, updates.clone());
        live.in_flight.spawn(async move {
            if let Some(previous_write) = previous_write {
                let _ = previous_write.await;
            }
            (generation, future.await, write_finished)
        });
        Ok(())
    }

    /// Gate a finished in-flight command reply on the active connection
    /// generation before publishing to `updates` or retiring the connection.
    pub(super) async fn accept_reply(
        &mut self,
        generation: u64,
        delivery: PendingDelivery,
        updates: &UpdateSender,
        now: Instant,
    ) -> ReplyVerdict {
        if self.active_generation() != Some(generation) {
            return ReplyVerdict::DiscardedStale;
        }
        let lost = delivery.transport().is_err();
        delivery.deliver(updates);
        if lost {
            self.lose(now, updates).await;
            ReplyVerdict::DeliveredAndLostLink
        } else {
            ReplyVerdict::Delivered
        }
    }

    /// Wait for the next observed snapshot or completed in-flight command on the
    /// active connection. Pends forever while down, so its `select!` arm is
    /// inert until connected, and cancel-safe like [`Observer::next`] and
    /// [`tokio::task::JoinSet::join_next`].
    pub(super) async fn next_event(&mut self) -> ConnectionEvent {
        let ConnectionState::Up(live) = &mut self.state else {
            return std::future::pending().await;
        };
        tokio::select! {
            observed = live.observer.next() => {
                ConnectionEvent::Observed(
                    observed.map(|item| item.map(|observed| Box::new(observed.snapshot))),
                )
            }
            Some(finished) = live.in_flight.join_next(), if !live.in_flight.is_empty() => {
                ConnectionEvent::CommandFinished(finished)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use openlogi_core::config::{ConfigRevision, DeviceResetField};
    use openlogi_core::hid::{DeviceRoute, FnLockState, LightCommand, PointerSpeed, WriteError};
    use openlogi_ipc::testing::in_memory_agent;
    use openlogi_ipc::{AgentRequest, AgentResponse};

    use super::super::request::{ApplyDeviceDefaults, LinkLost, SetFnLock, SetLight};
    use super::*;
    use crate::state::DeviceKey;

    fn newer_agent() -> ConnectError {
        ConnectError::Skew(ProtocolSkew::AgentNewer { agent: u32::MAX })
    }

    fn socket_down() -> ConnectError {
        std::io::Error::from(std::io::ErrorKind::ConnectionRefused).into()
    }

    #[test]
    fn a_newer_agent_is_reported_once_per_outage() {
        let mut owner = ConnectionOwner::cold(Instant::now());
        let down = owner.down_mut().expect("cold is down");

        assert!(matches!(
            down.connect_failed(&newer_agent()),
            Some(GuiUpdate::OutdatedGui)
        ));
        assert!(down.agent_is_newer);
        assert!(
            down.connect_failed(&newer_agent()).is_none(),
            "the retry every quarter second must not repeat the notice"
        );

        // The newer agent going away (quit or replaced) clears the fact, so
        // the spawn reflex may act on the next failed attempt.
        assert!(down.connect_failed(&socket_down()).is_none());
        assert!(!down.agent_is_newer);
    }

    #[test]
    fn a_live_newer_agent_is_never_called_unreachable() {
        let t0 = Instant::now();
        let mut owner = ConnectionOwner::cold(t0);
        let down = owner.down_mut().expect("cold is down");
        let long_after = t0 + UNREACHABLE_AFTER + UNREACHABLE_AFTER;

        assert!(down.connect_failed(&newer_agent()).is_some());
        assert!(
            down.notice(long_after).is_none(),
            "the relaunch notice must not be overwritten while the newer agent is live"
        );

        // Once it is gone the outage is an ordinary one, and when it comes back
        // the relaunch notice is owed again: the window shows the current
        // reason, not the first one.
        assert!(down.connect_failed(&socket_down()).is_none());
        assert!(matches!(
            down.notice(long_after),
            Some(GuiUpdate::Unreachable)
        ));
        assert!(matches!(
            down.connect_failed(&newer_agent()),
            Some(GuiUpdate::OutdatedGui)
        ));
    }

    #[test]
    fn the_unreachable_notice_outwaits_a_normal_start_and_fires_once() {
        let t0 = Instant::now();
        let mut owner = ConnectionOwner::cold(t0);
        let down = owner.down_mut().expect("cold is down");

        assert!(
            down.notice(t0 + UNREACHABLE_AFTER.saturating_sub(Duration::from_secs(1)))
                .is_none()
        );
        assert!(matches!(
            down.notice(t0 + UNREACHABLE_AFTER),
            Some(GuiUpdate::Unreachable)
        ));
        assert!(
            down.notice(t0 + UNREACHABLE_AFTER + Duration::from_secs(1))
                .is_none()
        );
    }

    #[test]
    fn a_lost_connection_is_announced_at_once_and_unreachable_later() {
        let lost_at = Instant::now();
        let mut down = Down::new(Outage::Lost, lost_at);

        assert!(
            matches!(down.notice(lost_at), Some(GuiUpdate::Reconnecting)),
            "the window must stop presenting the last snapshot as live right away"
        );
        assert!(
            down.notice(lost_at + Duration::from_secs(1)).is_none(),
            "the loss is announced once, not on every reconnect attempt"
        );
        assert!(matches!(
            down.notice(lost_at + UNREACHABLE_AFTER),
            Some(GuiUpdate::Unreachable)
        ));
    }

    #[tokio::test]
    async fn losing_the_link_starts_one_fresh_outage() {
        let (update_tx, _updates) = mpsc::unbounded_channel();
        let client = in_memory_agent(|_| Box::pin(std::future::pending()), std::future::pending());
        let mut owner = ConnectionOwner::cold(Instant::now());
        owner.connect_client(client);
        let lost_at = Instant::now();

        owner.lose(lost_at, &update_tx).await;
        let ConnectionState::Down(down) = owner.state() else {
            panic!("a lost link is down");
        };
        assert_eq!(down.outage, Outage::Lost);
        assert_eq!(down.since, lost_at);

        owner
            .lose(lost_at + Duration::from_secs(5), &update_tx)
            .await;
        let ConnectionState::Down(down) = owner.state() else {
            panic!("still down");
        };
        assert_eq!(down.since, lost_at, "an outage keeps its original start");
    }

    const TEST_TIMEOUT: Duration = Duration::from_secs(5);

    async fn bounded<T>(label: &str, future: impl std::future::Future<Output = T>) -> T {
        tokio::time::timeout(TEST_TIMEOUT, future)
            .await
            .unwrap_or_else(|_| panic!("{label} timed out after {TEST_TIMEOUT:?}"))
    }

    fn fn_lock_delivery(
        transport: Result<(), LinkLost>,
        result: Result<FnLockState, WriteError>,
    ) -> PendingDelivery {
        PendingDelivery::for_test(transport, move |tx| {
            let _ = tx.send(GuiUpdate::FnLockWritten {
                key: DeviceKey::from("keyboard"),
                result,
            });
        })
    }

    fn pointer_speed_delivery(
        transport: Result<(), LinkLost>,
        result: Result<PointerSpeed, WriteError>,
    ) -> PendingDelivery {
        PendingDelivery::for_test(transport, move |tx| {
            let _ = tx.send(GuiUpdate::PointerSpeedWritten {
                key: DeviceKey::from("mouse"),
                result,
            });
        })
    }

    #[tokio::test]
    async fn losing_connection_aborts_in_flight_jobs_and_discards_stale_disconnect() {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let gate = Arc::new(tokio::sync::Notify::new());
        let agent_gate = Arc::clone(&gate);
        let first_client = in_memory_agent(
            move |request| {
                let gate = Arc::clone(&agent_gate);
                Box::pin(async move {
                    match request {
                        AgentRequest::SetFnLock { fn_lock, .. } => {
                            gate.notified().await;
                            Ok(AgentResponse::SetFnLock(Ok(FnLockState {
                                fn_lock,
                                default_fn_lock: None,
                            })))
                        }
                        _ => std::future::pending().await,
                    }
                })
            },
            std::future::pending(),
        );

        let t0 = Instant::now();
        let mut owner = ConnectionOwner::cold(t0);
        owner.connect_client(first_client);
        let gen1 = owner.active_generation().expect("gen 1 active");

        owner
            .spawn_command(
                SetFnLock {
                    route: DeviceRoute::Bolt {
                        receiver_uid: "rx".to_owned(),
                        slot: 1,
                    },
                    fn_lock: true,
                    key: DeviceKey::from("keyboard"),
                }
                .into(),
                &update_tx,
            )
            .ok()
            .expect("up connection accepts commands");
        let (reply, reset_result) = oneshot::channel();
        owner
            .spawn_command(
                ApplyDeviceDefaults {
                    key: "keyboard".into(),
                    revision: ConfigRevision::default(),
                    fields: vec![DeviceResetField::FnLock],
                    reply,
                }
                .into(),
                &update_tx,
            )
            .ok()
            .expect("up connection accepts the waiting reset");
        tokio::task::yield_now().await;

        let lost_at = t0 + Duration::from_secs(1);
        bounded(
            "lose with blocked SetFnLock",
            owner.lose(lost_at, &update_tx),
        )
        .await;
        assert!(
            matches!(
                updates.try_recv(),
                Ok(GuiUpdate::FnLockWritten {
                    result: Err(WriteError::AgentUnavailable),
                    ..
                })
            ),
            "retiring a connection must settle its in-flight job as unavailable"
        );
        assert_eq!(
            reset_result.await.unwrap(),
            None,
            "retiring a connection must also settle a reset waiting behind the write"
        );
        gate.notify_waiters();
        tokio::task::yield_now().await;
        assert!(
            updates.try_recv().is_err(),
            "aborted in-flight job must not publish a late success after disconnect"
        );

        let stale_disconnect =
            pointer_speed_delivery(Err(LinkLost), Err(WriteError::AgentUnavailable));
        assert_eq!(
            owner
                .accept_reply(
                    gen1,
                    stale_disconnect,
                    &update_tx,
                    lost_at + Duration::from_secs(3),
                )
                .await,
            ReplyVerdict::DiscardedStale
        );
        assert!(updates.try_recv().is_err());
        let ConnectionState::Down(down) = owner.state() else {
            panic!("owner remains down");
        };
        assert_eq!(down.since, lost_at);
    }

    #[tokio::test]
    async fn losing_connection_settles_queued_success_as_unavailable() {
        bounded("losing_connection_settles_queued_success_as_unavailable", async {
            let (update_tx, mut updates) = mpsc::unbounded_channel();
            let completed = Arc::new(tokio::sync::Notify::new());
            let server_done = Arc::clone(&completed);
            let client = in_memory_agent(
                move |request| {
                    let server_done = Arc::clone(&server_done);
                    Box::pin(async move {
                        match request {
                            AgentRequest::SetLight { .. } => {
                                server_done.notify_one();
                                Ok(AgentResponse::SetLight(Ok(())))
                            }
                            _ => std::future::pending().await,
                        }
                    })
                },
                std::future::pending(),
            );

            let t0 = Instant::now();
            let mut owner = ConnectionOwner::cold(t0);
            owner.connect_client(client);
            owner
                .spawn_command(
                    SetLight {
                        route: DeviceRoute::Direct {
                            vendor_id: 0x046d,
                            product_id: 0xc900,
                        },
                        command: LightCommand::BrightnessPercent(80),
                        key: DeviceKey::from("litra"),
                        request_id: 7,
                    }
                    .into(),
                    &update_tx,
                )
                .ok()
                .expect("up connection accepts commands");
            bounded("SetLight handler completion", completed.notified()).await;
            // Let the spawned JoinSet task finish its RPC and park the completed
            // PendingDelivery inside JoinSet before `lose` drains it.
            for _ in 0..8 {
                tokio::task::yield_now().await;
            }

            bounded(
                "lose with queued SetLight success",
                owner.lose(t0 + Duration::from_secs(1), &update_tx),
            )
            .await;
            assert!(
                matches!(
                    updates.try_recv(),
                    Ok(GuiUpdate::LightCommandResult {
                        key,
                        request_id: 7,
                        command: LightCommand::BrightnessPercent(80),
                        result: Err(WriteError::AgentUnavailable),
                    }) if key == DeviceKey::from("litra")
                ),
                "already-finished job drained during lose must settle as unavailable without publishing stale Ok"
            );
            assert!(updates.try_recv().is_err());
        })
        .await;
    }

    #[tokio::test(start_paused = true)]
    async fn losing_connection_settles_never_started_light_write_as_unavailable() {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let completed = Arc::new(tokio::sync::Notify::new());
        let first_client =
            in_memory_agent(|_| Box::pin(std::future::pending()), std::future::pending());
        let second_client =
            in_memory_agent(|_| Box::pin(std::future::pending()), std::future::pending());

        let t0 = Instant::now();
        let mut owner = ConnectionOwner::cold(t0);
        owner.connect_client(first_client);
        owner
            .spawn_command(
                SetLight {
                    route: DeviceRoute::Direct {
                        vendor_id: 0x046d,
                        product_id: 0xc900,
                    },
                    command: LightCommand::BrightnessPercent(55),
                    key: DeviceKey::from("litra"),
                    request_id: 8,
                }
                .into(),
                &update_tx,
            )
            .ok()
            .expect("up connection accepts commands");

        // Retire immediately before yielding so the spawned task has not even
        // been polled once: the eager AbortGuard must still settle SetLight.
        bounded(
            "lose with unpolled SetLight",
            owner.lose(t0 + Duration::from_secs(1), &update_tx),
        )
        .await;
        assert!(
            matches!(
                updates.try_recv(),
                Ok(GuiUpdate::LightCommandResult {
                    key,
                    request_id: 8,
                    command: LightCommand::BrightnessPercent(55),
                    result: Err(WriteError::AgentUnavailable),
                }) if key == DeviceKey::from("litra")
            ),
            "unpolled SetLight must settle as unavailable on disconnect"
        );
        assert!(updates.try_recv().is_err());

        // When SetLight never reaches a handler that signals `completed`, the
        // bounded startup wait must time out rather than hang, and losing the
        // connection must still settle the pending light write.
        owner.connect_client(second_client);
        owner
            .spawn_command(
                SetLight {
                    route: DeviceRoute::Direct {
                        vendor_id: 0x046d,
                        product_id: 0xc900,
                    },
                    command: LightCommand::BrightnessPercent(40),
                    key: DeviceKey::from("litra"),
                    request_id: 9,
                }
                .into(),
                &update_tx,
            )
            .ok()
            .expect("up connection accepts commands");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), completed.notified())
                .await
                .is_err(),
            "startup wait must time out if SetLight never reaches the handler"
        );
        bounded(
            "lose with stalled SetLight",
            owner.lose(t0 + Duration::from_secs(2), &update_tx),
        )
        .await;
        assert!(
            matches!(
                updates.try_recv(),
                Ok(GuiUpdate::LightCommandResult {
                    key,
                    request_id: 9,
                    command: LightCommand::BrightnessPercent(40),
                    result: Err(WriteError::AgentUnavailable),
                }) if key == DeviceKey::from("litra")
            ),
            "stalled SetLight must settle as unavailable on disconnect"
        );
        assert!(updates.try_recv().is_err());
    }

    #[tokio::test]
    async fn replacement_connection_refuses_late_success_late_error_and_stale_disconnect() {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let first_client =
            in_memory_agent(|_| Box::pin(std::future::pending()), std::future::pending());
        let second_client =
            in_memory_agent(|_| Box::pin(std::future::pending()), std::future::pending());

        let t0 = Instant::now();
        let mut owner = ConnectionOwner::cold(t0);
        owner.connect_client(first_client);
        let gen1 = owner.active_generation().expect("gen 1 active");
        owner.lose(t0 + Duration::from_secs(1), &update_tx).await;
        owner.connect_client(second_client);
        let gen2 = owner.active_generation().expect("gen 2 active");
        assert_ne!(gen1, gen2);

        let now = t0 + Duration::from_secs(2);
        let late_success = fn_lock_delivery(
            Ok(()),
            Ok(FnLockState {
                fn_lock: true,
                default_fn_lock: None,
            }),
        );
        assert_eq!(
            owner
                .accept_reply(gen1, late_success, &update_tx, now)
                .await,
            ReplyVerdict::DiscardedStale
        );

        let late_error = pointer_speed_delivery(Ok(()), Err(WriteError::DeviceNotFound));
        assert_eq!(
            owner.accept_reply(gen1, late_error, &update_tx, now).await,
            ReplyVerdict::DiscardedStale
        );

        let stale_disconnect =
            pointer_speed_delivery(Err(LinkLost), Err(WriteError::AgentUnavailable));
        assert_eq!(
            owner
                .accept_reply(gen1, stale_disconnect, &update_tx, now)
                .await,
            ReplyVerdict::DiscardedStale
        );
        assert!(
            updates.try_recv().is_err(),
            "no reply from retired gen 1 may reach the GUI"
        );
        assert_eq!(
            owner.active_generation(),
            Some(gen2),
            "stale gen 1 disconnect must leave gen 2 active"
        );

        // Current gen 2 success publishes and keeps gen 2 up.
        let live_success = pointer_speed_delivery(Ok(()), Ok(PointerSpeed::clamped(256)));
        assert_eq!(
            owner
                .accept_reply(gen2, live_success, &update_tx, now)
                .await,
            ReplyVerdict::Delivered
        );
        assert!(matches!(
            updates.try_recv(),
            Ok(GuiUpdate::PointerSpeedWritten { result: Ok(_), .. })
        ));
        assert_eq!(owner.active_generation(), Some(gen2));

        // Current gen 2 transport failure publishes unavailable and retires gen 2.
        let live_disconnect = fn_lock_delivery(Err(LinkLost), Err(WriteError::AgentUnavailable));
        assert_eq!(
            owner
                .accept_reply(gen2, live_disconnect, &update_tx, now)
                .await,
            ReplyVerdict::DeliveredAndLostLink
        );
        assert!(matches!(
            updates.try_recv(),
            Ok(GuiUpdate::FnLockWritten {
                result: Err(WriteError::AgentUnavailable),
                ..
            })
        ));
        assert!(owner.is_down());
    }
}
