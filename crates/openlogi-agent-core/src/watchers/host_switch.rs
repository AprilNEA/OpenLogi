//! Keep configured keyboard → pointing-device host-switch links armed.

use std::time::Duration;

use openlogi_core::hid::HostSlot;
use openlogi_hid::{
    ChannelPool, ChannelRegistry, DeviceIoGate, DeviceRoute, HostSwitchFollowUp,
    HostSwitchRestoreOutcome, HostSwitchStopReason, PendingHostSwitchRestore,
    run_host_switch_session, switch_linked_hosts,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use super::capture_manager::{RestoreGrace, warn_unrestored};
use super::retry::{RETRY_DELAY, wait_for_deadline};
use super::shutdown::{ManagerCompletion, WatcherHandle};
use crate::receiver_access::{ExclusiveAccessReason, ReceiverAccess, ReceiverRequestState};

const DEPARTURE_TIMEOUT: Duration = Duration::from_secs(10);
// A sleeping device must not turn an old key press into a surprise host switch.
const SWITCH_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

/// Config keys are converted to live routes by the orchestrator so the transport
/// watcher never needs to understand inventory.
///
/// The keyboard's session moves the targets itself when the keyboard
/// switches by itself. A diverted host key instead becomes a transition that
/// moves the targets and then the keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostSwitchLink {
    /// Keyboard whose host switch keys initiate the transition.
    pub keyboard: DeviceRoute,
    /// Pointing devices that follow the keyboard.
    pub targets: Vec<DeviceRoute>,
}

impl HostSwitchLink {
    /// The link's session and its transition talk to all of these.
    fn routes(&self) -> Vec<DeviceRoute> {
        std::iter::once(&self.keyboard)
            .chain(&self.targets)
            .cloned()
            .collect()
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.routes()
            .iter()
            .any(|route| other.keyboard == *route || other.targets.contains(route))
    }
}

/// Read-only, lossless, coalescing view of resolved links.
pub type HostSwitchLinks = watch::Receiver<std::sync::Arc<Vec<HostSwitchLink>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkedSwitchRequest {
    /// The keyboard or one of its targets: the device whose action asked.
    route: DeviceRoute,
    /// The keyboard's zero-based slot. Each target moves to its slot for the
    /// same computer, as when the keyboard's own host key is pressed.
    host: HostSlot,
    expires_at: Instant,
}

/// The manager restores the keyboard's host keys, moves the targets, and moves
/// the keyboard last.
///
/// Only the latest request is kept, and a request no published link
/// answers for is refused, so the caller can move the one device instead.
#[derive(Clone)]
pub struct LinkedHostSwitch {
    links: HostSwitchLinks,
    requests: std::sync::Arc<watch::Sender<Option<LinkedSwitchRequest>>>,
}

impl LinkedHostSwitch {
    /// A handle over `links`, for the manager [`spawn`] starts.
    #[must_use]
    pub fn new(links: &HostSwitchLinks) -> Self {
        Self {
            links: links.clone(),
            requests: std::sync::Arc::new(watch::channel(None).0),
        }
    }

    /// `host` is the keyboard's slot. Returns `false`, and sends nothing, when
    /// no published link has `route`: its keyboard is offline, or nothing links
    /// it.
    /// `true` accepts the request and does not promise the switch: one that
    /// cannot start in time is dropped for good.
    #[must_use = "a refused request moves nothing, so the caller must move the device itself"]
    pub fn request(&self, route: &DeviceRoute, host: HostSlot) -> bool {
        if link_for(&self.links.borrow(), route).is_none() {
            return false;
        }
        self.requests.send_replace(Some(LinkedSwitchRequest {
            route: route.clone(),
            host,
            expires_at: Instant::now() + SWITCH_REQUEST_TIMEOUT,
        }));
        true
    }

    fn subscribe(&self) -> watch::Receiver<Option<LinkedSwitchRequest>> {
        self.requests.subscribe()
    }
}

impl Default for LinkedHostSwitch {
    fn default() -> Self {
        Self::new(&watch::channel(std::sync::Arc::new(Vec::new())).1)
    }
}

fn link_for<'a>(
    published: &'a [HostSwitchLink],
    route: &DeviceRoute,
) -> Option<&'a HostSwitchLink> {
    published
        .iter()
        .find(|link| link.keyboard == *route || link.targets.contains(route))
}

struct HostSwitchManagerContext {
    links: HostSwitchLinks,
    switch_requests: watch::Receiver<Option<LinkedSwitchRequest>>,
    channel_pool: ChannelPool,
    registry: ChannelRegistry,
    receiver_access: ReceiverAccess,
    receiver_requests: watch::Receiver<ReceiverRequestState>,
    device_io: DeviceIoGate,
    shutdown: oneshot::Receiver<()>,
}

/// Spawn the host switch session manager. It also serves the requests made
/// through `linked`.
#[must_use]
pub fn spawn(
    links: &HostSwitchLinks,
    linked: &LinkedHostSwitch,
    channel_pool: ChannelPool,
    receiver_access: ReceiverAccess,
    registry: ChannelRegistry,
    device_io: DeviceIoGate,
) -> WatcherHandle {
    let links = links.clone();
    let switch_requests = linked.subscribe();
    let receiver_requests = receiver_access.subscribe_requests();
    WatcherHandle::spawn("openlogi-host-switch-watcher", move |shutdown| {
        manage(HostSwitchManagerContext {
            links,
            switch_requests,
            channel_pool,
            registry,
            receiver_access,
            receiver_requests,
            device_io,
            shutdown,
        })
    })
}

/// A completion settles only the slot carrying its epoch, so a stale task cannot
/// settle its successor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SessionEpoch(u64);

impl SessionEpoch {
    fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }
}

enum SessionPhase {
    Active(oneshot::Sender<HostSwitchStopReason>),
    Draining,
}

struct RunningSession {
    link: HostSwitchLink,
    epoch: SessionEpoch,
    phase: SessionPhase,
}

impl RunningSession {
    fn stop(&mut self, reason: HostSwitchStopReason) {
        let SessionPhase::Active(stop) = std::mem::replace(&mut self.phase, SessionPhase::Draining)
        else {
            return;
        };
        let _ = stop.send(reason);
    }
}

enum RestorePhase {
    Ready {
        token: PendingHostSwitchRestore,
        retry_at: Instant,
    },
    Restoring,
}

struct Recovery {
    link: HostSwitchLink,
    epoch: SessionEpoch,
    restore: RestorePhase,
}

enum HostSwitchSlot {
    Running(RunningSession),
    Recovering(Recovery),
    Restarting {
        link: HostSwitchLink,
        retry_at: Instant,
    },
    /// The keyboard is switching hosts by itself and its session already
    /// moved the targets. No successor arms until inventory stops publishing
    /// the link or `until` passes: a successor would arm on a keyboard that
    /// is leaving.
    Departing {
        link: HostSwitchLink,
        until: Instant,
    },
}

impl HostSwitchSlot {
    fn link(&self) -> &HostSwitchLink {
        match self {
            Self::Running(session) => &session.link,
            Self::Recovering(recovery) => &recovery.link,
            Self::Restarting { link, .. } | Self::Departing { link, .. } => link,
        }
    }

    fn keyboard(&self) -> &DeviceRoute {
        &self.link().keyboard
    }
}

#[derive(Clone)]
struct TransitionIntent {
    link: HostSwitchLink,
    host: HostSlot,
    expires_at: Instant,
}

enum TransitionPhase {
    Waiting(TransitionIntent),
    Running(HostSwitchLink),
}

impl TransitionPhase {
    fn link(&self) -> &HostSwitchLink {
        match self {
            Self::Waiting(intent) => &intent.link,
            Self::Running(link) => link,
        }
    }
}

struct SessionCompletion {
    epoch: SessionEpoch,
    result: Result<SessionResult, tokio::task::JoinError>,
}

struct SessionResult {
    follow_up: HostSwitchFollowUp,
    pending_restore: Option<PendingHostSwitchRestore>,
    failed: bool,
}

