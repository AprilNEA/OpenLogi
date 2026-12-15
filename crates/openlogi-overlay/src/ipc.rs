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
use openlogi_core::binding::ActionRingPath;
use openlogi_ipc::client::{self, ConnectError, Observer, Stamped};
use openlogi_ipc::{
    ActionFeedbackObservation, ActionRingInvocation, AgentClient, BacklightObservation, ClientKind,
    GestureHintObservation, LockKeyObservation, NoticeObservation, RingObservation,
};
use succession::Standing;
use tarpc::context;
use tokio::sync::{mpsc, watch};
use tracing::{debug, info, warn};

use crate::session::allegiance;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum OverlayCommand {
    /// The pointer moved onto the item at `path`, or off every item when
    /// `None`.
    Hover {
        session_id: u64,
        path: Option<ActionRingPath>,
    },
    Activate {
        session_id: u64,
        path: ActionRingPath,
    },
    Cancel {
        session_id: u64,
    },
}

impl OverlayCommand {
    pub(crate) const fn is_terminal(&self) -> bool {
        matches!(self, Self::Activate { .. } | Self::Cancel { .. })
    }
}

/// What the view holds to talk to the agent.
pub(crate) struct Handle {
    /// The ring the agent says should be showing, each time that changes.
    /// `None` is no ring — including a dismissal, which is why there is no
    /// separate "close" message to recognise.
    pub(crate) invocations: mpsc::UnboundedReceiver<Option<ActionRingInvocation>>,
    /// Transient keyboard-backlight indicator state.
    pub(crate) backlights: mpsc::UnboundedReceiver<BacklightObservation>,
    /// The notices the agent says should be showing, each time that changes.
    /// An empty list is no notice, which is also how the last one ends.
    pub(crate) notices: mpsc::UnboundedReceiver<NoticeObservation>,
    /// The lock-key change the agent says should be showing, each time that
    /// changes. `None` is no indicator, which is also how one ends.
    pub(crate) lock_keys: mpsc::UnboundedReceiver<LockKeyObservation>,
    /// The action the agent says should be showing at the pointer, each time
    /// that changes. `None` is no indicator, which is also how one ends.
    pub(crate) action_feedback: mpsc::UnboundedReceiver<ActionFeedbackObservation>,
    /// The gestures the agent says should be showing around the pointer,
    /// each time that changes. `None` is no hint, which is also how one ends.
    pub(crate) gesture_hint: mpsc::UnboundedReceiver<GestureHintObservation>,
    /// Where the view reports hover, activation, and cancellation.
    pub(crate) commands: mpsc::UnboundedSender<OverlayCommand>,
}

