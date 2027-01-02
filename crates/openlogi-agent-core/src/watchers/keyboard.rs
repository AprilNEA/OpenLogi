//! Background HID++ key-capture watcher, one session per bound keyboard.
//!
//! Runs [`openlogi_hid::run_keyboard_capture_session`] on a dedicated thread
//! for every keyboard-family device the orchestrator publishes in
//! [`SharedKeyboardSpecs`] — an MX Keys and an MX Creative Keypad, or two
//! keypads, capture side by side — restarts a device's session when its route
//! changes, has it follow its set of bound keys in place, and dispatches each
//! captured key press against the bindings of the device it arrived on
//! through the common action path ([`crate::runtime::ActionDispatcher`]).
//!
//! The mouse capture watcher ([`super::gesture`]) and this one hold *shared*
//! receiver leases, so both run concurrently; pairing still waits for (and
//! excludes) both. Like the gesture watcher, this needs no macOS Accessibility
//! permission — the key events arrive over HID++.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use openlogi_core::binding::{Binding, ButtonId, GKeyProfile, GridKey};
use openlogi_core::bindings::{GamingPress, gaming_press};
use openlogi_core::config::{ConfigKey, GamingKeyMode};
use openlogi_core::device::UnitId;
use openlogi_hid::reprog_controls::ControlId;
use openlogi_hid::{
    CaptureHost, CaptureSessionOutcome, CaptureSessionStop, CapturedInput, DeviceRoute,
    GamingWanted, KeyboardWanted, PendingCaptureRestore, run_keyboard_capture_session,
};
use tokio::sync::{mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use super::capture_manager::{self, CaptureManager, ManagerInputs, PendingRestore};
use super::capture_session::{
    CaptureRecovery, CaptureSession, CaptureSlot, ReconcileAction, settle_capture_task,
};
use super::retry::RETRY_DELAY;
use super::shutdown::{ManagerCompletion, WatcherHandle};
use crate::hardware::{
    DeviceAccess, WriteOrder, WriteTicket, cycle_backlight_effect_in_background,
};
use crate::receiver_access::{ReceiverRequestState, SessionReceiverLease};
use crate::runtime::{ActionDispatcher, CaptureEpoch, CycleBacklightSink, HidppSessionId};

use rearm::{Failure, RearmPacing};

mod rearm;

/// `wanted` and `grid` are not part of the hardware target. When a per-app
/// profile binds a key the device-wide profile leaves native, the running
/// session diverts (or observes) that key in place as the app comes to the
/// front, and hands it back when the app leaves; the keys that stay diverted
/// are not written (#2140). Bindings that only change an already-captured
/// key's action hot-swap without touching firmware. Only a different route or a
/// system resume restarts the session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyboardSpec {
    /// Settings adoption may change this without cycling an unchanged hardware
    /// target.
    pub config_key: ConfigKey,
    /// HID++ route of the keyboard.
    pub route: DeviceRoute,
    /// System resumes so far. The machine's sleep can lose the `0x1d4b` broadcast
    /// that would re-arm a running session, so a resume restarts it.
    pub resumes: u64,
    /// As inventory last saw it. Paces arming only: a running session outlives
    /// the keyboard's naps.
    pub online: bool,
    /// `0x1b04` controls for exactly the bound keys. Empty while
    /// the app in front binds no key of a keyboard that binds keys for other
    /// apps.
    pub wanted: BTreeSet<ControlId>,
    /// Keypad grid keys for exactly the
    /// bound keys. These change no firmware state.
    pub grid: BTreeSet<GridKey>,
    /// The `0x8010` G-key row and the M keys above it. Default for every other
    /// keyboard.
    pub gaming: GamingWanted,
    /// Applies only to a keyboard whose G-key row is taken.
    pub gaming_mode: GamingKeyMode,
    /// Effective per-key immediate or threshold map (per-app overlay applied).
    pub bindings: BTreeMap<ButtonId, Binding>,
    /// The `0x0003` unit ID inventory last reported, so a device write fired
    /// from a key press can refuse a replacement paired into the same route
    /// while the write waited. Unknown for a device never probed.
    pub unit_id: UnitId,
}

/// At most one spec per route.
pub type SharedKeyboardSpecs = watch::Receiver<Arc<Vec<KeyboardSpec>>>;

/// Only a change here restarts the hardware session.
#[derive(Clone, PartialEq, Eq)]
struct KeyboardTarget {
    route: DeviceRoute,
    resumes: u64,
}