struct RestoreCompletion {
    epoch: SessionEpoch,
    result: Result<HostSwitchRestoreOutcome, tokio::task::JoinError>,
}

enum ManagerEvent {
    Session(SessionCompletion),
    Restore(RestoreCompletion),
    Transition(Result<(), tokio::task::JoinError>),
}

struct SessionServices {
    channel_pool: ChannelPool,
    registry: ChannelRegistry,
    receiver_access: ReceiverAccess,
    device_io: DeviceIoGate,
    events: mpsc::UnboundedSender<ManagerEvent>,
}

struct HostSwitchManagerState {
    slots: Vec<HostSwitchSlot>,
    last_epoch: SessionEpoch,
    transition: Option<TransitionPhase>,
    task_failed: bool,
    phase: ManagerPhase,
}

/// Moves forward only, and only in [`HostSwitchManagerState::advance_phase`].
enum ManagerPhase {
    Running,
    /// A terminal stop was requested, and a session has yet to end.
    StoppingSessions,
    /// Every session has ended; only the restores they left are owed.
    Restoring(RestoreGrace),
}

#[derive(Clone, Copy)]
enum PhaseEvent {
    StopRequested,
    /// A session or restore may have ended.
    SlotsChanged,
}

impl ManagerPhase {
    fn is_terminal(&self) -> bool {
        !matches!(self, Self::Running)
    }
}

/// Only a queued linked switch waits for a held host key before the keys are
/// handed back: an exit, whose deadline has no room for the wait, and a receiver
/// wanted elsewhere hand them back at once.
fn stop_reason(
    terminal: bool,
    receiver_wanted_elsewhere: bool,
    transition_queued: bool,
) -> HostSwitchStopReason {
    if !terminal && !receiver_wanted_elsewhere && transition_queued {
        HostSwitchStopReason::Handoff
    } else {
        HostSwitchStopReason::Graceful
    }
}

impl HostSwitchManagerState {
    fn new() -> Self {
        Self {
            slots: Vec::new(),
            last_epoch: SessionEpoch(0),
            transition: None,
            task_failed: false,
            phase: ManagerPhase::Running,
        }
    }

