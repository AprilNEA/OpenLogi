//! The overlay's IPC client: connecting to the agent, receiving ring
//! invocations, and reporting what the user does with them.
//!
//! Reporting is not fire-and-forget. A hover that never lands leaves the ring
//! showing the wrong slot, and a dropped activation loses the user's click
//! outright — so terminal commands retry until the session's own deadline. A
//! newer command for the same ring supersedes a stalled one rather than
//! queueing behind it, which is what keeps the ring responsive when the agent
//! is briefly slow.

use std::{
    future::Future,
    pin::Pin,
    time::{Duration, Instant},
};

use openlogi_core::action_ring::DISPLAY_LIFETIME;
use openlogi_core::binding::ActionRingSlot;
#[cfg(target_os = "macos")]
use openlogi_ipc::MicrophoneIndicatorObservation;
use openlogi_ipc::client::{self, ConnectError, Observer, Stamped};
use openlogi_ipc::{
    ActionRingInvocation, ActionRingSessionId, AgentClient, BacklightDisplay, BacklightObservation,
    ClientKind, LockKeyObservation, NoticeObservation, RingObservation,
};
use succession::Standing;
use tarpc::context;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::session::allegiance;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlayCommand {
    /// `None` is off every slot.
    Hover {
        session_id: ActionRingSessionId,
        slot: Option<ActionRingSlot>,
    },
    Activate {
        session_id: ActionRingSessionId,
        slot: ActionRingSlot,
    },
    Cancel {
        session_id: ActionRingSessionId,
    },
}

impl OverlayCommand {
    pub(crate) const fn is_terminal(self) -> bool {
        matches!(self, Self::Activate { .. } | Self::Cancel { .. })
    }
}

pub(crate) struct Handle {
    /// `None` is no ring — including a dismissal, which is why there is no separate
    /// "close" message to recognise.
    pub(crate) invocations: mpsc::UnboundedReceiver<Option<ActionRingInvocation>>,
    pub(crate) backlights: mpsc::UnboundedReceiver<BacklightObservation>,
    /// An empty list is no notice, which is also how the last one ends.
    pub(crate) notices: mpsc::UnboundedReceiver<NoticeObservation>,
    /// `shown` is `None` for no indicator, which is also how one ends.
    pub(crate) lock_keys: mpsc::UnboundedReceiver<LockKeyObservation>,
    /// Default microphone mute state and configured language.
    #[cfg(target_os = "macos")]
    pub(crate) microphone: mpsc::UnboundedReceiver<MicrophoneIndicatorObservation>,
    pub(crate) commands: mpsc::UnboundedSender<OverlayCommand>,
}

/// Returns immediately; the thread connects (and reconnects) on its own.
pub(crate) fn spawn() -> Handle {
    let (invocation_tx, invocations) = mpsc::unbounded_channel();
    let (backlight_tx, backlights) = mpsc::unbounded_channel();
    let (notice_tx, notices) = mpsc::unbounded_channel();
    let (lock_key_tx, lock_keys) = mpsc::unbounded_channel();
    #[cfg(target_os = "macos")]
    let (microphone_tx, microphone) = mpsc::unbounded_channel();
    let (commands, mut command_rx) = mpsc::unbounded_channel();
    let started = openlogi_core::worker::spawn("openlogi-overlay-ipc", move |runtime| {
        runtime.block_on(async {
            let (link_tx, disconnect_rx, link) = shared_link();
            let ring_link = link.clone();
            let backlight_link = link.clone();
            let notice_link = link.clone();
            let lock_key_link = link.clone();
            #[cfg(target_os = "macos")]
            tokio::spawn(observe_microphone(link.clone(), microphone_tx));
            tokio::join!(
                drive_connection(connect, link_tx, disconnect_rx, |because| stand_down(
                    because
                )),
                observe(ring_link, RING, |ring| invocation_tx
                    .send(ring.invocation)
                    .is_ok()),
                observe(backlight_link, BACKLIGHT, |observed| backlight_tx
                    .send(observed)
                    .is_ok()),
                observe(notice_link, NOTICES, |observed| notice_tx
                    .send(observed)
                    .is_ok()),
                observe(lock_key_link, LOCK_KEYS, |observed| lock_key_tx
                    .send(observed)
                    .is_ok()),
                send_commands(link, &mut command_rx),
            );
        });
    });
    if let Err(error) = started {
        warn!(%error, "overlay IPC client thread could not start");
    }
    Handle {
        invocations,
        backlights,
        notices,
        lock_keys,
        #[cfg(target_os = "macos")]
        microphone,
        commands,
    }
}