impl KeyboardTarget {
    fn for_spec(spec: &KeyboardSpec) -> Self {
        Self {
            route: spec.route.clone(),
            resumes: spec.resumes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct KeyboardDispatchPlan {
    config_key: ConfigKey,
    bindings: BTreeMap<ButtonId, Binding>,
    gaming_mode: GamingKeyMode,
    keys: KeyboardWanted,
}
type RunningKeyboardSession =
    CaptureSession<KeyboardTarget, KeyboardDispatchPlan, CaptureSessionStop>;
type KeyboardSlot =
    CaptureSlot<KeyboardTarget, KeyboardDispatchPlan, PendingRestore, CaptureSessionStop>;

struct KeyboardInput {
    route: DeviceRoute,
    session: HidppSessionId,
    input: CapturedInput,
}

struct KeyboardDone {
    route: DeviceRoute,
    session: HidppSessionId,
    pending_restore: Option<PendingCaptureRestore>,
}

/// An applied backlight-effect cycle reported by the background write, carried
/// with the session that pressed the key so a reply landing after that session
/// left its slot is dropped (see the `Effect` arm of
/// [`KeyboardManagerState::handle_session_event`]).
struct KeyboardEffect {
    route: DeviceRoute,
    session: HidppSessionId,
    effect: u8,
}

/// A resolved [`Action::CycleBacklightEffect`] handed back by the action
/// executor. The common press path resolves it — as a short action, a pulse,
/// or a long-press action — so a key can cycle on its click and still run a
/// long-press action on hold. The pressing HID++ session travels with it: the
/// manager refuses a cycle whose session no longer owns a keyboard slot, so a
/// press queued across a reconnect never switches the replacement session.
struct KeyboardCycle {
    config_key: ConfigKey,
    session: HidppSessionId,
}

enum KeyboardSessionEvent {
    Input(KeyboardInput),
    Done(KeyboardDone),
    Cycle(KeyboardCycle),
    Effect(KeyboardEffect),
}

struct KeyboardManagerState {
    slots: HashMap<DeviceRoute, KeyboardSlot>,
    dispatcher: ActionDispatcher,
    /// Written only from the dispatch plan of each route's session; the session
    /// reads it.
    keys: RouteKeys,
    profiles: GKeyProfiles,
    /// A route's slot holds only what its session owes the firmware, never a
    /// restart deadline.
    rearm: RearmPacing,
    /// Device I/O for keyboard-side actions that never reach the OS hook —
    /// the backlight-effect cycle writes to the device itself.
    access: DeviceAccess,
    /// Requests a ticket per effect cycle, so a cycle lands in the route's
    /// backlight sequence next to the settings writes.
    backlight_order: BacklightOrder,
    /// The event loop's own sender: an applied effect reports back through it
    /// with the requesting session's identity, so the retirement check below
    /// runs on the thread that owns the slots.
    events: mpsc::UnboundedSender<KeyboardSessionEvent>,
    /// Reports each applied backlight effect, for the overlay's indicator.
    backlight_effects: mpsc::UnboundedSender<u8>,
}

/// The shared backlight write order, typed opaquely for the spawn boundary:
/// [`SharedHandles::backlight_order`] hands it over and a cycle takes its
/// place in the route's sequence with a per-press ticket.
pub struct BacklightOrder(pub(crate) WriteOrder);

impl BacklightOrder {
    fn ticket(&self, route: &DeviceRoute) -> WriteTicket {
        self.0.request(route)
    }
}

type RouteKeys = HashMap<DeviceRoute, watch::Sender<KeyboardWanted>>;

fn route_keys<'a>(
    keys: &'a mut RouteKeys,
    route: &DeviceRoute,
) -> &'a watch::Sender<KeyboardWanted> {
    keys.entry(route.clone())
        .or_insert_with(|| watch::Sender::new(KeyboardWanted::default()))
}

struct KeyboardSessionChannels {
    access: DeviceAccess,
    events: mpsc::UnboundedSender<KeyboardSessionEvent>,
}

struct KeyboardManagerContext {
    specs: SharedKeyboardSpecs,
    access: DeviceAccess,
    receiver_requests: watch::Receiver<ReceiverRequestState>,
    dispatcher: ActionDispatcher,
    backlight_order: BacklightOrder,
    events: mpsc::UnboundedSender<KeyboardSessionEvent>,
    event_rx: mpsc::UnboundedReceiver<KeyboardSessionEvent>,
    backlight_effects: mpsc::UnboundedSender<u8>,
    shutdown: oneshot::Receiver<()>,
}

/// Spawn the keyboard-capture manager thread. It owns a current-thread tokio
/// runtime that keeps one capture session pointed at each bound keyboard and
/// dispatches each captured key press.
#[must_use]
pub fn spawn(
    specs: &SharedKeyboardSpecs,
    access: DeviceAccess,
    dispatcher: ActionDispatcher,
    backlight_order: BacklightOrder,
    cycles: &CycleBacklightSink,
    backlight_effects: mpsc::UnboundedSender<u8>,
) -> WatcherHandle {
    let specs = specs.clone();
    let receiver_requests = access.receiver_access.subscribe_requests();
    let (events, event_rx) = mpsc::unbounded_channel();
    // The action executor resolves an effect cycle on the common press path —
    // short, pulse, or long-press placement alike — and hands it back here;
    // the event loop runs the write where the slots are owned. A watcher
    // restart registers the forwarder of its new run, replacing the old one.
    cycles.register({
        let events = events.clone();
        move |config_key, session| {
            events
                .send(KeyboardSessionEvent::Cycle(KeyboardCycle {
                    config_key: config_key.clone(),
                    session: session.clone(),
                }))
                .is_ok()
        }
    });
    WatcherHandle::spawn("openlogi-keyboard-watcher", move |shutdown| {
        manage(KeyboardManagerContext {
            specs,
            access,
            receiver_requests,
            dispatcher,
            backlight_order,
            events,
            event_rx,
            backlight_effects,
            shutdown,
        })
    })
}

fn dispatch_input(
    session: &HidppSessionId,
    input: CapturedInput,
    bindings: &KeyboardDispatchPlan,
    dispatcher: &ActionDispatcher,
) {
    match input {
        CapturedInput::ButtonDown(button) => {
            let binding = bindings.bindings.get(&button);
            if let Some(binding) = binding {
                info!(button = %button, action = %binding.click_action().label(), "keyboard key → handling binding");
            } else {
                debug!(?button, "keyboard key with no binding — ignored");
            }
            dispatcher.try_hidpp_button_down(session, button, binding, None);
        }
        CapturedInput::ButtonUp(button) => {
            dispatcher.try_hidpp_button_up(session, button);
        }
        CapturedInput::ButtonPulse(button) => {
            dispatcher.dispatch_hidpp_button_pulse(
                session,
                button,
                bindings.bindings.get(&button),
                None,
            );
        }
        CapturedInput::Interrupted => dispatcher.cancel_hidpp_session(session),
        CapturedInput::Gesture(..)
        | CapturedInput::Motion { .. }
        | CapturedInput::Scroll { .. }
        | CapturedInput::ButtonDiverted(_)
        | CapturedInput::HeldWheel { .. }
        | CapturedInput::MainWheel { .. }
        | CapturedInput::HostModeEntered => {}
    }
}

/// By route, with the epoch of the session that selected the profile. Only that
/// session reads it back, and only until the keyboard power-cycles: a
/// reconnected, restarted, or woken keyboard starts on M1 like its firmware
/// does, and two keyboards never share one.
#[derive(Debug, Default)]
struct GKeyProfiles(HashMap<DeviceRoute, (CaptureEpoch, GKeyProfile)>);

impl GKeyProfiles {
    fn forget(&mut self, route: &DeviceRoute) {
        self.0.remove(route);
    }