/// Spawn the IPC client thread. Returns immediately; the thread connects (and
/// reconnects) on its own.
pub(crate) fn spawn() -> Handle {
    let (invocation_tx, invocations) = mpsc::unbounded_channel();
    let (backlight_tx, backlights) = mpsc::unbounded_channel();
    let (notice_tx, notices) = mpsc::unbounded_channel();
    let (lock_key_tx, lock_keys) = mpsc::unbounded_channel();
    let (action_feedback_tx, action_feedback) = mpsc::unbounded_channel();
    let (gesture_hint_tx, gesture_hint) = mpsc::unbounded_channel();
    let (commands, mut command_rx) = mpsc::unbounded_channel();
    let started = openlogi_core::worker::spawn("openlogi-overlay-ipc", move |runtime| {
        runtime.block_on(async {
            let (link_tx, disconnect_rx, link) = shared_link();
            let ring_link = link.clone();
            let backlight_link = link.clone();
            let notice_link = link.clone();
            let lock_key_link = link.clone();
            let action_feedback_link = link.clone();
            let gesture_hint_link = link.clone();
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
                observe(action_feedback_link, ACTION_FEEDBACK, |observed| {
                    action_feedback_tx.send(observed).is_ok()
                }),
                observe(gesture_hint_link, GESTURE_HINT, |observed| {
                    gesture_hint_tx.send(observed).is_ok()
                }),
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
        action_feedback,
        gesture_hint,
        commands,
    }
}

/// One of the agent's observed cells, as the overlay follows it.
struct Cell<T: Stamped> {
    /// Start observing it over a fresh connection.
    open: fn(AgentClient) -> Observer<T>,
    /// What to call it in the log.
    what: &'static str,
    /// What to show once the agent is gone, for a cell whose agent also ends
    /// what it shows: the agent's timer went with it, so nothing else would
    /// ever end what is on screen.
    lost: Option<fn() -> T>,
}

/// The Actions Ring. It needs no `lost` value: the overlay owns how long a
/// ring shows ([`DISPLAY_LIFETIME`]).
const RING: Cell<RingObservation> = Cell {
    open: Observer::action_ring,
    what: "Actions Ring state",
    lost: None,
};

/// The keyboard-backlight indicator, which the agent hides when its time is
/// up.
const BACKLIGHT: Cell<BacklightObservation> = Cell {
    open: Observer::backlight,
    what: "backlight",
    lost: Some(backlight_lost),
};

/// The notices, which the agent ends when their time is up.
const NOTICES: Cell<NoticeObservation> = Cell {
    open: Observer::notices,
    what: "notice",
    lost: Some(no_notices),
};

/// The lock-key indicator, which the agent hides when its time is up.
const LOCK_KEYS: Cell<LockKeyObservation> = Cell {
    open: Observer::lock_keys,
    what: "lock-key",
    lost: Some(no_lock_key),
};

/// The action indicator, which the agent hides when its time is up.
const ACTION_FEEDBACK: Cell<ActionFeedbackObservation> = Cell {
    open: Observer::action_feedback,
    what: "action indicator",
    lost: Some(no_action_feedback),
};

/// The gesture hint, which the agent hides when the hold ends.
const GESTURE_HINT: Cell<GestureHintObservation> = Cell {
    open: Observer::gesture_hint,
    what: "gesture hint",
    lost: Some(no_gesture_hint),
};

/// The observation that closes the gesture hint of an agent that is gone.
/// The window reads only `shown`.
const fn no_gesture_hint() -> GestureHintObservation {
    GestureHintObservation {
        generation: 0,
        shown: None,
        language: None,
    }
}

/// The observation that closes the action indicator of an agent that is gone.
/// The window reads only `shown`.
const fn no_action_feedback() -> ActionFeedbackObservation {
    ActionFeedbackObservation {
        generation: 0,
        shown: None,
        language: None,
    }
}

/// The observation that closes the indicator when the agent that was driving
/// it is gone. The generation is meaningless to the window, which only reads
/// `visible`.
const fn backlight_lost() -> BacklightObservation {
    BacklightObservation {
        generation: 0,
        current_level: 0,
        levels: 0,
        visible: false,
    }
}

/// The observation that clears the notices of an agent that is gone. The
/// window reads only the list.
const fn no_notices() -> NoticeObservation {
    NoticeObservation {
        generation: 0,
        notices: Vec::new(),
        language: None,
    }
}

/// The observation that closes the lock-key indicator of an agent that is
/// gone. The window reads only `shown`.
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

/// Exit, releasing the overlay role.
///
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

/// How long to keep reaching for an agent before giving up and exiting.
///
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

/// How long to wait between attempts to reach an agent.
const RETRY_PERIOD: Duration = Duration::from_secs(1);

/// One active multiplexed connection to the agent, tagged with a monotonic
/// generation so stale disconnect reports from an earlier connection cannot
/// drop its replacement.
#[derive(Clone)]
struct LiveConnection {
    id: u64,
    client: AgentClient,
}

/// Handle shared by all overlay observers and the command sender to reuse one
/// multiplexed [`AgentClient`] connection.
#[derive(Clone)]
struct SharedLink {
    rx: watch::Receiver<Option<LiveConnection>>,
    disconnected: mpsc::UnboundedSender<u64>,
}

impl SharedLink {
    /// Return the current live connection unless its ID matches `avoid_id`, in
    /// which case wait until the coordinator publishes a newer connection.
    /// Returns `None` once the coordinator stops.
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

/// The shared connection's phase and the state meaningful within each phase.
///
/// A successful connection carries its monotonic generation; a reconnect
/// episode owns the give-up clock. Transitioning between them resets the fact
/// from the previous phase by construction.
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

/// Maintain one shared connection to the agent for all overlay cells and
/// commands. Exits once every consumer drops its [`SharedLink`].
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

/// Follow one of the agent's observed cells over the shared connection for as
/// long as this process runs, handing each new value to `deliver` until it
/// reports that nobody is listening any more. A lost connection hands over the
/// cell's `lost` value first, if it has one.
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

/// Fold a newly-produced command into the one still waiting to be sent.
///
/// A hover is dropped once its own session has already been activated or
/// cancelled — the buzz would be for a ring that is closing. It must be the
/// *same* session though: rings open back to back, and the view only emits a
/// hover when the hovered slot changes, so swallowing the new ring's first
/// hover loses it for as long as the pointer stays where it is.
fn coalesce_command(current: OverlayCommand, next: OverlayCommand) -> OverlayCommand {
    let closing = match &current {
        OverlayCommand::Activate { session_id, .. } | OverlayCommand::Cancel { session_id } => {
            Some(*session_id)
        }
        OverlayCommand::Hover { .. } => None,
    };
    match &next {
        OverlayCommand::Hover { session_id, .. } if Some(*session_id) == closing => current,
        _ => next,
    }
}

type CommandFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

async fn send_command(client: &AgentClient, command: OverlayCommand) -> bool {
    let ctx = context::current();
    match command {
        OverlayCommand::Hover {
            session_id,
            path: Some(path),
        } => client
            .action_ring_hover(ctx, session_id, path)
            .await
            .is_ok(),
        OverlayCommand::Hover {
            session_id,
            path: None,
        } => client.action_ring_unhover(ctx, session_id).await.is_ok(),
        OverlayCommand::Activate { session_id, path } => client
            .action_ring_activate(ctx, session_id, path)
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
        let mut deadline = command_deadline(&command);
        loop {
            while let Ok(next) = rx.try_recv() {
                (command, deadline) = merge_pending(&command, deadline, next);
            }
            let (conn_id, active) = match await_command_attempt(
                rx,
                &command,
                deadline,
                acquire_client(failed_id),
            )
            .await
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
            match await_command_attempt(rx, &command, deadline, send(&active, command.clone()))
                .await
            {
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
    command: &OverlayCommand,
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
                    pending = merge_pending(&pending.0, pending.1, next);
                }
                if pending.0 != *command {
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

fn command_deadline(command: &OverlayCommand) -> Option<Instant> {
    command
        .is_terminal()
        .then(|| Instant::now() + DISPLAY_LIFETIME)
}

fn merge_pending(
    command: &OverlayCommand,
    deadline: Option<Instant>,
    next: OverlayCommand,
) -> (OverlayCommand, Option<Instant>) {
    let pending = coalesce_command(command.clone(), next);
    let deadline = if pending == *command {
        deadline
    } else {
        command_deadline(&pending)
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
            let mut pending = merge_pending(&command, deadline, next?);
            while let Ok(next) = rx.try_recv() {
                pending = merge_pending(&pending.0, pending.1, next);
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