struct Cell<T: Stamped> {
    open: fn(AgentClient) -> Observer<T>,
    what: &'static str,
    /// For a cell whose agent also ends what it shows: the agent's timer went with
    /// it, so nothing else would ever end what is on screen.
    lost: Option<fn() -> T>,
}

/// No `lost` value: the overlay owns how long a ring shows
/// ([`DISPLAY_LIFETIME`]).
const RING: Cell<RingObservation> = Cell {
    open: Observer::action_ring,
    what: "Actions Ring state",
    lost: None,
};

const BACKLIGHT: Cell<BacklightObservation> = Cell {
    open: Observer::backlight,
    what: "backlight",
    lost: Some(backlight_lost),
};

const NOTICES: Cell<NoticeObservation> = Cell {
    open: Observer::notices,
    what: "notice",
    lost: Some(no_notices),
};

const LOCK_KEYS: Cell<LockKeyObservation> = Cell {
    open: Observer::lock_keys,
    what: "lock-key",
    lost: Some(no_lock_key),
};

/// The generation is meaningless to the window, which only reads `display`.
const fn backlight_lost() -> BacklightObservation {
    BacklightObservation {
        generation: 0,
        current_level: openlogi_core::hid::BacklightLevel::OFF,
        levels: 0,
        display: BacklightDisplay::Hidden,
    }
}

/// The window reads only the list.
const fn no_notices() -> NoticeObservation {
    NoticeObservation {
        generation: 0,
        notices: Vec::new(),
        language: None,
    }
}

/// The window reads only `shown`.
const fn no_lock_key() -> LockKeyObservation {
    LockKeyObservation {
        generation: 0,
        shown: None,
        language: None,
    }
}

async fn connect() -> Option<AgentClient> {
    // Declaring as an overlay is part of the handshake: an overlay
    // reconnecting on its own is an orphan of a previous run and must not wake
    // a dormant agent — an armed agent spawns its own overlay.
    let client = match client::connect_as(ClientKind::Overlay).await {
        Ok(client) => client,
        // A mismatch in either direction is not transient — this binary is
        // from a superseded install, and the agent will start the overlay
        // that matches it as soon as this one releases the role.
        Err(ConnectError::Skew(skew)) => stand_down(&skew.to_string()),
        Err(_) => return None,
    };
    let identity = client.identity(context::current()).await.ok()?;
    if let Standing::Superseded(because) = allegiance().observe(identity) {
        stand_down(&because.to_string());
    }
    Some(client)
}

/// Staying alive is worse than useless in every case that reaches here. A
/// superseded helper cannot serve a ring it can no longer be asked about, and
/// its claim on the role is exactly what stops the agent's supervisor from
/// starting the one that can; an orphaned helper has no agent to serve at all.
#[expect(
    clippy::exit,
    reason = "the IPC tasks run off the GPUI main thread and cannot return a status to `main`, which is parked in the application run loop; releasing the role by exiting is the point"
)]
pub(crate) fn stand_down(because: &str) -> ! {
    info!("{because} — exiting and releasing the Actions Ring overlay role");
    std::process::exit(0)
}

/// Nothing else bounds this process's life. The agent starts it detached and
/// never kills it — the menu-bar Quit is a `process::exit`, which runs no
/// destructors — and every other exit path here needs a *replacement* agent to
/// answer. So an agent that stops for good leaves its helper reconnecting
/// forever; one was found still at it three days on. Giving up costs almost
/// nothing: the helper only exists to keep process-start latency off the first
/// ring press, which is worth exactly zero while no agent is running, and the
/// supervisor starts a fresh one within its restart backoff once an agent is
/// back.
const GIVE_UP_AFTER: Duration = Duration::from_mins(1);

const RETRY_PERIOD: Duration = Duration::from_secs(1);

/// The monotonic generation keeps a stale disconnect report from an earlier
/// connection from dropping its replacement.
#[derive(Clone)]
struct LiveConnection {
    id: u64,
    client: AgentClient,
}