    fn active(&self, route: &DeviceRoute, epoch: CaptureEpoch) -> GKeyProfile {
        match self.0.get(route) {
            Some(&(selected_by, profile)) if selected_by == epoch => profile,
            _ => GKeyProfile::M1,
        }
    }

    fn resolve(
        &mut self,
        route: &DeviceRoute,
        epoch: CaptureEpoch,
        mode: GamingKeyMode,
        input: CapturedInput,
    ) -> Resolved {
        // A power cycle puts the keyboard back on M1 within the same session.
        if matches!(input, CapturedInput::Interrupted) {
            self.forget(route);
        }
        let active = self.active(route, epoch);
        let (button, edge): (ButtonId, fn(ButtonId) -> CapturedInput) = match input {
            CapturedInput::ButtonDown(button) => (button, CapturedInput::ButtonDown),
            CapturedInput::ButtonUp(button) => (button, CapturedInput::ButtonUp),
            CapturedInput::ButtonPulse(button) => (button, CapturedInput::ButtonPulse),
            other => return Resolved::Dispatch(other),
        };
        match gaming_press(button, mode, active) {
            GamingPress::Dispatch(button) => Resolved::Dispatch(edge(button)),
            // The release of a profile key ends nothing it started.
            GamingPress::SelectProfile(_) if matches!(input, CapturedInput::ButtonUp(_)) => {
                Resolved::Ignored
            }
            GamingPress::SelectProfile(profile) if profile == active => Resolved::Ignored,
            GamingPress::SelectProfile(profile) => {
                self.0.insert(route.clone(), (epoch, profile));
                Resolved::SelectedProfile
            }
        }
    }
}

#[derive(Debug, PartialEq)]
enum Resolved {
    Dispatch(CapturedInput),
    SelectedProfile,
    Ignored,
}

fn wanted_sessions(
    requests: &ReceiverRequestState,
    specs: &[KeyboardSpec],
) -> Vec<(KeyboardTarget, KeyboardDispatchPlan)> {
    specs
        .iter()
        .filter(|spec| !requests.covers(&spec.route))
        .map(|spec| {
            (
                KeyboardTarget::for_spec(spec),
                KeyboardDispatchPlan {
                    config_key: spec.config_key.clone(),
                    bindings: spec.bindings.clone(),
                    gaming_mode: spec.gaming_mode,
                    keys: KeyboardWanted {
                        controls: spec.wanted.clone(),
                        grid: spec.grid.clone(),
                        gaming: spec.gaming.clone(),
                    },
                },
            )
        })
        .collect()
}

fn wanted_for<'a>(
    wanted: &'a [(KeyboardTarget, KeyboardDispatchPlan)],
    route: &DeviceRoute,
) -> Option<(&'a KeyboardTarget, &'a KeyboardDispatchPlan)> {
    wanted
        .iter()
        .find(|(target, _)| target.route == *route)
        .map(|(target, dispatch)| (target, dispatch))
}

