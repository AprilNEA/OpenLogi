//! The agent connection as the loop sees it: one typestate, each phase owning
//! the facts that are true only in that phase.
//!
//! While up, [`LiveConnection`] owns the [`StateRead`], its monotonic connection
//! generation, and the `JoinSet` of in-flight RPCs started on that connection —
//! so dropping it cancels the observer and aborts every orphaned job, and
//! [`ConnectionOwner::accept_reply`] discards any reply whose generation is no
//! longer current before it can publish to the GUI or tear down a replacement
//! link. [`Down`] owns the outage clock and what the GUI has already been told
//! about it, so a fresh outage starts with a clean slate by construction rather
//! than by resetting flags at every reconnect site.

use std::time::{Duration, Instant};

use openlogi_ipc::client::{ConnectError, Observer, ProtocolSkew};
use openlogi_ipc::{AgentClient, AgentSnapshot, Observation};
use tarpc::client::RpcError;
use tokio::sync::mpsc;
use tracing::{debug, warn};

use super::request::{Command, PendingDelivery, UpdateSender};
use super::{Effects, GuiUpdate};

/// Past this the agent is genuinely unreachable rather than still starting
/// (agent start plus a worst-case first enumeration is ~6 s).
const UNREACHABLE_AFTER: Duration = Duration::from_secs(15);

pub(super) enum ConnectionEvent {
    /// The snapshot is boxed so the other wakes do not carry its size.
    Observed(Result<Option<Box<AgentSnapshot>>, RpcError>),
    CommandFinished(Result<(u64, PendingDelivery), tokio::task::JoinError>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReplyVerdict {
    Delivered,
    /// Kept for [`ConnectionOwner::publish_state`].
    AwaitsState,
    DeliveredAndLostLink,
    DiscardedStale,
}

pub(super) struct LiveConnection {
    generation: u64,
    state_read: StateRead,
    in_flight: tokio::task::JoinSet<(u64, PendingDelivery)>,
}

/// The read of the agent's state in flight, and the answers that wait for one
/// begun after them. An [`Observer`] sends its first read, of the whole state,
/// only when it is polled.
enum StateRead {
    /// No answer waits, so the agent answers when something changes.
    Observing(Observer<Observation>),
    Refreshing {
        observer: Observer<Observation>,
        /// Answers that `observer` was begun after, oldest first.
        covered: Vec<PendingDelivery>,
        /// Answers that came since, oldest first. They need one more read.
        later: Vec<PendingDelivery>,
    },
}

pub(super) enum ConnectionState {
    Down(Down),
    /// Declared and version-matched.
    Up(LiveConnection),
}

/// Single transition authority over [`ConnectionState`].
pub(super) struct ConnectionOwner {
    state: ConnectionState,
    next_generation: u64,
}

/// The two differ in who else might act.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outage {
    /// No connection has ever existed — down since process start — or the
    /// user asked to try again. Nobody else is coming, so the spawn reflex
    /// fires at once.
    Cold,
    /// The reflex waits out the first responders for
    /// [`super::reflex::SPAWN_AFTER_LOSS`].
    Lost,
}

pub(super) struct Down {
    pub(super) since: Instant,
    pub(super) outage: Outage,
    /// Spawning cannot help — kickstart is a no-op on a running service and a fresh
    /// copy exits as a duplicate — only a GUI relaunch does.
    pub(super) agent_is_newer: bool,
    /// Each notice goes out when it becomes true and again only after the other has
    /// superseded it, so the window always shows the current reason and never a
    /// stale one.
    told: Option<Notice>,
}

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

    /// A newer agent is a fact about this process, told once; the retry that finds
    /// it every quarter second would otherwise spam both the log and the window.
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

    /// A lost connection is announced at once, so the window stops presenting its
    /// last snapshot as live. Before [`UNREACHABLE_AFTER`] the agent may simply be
    /// starting — and a newer agent is not unreachable at all, so the relaunch
    /// notice stands while it is live.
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
    pub(super) fn cold(now: Instant) -> Self {
        Self {
            state: ConnectionState::Down(Down::new(Outage::Cold, now)),
            next_generation: 1,
        }
    }