    fn has_pending_restores(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| matches!(slot, HostSwitchSlot::Recovering(_)))
    }

    fn advance_phase(&mut self, event: PhaseEvent) {
        match event {
            PhaseEvent::StopRequested if !self.phase.is_terminal() => {
                self.phase = ManagerPhase::StoppingSessions;
            }
            PhaseEvent::StopRequested | PhaseEvent::SlotsChanged => {}
        }
        if matches!(self.phase, ManagerPhase::StoppingSessions) && !self.has_running_sessions() {
            self.phase = ManagerPhase::Restoring(RestoreGrace::default());
        }
    }

    /// Once the grace is over, give up the restores still owed. One that a task
    /// is running may have a write the host accepted, so it stays.
    fn limit_owed_restores(&mut self, device_io: &DeviceIoGate) {
        let ManagerPhase::Restoring(grace) = &mut self.phase else {
            return;
        };
        let now = Instant::now();
        grace.track(device_io, now);
        if !grace.is_over(now) {
            return;
        }
        self.slots.retain(|slot| {
            let HostSwitchSlot::Recovering(Recovery {
                restore: RestorePhase::Ready { token, .. },
                ..
            }) = slot
            else {
                return true;
            };
            warn_unrestored(token.route());
            false
        });
    }

    fn wanted_links(
        &self,
        published: &[HostSwitchLink],
        requests: &ReceiverRequestState,
    ) -> Vec<HostSwitchLink> {
        published
            .iter()
            .filter(|link| {
                !link.routes().iter().any(|route| requests.covers(route))
                    && !self
                        .transition
                        .as_ref()
                        .is_some_and(|phase| phase.link().overlaps(link))
            })
            .cloned()
            .collect()
    }

    fn has_running_sessions(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| matches!(slot, HostSwitchSlot::Running(_)))
    }

    fn owns_keyboard(&self, keyboard: &DeviceRoute) -> bool {
        self.slots.iter().any(|slot| slot.keyboard() == keyboard)
    }

    fn reconcile_transition(&mut self, published: &[HostSwitchLink], terminal: bool) {
        if matches!(
            &self.transition,
            Some(TransitionPhase::Waiting(intent)) if terminal
                || !published.contains(&intent.link) || Instant::now() >= intent.expires_at
        ) {
            self.transition = None;
        }
    }

    /// Only sessions sharing a path stop and restore before the link moves.
    fn request_switch(&mut self, published: &[HostSwitchLink], request: &LinkedSwitchRequest) {
        let Some(link) = link_for(published, &request.route) else {
            debug!(route = %request.route, "linked host switch for an unlinked device — dropped");
            return;
        };
        if matches!(self.transition, Some(TransitionPhase::Running(_))) {
            debug!(route = %request.route, "a host transition is already switching — request dropped");
            return;
        }
        self.transition = Some(TransitionPhase::Waiting(TransitionIntent {
            link: link.clone(),
            host: request.host,
            expires_at: request.expires_at,
        }));
    }

    fn begin_transition(&mut self, terminal: bool) -> Option<TransitionIntent> {
        let Some(TransitionPhase::Waiting(intent)) = &self.transition else {
            return None;
        };
        if terminal
            || Instant::now() >= intent.expires_at
            || self.slots.iter().any(|slot| {
                matches!(
                    slot,
                    HostSwitchSlot::Running(_) | HostSwitchSlot::Recovering(_)
                ) && intent.link.overlaps(slot.link())
            })
        {
            return None;
        }
        let Some(TransitionPhase::Waiting(intent)) = self
            .transition
            .take_if(|phase| matches!(phase, TransitionPhase::Waiting(_)))
        else {
            return None;
        };
        self.transition = Some(TransitionPhase::Running(intent.link.clone()));
        Some(intent)
    }

    fn terminal_completion(&self, terminal: bool) -> Option<ManagerCompletion> {
        (terminal
            && !self.has_running_sessions()
            && !self.has_pending_restores()
            && self.transition.is_none())
        .then_some(if self.task_failed {
            ManagerCompletion::Unexpected
        } else {
            ManagerCompletion::Graceful
        })
    }

    fn deadline(
        &self,
        requests: &ReceiverRequestState,
        device_io_allowed: bool,
    ) -> Option<Instant> {
        let expiry = match &self.transition {
            Some(TransitionPhase::Waiting(intent)) => Some(intent.expires_at),
            _ => None,
        };
        let grace = match &self.phase {
            ManagerPhase::Restoring(grace) => grace.deadline(Instant::now()),
            ManagerPhase::Running | ManagerPhase::StoppingSessions => None,
        };
        self.slots
            .iter()
            .filter_map(|slot| match slot {
                HostSwitchSlot::Recovering(Recovery {
                    restore: RestorePhase::Ready { retry_at, .. },
                    ..
                })
                | HostSwitchSlot::Restarting { retry_at, .. }
                    if device_io_allowed
                        && !slot
                            .link()
                            .routes()
                            .iter()
                            .any(|route| requests.covers(route)) =>
                {
                    Some(*retry_at)
                }
                HostSwitchSlot::Departing { until, .. } if device_io_allowed => Some(*until),
                HostSwitchSlot::Restarting { .. }
                | HostSwitchSlot::Departing { .. }
                | HostSwitchSlot::Running(_)
                | HostSwitchSlot::Recovering(_) => None,
            })
            .chain(expiry)
            .chain(grace)
            .min()
    }

    fn stop_sessions(
        &mut self,
        wanted: &[HostSwitchLink],
        requests: &ReceiverRequestState,
        terminal: bool,
        transition_queued: bool,
    ) {
        for slot in &mut self.slots {
            let HostSwitchSlot::Running(session) = slot else {
                continue;
            };
            if terminal || !wanted.contains(&session.link) {
                session.stop(stop_reason(
                    terminal,
                    session
                        .link
                        .routes()
                        .iter()
                        .any(|route| requests.covers(route)),
                    transition_queued,
                ));
            }
        }
    }

    fn reconcile_recoveries(
        &mut self,
        published: &[HostSwitchLink],
        requests: &ReceiverRequestState,
        services: &SessionServices,
        terminal: bool,
    ) {
        let now = Instant::now();
        self.slots.retain(|slot| match slot {
            HostSwitchSlot::Restarting { link, retry_at } => {
                !terminal
                    && published.contains(link)
                    && (*retry_at > now || link.routes().iter().any(|route| requests.covers(route)))
            }
            HostSwitchSlot::Departing { link, until } => {
                !terminal && published.contains(link) && *until > now
            }
            HostSwitchSlot::Running(_) | HostSwitchSlot::Recovering(_) => true,
        });
        for slot in &mut self.slots {
            let HostSwitchSlot::Recovering(recovery) = slot else {
                continue;
            };
            let RestorePhase::Ready { retry_at, .. } = &recovery.restore else {
                continue;
            };
            if *retry_at > now
                || recovery
                    .link
                    .routes()
                    .iter()
                    .any(|route| requests.covers(route))
            {
                continue;
            }
            let Some(lease) = services
                .receiver_access
                .try_acquire_for_session(&recovery.link.routes())
            else {
                continue;
            };
            let epoch = recovery.epoch;
            let RestorePhase::Ready { token, .. } =
                std::mem::replace(&mut recovery.restore, RestorePhase::Restoring)
            else {
                continue;
            };
            let registry = services.registry.clone();
            let device_io = services.device_io.clone();
            let events = services.events.clone();
            tokio::spawn(async move {
                let task = tokio::spawn(async move {
                    let _lease = lease;
                    if device_io.allows_io() {
                        token.retry(&registry).await
                    } else {
                        HostSwitchRestoreOutcome::RestorePending(token)
                    }
                });
                let _ = events.send(ManagerEvent::Restore(RestoreCompletion {
                    epoch,
                    result: task.await,
                }));
            });
        }
    }

    fn spawn_successors(&mut self, wanted: &[HostSwitchLink], services: &SessionServices) {
        if self.phase.is_terminal() {
            return;
        }
        for link in wanted {
            if self.owns_keyboard(&link.keyboard) {
                continue;
            }
            let Some(lease) = services
                .receiver_access
                .try_acquire_for_session(&link.routes())
            else {
                continue;
            };
            self.last_epoch = self.last_epoch.next();
            self.slots.push(HostSwitchSlot::Running(spawn_session(
                link.clone(),
                self.last_epoch,
                lease,
                services,
            )));
        }
    }

    fn handle_session_completion(
        &mut self,
        completion: SessionCompletion,
        published: &[HostSwitchLink],
        terminal: bool,
    ) {
        let Some(index) = self.slots.iter().position(|slot| {
            matches!(slot, HostSwitchSlot::Running(session) if session.epoch == completion.epoch)
        }) else {
            return;
        };
        let HostSwitchSlot::Running(session) = self.slots.remove(index) else {
            return;
        };
        let result = match completion.result {
            Ok(result) => result,
            Err(error) => {
                warn!(%error, route = %session.link.keyboard, "host switch session task failed");
                self.task_failed = true;
                return;
            }
        };
        if result.failed {
            debug!(route = %session.link.keyboard, "host switch session ended");
        }
        let request_is_current = !terminal && published.contains(&session.link);
        let requested_host = match result.follow_up {
            HostSwitchFollowUp::Switch(host) => request_is_current.then_some(host),
            HostSwitchFollowUp::Rearm | HostSwitchFollowUp::AwaitDeparture => None,
        }
        .filter(|_| self.transition.is_none() && matches!(session.phase, SessionPhase::Active(_)));
        if let Some(host) = requested_host {
            // Keep the request in the timed queue, never in recovery: a late
            // restore acknowledgement must not resurrect an expired request.
            self.transition = Some(TransitionPhase::Waiting(TransitionIntent {
                link: session.link.clone(),
                host,
                expires_at: Instant::now() + SWITCH_REQUEST_TIMEOUT,
            }));
        }
        let departing = result.follow_up == HostSwitchFollowUp::AwaitDeparture;
        if let Some(token) = result.pending_restore {
            // A keyboard that is leaving cannot answer a restore write. The
            // first retry waits for it to go, unless inventory changes first.
            let first_retry = if departing {
                DEPARTURE_TIMEOUT
            } else {
                RETRY_DELAY
            };
            self.slots.push(HostSwitchSlot::Recovering(Recovery {
                link: session.link,
                epoch: session.epoch,
                restore: RestorePhase::Ready {
                    token,
                    retry_at: Instant::now() + first_retry,
                },
            }));
        } else if departing && request_is_current {
            self.slots.push(HostSwitchSlot::Departing {
                link: session.link,
                until: Instant::now() + DEPARTURE_TIMEOUT,
            });
        } else if result.failed && request_is_current {
            self.slots.push(HostSwitchSlot::Restarting {
                link: session.link,
                retry_at: Instant::now() + RETRY_DELAY,
            });
        }
    }

    fn handle_restore_completion(&mut self, completion: RestoreCompletion) {
        let Some(index) = self.slots.iter().position(|slot| {
            matches!(slot, HostSwitchSlot::Recovering(recovery) if recovery.epoch == completion.epoch)
        }) else {
            return;
        };
        let HostSwitchSlot::Recovering(mut recovery) = self.slots.remove(index) else {
            return;
        };
        match completion.result {
            Ok(HostSwitchRestoreOutcome::RestorePending(token)) => {
                recovery.restore = RestorePhase::Ready {
                    token,
                    retry_at: Instant::now() + RETRY_DELAY,
                };
                self.slots.push(HostSwitchSlot::Recovering(recovery));
            }
            Ok(HostSwitchRestoreOutcome::Restored) => {}
            Err(error) => {
                warn!(%error, route = %recovery.link.keyboard, "host switch restore task failed");
                self.task_failed = true;
            }
        }
    }
}

async fn manage(context: HostSwitchManagerContext) -> ManagerCompletion {
    let HostSwitchManagerContext {
        mut links,
        mut switch_requests,
        channel_pool,
        registry,
        receiver_access,
        mut receiver_requests,
        mut device_io,
        mut shutdown,
    } = context;
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let mut registry_changes = registry.subscribe();
    let services = SessionServices {
        channel_pool,
        registry,
        receiver_access,
        device_io: device_io.clone(),
        events,
    };
    let mut state = HostSwitchManagerState::new();
    let mut switch_requests_open = true;

    loop {
        state.advance_phase(PhaseEvent::SlotsChanged);
        let terminal = state.phase.is_terminal();
        let requests = receiver_requests.borrow_and_update().clone();
        let published = std::sync::Arc::clone(&links.borrow_and_update());
        let io_allowed = device_io.allows_io();
        state.reconcile_transition(&published, terminal);
        let wanted = if terminal {
            Vec::new()
        } else {
            state.wanted_links(&published, &requests)
        };
        if io_allowed || terminal {
            state.stop_sessions(&wanted, &requests, terminal, state.transition.is_some());
        }
        state.limit_owed_restores(&device_io);
        if io_allowed {
            state.reconcile_recoveries(&published, &requests, &services, terminal);
            state.spawn_successors(&wanted, &services);
        }
        if let Some(completion) = state.terminal_completion(terminal) {
            return completion;
        }
        maybe_spawn_transition(&mut state, &links, &services, terminal);

        let deadline = state.deadline(&receiver_requests.borrow(), device_io.allows_io());
        if deadline.is_some_and(|deadline| deadline <= Instant::now()) {
            continue;
        }

        tokio::select! {
            biased;

            _ = &mut shutdown, if !terminal => {
                state.advance_phase(PhaseEvent::StopRequested);
            }
            Some(event) = event_rx.recv() => {
                let published = links.borrow().clone();
                handle_manager_event(&mut state, event, &published, terminal);
            }
            result = links.changed() => {
                if result.is_err() {
                    return ManagerCompletion::Unexpected;
                }
            }
            result = switch_requests.changed(), if switch_requests_open && !terminal => {
                if result.is_err() {
                    switch_requests_open = false;
                } else if let Some(request) = switch_requests.borrow_and_update().clone() {
                    state.request_switch(&links.borrow(), &request);
                }
            }
            result = receiver_requests.changed() => {
                if result.is_err() {
                    return ManagerCompletion::Unexpected;
                }
            }
            allowed = device_io.changed() => match allowed {
                Some(_) => {}
                None => return ManagerCompletion::Unexpected,
            },
            changed = registry_changes.changed() => {
                if changed.is_err() {
                    return ManagerCompletion::Unexpected;
                }
                expedite_pending_restores(&mut state);
            }
            () = wait_for_deadline(deadline) => {}
        }
    }
}