/// Answers whether the hot swap handed the G-key row over or back, or changed
/// what M1–M3 do: the M profile the agent selected then no longer describes the
/// keyboard, whose own M keys may have run meanwhile.
fn reconcile_session(
    running: &mut RunningKeyboardSession,
    wanted: Option<(&KeyboardTarget, &KeyboardDispatchPlan)>,
    dispatcher: &ActionDispatcher,
    keys: &watch::Sender<KeyboardWanted>,
) -> bool {
    let gaming = |plan: &KeyboardDispatchPlan| (plan.keys.gaming.take_g_row, plan.gaming_mode);
    let before = gaming(running.dispatch());
    let action = running.reconcile_with(wanted, |_, _| CaptureSessionStop::Shutdown);
    if action != ReconcileAction::None {
        dispatcher.cancel_hidpp_session(running.id());
    }
    if action == ReconcileAction::DispatchChanged {
        let config_key = running.dispatch().config_key.clone();
        running.rekey(&config_key);
        let wanted = &running.dispatch().keys;
        keys.send_if_modified(|current| {
            let changed = current != wanted;
            if changed {
                current.clone_from(wanted);
            }
            changed
        });
    }
    action == ReconcileAction::DispatchChanged && gaming(running.dispatch()) != before
}

/// Input calls this before dispatch so an event cannot slip between publishing
/// a hot binding update and processing its notification.
fn reconcile_published_session(
    route: &DeviceRoute,
    running: &mut RunningKeyboardSession,
    receiver_requests: &watch::Receiver<ReceiverRequestState>,
    specs: &SharedKeyboardSpecs,
    dispatcher: &ActionDispatcher,
    keys: &watch::Sender<KeyboardWanted>,
) -> bool {
    let wanted = wanted_sessions(&receiver_requests.borrow(), &specs.borrow());
    reconcile_session(running, wanted_for(&wanted, route), dispatcher, keys)
}