    pub(super) fn reset_cold(&mut self, now: Instant) {
        if self.is_down() {
            self.state = ConnectionState::Down(Down::new(Outage::Cold, now));
        }
    }

    pub(super) const fn state(&self) -> &ConnectionState {
        &self.state
    }

    /// A no-op while already down: the original outage keeps its start.
    pub(super) async fn lose(&mut self, now: Instant, updates: &UpdateSender) {
        if matches!(self.state, ConnectionState::Up(_)) {
            let previous = std::mem::replace(
                &mut self.state,
                ConnectionState::Down(Down::new(Outage::Lost, now)),
            );
            if let ConnectionState::Up(mut live) = previous {
                for delivery in live.state_read.retire() {
                    delivery.settle_retired(updates);
                }
                live.in_flight.abort_all();
                while let Some(finished) = live.in_flight.join_next().await {
                    if let Ok((_generation, delivery)) = finished {
                        delivery.settle_retired(updates);
                    }
                }
            }
        }
    }

    pub(super) const fn is_down(&self) -> bool {
        matches!(self.state, ConnectionState::Down(_))
    }

    pub(super) const fn active_generation(&self) -> Option<u64> {
        match &self.state {
            ConnectionState::Up(live) => Some(live.generation),
            ConnectionState::Down(_) => None,
        }
    }

    /// Read the whole state again, and drop the observation in flight. The buffered
    /// phase of one begun before a pairing command must not overwrite the command's
    /// completion or newly started flow.
    pub(super) fn refresh_state(&mut self) {
        if let ConnectionState::Up(live) = &mut self.state {
            live.state_read.restart();
        }
    }

    /// Hand the GUI what the observer read, then the answers that waited for it.
    pub(super) fn publish_state(&mut self, snapshot: Box<AgentSnapshot>, updates: &UpdateSender) {
        let ConnectionState::Up(live) = &mut self.state else {
            return;
        };
        let settled = live.state_read.finish();
        if updates.send(GuiUpdate::Snapshot(snapshot)).is_err() {
            warn!(
                waiting_answers = settled.len(),
                "nobody received the agent's state"
            );
        }
        for delivery in settled {
            delivery.deliver(updates);
        }
    }

    pub(super) fn down_mut(&mut self) -> Option<&mut Down> {
        match &mut self.state {
            ConnectionState::Down(down) => Some(down),
            ConnectionState::Up(_) => None,
        }
    }

    pub(super) fn client(&self) -> Option<&AgentClient> {
        match &self.state {
            ConnectionState::Up(live) => Some(live.state_read.observer().client()),
            ConnectionState::Down(_) => None,
        }
    }

    fn connect_client(&mut self, client: AgentClient) {
        let generation = self.next_generation;
        self.next_generation = self.next_generation.wrapping_add(1);
        self.state = ConnectionState::Up(LiveConnection {
            generation,
            state_read: StateRead::Observing(Observer::state(client)),
            in_flight: tokio::task::JoinSet::new(),
        });
    }

    /// `None` when the attempt failed — the GUI has then been told whatever that
    /// failure means for it.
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