#[derive(Clone)]
struct SharedLink {
    rx: watch::Receiver<Option<LiveConnection>>,
    disconnected: mpsc::UnboundedSender<u64>,
}

impl SharedLink {
    /// Waits past the connection `avoid_id` names. `None` once the coordinator
    /// stops.
    async fn wait_after(&mut self, avoid_id: Option<u64>) -> Option<LiveConnection> {
        loop {
            if let Some(conn) = self.rx.borrow_and_update().clone()
                && Some(conn.id) != avoid_id
            {
                return Some(conn);
            }
            self.rx.changed().await.ok()?;
        }
    }

    async fn changed(&mut self) -> bool {
        self.rx.changed().await.is_ok()
    }

    fn current_id(&self) -> Option<u64> {
        self.rx.borrow().as_ref().map(|conn| conn.id)
    }

    fn report_disconnected(&self, id: u64) {
        let _ = self.disconnected.send(id);
    }
}

fn shared_link() -> (
    watch::Sender<Option<LiveConnection>>,
    mpsc::UnboundedReceiver<u64>,
    SharedLink,
) {
    let (link_tx, rx) = watch::channel(None);
    let (disconnected, disconnect_rx) = mpsc::unbounded_channel();
    (link_tx, disconnect_rx, SharedLink { rx, disconnected })
}

/// A reconnect episode owns the give-up clock. Transitioning between phases
/// resets the fact from the previous phase by construction.
enum ConnectionPhase {
    Reconnecting { unreachable_since: Option<Instant> },
    Connected { id: u64 },
}

impl Default for ConnectionPhase {
    fn default() -> Self {
        Self::Reconnecting {
            unreachable_since: None,
        }
    }
}

impl ConnectionPhase {
    fn connected(&mut self, id: u64) {
        *self = Self::Connected { id };
    }

    fn connect_failed(&mut self, now: Instant) -> bool {
        let Self::Reconnecting { unreachable_since } = self else {
            return false;
        };
        let armed = *unreachable_since.get_or_insert(now);
        now.duration_since(armed) >= GIVE_UP_AFTER
    }

    fn disconnected(&mut self) {
        *self = Self::Reconnecting {
            unreachable_since: None,
        };
    }
}

/// Exits once every consumer drops its [`SharedLink`].
async fn drive_connection<C: Future<Output = Option<AgentClient>>>(
    mut connect: impl FnMut() -> C,
    link_tx: watch::Sender<Option<LiveConnection>>,
    mut disconnect_rx: mpsc::UnboundedReceiver<u64>,
    mut on_give_up: impl FnMut(&str),
) {
    let mut phase = ConnectionPhase::default();
    let mut next_id = 0_u64;
    loop {
        match phase {
            ConnectionPhase::Reconnecting { .. } => {
                let connected = tokio::select! {
                    () = link_tx.closed() => return,
                    client = connect() => client,
                };
                if let Some(client) = connected {
                    next_id += 1;
                    phase.connected(next_id);
                    if link_tx
                        .send(Some(LiveConnection {
                            id: next_id,
                            client,
                        }))
                        .is_err()
                    {
                        return;
                    }
                } else {
                    if phase.connect_failed(Instant::now()) {
                        on_give_up(&format!("no agent has answered for {GIVE_UP_AFTER:?}"));
                        return;
                    }
                    tokio::select! {
                        () = link_tx.closed() => return,
                        () = tokio::time::sleep(RETRY_PERIOD) => {}
                    }
                }
            }
            ConnectionPhase::Connected { id } => {
                tokio::select! {
                    () = link_tx.closed() => return,
                    failed_id = disconnect_rx.recv() => {
                        let Some(failed_id) = failed_id else {
                            return;
                        };
                        if failed_id == id {
                            phase.disconnected();
                            if link_tx.send(None).is_err() {
                                return;
                            }
                        }
                    }
                }
            }
        }
    }
}