/// A restore on a keyboard that an exclusive operation holds stays owed. Returns
/// the leases of the others.
async fn retry_pending_restores(
    slots: &mut HashMap<DeviceRoute, KeyboardSlot>,
    access: &DeviceAccess,
    now: tokio::time::Instant,
) -> Vec<SessionReceiverLease> {
    let mut leases = Vec::new();
    let due: Vec<_> = slots
        .iter()
        .filter(|(_, slot)| {
            slot.recovery()
                .and_then(|recovery| recovery.pending_restore.as_ref())
                .is_some_and(|pending| pending.retry_at <= now)
        })
        .map(|(route, _)| route.clone())
        .collect();
    for route in due {
        let Some(lease) = access
            .receiver_access
            .try_acquire_for_session(std::slice::from_ref(&route))
        else {
            continue;
        };
        leases.push(lease);
        let Some(KeyboardSlot::Recovering(mut recovery)) = slots.remove(&route) else {
            continue;
        };
        let Some(pending) = recovery.pending_restore.take() else {
            slots.insert(route, KeyboardSlot::Recovering(recovery));
            continue;
        };
        if let CaptureSessionOutcome::RestorePending(token) =
            pending.token.retry(&access.registry).await
        {
            recovery.pending_restore = Some(PendingRestore {
                token,
                retry_at: tokio::time::Instant::now() + RETRY_DELAY,
            });
        }
        if !recovery.is_empty() {
            slots.insert(route, KeyboardSlot::Recovering(recovery));
        }
    }
    leases
}

/// `None` while an exclusive request or suspended device I/O parks the work.
fn next_deadline(
    requests: &ReceiverRequestState,
    device_io_allowed: bool,
    slots: &HashMap<DeviceRoute, KeyboardSlot>,
    rearm: &RearmPacing,
) -> Option<tokio::time::Instant> {
    if requests.any() || !device_io_allowed {
        return None;
    }
    slots
        .values()
        .filter_map(KeyboardSlot::recovery)
        .filter_map(|recovery| recovery.next_deadline(|pending| pending.retry_at))
        .chain(
            // A route that still owes a restore cannot arm however due it is.
            rearm
                .deadlines()
                .filter(|(route, _)| !slots.contains_key(*route))
                .map(|(_, until)| until),
        )
        .min()
}

impl KeyboardManagerState {
    fn new(
        dispatcher: ActionDispatcher,
        access: DeviceAccess,
        backlight_order: BacklightOrder,
        events: mpsc::UnboundedSender<KeyboardSessionEvent>,
        backlight_effects: mpsc::UnboundedSender<u8>,
    ) -> Self {
        Self {
            slots: HashMap::new(),
            dispatcher,
            keys: HashMap::new(),
            profiles: GKeyProfiles::default(),
            rearm: RearmPacing::default(),
            access,
            backlight_order,
            events,
            backlight_effects,
        }
    }

    /// A later session on a forgotten route starts from its own plan.
    fn forget_idle_routes(&mut self) {
        let tracked =
            |route: &DeviceRoute| self.slots.contains_key(route) || self.rearm.contains(route);
        self.keys.retain(|route, _| tracked(route));
        self.profiles.0.retain(|route, _| tracked(route));
    }
}

impl CaptureManager for KeyboardManagerState {
    type Published = Arc<Vec<KeyboardSpec>>;
    type Event = KeyboardSessionEvent;
    type Channels = KeyboardSessionChannels;

    fn deadline(
        &self,
        requests: &ReceiverRequestState,
        device_io_allowed: bool,
        _published: &Self::Published,
    ) -> Option<tokio::time::Instant> {
        next_deadline(requests, device_io_allowed, &self.slots, &self.rearm)
    }

    fn expedite_pending_restores(&mut self) {
        capture_manager::expedite_pending_restores(
            self.slots
                .values_mut()
                .filter_map(CaptureSlot::recovery_mut),
        );
    }

    fn has_pending_restores(&self) -> bool {
        capture_manager::has_pending_restores(self.slots.values().filter_map(CaptureSlot::recovery))
    }