    /// Returns `Err(cmd)` when currently down so the caller can answer it as
    /// unavailable.
    pub(super) fn spawn_command(
        &mut self,
        cmd: Command,
        updates: &UpdateSender,
    ) -> Result<(), Command> {
        let ConnectionState::Up(live) = &mut self.state else {
            return Err(cmd);
        };
        let generation = live.generation;
        let client = live.state_read.observer().client().clone();
        // Build the request future eagerly so its cancellation guard is live
        // even if `lose` aborts this task before Tokio polls it once.
        let future = cmd.execute(client, updates.clone());
        live.in_flight
            .spawn(async move { (generation, future.await) });
        Ok(())
    }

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
        if delivery.follows_state()
            && let ConnectionState::Up(live) = &mut self.state
        {
            live.state_read.hold(delivery);
            return ReplyVerdict::AwaitsState;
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

    /// Pends forever while down, so its `select!` arm is inert until connected, and
    /// cancel-safe like [`Observer::next`] and [`tokio::task::JoinSet::join_next`].
    pub(super) async fn next_event(&mut self) -> ConnectionEvent {
        let ConnectionState::Up(live) = &mut self.state else {
            return std::future::pending().await;
        };
        tokio::select! {
            observed = live.state_read.observer_mut().next() => {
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

impl StateRead {
    /// Keep `answer` for a read begun after it. A read that an earlier answer
    /// waits for runs on, so answers faster than reads cannot keep cancelling it
    /// or extend its deadline.
    fn hold(&mut self, answer: PendingDelivery) {
        match self {
            // This read can predate the answer.
            Self::Observing(observer) => {
                *self = Self::Refreshing {
                    observer: Observer::state(observer.client().clone()),
                    covered: vec![answer],
                    later: Vec::new(),
                };
            }
            Self::Refreshing { later, .. } => later.push(answer),
        }
    }

    /// Drop the read in flight for a new one, which covers every answer so far.
    fn restart(&mut self) {
        let (Self::Observing(observer) | Self::Refreshing { observer, .. }) = self;
        *observer = Observer::state(observer.client().clone());
        if let Self::Refreshing { covered, later, .. } = self {
            covered.append(later);
        }
    }

    /// The read in flight has arrived. Returns the answers that it settles, and
    /// begins one more read for all the later ones.
    fn finish(&mut self) -> Vec<PendingDelivery> {
        let Self::Refreshing {
            observer,
            covered,
            later,
        } = self
        else {
            return Vec::new();
        };
        let settled = std::mem::take(covered);
        let later = std::mem::take(later);
        let next = Observer::state(observer.client().clone());
        *self = if later.is_empty() {
            // The old observer knows what the GUI already shows.
            Self::Observing(std::mem::replace(observer, next))
        } else {
            Self::Refreshing {
                observer: next,
                covered: later,
                later: Vec::new(),
            }
        };
        settled
    }

    /// Cancel the read. Returns every answer that waited, oldest first.
    fn retire(self) -> Vec<PendingDelivery> {
        match self {
            Self::Observing(_) => Vec::new(),
            Self::Refreshing {
                mut covered, later, ..
            } => {
                covered.extend(later);
                covered
            }
        }
    }

    const fn observer(&self) -> &Observer<Observation> {
        let (Self::Observing(observer) | Self::Refreshing { observer, .. }) = self;
        observer
    }

    const fn observer_mut(&mut self) -> &mut Observer<Observation> {
        let (Self::Observing(observer) | Self::Refreshing { observer, .. }) = self;
        observer
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use openlogi_core::hid::{DeviceRoute, FnLockState, LightCommand, PointerSpeed, WriteError};
    use openlogi_core::microphone::MicrophoneChange;
    use openlogi_ipc::testing::in_memory_agent;
    use openlogi_ipc::{AgentRequest, AgentResponse};
    use tokio::sync::oneshot;

    use super::super::request::tests::logged;
    use super::super::request::{LinkLost, SetFnLock, SetLight, SetMicrophone};
    use super::super::tests::snapshot;
    use super::*;
    use crate::state::tests::host_microphone::{BLUE_YETI_ID, yeti};
    use crate::state::{ConfigKey, WriteId};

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

        // The window shows the current reason, not the first one.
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
                key: ConfigKey::legacy_model("keyboard"),
                write: crate::state::WriteId::next(),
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
                key: ConfigKey::legacy_model("mouse"),
                write: crate::state::WriteId::next(),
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
                        receiver_uid: "rx".into(),
                        slot: 1,
                    },
                    fn_lock: true,
                    key: ConfigKey::legacy_model("keyboard"),
                    write: crate::state::WriteId::next(),
                }
                .into(),
                &update_tx,
            )
            .ok()
            .expect("up connection accepts commands");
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
            let id = WriteId::next();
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
                        command: LightCommand::BrightnessPercent(openlogi_core::hid::Percent::clamped(80)),
                        key: ConfigKey::legacy_model("litra"),
                        request_id: id,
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
                                    request_id,
                                    command: LightCommand::BrightnessPercent(percent),
                                    result: Err(WriteError::AgentUnavailable),
                                }) if key == ConfigKey::legacy_model("litra") && request_id == id && percent.into_inner() == 80
                            ),
                            "already-finished job drained during lose must settle as unavailable without publishing stale Ok"
                        );
            assert!(updates.try_recv().is_err());
        })
        .await;
    }

    /// The agent wrote the microphone, then went away before it reported the
    /// result. The write must not leave its control waiting.
    #[tokio::test(start_paused = true)]
    async fn losing_connection_settles_a_microphone_answer_without_its_snapshot() {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (client, _reads) = agent_with_held_reads();
        let mut owner = ConnectionOwner::cold(Instant::now());
        owner.connect_client(client);

        let write = answer_microphone_write(&mut owner, &update_tx).await;
        let before_the_loss = delivered(&mut updates);
        owner.lose(Instant::now(), &update_tx).await;

        assert!(
            before_the_loss.is_empty(),
            "no snapshot reported the write yet: {before_the_loss:?}"
        );
        assert_eq!(delivered(&mut updates), [Delivered::Unavailable(write)]);
    }

    /// Writes can be answered faster than the state is read. Each answer needs
    /// a read begun after it, and must not cancel the one that an earlier
    /// answer waits for.
    #[tokio::test(start_paused = true)]
    async fn a_microphone_answer_settles_on_its_own_read_while_later_answers_wait() {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (client, mut reads) = agent_with_held_reads();
        let mut owner = ConnectionOwner::cold(Instant::now());
        owner.connect_client(client);
        let _before_the_writes = begun_read(&mut owner, &mut reads).await;
        let first = answer_microphone_write(&mut owner, &update_tx).await;
        let after_the_first = begun_read(&mut owner, &mut reads).await;
        let second = answer_microphone_write(&mut owner, &update_tx).await;
        let third = answer_microphone_write(&mut owner, &update_tx).await;

        let _ = after_the_first.send(());
        publish_next_state(&mut owner, &update_tx).await;
        let on_the_first_read = delivered(&mut updates);
        let after_the_others = begun_read(&mut owner, &mut reads).await;
        let _ = after_the_others.send(());
        publish_next_state(&mut owner, &update_tx).await;
        let on_the_second_read = delivered(&mut updates);

        assert_eq!(
            on_the_first_read,
            [Delivered::State, Delivered::Answered(first)]
        );
        assert_eq!(
            on_the_second_read,
            [
                Delivered::State,
                Delivered::Answered(second),
                Delivered::Answered(third)
            ]
        );
    }

    /// The deadline of the read bounds the wait of the first answer, however
    /// many answers follow it.
    #[tokio::test(start_paused = true)]
    async fn later_microphone_answers_do_not_extend_the_wait_for_a_read_that_hangs() {
        let alone = wait_on_a_hanging_read(None).await;

        let followed = wait_on_a_hanging_read(Some(alone / 2)).await;

        assert!(
            followed < alone + alone / 4,
            "{followed:?} instead of {alone:?}"
        );
    }

    /// How long a microphone answer waits when the agent never answers the read
    /// begun after it. A second write is answered `second_answer_after` that.
    async fn wait_on_a_hanging_read(second_answer_after: Option<Duration>) -> Duration {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (client, mut reads) = agent_with_held_reads();
        let mut owner = ConnectionOwner::cold(Instant::now());
        owner.connect_client(client);
        let first = answer_microphone_write(&mut owner, &update_tx).await;
        let answered = tokio::time::Instant::now();
        let _hanging = begun_read(&mut owner, &mut reads).await;
        let mut settled = vec![Delivered::Unavailable(first)];
        if let Some(delay) = second_answer_after {
            let early = tokio::time::timeout(delay, owner.next_event()).await;
            assert!(early.is_err(), "the read is still in time");
            let second = answer_microphone_write(&mut owner, &update_tx).await;
            settled.push(Delivered::Unavailable(second));
        }

        let ended = owner.next_event().await;
        assert!(matches!(ended, ConnectionEvent::Observed(Err(_))));
        owner.lose(Instant::now(), &update_tx).await;
        assert_eq!(delivered(&mut updates), settled);
        answered.elapsed()
    }

    /// Both answers wait when the link goes: one for the read in flight, one for
    /// the read after it. The next connection answers neither of them again.
    #[tokio::test(start_paused = true)]
    async fn losing_connection_settles_answers_of_this_read_and_the_next_once() {
        let mut waiting = two_answers_waiting().await;
        let (next_client, mut next_reads) = agent_with_held_reads();

        waiting.owner.lose(Instant::now(), &waiting.update_tx).await;
        let on_the_loss = delivered(&mut waiting.updates);
        waiting.owner.lose(Instant::now(), &waiting.update_tx).await;
        waiting.owner.connect_client(next_client);
        let next_read = begun_read(&mut waiting.owner, &mut next_reads).await;
        let _ = next_read.send(());
        publish_next_state(&mut waiting.owner, &waiting.update_tx).await;
        waiting.owner.lose(Instant::now(), &waiting.update_tx).await;

        assert_eq!(
            on_the_loss,
            [
                Delivered::Unavailable(waiting.first),
                Delivered::Unavailable(waiting.second)
            ]
        );
        assert_eq!(delivered(&mut waiting.updates), [Delivered::State]);
    }

    /// A pairing command reads the state again. That read is newer than every
    /// answer so far, so none of them needs one more.
    #[tokio::test(start_paused = true)]
    async fn a_pairing_refresh_settles_every_microphone_answer_before_it() {
        let mut waiting = two_answers_waiting().await;

        waiting.owner.refresh_state();
        let after_pairing = begun_read(&mut waiting.owner, &mut waiting.reads).await;
        let _ = after_pairing.send(());
        publish_next_state(&mut waiting.owner, &waiting.update_tx).await;

        assert_eq!(
            delivered(&mut waiting.updates),
            [
                Delivered::State,
                Delivered::Answered(waiting.first),
                Delivered::Answered(waiting.second)
            ]
        );
    }

    /// Once its answers are settled, the link waits for news. It does not hand
    /// over the state that the GUI already shows.
    #[tokio::test(start_paused = true)]
    async fn a_settled_microphone_answer_does_not_publish_the_same_state_again() {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (client, mut reads) = agent_with_held_reads();
        let mut owner = ConnectionOwner::cold(Instant::now());
        owner.connect_client(client);
        let _before_the_write = begun_read(&mut owner, &mut reads).await;
        let first = answer_microphone_write(&mut owner, &update_tx).await;
        let after_the_write = begun_read(&mut owner, &mut reads).await;
        let _ = after_the_write.send(());
        publish_next_state(&mut owner, &update_tx).await;

        let unchanged = begun_read(&mut owner, &mut reads).await;
        let _ = unchanged.send(());
        let observed = bounded("the unchanged state", owner.next_event()).await;

        assert!(matches!(observed, ConnectionEvent::Observed(Ok(None))));
        assert_eq!(
            delivered(&mut updates),
            [Delivered::State, Delivered::Answered(first)]
        );
    }

    /// A microphone answer from a retired connection says nothing about the
    /// agent behind the next one.
    #[tokio::test(start_paused = true)]
    async fn a_replacement_connection_never_holds_a_retired_microphone_answer() {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let (client, _reads) = agent_with_held_reads();
        let (next_client, mut next_reads) = agent_with_held_reads();
        let mut owner = ConnectionOwner::cold(Instant::now());
        owner.connect_client(client);
        let (retired, delivery) = microphone_reply(&mut owner, WriteId::next(), &update_tx).await;
        owner.lose(Instant::now(), &update_tx).await;
        owner.connect_client(next_client);

        let verdict = owner
            .accept_reply(retired, delivery, &update_tx, Instant::now())
            .await;
        let next_read = begun_read(&mut owner, &mut next_reads).await;
        let _ = next_read.send(());
        publish_next_state(&mut owner, &update_tx).await;

        assert_eq!(verdict, ReplyVerdict::DiscardedStale);
        assert_eq!(delivered(&mut updates), [Delivered::State]);
    }

    /// The window is gone, so neither the state nor the answer behind it can
    /// arrive. The log says so, and nothing is answered a second time.
    #[tokio::test(start_paused = true)]
    async fn a_state_nobody_receives_is_logged_and_settles_its_answers_once() {
        let (update_tx, updates) = mpsc::unbounded_channel();
        let (client, _reads) = agent_with_held_reads();
        let mut owner = ConnectionOwner::cold(Instant::now());
        owner.connect_client(client);
        let write = answer_microphone_write(&mut owner, &update_tx).await;
        drop(updates);

        let log = logged(|| owner.publish_state(Box::new(snapshot(false)), &update_tx));
        let (reopened_tx, mut reopened) = mpsc::unbounded_channel();
        owner.lose(Instant::now(), &reopened_tx).await;

        let lines: Vec<_> = log.lines().collect();
        assert!(
            matches!(lines[..], [state, answer]
                if state.contains("nobody received the agent's state")
                    && state.contains("waiting_answers=1")
                    && answer.contains(&format!("write={write:?}"))),
            "{log}"
        );
        assert!(delivered(&mut reopened).is_empty(), "it was settled before");
    }

    struct TwoAnswersWaiting {
        owner: ConnectionOwner,
        reads: mpsc::UnboundedReceiver<oneshot::Sender<()>>,
        update_tx: UpdateSender,
        updates: mpsc::UnboundedReceiver<GuiUpdate>,
        first: WriteId,
        second: WriteId,
        _read_in_flight: oneshot::Sender<()>,
    }

    /// The read in flight was begun after the first write was answered, and
    /// before the second was.
    async fn two_answers_waiting() -> TwoAnswersWaiting {
        let (update_tx, updates) = mpsc::unbounded_channel();
        let (client, mut reads) = agent_with_held_reads();
        let mut owner = ConnectionOwner::cold(Instant::now());
        owner.connect_client(client);
        let _before_the_writes = begun_read(&mut owner, &mut reads).await;
        let first = answer_microphone_write(&mut owner, &update_tx).await;
        let read_in_flight = begun_read(&mut owner, &mut reads).await;
        let second = answer_microphone_write(&mut owner, &update_tx).await;
        TwoAnswersWaiting {
            owner,
            reads,
            update_tx,
            updates,
            first,
            second,
            _read_in_flight: read_in_flight,
        }
    }

    /// An agent that applies every microphone write at once, and answers a read
    /// of its state only when the test releases that read.
    fn agent_with_held_reads() -> (AgentClient, mpsc::UnboundedReceiver<oneshot::Sender<()>>) {
        let (begun, reads) = mpsc::unbounded_channel();
        let client = in_memory_agent(
            move |request| {
                let begun = begun.clone();
                Box::pin(async move {
                    match request {
                        AgentRequest::SetMicrophone { .. } => {
                            Ok(AgentResponse::SetMicrophone(Ok(yeti(true))))
                        }
                        AgentRequest::Observe { .. } => {
                            let (release, released) = oneshot::channel();
                            let _ = begun.send(release);
                            if released.await.is_err() {
                                std::future::pending::<()>().await;
                            }
                            Ok(AgentResponse::Observe(Observation {
                                generation: 1,
                                snapshot: snapshot(false),
                            }))
                        }
                        other => panic!("unexpected request: {other:?}"),
                    }
                })
            },
            std::future::pending(),
        );
        (client, reads)
    }

    /// The next read of the state to reach the agent. Sending releases it.
    async fn begun_read(
        owner: &mut ConnectionOwner,
        reads: &mut mpsc::UnboundedReceiver<oneshot::Sender<()>>,
    ) -> oneshot::Sender<()> {
        let begun = async {
            tokio::select! {
                _ = owner.next_event() => panic!("nothing was answered yet"),
                read = reads.recv() => read.expect("the agent runs"),
            }
        };
        bounded("the next read of the state", begun).await
    }

    async fn answer_microphone_write(
        owner: &mut ConnectionOwner,
        updates: &UpdateSender,
    ) -> WriteId {
        let write = WriteId::next();
        let (generation, delivery) = microphone_reply(owner, write, updates).await;
        let _ = owner
            .accept_reply(generation, delivery, updates, Instant::now())
            .await;
        write
    }

    async fn microphone_reply(
        owner: &mut ConnectionOwner,
        write: WriteId,
        updates: &UpdateSender,
    ) -> (u64, PendingDelivery) {
        let mute = SetMicrophone {
            id: BLUE_YETI_ID.to_owned(),
            change: MicrophoneChange::Muted(true),
            write,
        };
        assert!(owner.spawn_command(mute.into(), updates).is_ok());
        let answered = bounded("the microphone's answer", owner.next_event()).await;
        let ConnectionEvent::CommandFinished(Ok(reply)) = answered else {
            panic!("only the write is answered");
        };
        reply
    }

    async fn publish_next_state(owner: &mut ConnectionOwner, updates: &UpdateSender) {
        let read = bounded("the released read of the state", owner.next_event()).await;
        let ConnectionEvent::Observed(Ok(Some(snapshot))) = read else {
            panic!("only the state is read");
        };
        owner.publish_state(snapshot, updates);
    }

    #[derive(Debug, PartialEq)]
    enum Delivered {
        State,
        Answered(WriteId),
        Unavailable(WriteId),
    }

    /// What the GUI received since the last call, in order.
    fn delivered(updates: &mut mpsc::UnboundedReceiver<GuiUpdate>) -> Vec<Delivered> {
        std::iter::from_fn(|| updates.try_recv().ok())
            .map(|update| match update {
                GuiUpdate::Snapshot(_) => Delivered::State,
                GuiUpdate::MicrophoneWritten {
                    write,
                    result: Some(Ok(_)),
                    ..
                } => Delivered::Answered(write),
                GuiUpdate::MicrophoneWritten {
                    write,
                    result: None,
                    ..
                } => Delivered::Unavailable(write),
                _ => panic!("only states and microphone answers were expected"),
            })
            .collect()
    }

    #[tokio::test(start_paused = true)]
    async fn losing_connection_settles_never_started_light_write_as_unavailable() {
        let (update_tx, mut updates) = mpsc::unbounded_channel();
        let first = WriteId::next();
        let second = WriteId::next();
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
                    command: LightCommand::BrightnessPercent(openlogi_core::hid::Percent::clamped(
                        55,
                    )),
                    key: ConfigKey::legacy_model("litra"),
                    request_id: first,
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
                    request_id,
                    command: LightCommand::BrightnessPercent(percent),
                    result: Err(WriteError::AgentUnavailable),
                }) if key == ConfigKey::legacy_model("litra") && request_id == first && percent.into_inner() == 55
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
                    command: LightCommand::BrightnessPercent(openlogi_core::hid::Percent::clamped(
                        40,
                    )),
                    key: ConfigKey::legacy_model("litra"),
                    request_id: second,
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
                    request_id,
                    command: LightCommand::BrightnessPercent(percent),
                    result: Err(WriteError::AgentUnavailable),
                }) if key == ConfigKey::legacy_model("litra") && request_id == second && percent.into_inner() == 40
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