/// `deliver` returns `false` once nobody is listening any more.
async fn observe<T: Stamped>(
    mut link: SharedLink,
    cell: Cell<T>,
    mut deliver: impl FnMut(T) -> bool,
) {
    let mut last_connection_id: Option<u64> = None;
    loop {
        let Some(connection) = link.wait_after(last_connection_id).await else {
            return;
        };
        last_connection_id = Some(connection.id);
        // Generation 0 says "I have seen nothing", so the first answer is
        // whatever is showing right now. A replacement agent numbers its own
        // generations, so every connection starts there independently.
        let mut observer = (cell.open)(connection.client);
        let lost_connection = loop {
            tokio::select! {
                result = observer.next() => match result {
                    // The hold elapsing with nothing new, or a stale reply:
                    // still alive, nothing to show.
                    Ok(None) => {}
                    Ok(Some(latest)) => {
                        if !deliver(latest) {
                            return;
                        }
                    }
                    Err(error) => {
                        debug!(?error, "{} channel disconnected", cell.what);
                        link.report_disconnected(connection.id);
                        break true;
                    }
                },
                changed = link.changed() => {
                    if !changed {
                        return;
                    }
                    if link.current_id() != Some(connection.id) {
                        debug!("{} channel reset after shared connection loss", cell.what);
                        break true;
                    }
                }
            }
        };
        if lost_connection
            && let Some(lost) = cell.lost
            && !deliver(lost())
        {
            return;
        }
    }
}

/// A hover is dropped once its own session has already been activated or
/// cancelled — the buzz would be for a ring that is closing. It must be the
/// *same* session though: rings open back to back, and the view only emits a
/// hover when the hovered slot changes, so swallowing the new ring's first
/// hover loses it for as long as the pointer stays where it is.
fn coalesce_command(current: OverlayCommand, next: OverlayCommand) -> OverlayCommand {
    match (next, current) {
        (
            OverlayCommand::Hover { session_id, .. },
            OverlayCommand::Activate {
                session_id: closing,
                ..
            }
            | OverlayCommand::Cancel {
                session_id: closing,
            },
        ) if session_id == closing => current,
        _ => next,
    }
}

type CommandFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

async fn send_command(client: &AgentClient, command: OverlayCommand) -> bool {
    let ctx = context::current();
    match command {
        OverlayCommand::Hover {
            session_id,
            slot: Some(slot),
        } => client
            .action_ring_hover(ctx, session_id, slot)
            .await
            .is_ok(),
        OverlayCommand::Hover {
            session_id,
            slot: None,
        } => client.action_ring_unhover(ctx, session_id).await.is_ok(),
        OverlayCommand::Activate { session_id, slot } => client
            .action_ring_activate(ctx, session_id, slot)
            .await
            .is_ok(),
        OverlayCommand::Cancel { session_id } => {
            client.action_ring_cancel(ctx, session_id).await.is_ok()
        }
    }
}

async fn send_commands(link: SharedLink, rx: &mut mpsc::UnboundedReceiver<OverlayCommand>) {
    let report = link.clone();
    send_commands_with(
        rx,
        move |failed_id| {
            let mut link = link.clone();
            Box::pin(async move {
                link.wait_after(failed_id)
                    .await
                    .map(|conn| (conn.id, conn.client))
            })
        },
        move |failed_id| report.report_disconnected(failed_id),
        |client, command| Box::pin(send_command(client, command)),
    )
    .await;
}

async fn send_commands_with<C>(
    rx: &mut mpsc::UnboundedReceiver<OverlayCommand>,
    mut acquire_client: impl FnMut(Option<u64>) -> CommandFuture<'static, Option<(u64, C)>>,
    mut on_failed: impl FnMut(u64),
    mut send: impl for<'a> FnMut(&'a C, OverlayCommand) -> CommandFuture<'a, bool>,
) {
    let mut failed_id = None;
    while let Some(mut command) = rx.recv().await {
        while let Ok(next) = rx.try_recv() {
            command = coalesce_command(command, next);
        }
        let mut deadline = command_deadline(command);
        loop {
            while let Ok(next) = rx.try_recv() {
                (command, deadline) = merge_pending(command, deadline, next);
            }
            let (conn_id, active) =
                match await_command_attempt(rx, command, deadline, acquire_client(failed_id)).await
                {
                    CommandAttempt::Completed(Some(connected)) => {
                        failed_id = None;
                        connected
                    }
                    CommandAttempt::Completed(None) | CommandAttempt::Closed => return,
                    CommandAttempt::Superseded(next, next_deadline) => {
                        command = next;
                        deadline = next_deadline;
                        continue;
                    }
                    CommandAttempt::Expired => break,
                };
            match await_command_attempt(rx, command, deadline, send(&active, command)).await {
                CommandAttempt::Completed(false) => {
                    on_failed(conn_id);
                    failed_id = Some(conn_id);
                }
                CommandAttempt::Superseded(next, next_deadline) => {
                    command = next;
                    deadline = next_deadline;
                    continue;
                }
                CommandAttempt::Completed(true) | CommandAttempt::Expired => break,
                CommandAttempt::Closed => return,
            }
            let Some((next, next_deadline)) = wait_for_retry(rx, command, deadline).await else {
                break;
            };
            command = next;
            deadline = next_deadline;
        }
    }
}