    async fn reconcile(
        &mut self,
        requests: &ReceiverRequestState,
        published: &Self::Published,
        channels: &KeyboardSessionChannels,
    ) {
        let now = tokio::time::Instant::now();
        let wanted = wanted_sessions(requests, published);
        for (route, slot) in &mut self.slots {
            if let Some(running) = slot.session_mut()
                && reconcile_session(
                    running,
                    wanted_for(&wanted, route),
                    &self.dispatcher,
                    route_keys(&mut self.keys, route),
                )
            {
                self.profiles.forget(route);
            }
        }
        // A keyboard no longer published needs no restart, but the restore its
        // slot owes remains mandatory.
        let online = |route: &DeviceRoute| {
            published
                .iter()
                .find(|spec| spec.route == *route)
                .map(|spec| spec.online)
        };
        self.rearm.follow(online, now);
        self.forget_idle_routes();

        // Keep the leases through successor spawning, so a due retry hands its
        // receiver access straight to the re-armed session. A keyboard's
        // restore stays on its own route.
        let _restored = retry_pending_restores(&mut self.slots, &channels.access, now).await;

        for (target, dispatch) in wanted {
            if self
                .slots
                .get(&target.route)
                .is_some_and(|slot| match slot {
                    KeyboardSlot::Running(_) => true,
                    KeyboardSlot::Recovering(recovery) => recovery.blocks_restart(now),
                })
                || self.rearm.blocks(&target.route, now)
            {
                continue;
            }
            let route = target.route.clone();
            let Some(lease) = channels
                .access
                .receiver_access
                .try_acquire_for_session(std::slice::from_ref(&route))
            else {
                self.rearm.postponed(&route, now);
                continue;
            };
            let keys = route_keys(&mut self.keys, &route);
            let session = spawn_session(target, dispatch, lease, channels, keys);
            self.rearm.started(&route);
            self.slots.insert(route, KeyboardSlot::running(session));
        }
    }

    fn handle_session_event(
        &mut self,
        event: KeyboardSessionEvent,
        device_io_allowed: bool,
        receiver_requests: &watch::Receiver<ReceiverRequestState>,
        specs: &SharedKeyboardSpecs,
    ) -> bool {
        match event {
            KeyboardSessionEvent::Input(input) => {
                let route = &input.route;
                if device_io_allowed
                    && let Some(running) = self
                        .slots
                        .get_mut(route)
                        .and_then(KeyboardSlot::session_mut)
                    && reconcile_published_session(
                        route,
                        running,
                        receiver_requests,
                        specs,
                        &self.dispatcher,
                        route_keys(&mut self.keys, route),
                    )
                {
                    self.profiles.forget(route);
                }

                let Some(running) = self
                    .slots
                    .get(route)
                    .and_then(KeyboardSlot::session)
                    .filter(|running| running.owns(&input.session))
                else {
                    self.dispatcher.cancel_hidpp_session(&input.session);
                    debug!(
                        epoch = %input.session.epoch(),
                        "input from a stale keyboard session — ignored"
                    );
                    return false;
                };
                let dispatch = running.dispatch();
                match self.profiles.resolve(
                    route,
                    running.id().epoch(),
                    dispatch.gaming_mode,
                    input.input,
                ) {
                    Resolved::Dispatch(resolved) => {
                        // Every resolved press takes the common path, cycles
                        // included: intercepting a ButtonDown here would skip
                        // the shared press timer, and a long press sharing the
                        // key with a short cycle would never run. The cycle
                        // reaches this watcher as a `Cycle` event once the
                        // runtime resolves the action.
                        dispatch_input(running.id(), resolved, dispatch, &self.dispatcher);
                    }
                    // G-keys held under the old profile would release as the
                    // new profile's: end them here instead. Other keys are
                    // bound the same in every profile and keep running.
                    Resolved::SelectedProfile => {
                        self.dispatcher.cancel_hidpp_g_keys(running.id());
                    }
                    Resolved::Ignored => {}
                }
                false
            }
            KeyboardSessionEvent::Done(done) => {
                // Input and Done share this queue, and the forwarding task is
                // drained before Done is sent. A tracked draining session
                // therefore remains the sole input owner until firmware
                // restoration is complete.
                let now = tokio::time::Instant::now();
                let pending_restore = done.pending_restore.map(|token| PendingRestore {
                    token,
                    retry_at: now + RETRY_DELAY,
                });
                let Some(slot) = self.slots.get_mut(&done.route) else {
                    return false;
                };
                let Some((dispatch_session, unexpected)) =
                    slot.complete(&done.session, pending_restore, None)
                else {
                    return false;
                };
                if unexpected && device_io_allowed {
                    let offline = specs
                        .borrow()
                        .iter()
                        .any(|spec| spec.route == done.route && !spec.online);
                    let failure = if offline {
                        self.rearm.failed_offline(&done.route, now)
                    } else {
                        self.rearm.failed_online(&done.route, now)
                    };
                    match failure {
                        Failure::First => warn!(
                            route = ?done.route,
                            offline,
                            "keyboard capture session ended unexpectedly, delaying re-arm"
                        ),
                        Failure::StillOffline => {
                            debug!(route = ?done.route, "keyboard is still offline, delaying re-arm");
                        }
                    }
                } else {
                    self.rearm.stopped(&done.route);
                }
                let recovery_finished = slot.recovery().is_some_and(CaptureRecovery::is_empty);
                self.dispatcher.cancel_hidpp_session(&dispatch_session);
                if recovery_finished {
                    self.slots.remove(&done.route);
                    self.forget_idle_routes();
                }
                true
            }
            KeyboardSessionEvent::Cycle(cycle) => {
                self.handle_backlight_cycle(&cycle, device_io_allowed, specs)
            }
            KeyboardSessionEvent::Effect(report) => self.handle_effect_report(&report),
        }
    }