fn handle_manager_event(
    state: &mut HostSwitchManagerState,
    event: ManagerEvent,
    published: &[HostSwitchLink],
    terminal: bool,
) {
    match event {
        ManagerEvent::Session(completion) => {
            state.handle_session_completion(completion, published, terminal);
        }
        ManagerEvent::Restore(completion) => {
            state.handle_restore_completion(completion);
        }
        ManagerEvent::Transition(result) => {
            if let Err(error) = result {
                warn!(%error, "host transition task failed");
                state.task_failed = true;
            }
            state.transition = None;
        }
    }
}

fn spawn_session(
    link: HostSwitchLink,
    epoch: SessionEpoch,
    receiver_lease: crate::receiver_access::SessionReceiverLease,
    services: &SessionServices,
) -> RunningSession {
    let (stop, stop_rx) = oneshot::channel();
    let session_link = link.clone();
    let registry = services.registry.clone();
    let channel_pool = services.channel_pool.clone();
    let device_io = services.device_io.clone();
    let events = services.events.clone();
    tokio::spawn(async move {
        let task = tokio::spawn(async move {
            let _receiver_lease = receiver_lease;
            match run_host_switch_session(
                session_link.keyboard.clone(),
                &session_link.targets,
                stop_rx,
                &registry,
                &channel_pool,
                device_io,
            )
            .await
            {
                Ok(outcome) => {
                    let (follow_up, pending_restore) = outcome.into_parts();
                    SessionResult {
                        follow_up,
                        pending_restore,
                        failed: false,
                    }
                }
                Err(failure) => {
                    let (error, pending_restore) = failure.into_parts();
                    debug!(%error, route = %session_link.keyboard, "host switch session ended");
                    SessionResult {
                        follow_up: HostSwitchFollowUp::Rearm,
                        pending_restore,
                        failed: true,
                    }
                }
            }
        });
        let _ = events.send(ManagerEvent::Session(SessionCompletion {
            epoch,
            result: task.await,
        }));
    });
    RunningSession {
        link,
        epoch,
        phase: SessionPhase::Active(stop),
    }
}

fn maybe_spawn_transition(
    state: &mut HostSwitchManagerState,
    links: &HostSwitchLinks,
    services: &SessionServices,
    terminal: bool,
) {
    let Some(intent) = state.begin_transition(terminal) else {
        return;
    };
    let links = links.clone();
    let pool = services.channel_pool.clone();
    let receiver_access = services.receiver_access.clone();
    let device_io = services.device_io.clone();
    let events = services.events.clone();
    tokio::spawn(async move {
        let task = tokio::spawn(run_transition(
            links,
            pool,
            receiver_access,
            device_io,
            intent,
        ));
        let _ = events.send(ManagerEvent::Transition(task.await));
    });
}

async fn run_transition(
    mut links: HostSwitchLinks,
    channel_pool: ChannelPool,
    receiver_access: ReceiverAccess,
    device_io: DeviceIoGate,
    intent: TransitionIntent,
) {
    let Ok(_lease) = tokio::time::timeout_at(
        intent.expires_at,
        receiver_access
            .acquire_exclusive(ExclusiveAccessReason::HostTransition(intent.link.routes())),
    )
    .await
    else {
        return;
    };
    if Instant::now() >= intent.expires_at
        || !device_io.allows_io()
        || !links.borrow().contains(&intent.link)
    {
        return;
    }
    match switch_linked_hosts(
        &intent.link.keyboard,
        &intent.link.targets,
        intent.host,
        &channel_pool,
    )
    .await
    {
        Ok(true) => wait_for_departure(&mut links, &intent.link.keyboard).await,
        Ok(false) => {}
        Err(error) => {
            debug!(%error, route = %intent.link.keyboard, host = %intent.host, "keyboard host switch failed");
        }
    }
}

fn expedite_pending_restores(state: &mut HostSwitchManagerState) {
    let now = Instant::now();
    for slot in &mut state.slots {
        if let HostSwitchSlot::Recovering(Recovery {
            restore: RestorePhase::Ready { retry_at, .. },
            ..
        }) = slot
        {
            *retry_at = now;
        }
    }
}