#[derive(Debug)]
enum CommandAttempt<T> {
    Completed(T),
    Superseded(OverlayCommand, Option<Instant>),
    Expired,
    Closed,
}

async fn await_command_attempt<T>(
    rx: &mut mpsc::UnboundedReceiver<OverlayCommand>,
    command: OverlayCommand,
    deadline: Option<Instant>,
    attempt: impl Future<Output = T>,
) -> CommandAttempt<T> {
    tokio::pin!(attempt);
    loop {
        tokio::select! {
            result = &mut attempt => return CommandAttempt::Completed(result),
            next = rx.recv() => {
                let Some(next) = next else {
                    return CommandAttempt::Closed;
                };
                let mut pending = merge_pending(command, deadline, next);
                while let Ok(next) = rx.try_recv() {
                    pending = merge_pending(pending.0, pending.1, next);
                }
                if pending.0 != command {
                    return CommandAttempt::Superseded(pending.0, pending.1);
                }
            }
            () = deadline_elapsed(deadline) => return CommandAttempt::Expired,
        }
    }
}

async fn deadline_elapsed(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline.into()).await;
    } else {
        std::future::pending::<()>().await;
    }
}

fn command_deadline(command: OverlayCommand) -> Option<Instant> {
    command
        .is_terminal()
        .then(|| Instant::now() + DISPLAY_LIFETIME)
}

fn merge_pending(
    command: OverlayCommand,
    deadline: Option<Instant>,
    next: OverlayCommand,
) -> (OverlayCommand, Option<Instant>) {
    let pending = coalesce_command(command, next);
    let deadline = if pending == command {
        deadline
    } else {
        command_deadline(pending)
    };
    (pending, deadline)
}

async fn wait_for_retry(
    rx: &mut mpsc::UnboundedReceiver<OverlayCommand>,
    command: OverlayCommand,
    deadline: Option<Instant>,
) -> Option<(OverlayCommand, Option<Instant>)> {
    if !retry_before(deadline) {
        return None;
    }
    tokio::select! {
        () = tokio::time::sleep(Duration::from_millis(100)) => Some((command, deadline)),
        next = rx.recv() => {
            let mut pending = merge_pending(command, deadline, next?);
            while let Ok(next) = rx.try_recv() {
                pending = merge_pending(pending.0, pending.1, next);
            }
            Some(pending)
        }
    }
}

fn retry_before(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| Instant::now() < deadline)
}

#[cfg(test)]
mod tests;

#[cfg(target_os = "macos")]
async fn observe_microphone(
    mut link: SharedLink,
    tx: mpsc::UnboundedSender<MicrophoneIndicatorObservation>,
) {
    let mut last_connection = None;
    while let Some(connection) = link.wait_after(last_connection).await {
        last_connection = Some(connection.id);
        let mut previous = MicrophoneIndicatorObservation::default();
        loop {
            tokio::select! {
                result = connection.client.microphone_indicator(context::current(), previous.clone()) => {
                    match result {
                        Ok(state) => {
                            previous = state.clone();
                            if tx.send(state).is_err() { return; }
                        }
                        Err(error) => {
                            debug!(?error, "microphone indicator channel disconnected");
                            link.report_disconnected(connection.id);
                            break;
                        }
                    }
                }
                changed = link.changed() => {
                    if !changed { return; }
                    if link.current_id() != Some(connection.id) { break; }
                }
            }
        }
        if tx.send(MicrophoneIndicatorObservation::default()).is_err() {
            return;
        }
    }
}