    async fn drain_for_shutdown(
        &mut self,
        event_rx: &mut mpsc::UnboundedReceiver<KeyboardSessionEvent>,
        receiver_requests: &watch::Receiver<ReceiverRequestState>,
        specs: &SharedKeyboardSpecs,
        channels: &KeyboardSessionChannels,
    ) {
        for (route, slot) in &mut self.slots {
            if let Some(running) = slot.session_mut() {
                reconcile_session(
                    running,
                    None,
                    &self.dispatcher,
                    route_keys(&mut self.keys, route),
                );
            }
        }
        while self.slots.values().any(|slot| slot.session().is_some()) {
            let Some(event) = event_rx.recv().await else {
                break;
            };
            self.handle_session_event(
                event,
                channels.access.device_io.allows_io(),
                receiver_requests,
                specs,
            );
        }

        if self.has_pending_restores() {
            warn!("keyboard watcher is waiting for pending firmware restoration before stopping");
        }
        let mut device_io = channels.access.device_io.clone();
        let unpublished = Arc::new(Vec::new());
        while self.has_pending_restores() {
            if !device_io.allows_io() && !device_io.wait_until_allowed().await {
                // A closed suspended gate cannot prove firmware is native. The
                // process lifecycle bounds terminal exits; confirmed replacement
                // deliberately remains here rather than losing these tokens.
                std::future::pending::<()>().await;
            }
            self.expedite_pending_restores();
            let requests = receiver_requests.borrow().clone();
            self.reconcile(&requests, &unpublished, channels).await;
            if self.has_pending_restores() {
                tokio::time::sleep(RETRY_DELAY).await;
            }
        }
    }
}

impl KeyboardManagerState {
    fn handle_backlight_cycle(
        &mut self,
        cycle: &KeyboardCycle,
        device_io_allowed: bool,
        specs: &SharedKeyboardSpecs,
    ) -> bool {
        if !device_io_allowed {
            debug!("backlight effect cycle while device I/O is suspended — ignored");
            return false;
        }
        // The session that pressed the key must still own a keyboard slot:
        // a press queued while the keyboard reconnected or moved routes is
        // retired and rejected before it takes a write ticket, so the old
        // press can never switch the session that replaced it. The route and
        // unit ID come from the spec the owning session is running on.
        let Some((route, unit_id)) = specs
            .borrow()
            .iter()
            .find(|spec| {
                spec.config_key == cycle.config_key
                    && self
                        .slots
                        .get(&spec.route)
                        .and_then(KeyboardSlot::session)
                        .is_some_and(|running| running.owns(&cycle.session))
            })
            .map(|spec| (spec.route.clone(), spec.unit_id))
        else {
            debug!(
                config = %cycle.config_key,
                "backlight effect cycle from a session that no longer owns its keyboard — ignored"
            );
            return false;
        };
        info!(route = ?route, "keyboard action → cycling backlight effect");
        // The write's own preflight compares this identity against the
        // `0x0003` unit ID it reads before it writes, so a receiver slot
        // re-paired while the queued cycle waited is never switched.
        let reported_route = route.clone();
        let reported_session = cycle.session.clone();
        let events = self.events.clone();
        cycle_backlight_effect_in_background(
            self.access.op(&route),
            self.backlight_order.ticket(&route),
            unit_id,
            move |effect| {
                // Routed through the event loop, not published directly: the
                // loop drops the report once the session that asked for it no
                // longer owns its slot.
                let _ = events.send(KeyboardSessionEvent::Effect(KeyboardEffect {
                    route: reported_route,
                    session: reported_session,
                    effect,
                }));
            },
        );
        false
    }