async fn wait_for_departure(links: &mut HostSwitchLinks, keyboard: &DeviceRoute) {
    let deadline = tokio::time::sleep(DEPARTURE_TIMEOUT);
    tokio::pin!(deadline);
    loop {
        let departed = !links
            .borrow_and_update()
            .iter()
            .any(|link| link.keyboard == *keyboard);
        if departed {
            return;
        }
        tokio::select! {
            result = links.changed() => {
                if result.is_err() {
                    return;
                }
            }
            () = &mut deadline => {
                warn!(route = %keyboard, "host transition departure was not observed");
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_device::test_support::{
        publish_scripted_channel, republish_scripted_channel, withdraw_scripted_channel,
    };

    fn host_slot(index: u8) -> HostSlot {
        HostSlot::new(index).expect("a host slot")
    }

    fn request(route: DeviceRoute, host: u8) -> LinkedSwitchRequest {
        LinkedSwitchRequest {
            route,
            host: host_slot(host),
            expires_at: Instant::now() + SWITCH_REQUEST_TIMEOUT,
        }
    }

    fn route(slot: u8) -> DeviceRoute {
        DeviceRoute::Bolt {
            receiver_uid: "cafe".into(),
            slot,
        }
    }

    #[test]
    fn only_a_queued_linked_switch_waits_for_a_held_key() {
        assert_eq!(
            stop_reason(false, false, true),
            HostSwitchStopReason::Handoff
        );
        assert_eq!(
            stop_reason(true, false, true),
            HostSwitchStopReason::Graceful,
            "an exit has no room for the wait"
        );
        assert_eq!(
            stop_reason(false, true, true),
            HostSwitchStopReason::Graceful,
            "a receiver wanted elsewhere is not held up"
        );
        assert_eq!(
            stop_reason(false, false, false),
            HostSwitchStopReason::Graceful,
            "a link that is only unpublished is not a handoff"
        );
    }

    fn link(target: u8) -> HostSwitchLink {
        HostSwitchLink {
            keyboard: route(1),
            targets: vec![route(target)],
        }
    }

    fn host_keyboard(request: &[u8]) -> Option<Vec<u8>> {
        let mut response = vec![0; 20];
        response[0] = 0x11;
        response[1..4].copy_from_slice(&request[1..4]);
        match (request[2], request[3] >> 4) {
            (0, 1) => {
                response[4] = 4;
                response[6] = request[6];
            }
            (0, 0) => {
                response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                    0x1b04 => 0x22,
                    0x1814 => 0x04,
                    _ => 0,
                }
            }
            (0x04, 0) => response[4..6].copy_from_slice(&[3, 0]),
            (0x22, 0) => response[4] = 1,
            (0x22, 1) => response[4..9].copy_from_slice(&[0, 0xd2, 0, 0, 0x20]),
            (0x22, 2) => response[4..6].copy_from_slice(&request[4..6]),
            (0x22, 3) => return Some(request.to_vec()),
            _ => return None,
        }
        Some(response)
    }

    fn reporting_modes(wire: &openlogi_device::replay::ReplayChannelHandle) -> Vec<bool> {
        wire.written_reports()
            .iter()
            .filter(|report| report[2] == 0x22 && report[3] >> 4 == 3)
            .map(|report| report[6] & 1 != 0)
            .collect()
    }

    /// The replacement waits for this watcher, so a keyboard that sleeps
    /// through an update must not keep it from stopping.
    #[tokio::test]
    async fn a_sleeping_keyboard_does_not_hold_up_the_replacement() {
        use crate::watchers::capture_manager::OWED_RESTORE_GRACE;

        let registry = ChannelRegistry::default();
        let (reporting, mut writes) = mpsc::unbounded_channel();
        let _keyboard = publish_scripted_channel(&registry, "1", route(1), move |request| {
            if request[2] == 0x22 && request[3] >> 4 == 3 {
                reporting.send(request[6] & 1 != 0).unwrap();
            }
            host_keyboard(request)
        })
        .await;
        let (_published, links) = watch::channel(std::sync::Arc::new(vec![link(2)]));
        let linked = LinkedHostSwitch::new(&links);
        let access = ReceiverAccess::default();
        let (_signal, gate) = openlogi_hid::device_io_channel();
        let (stop, shutdown) = oneshot::channel();
        let mut manager = tokio::spawn(manage(HostSwitchManagerContext {
            links,
            switch_requests: linked.subscribe(),
            channel_pool: openlogi_hid::channel_pool(),
            registry: registry.clone(),
            receiver_access: access.clone(),
            receiver_requests: access.subscribe_requests(),
            device_io: gate,
            shutdown,
        }));
        let armed = tokio::time::timeout(Duration::from_secs(5), writes.recv())
            .await
            .expect("the session arms the host keys");
        assert_eq!(armed, Some(true));
        withdraw_scripted_channel(&registry, "1");
        // Releasing the session's lease precedes its completion.
        drop(
            tokio::time::timeout(
                Duration::from_secs(5),
                access.acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![route(1)])),
            )
            .await
            .expect("the withdrawal ends the session"),
        );

        // No I/O is left, only the wait for the keyboard.
        tokio::time::pause();
        let started = Instant::now();
        stop.send(()).unwrap();
        let completion = tokio::time::timeout(3 * OWED_RESTORE_GRACE, &mut manager)
            .await
            .expect("the watcher stops although the keyboard never answers")
            .unwrap();
        assert!(matches!(completion, ManagerCompletion::Graceful));
        assert!(
            started.elapsed() >= OWED_RESTORE_GRACE,
            "an awake keyboard has its chance first"
        );
    }

    #[tokio::test]
    async fn manager_isolates_other_groups_and_rearms_after_exclusive_wait_expires() {
        for other_away in [false, true] {
            let registry = ChannelRegistry::default();
            let (reporting, mut writes) = mpsc::unbounded_channel();
            let mut keyboards = Vec::new();
            for slot in [1, 3] {
                let reporting = reporting.clone();
                keyboards.push(
                    publish_scripted_channel(
                        &registry,
                        &slot.to_string(),
                        route(slot),
                        move |request| {
                            if request[2] == 0x22 && request[3] >> 4 == 3 {
                                reporting.send((slot, request[6] & 1 != 0)).unwrap();
                            }
                            host_keyboard(request)
                        },
                    )
                    .await,
                );
            }
            let other = HostSwitchLink {
                keyboard: route(3),
                targets: vec![route(4)],
            };
            let (published, links) =
                watch::channel(std::sync::Arc::new(vec![link(2), other.clone()]));
            let linked = LinkedHostSwitch::new(&links);
            let access = ReceiverAccess::default();
            let (_signal, gate) = openlogi_hid::device_io_channel();
            let (stop, shutdown) = oneshot::channel();
            let manager = tokio::spawn(manage(HostSwitchManagerContext {
                links,
                switch_requests: linked.subscribe(),
                channel_pool: openlogi_hid::channel_pool(),
                registry: registry.clone(),
                receiver_access: access.clone(),
                receiver_requests: access.subscribe_requests(),
                device_io: gate,
                shutdown,
            }));
            let first = writes.recv().await.unwrap();
            let second = writes.recv().await.unwrap();
            assert!(
                first.1 && second.1 && first.0 != second.0,
                "both sessions arm"
            );
            if other_away {
                withdraw_scripted_channel(&registry, "3");
                published.send_replace(std::sync::Arc::new(vec![link(2)]));
                // Releasing the old session's lease precedes its completion.
                drop(
                    access
                        .acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![route(3)]))
                        .await,
                );
            }
            let hold = access.try_acquire_for_session(&[route(2)]).unwrap();
            assert!(linked.request(&route(1), host_slot(1)));
            tokio::time::timeout(Duration::from_secs(1), access.requested_for(&route(1)))
                .await
                .expect("another group's session or unreachable restore cannot block the switch");
            assert_eq!(writes.recv().await.unwrap(), (1, false));
            assert_eq!(
                reporting_modes(&keyboards[1].1),
                [true],
                "the other session is never stopped for this transition"
            );

            // HID++ reads use an OS thread. Pause only the lease wait, not I/O.
            tokio::time::pause();
            tokio::time::advance(Duration::from_secs(5)).await;
            tokio::time::resume();
            assert_eq!(
                tokio::time::timeout(Duration::from_secs(1), writes.recv())
                    .await
                    .unwrap()
                    .unwrap(),
                (1, true),
                "expiry withdraws the exclusive request and rearms this group"
            );
            drop(hold);
            if other_away {
                republish_scripted_channel(&registry, "3", &keyboards[1].0);
                published.send_replace(std::sync::Arc::new(vec![link(2), other]));
                // The returning keyboard is first restored, then armed.
                assert_eq!(writes.recv().await.unwrap(), (3, false));
                assert_eq!(writes.recv().await.unwrap(), (3, true));
            }
            assert!(
                !access.subscribe_requests().borrow().any(),
                "a late return cannot revive the request"
            );
            assert_eq!(reporting_modes(&keyboards[0].1), [true, false, true]);
            stop.send(()).unwrap();
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(1), manager)
                    .await
                    .unwrap()
                    .unwrap(),
                ManagerCompletion::Graceful
            ));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_key_press_waiting_for_restore_starts_before_but_never_at_its_deadline() {
        for elapsed in [Duration::from_millis(4999), Duration::from_secs(5)] {
            let mut state = HostSwitchManagerState::new();
            let (stop, _stopped) = oneshot::channel();
            state.slots.push(HostSwitchSlot::Running(RunningSession {
                link: link(2),
                epoch: SessionEpoch(1),
                phase: SessionPhase::Active(stop),
            }));
            state.handle_session_completion(
                SessionCompletion {
                    epoch: SessionEpoch(1),
                    result: Ok(SessionResult {
                        follow_up: HostSwitchFollowUp::Switch(host_slot(2)),
                        failed: false,
                        pending_restore: Some(PendingHostSwitchRestore::detached(route(1))),
                    }),
                },
                &[link(2)],
                false,
            );
            assert!(
                state.begin_transition(false).is_none(),
                "its own restore blocks the key press"
            );
            tokio::time::advance(elapsed).await;
            state.reconcile_transition(&[link(2)], false);
            state.handle_restore_completion(RestoreCompletion {
                epoch: SessionEpoch(1),
                result: Ok(HostSwitchRestoreOutcome::Restored),
            });
            assert_eq!(
                state
                    .begin_transition(false)
                    .map(|intent| intent.host.get()),
                (elapsed < Duration::from_secs(5)).then_some(2)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn exclusive_requests_suppress_only_overlapping_recovery_and_retry_deadlines() {
        for requested in [2, 9] {
            let mut services = services();
            let (events, mut completed) = mpsc::unbounded_channel();
            services.events = events;
            let _exclusive = services
                .receiver_access
                .acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![route(
                    requested,
                )]))
                .await;
            let requests = services
                .receiver_access
                .subscribe_requests()
                .borrow()
                .clone();
            let mut state = HostSwitchManagerState::new();
            let retry_at = Instant::now();
            state.slots.push(HostSwitchSlot::Recovering(Recovery {
                link: link(2),
                epoch: SessionEpoch(1),
                restore: RestorePhase::Ready {
                    token: PendingHostSwitchRestore::detached(route(1)),
                    retry_at,
                },
            }));
            let other = HostSwitchLink {
                keyboard: route(3),
                targets: vec![route(4)],
            };
            state.slots.push(HostSwitchSlot::Restarting {
                link: other.clone(),
                retry_at,
            });
            assert_eq!(
                state.deadline(&requests, true),
                Some(retry_at),
                "at least the disjoint restart remains eligible"
            );
            state.reconcile_recoveries(&[link(2), other], &requests, &services, false);
            assert_eq!(
                state.slots.len(),
                1,
                "the disjoint restart is not held by another request"
            );
            if requested == 2 {
                assert_eq!(state.deadline(&requests, true), None);
                assert!(matches!(
                    state.slots[0],
                    HostSwitchSlot::Recovering(Recovery {
                        restore: RestorePhase::Ready { .. },
                        ..
                    })
                ));
            } else {
                assert!(
                    matches!(
                        tokio::time::timeout(Duration::from_millis(1), completed.recv())
                            .await
                            .unwrap(),
                        Some(ManagerEvent::Restore(_))
                    ),
                    "a disjoint exclusive lease cannot suppress retry"
                );
            }
        }
    }

    #[tokio::test]
    async fn an_unrelated_exclusive_request_does_not_skip_the_held_key_handoff() {
        for (requested, expected) in [
            (2, HostSwitchStopReason::Graceful),
            (9, HostSwitchStopReason::Handoff),
        ] {
            let access = ReceiverAccess::default();
            let _exclusive = access
                .acquire_exclusive(ExclusiveAccessReason::HostTransition(vec![route(
                    requested,
                )]))
                .await;
            let mut state = HostSwitchManagerState::new();
            let (stop, mut stopped) = oneshot::channel();
            state.slots.push(HostSwitchSlot::Running(RunningSession {
                link: link(2),
                epoch: SessionEpoch(1),
                phase: SessionPhase::Active(stop),
            }));
            state.stop_sessions(&[], &access.subscribe_requests().borrow(), false, true);
            assert_eq!(stopped.try_recv().unwrap(), expected);
        }
    }

    #[test]
    fn a_switch_waits_only_for_sessions_and_restores_on_its_paths() {
        for shared in [false, true] {
            for recovering in [false, true] {
                let other = HostSwitchLink {
                    keyboard: route(3),
                    targets: vec![route(if shared { 2 } else { 4 })],
                };
                let mut state = HostSwitchManagerState::new();
                let (stop, _stopped) = oneshot::channel();
                state.slots.push(if recovering {
                    HostSwitchSlot::Recovering(Recovery {
                        link: other,
                        epoch: SessionEpoch(1),
                        restore: RestorePhase::Restoring,
                    })
                } else {
                    HostSwitchSlot::Running(RunningSession {
                        link: other,
                        epoch: SessionEpoch(1),
                        phase: SessionPhase::Active(stop),
                    })
                });
                state.request_switch(&[link(2)], &request(route(1), 1));
                assert_eq!(
                    state.begin_transition(false).is_some(),
                    !shared,
                    "shared={shared}, recovering={recovering}"
                );
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_queued_switch_expires_even_while_device_io_is_suspended() {
        let (published, links) = watch::channel(std::sync::Arc::new(vec![link(2)]));
        let linked = LinkedHostSwitch::new(&links);
        let requests = linked.subscribe();
        assert!(linked.request(&route(1), host_slot(1)));
        let request = requests.borrow().clone().unwrap();
        let mut state = HostSwitchManagerState::new();
        state.request_switch(&published.borrow(), &request);
        assert_eq!(
            state.deadline(&ReceiverRequestState::default(), false),
            Some(Instant::now() + Duration::from_secs(5))
        );
        tokio::time::advance(Duration::from_secs(5)).await;
        state.reconcile_transition(&published.borrow(), false);
        assert!(
            state.transition.is_none(),
            "the deadline discards the request"
        );
        assert!(state.begin_transition(false).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn an_unconsumed_request_keeps_its_original_deadline() {
        let (_published, links) = watch::channel(std::sync::Arc::new(vec![link(2)]));
        let linked = LinkedHostSwitch::new(&links);
        let requests = linked.subscribe();
        assert!(linked.request(&route(1), host_slot(1)));
        tokio::time::advance(Duration::from_secs(5)).await;
        let mut state = HostSwitchManagerState::new();
        state.request_switch(&links.borrow(), &requests.borrow().clone().unwrap());
        assert!(
            state.begin_transition(false).is_none(),
            "receiving is not renewing"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_draining_sessions_late_key_press_cannot_revive_an_expired_switch() {
        let mut state = HostSwitchManagerState::new();
        let (stop, _stopped) = oneshot::channel();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: link(2),
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));
        state.request_switch(&[link(2)], &request(route(1), 2));
        state.stop_sessions(&[], &ReceiverRequestState::default(), false, true);
        tokio::time::advance(Duration::from_secs(5)).await;
        state.reconcile_transition(&[link(2)], false);
        state.handle_session_completion(
            SessionCompletion {
                epoch: SessionEpoch(1),
                result: Ok(SessionResult {
                    follow_up: HostSwitchFollowUp::Switch(host_slot(1)),
                    pending_restore: None,
                    failed: false,
                }),
            },
            &[link(2)],
            false,
        );
        assert!(
            state.begin_transition(false).is_none(),
            "a stale completion cannot create a fresh deadline"
        );
    }

    #[test]
    fn another_groups_completion_cannot_replace_a_queued_switch() {
        let other = HostSwitchLink {
            keyboard: route(3),
            targets: vec![route(4)],
        };
        let published = [link(2), other.clone()];
        let mut state = HostSwitchManagerState::new();
        let (stop, _stopped) = oneshot::channel();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: other,
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));
        state.request_switch(&published, &request(route(1), 2));
        state.handle_session_completion(
            SessionCompletion {
                epoch: SessionEpoch(1),
                result: Ok(SessionResult {
                    follow_up: HostSwitchFollowUp::Switch(host_slot(1)),
                    pending_restore: None,
                    failed: false,
                }),
            },
            &published,
            false,
        );
        assert_eq!(state.begin_transition(false).unwrap().link, link(2));
    }

    #[test]
    fn target_change_drains_old_session_before_successor_can_arm() {
        let (stop, mut stop_rx) = oneshot::channel();
        let mut state = HostSwitchManagerState::new();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: link(2),
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));

        state.stop_sessions(&[link(3)], &ReceiverRequestState::default(), false, false);

        assert_eq!(
            stop_rx
                .try_recv()
                .expect("old session should begin draining"),
            HostSwitchStopReason::Graceful,
        );
        assert!(state.slots.iter().any(|slot| slot.keyboard() == &route(1)));
    }

    #[test]
    fn a_linked_switch_request_from_either_end_queues_the_link() {
        let published = [link(2), link(3)];
        for asking in [route(1), route(3)] {
            let mut state = HostSwitchManagerState::new();
            state.request_switch(&published, &request(asking.clone(), 1));
            let Some(TransitionPhase::Waiting(intent)) = &state.transition else {
                panic!("{asking} queues a transition");
            };
            assert_eq!(intent.host.get(), 1);
            assert!(
                intent.link.keyboard == route(1),
                "the keyboard leads whichever device asked"
            );
        }
        let mut state = HostSwitchManagerState::new();
        state.request_switch(&published, &request(route(9), 1));
        assert!(
            state.transition.is_none(),
            "an unlinked device is not queued"
        );
    }

    #[test]
    fn a_linked_switch_request_waits_for_sessions_and_never_preempts_a_running_switch() {
        let (stop, mut stop_rx) = oneshot::channel();
        let mut state = HostSwitchManagerState::new();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: link(2),
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));
        let request = request(route(2), 2);
        state.request_switch(&[link(2)], &request);
        assert!(
            state.begin_transition(false).is_none(),
            "the keyboard's session restores its host keys first"
        );
        state.stop_sessions(&[], &ReceiverRequestState::default(), false, false);
        assert!(stop_rx.try_recv().is_ok(), "the session is asked to stop");

        state.slots.clear();
        assert_eq!(
            state
                .begin_transition(false)
                .map(|intent| intent.host.get()),
            Some(2)
        );
        state.request_switch(
            &[link(2)],
            &LinkedSwitchRequest {
                host: host_slot(0),
                ..request
            },
        );
        assert!(
            matches!(state.transition, Some(TransitionPhase::Running(_))),
            "a running switch is not replaced"
        );
    }

    #[test]
    fn a_newer_linked_switch_request_outlives_the_restore_of_an_older_one() {
        // A key press asked for host 1 and the session is still restoring the
        // keyboard's host keys when an action asks for host 2.
        let mut state = HostSwitchManagerState::new();
        let (stop, _stopped) = oneshot::channel();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: link(2),
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));
        state.handle_session_completion(
            SessionCompletion {
                epoch: SessionEpoch(1),
                result: Ok(SessionResult {
                    follow_up: HostSwitchFollowUp::Switch(host_slot(1)),
                    pending_restore: Some(PendingHostSwitchRestore::detached(route(1))),
                    failed: false,
                }),
            },
            &[link(2)],
            false,
        );
        state.request_switch(&[link(2)], &request(route(2), 2));

        state.handle_restore_completion(RestoreCompletion {
            epoch: SessionEpoch(1),
            result: Ok(HostSwitchRestoreOutcome::Restored),
        });

        assert_eq!(
            state
                .begin_transition(false)
                .map(|intent| intent.host.get()),
            Some(2),
            "the older request does not replace the newer one"
        );
    }

    #[test]
    fn a_restore_that_began_after_a_newer_request_does_not_replace_it() {
        // A session completion arrives after an action already queued host 2.
        let mut state = HostSwitchManagerState::new();
        state.request_switch(&[link(2)], &request(route(2), 2));
        let (stop, _stopped) = oneshot::channel();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: link(2),
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));
        state.handle_session_completion(
            SessionCompletion {
                epoch: SessionEpoch(1),
                result: Ok(SessionResult {
                    follow_up: HostSwitchFollowUp::Switch(host_slot(1)),
                    pending_restore: Some(PendingHostSwitchRestore::detached(route(1))),
                    failed: false,
                }),
            },
            &[link(2)],
            false,
        );

        state.handle_restore_completion(RestoreCompletion {
            epoch: SessionEpoch(1),
            result: Ok(HostSwitchRestoreOutcome::Restored),
        });

        assert_eq!(
            state
                .begin_transition(false)
                .map(|intent| intent.host.get()),
            Some(2),
            "the key press does not replace the queued request"
        );
    }

    #[test]
    fn a_session_that_ends_on_a_key_press_does_not_replace_a_queued_request() {
        let mut state = HostSwitchManagerState::new();
        let (stop, _stop_rx) = oneshot::channel();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: link(2),
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));
        state.request_switch(&[link(2)], &request(route(2), 2));

        state.handle_session_completion(
            SessionCompletion {
                epoch: SessionEpoch(1),
                result: Ok(SessionResult {
                    follow_up: HostSwitchFollowUp::Switch(host_slot(1)),
                    pending_restore: None,
                    failed: false,
                }),
            },
            &[link(2)],
            false,
        );

        assert_eq!(
            state
                .begin_transition(false)
                .map(|intent| intent.host.get()),
            Some(2),
            "the key press does not replace the queued request"
        );
    }

    #[test]
    fn a_key_press_with_no_request_queued_still_switches() {
        let mut state = HostSwitchManagerState::new();
        let (stop, _stop_rx) = oneshot::channel();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: link(2),
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));

        state.handle_session_completion(
            SessionCompletion {
                epoch: SessionEpoch(1),
                result: Ok(SessionResult {
                    follow_up: HostSwitchFollowUp::Switch(host_slot(1)),
                    pending_restore: None,
                    failed: false,
                }),
            },
            &[link(2)],
            false,
        );

        assert_eq!(
            state
                .begin_transition(false)
                .map(|intent| intent.host.get()),
            Some(1),
            "the press is the only request"
        );
    }

    #[test]
    fn a_linked_switch_request_for_an_unpublished_link_is_refused() {
        let mut state = HostSwitchManagerState::new();
        state.request_switch(&[], &request(route(2), 1));
        assert!(state.transition.is_none());
    }

    #[test]
    fn a_linked_switch_handle_refuses_devices_no_published_link_has() {
        let (links_tx, links) = watch::channel(std::sync::Arc::new(vec![link(2)]));
        let linked = LinkedHostSwitch::new(&links);
        let mut requests = linked.subscribe();
        assert!(!linked.request(&route(9), host_slot(1)));
        assert!(!requests.has_changed().unwrap_or(false));
        assert!(linked.request(&route(2), host_slot(1)));
        let sent = requests.borrow_and_update().clone().unwrap();
        assert_eq!((sent.route, sent.host), (route(2), host_slot(1)));
        links_tx.send_replace(std::sync::Arc::new(Vec::new()));
        assert!(
            !linked.request(&route(2), host_slot(1)),
            "the keyboard went offline"
        );
        assert!(!LinkedHostSwitch::default().request(&route(1), host_slot(0)));
    }

    #[test]
    fn stale_link_invalidates_transition_intent() {
        let mut state = HostSwitchManagerState::new();
        state.transition = Some(TransitionPhase::Waiting(TransitionIntent {
            link: link(2),
            host: host_slot(1),
            expires_at: Instant::now() + SWITCH_REQUEST_TIMEOUT,
        }));

        state.reconcile_transition(&[link(3)], false);
        assert!(state.transition.is_none());
        assert!(state.begin_transition(false).is_none());
    }

    #[test]
    fn restoring_firmware_blocks_a_changed_link_for_the_same_keyboard() {
        let mut state = HostSwitchManagerState::new();
        state.slots.push(HostSwitchSlot::Recovering(Recovery {
            link: link(2),
            epoch: SessionEpoch(1),
            restore: RestorePhase::Restoring,
        }));

        assert!(
            state.owns_keyboard(&link(3).keyboard),
            "target changes must not permit re-arm over pending keyboard firmware"
        );
    }

    #[test]
    fn terminal_completion_waits_for_restore_acknowledgement() {
        let mut state = HostSwitchManagerState::new();
        state.slots.push(HostSwitchSlot::Recovering(Recovery {
            link: link(2),
            epoch: SessionEpoch(1),
            restore: RestorePhase::Restoring,
        }));

        assert!(state.terminal_completion(true).is_none());
        state.handle_restore_completion(RestoreCompletion {
            epoch: SessionEpoch(0),
            result: Ok(HostSwitchRestoreOutcome::Restored),
        });
        assert!(
            state.terminal_completion(true).is_none(),
            "stale completion cannot discard recovery"
        );
        state.handle_restore_completion(RestoreCompletion {
            epoch: SessionEpoch(1),
            result: Ok(HostSwitchRestoreOutcome::Restored),
        });
        assert!(matches!(
            state.terminal_completion(true),
            Some(ManagerCompletion::Graceful)
        ));
    }

    #[tokio::test]
    async fn the_manager_phase_only_moves_forward() {
        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let (events, _events) = mpsc::unbounded_channel();
        let services = SessionServices {
            channel_pool: openlogi_hid::channel_pool(),
            registry: ChannelRegistry::default(),
            receiver_access: ReceiverAccess::default(),
            device_io,
            events,
        };
        let mut state = HostSwitchManagerState::new();
        state.advance_phase(PhaseEvent::SlotsChanged);
        assert!(matches!(state.phase, ManagerPhase::Running));
        state.spawn_successors(&[link(2)], &services);
        assert!(state.has_running_sessions());

        state.advance_phase(PhaseEvent::StopRequested);
        state.limit_owed_restores(&services.device_io);
        assert!(
            matches!(state.phase, ManagerPhase::StoppingSessions),
            "the grace starts only once the last session has ended"
        );

        state.slots.clear();
        state.advance_phase(PhaseEvent::SlotsChanged);
        state.limit_owed_restores(&services.device_io);
        let ManagerPhase::Restoring(grace) = &state.phase else {
            panic!("no session is left to stop");
        };
        let deadline = grace.deadline(Instant::now());
        assert!(deadline.is_some());

        state.spawn_successors(&[link(2)], &services);
        assert!(
            !state.has_running_sessions(),
            "a stopping manager arms nothing"
        );
        for event in [PhaseEvent::SlotsChanged, PhaseEvent::StopRequested] {
            state.advance_phase(event);
            let ManagerPhase::Restoring(grace) = &state.phase else {
                panic!("the phase went back");
            };
            assert_eq!(
                grace.deadline(Instant::now()),
                deadline,
                "the grace restarted"
            );
        }
    }

    #[test]
    fn transition_waits_for_restoration_and_keeps_running_until_acknowledged() {
        let mut state = HostSwitchManagerState::new();
        state.slots.push(HostSwitchSlot::Recovering(Recovery {
            link: link(2),
            epoch: SessionEpoch(1),
            restore: RestorePhase::Restoring,
        }));
        state.transition = Some(TransitionPhase::Waiting(TransitionIntent {
            link: link(2),
            host: host_slot(2),
            expires_at: Instant::now() + SWITCH_REQUEST_TIMEOUT,
        }));
        assert!(state.begin_transition(false).is_none());
        assert!(matches!(
            state.transition,
            Some(TransitionPhase::Waiting(_))
        ));

        state.handle_restore_completion(RestoreCompletion {
            epoch: SessionEpoch(1),
            result: Ok(HostSwitchRestoreOutcome::Restored),
        });
        assert_eq!(state.begin_transition(false).unwrap().host.get(), 2);
        // Another manager wake while switching must not remove Running.
        assert!(state.begin_transition(false).is_none());
        assert!(state.terminal_completion(true).is_none());
        handle_manager_event(&mut state, ManagerEvent::Transition(Ok(())), &[], true);
        assert!(matches!(
            state.terminal_completion(true),
            Some(ManagerCompletion::Graceful)
        ));
    }

    #[tokio::test]
    async fn completed_session_releases_receiver_lease_before_manager_acknowledgement() {
        let access = ReceiverAccess::default();
        let registry = ChannelRegistry::default();
        let (_signal, gate) = openlogi_hid::device_io_channel();
        let (events, mut received) = mpsc::unbounded_channel();
        let services = SessionServices {
            channel_pool: openlogi_hid::channel_pool(),
            registry,
            receiver_access: access.clone(),
            device_io: gate,
            events,
        };
        let _session = spawn_session(
            link(2),
            SessionEpoch(1),
            access.try_acquire_for_session(&link(2).routes()).unwrap(),
            &services,
        );
        let _exclusive = tokio::time::timeout(
            Duration::from_secs(1),
            access.acquire_exclusive(ExclusiveAccessReason::Pairing),
        )
        .await
        .expect("the failed session must release its lease even before the manager consumes Done");
        let Some(ManagerEvent::Session(completion)) = received.recv().await else {
            panic!("expected session completion");
        };
        assert!(completion.result.unwrap().failed);
    }

    #[test]
    fn suspended_device_io_disables_retry_deadlines() {
        let retry_at = Instant::now() + RETRY_DELAY;
        let mut state = HostSwitchManagerState::new();
        state.slots.push(HostSwitchSlot::Restarting {
            link: link(2),
            retry_at,
        });

        assert_eq!(
            state.deadline(&ReceiverRequestState::default(), true),
            Some(retry_at)
        );
        assert_eq!(
            state.deadline(&ReceiverRequestState::default(), false),
            None
        );
    }

    fn departed(
        state: &mut HostSwitchManagerState,
        pending_restore: Option<PendingHostSwitchRestore>,
    ) {
        let (stop, _stop_rx) = oneshot::channel();
        state.slots.push(HostSwitchSlot::Running(RunningSession {
            link: link(2),
            epoch: SessionEpoch(1),
            phase: SessionPhase::Active(stop),
        }));
        state.handle_session_completion(
            SessionCompletion {
                epoch: SessionEpoch(1),
                result: Ok(SessionResult {
                    follow_up: HostSwitchFollowUp::AwaitDeparture,
                    pending_restore,
                    failed: false,
                }),
            },
            &[link(2)],
            false,
        );
    }

    fn services() -> SessionServices {
        let (_signal, gate) = openlogi_hid::device_io_channel();
        let (events, _received) = mpsc::unbounded_channel();
        SessionServices {
            channel_pool: openlogi_hid::channel_pool(),
            registry: ChannelRegistry::default(),
            receiver_access: ReceiverAccess::default(),
            device_io: gate,
            events,
        }
    }

    #[tokio::test]
    async fn a_departing_keyboard_rearms_only_after_its_link_is_unpublished() {
        let mut state = HostSwitchManagerState::new();
        departed(&mut state, None);

        assert!(
            state.transition.is_none(),
            "the session already moved the targets"
        );
        assert!(
            state.owns_keyboard(&route(1)),
            "no successor may arm on a keyboard that is leaving"
        );
        let services = services();
        state.reconcile_recoveries(
            &[link(2)],
            &ReceiverRequestState::default(),
            &services,
            false,
        );
        assert!(
            state.owns_keyboard(&route(1)),
            "the link is still published"
        );

        state.reconcile_recoveries(&[], &ReceiverRequestState::default(), &services, false);
        assert!(
            !state.owns_keyboard(&route(1)),
            "a returning keyboard arms a fresh session"
        );
    }

    #[test]
    fn a_departing_keyboard_rearms_after_the_departure_timeout() {
        let mut state = HostSwitchManagerState::new();
        departed(&mut state, None);
        let Some(HostSwitchSlot::Departing { until, .. }) = state.slots.first() else {
            panic!("a departed session leaves a departing slot");
        };
        assert_eq!(
            state.deadline(&ReceiverRequestState::default(), true),
            Some(*until),
            "the manager wakes when the wait ends"
        );
    }

    #[tokio::test]
    async fn a_departed_restore_waits_for_the_keyboard_to_go() {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb35b,
        };
        let mut state = HostSwitchManagerState::new();
        departed(&mut state, Some(PendingHostSwitchRestore::detached(route)));

        let Some(HostSwitchSlot::Recovering(Recovery {
            restore: RestorePhase::Ready { retry_at, .. },
            ..
        })) = state.slots.first()
        else {
            panic!("a departed session that owes firmware keeps it");
        };
        assert!(
            *retry_at > Instant::now() + RETRY_DELAY,
            "the first retry does not write to a keyboard that is leaving"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn departure_publication_finishes_wait_without_advancing_time() {
        let keyboard = route(1);
        let active = HostSwitchLink {
            keyboard: keyboard.clone(),
            targets: vec![route(2)],
        };
        let (links, mut published) = watch::channel(std::sync::Arc::new(vec![active]));
        let started = Instant::now();
        let waiting = tokio::spawn(async move {
            wait_for_departure(&mut published, &keyboard).await;
            Instant::now()
        });
        tokio::task::yield_now().await;

        links.send_replace(std::sync::Arc::new(Vec::new()));
        tokio::task::yield_now().await;

        assert_eq!(
            waiting.await.expect("departure waiter should finish"),
            started,
            "the link publication should reconcile departure immediately"
        );
    }
}