    fn handle_effect_report(&self, report: &KeyboardEffect) -> bool {
        // The completion carries only an effect byte: without the requesting
        // session's identity a delayed write would show a replaced session's
        // indicator. Publishing requires the session that pressed the key to
        // still own its slot.
        if self
            .slots
            .get(&report.route)
            .and_then(KeyboardSlot::session)
            .is_some_and(|running| running.owns(&report.session))
        {
            // Unbounded and low-frequency: a full channel only means the
            // indicator host is gone.
            let _ = self.backlight_effects.send(report.effect);
        } else {
            debug!(
                route = %report.route,
                "backlight effect from a retired session — ignored"
            );
        }
        false
    }
}

async fn manage(context: KeyboardManagerContext) -> ManagerCompletion {
    let KeyboardManagerContext {
        specs,
        access,
        receiver_requests,
        dispatcher,
        backlight_order,
        events,
        event_rx,
        backlight_effects,
        shutdown,
    } = context;
    let registry_changes = access.registry.subscribe();
    let device_io = access.device_io.clone();
    let channels = KeyboardSessionChannels {
        access: access.clone(),
        events: events.clone(),
    };
    capture_manager::run(
        KeyboardManagerState::new(
            dispatcher,
            access,
            backlight_order,
            events,
            backlight_effects,
        ),
        ManagerInputs {
            channels,
            published: specs,
            receiver_requests,
            registry_changes,
            device_io,
            events: event_rx,
            shutdown,
        },
    )
    .await
}

fn spawn_session(
    target: KeyboardTarget,
    dispatch: KeyboardDispatchPlan,
    receiver_lease: SessionReceiverLease,
    channels: &KeyboardSessionChannels,
    keys: &watch::Sender<KeyboardWanted>,
) -> RunningKeyboardSession {
    let (stop_tx, stop_rx) = oneshot::channel();
    let slot = Arc::clone(&channels.access.channel);
    let session_registry = channels.access.registry.clone();
    let id = HidppSessionId::new(&dispatch.config_key);
    let (sink, session_rx) = mpsc::unbounded_channel();
    let forward = spawn_input_forwarder(
        target.route.clone(),
        id.clone(),
        session_rx,
        channels.events.clone(),
    );
    let session_events = channels.events.clone();
    let done_id = id.clone();
    let route = target.route.clone();
    keys.send_replace(dispatch.keys.clone());
    let wanted = keys.subscribe();
    let device_io = channels.access.device_io.clone();
    // The session body runs in a task of its own so that even a panic in it
    // still reaches the completion report below (`settle_capture_task`).
    let session_task = tokio::spawn(async move {
        let _receiver_lease = receiver_lease;
        match run_keyboard_capture_session(
            route,
            wanted,
            CaptureHost {
                sink,
                shutdown: stop_rx,
                channel_slot: slot,
                registry: &session_registry,
                device_io,
            },
        )
        .await
        {
            Ok(CaptureSessionOutcome::Restored) => None,
            Ok(CaptureSessionOutcome::RestorePending(pending)) => Some(pending),
            Err(failure) => {
                let (error, pending) = failure.into_parts();
                debug!(%error, "keyboard capture session ended");
                pending
            }
        }
    });
    tokio::spawn(complete_session(
        session_task,
        forward,
        session_events,
        target.route.clone(),
        done_id,
    ));
    CaptureSession::active(id, target, dispatch, stop_tx)
}

/// The sender closes only after the device listener has been dropped.
fn spawn_input_forwarder(
    route: DeviceRoute,
    session: HidppSessionId,
    mut inputs: mpsc::UnboundedReceiver<CapturedInput>,
    events: mpsc::UnboundedSender<KeyboardSessionEvent>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(input) = inputs.recv().await {
            let _ = events.send(KeyboardSessionEvent::Input(KeyboardInput {
                route: route.clone(),
                session: session.clone(),
                input,
            }));
        }
    })
}

/// Apart from [`spawn_session`] so the path a panicking body takes can be
/// driven in a test without a device.
async fn complete_session(
    session_task: tokio::task::JoinHandle<Option<PendingCaptureRestore>>,
    forward: tokio::task::JoinHandle<()>,
    events: mpsc::UnboundedSender<KeyboardSessionEvent>,
    route: DeviceRoute,
    session: HidppSessionId,
) {
    let pending_restore = settle_capture_task(session_task, "keyboard").await;
    // The device layer drops its listener only after restoration. Draining
    // the forwarder before Done preserves every input accepted while
    // diversion was still active ahead of the ownership boundary.
    let _ = forward.await;
    let _ = events.send(KeyboardSessionEvent::Done(KeyboardDone {
        route,
        session,
        pending_restore,
    }));
}

#[cfg(test)]
mod tests;
