//! Background HID++ control-capture watcher, one session per online device.
//!
//! Runs [`openlogi_hid::run_capture_session`] concurrently for every device in
//! the shared capture-plan list (not just the GUI's selection), restarts a
//! session when its device's plan — route, diverted controls, thumb-wheel
//! arming — changes, and dispatches each captured input against the binding
//! maps of the device it arrived on:
//!
//! - a gesture swipe through the gesture binding map,
//! - a DPI/ModeShift or thumb-wheel-tap press through the button binding map,
//! - thumb-wheel rotation through the
//!   [`ThumbwheelScrollUp`](openlogi_core::binding::ButtonId::ThumbwheelScrollUp) /
//!   [`ThumbwheelScrollDown`](openlogi_core::binding::ButtonId::ThumbwheelScrollDown)
//!   bindings — either re-synthesised as continuous, sensitivity-scaled scroll
//!   or accumulated into a custom action,
//!
//! all via the common [`crate::runtime::ActionDispatcher`].
//!
//! Unlike the CGEventTap hook, this needs no macOS Accessibility permission —
//! the events arrive over HID++, and the bound action is synthesised the same
//! way regardless.

mod dispatch;

use std::collections::HashMap;
use std::sync::Arc;

use openlogi_core::binding::ButtonId;
use openlogi_core::config::MomentumParams;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_core::scroll::ScrollDelta;
use openlogi_hid::{
    CaptureHost, CaptureSessionOutcome, CaptureSessionStop, CapturedInput, DeviceRoute,
    PendingCaptureRestore, run_capture_session,
};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use self::dispatch::{InputDispatcher, LiveDrags, SharedDragOutput};
use super::capture_manager::{
    self, CaptureManager, ManagerInputs, OwedRestore, PendingRestore, RestoreGrace,
};
use super::capture_session::{
    CaptureRecovery, CaptureSession, CaptureSlot, ReconcileAction, settle_capture_task,
};
use super::retry::{RETRY_DELAY, wait_for_deadline};
use super::shutdown::{ManagerCompletion, WatcherHandle};
use crate::capture_plan::{
    CapturePublication, CaptureTarget, DeviceCapturePlan, DispatchPlan, SharedCapturePlans,
};
use crate::hardware::DeviceAccess;
use crate::receiver_access::{ReceiverAccess, ReceiverRequestState, SessionReceiverLease};
use crate::runtime::hook::SharedHookMaps;
use crate::runtime::scroll::ScrollInputHandle;
use crate::runtime::{ActionDispatcher, HidppSessionId};

/// Output capabilities shared by every HID++ gesture capture session.
#[derive(Clone)]
pub struct GestureOutputs {
    actions: ActionDispatcher,
    scroll: ScrollInputHandle,
    hook_maps: SharedHookMaps,
    /// Where drag holds play their trackpad gestures.
    drags: SharedDragOutput,
}

impl GestureOutputs {
    /// Build gesture outputs backed by the shared action and scroll runtimes.
    #[must_use]
    pub fn new(
        actions: ActionDispatcher,
        scroll: ScrollInputHandle,
        hook_maps: SharedHookMaps,
    ) -> Self {
        Self {
            actions,
            scroll,
            hook_maps,
            drags: Arc::new(LiveDrags),
        }
    }

    fn cancel_session(&self, session: &HidppSessionId) {
        self.actions.cancel_hidpp_session(session);
        self.scroll.cancel_hidpp_session(session);
    }

    fn post_scroll(&self, session: &HidppSessionId, delta: ScrollDelta) {
        if !self.scroll.try_hidpp_scroll(session, delta) {
            // HID++ diversion consumed the physical input already, so direct
            // synthesis is this source's fail-open path.
            openlogi_inject::post_scroll(delta);
        }
    }

    fn post_main_wheel_scroll(
        &self,
        session: &HidppSessionId,
        delta: ScrollDelta,
        momentum: Option<MomentumParams>,
    ) {
        if let Err(direct) = self.scroll.try_hidpp_wheel_scroll(session, delta, momentum) {
            // As for `post_scroll`: the wheel no longer scrolls by itself.
            // `direct` is already scaled by the wheel's sensitivity.
            openlogi_inject::post_scroll(direct);
        }
    }
}

/// Spawn the capture-manager thread. It owns a current-thread tokio runtime that
/// keeps one capture session per device in the capture plans and dispatches
/// each captured input.
#[must_use]
pub fn spawn(
    capture_plans: &SharedCapturePlans,
    access: DeviceAccess,
    outputs: GestureOutputs,
) -> WatcherHandle {
    let plans = capture_plans.clone();
    let receiver_requests = access.receiver_access.subscribe_requests();
    WatcherHandle::spawn("openlogi-gesture-watcher", move |shutdown| {
        manage(GestureManagerContext {
            capture_plans: plans,
            access,
            receiver_requests,
            outputs,
            shutdown,
        })
    })
}

type RunningSession = CaptureSession<CaptureTarget, DispatchPlan, CaptureSessionStop>;
type GestureSlot = CaptureSlot<CaptureTarget, DispatchPlan, GestureRestore, CaptureSessionStop>;

enum GestureRestore {
    Ready(PendingRestore),
    Running {
        id: HidppSessionId,
        routes: Vec<DeviceRoute>,
    },
}

impl OwedRestore for GestureRestore {
    fn waiting_mut(&mut self) -> Option<&mut PendingRestore> {
        match self {
            Self::Ready(pending) => Some(pending),
            Self::Running { .. } => None,
        }
    }
}

struct CapturedEvent {
    physical_key: PhysicalDeviceKey,
    session: HidppSessionId,
    input: CapturedInput,
}

struct SessionDone {
    physical_key: PhysicalDeviceKey,
    session: HidppSessionId,
    pending_restore: Option<PendingCaptureRestore>,
}

enum SessionEvent {
    Input(CapturedEvent),
    Done(SessionDone),
    Restored(SessionDone),
}

struct GestureManagerState {
    slots: HashMap<PhysicalDeviceKey, GestureSlot>,
    input_dispatcher: InputDispatcher,
}

#[derive(Clone)]
struct SessionChannels {
    events: mpsc::UnboundedSender<SessionEvent>,
    access: DeviceAccess,
    hook_maps: SharedHookMaps,
}

struct GestureManagerContext {
    capture_plans: SharedCapturePlans,
    access: DeviceAccess,
    receiver_requests: watch::Receiver<ReceiverRequestState>,
    outputs: GestureOutputs,
    shutdown: oneshot::Receiver<()>,
}

/// The session's own forwarder and completion tasks write this, not the manager
/// loop. The hook must know a button's owner before the kernel's echo of the
/// button's first press arrives (#2158), before the manager processes its input.
#[derive(Clone)]
struct DivertedButtonRecord {
    hook_maps: SharedHookMaps,
    session: HidppSessionId,
    route: DeviceRoute,
}

impl DivertedButtonRecord {
    fn record(&self, button: ButtonId) {
        if let Ok(mut maps) = self.hook_maps.write() {
            maps.diverted_buttons
                .record(&self.session, &self.route, button);
        }
    }

    /// Called once the session's task has ended and its inputs are drained, so
    /// it reports no more.
    fn release(&self) {
        if let Ok(mut maps) = self.hook_maps.write() {
            maps.diverted_buttons.release(&self.session);
        }
    }
}

/// The sender closes only after the device listener has been dropped. A
/// diverted-button report goes into `diverted` instead, before any press the
/// session reports after it is forwarded.
fn spawn_input_forwarder(
    physical_key: PhysicalDeviceKey,
    session: HidppSessionId,
    mut inputs: mpsc::UnboundedReceiver<CapturedInput>,
    events: mpsc::UnboundedSender<SessionEvent>,
    diverted: DivertedButtonRecord,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(input) = inputs.recv().await {
            if let CapturedInput::ButtonDiverted(button) = input {
                diverted.record(button);
                continue;
            }
            let _ = events.send(SessionEvent::Input(CapturedEvent {
                physical_key: physical_key.clone(),
                session: session.clone(),
                input,
            }));
        }
    })
}

/// Report completion only after every input accepted by the device listener
/// has reached the manager's event channel, and the hook has been handed back
/// the buttons the session diverted.
async fn report_done_after_inputs(
    forward_task: tokio::task::JoinHandle<()>,
    events: mpsc::UnboundedSender<SessionEvent>,
    done: SessionDone,
    diverted: DivertedButtonRecord,
) {
    if let Err(error) = forward_task.await {
        debug!(%error, "capture input forwarder ended unexpectedly");
    }
    diverted.release();
    let _ = events.send(SessionEvent::Done(done));
}

/// Apart from [`spawn_session`] so the path a panicking body takes can be
/// driven in a test without a device.
async fn complete_session(
    session_task: tokio::task::JoinHandle<Option<PendingCaptureRestore>>,
    forward_task: tokio::task::JoinHandle<()>,
    events: mpsc::UnboundedSender<SessionEvent>,
    physical_key: PhysicalDeviceKey,
    session: HidppSessionId,
    diverted: DivertedButtonRecord,
) {
    let pending_restore = settle_capture_task(session_task, "gesture").await;
    // Use the same channel as input so completion follows every diverted
    // report accepted before the listener was dropped.
    report_done_after_inputs(
        forward_task,
        events,
        SessionDone {
            physical_key,
            session,
            pending_restore,
        },
        diverted,
    )
    .await;
}

/// An active session follows compatible plan updates; a deliberately stopped
/// session keeps its frozen plan and remains admissible until its task reports
/// that native firmware reporting has been restored.
fn dispatch_context_for<'a>(
    input_session: &HidppSessionId,
    live: Option<&'a RunningSession>,
) -> Option<(&'a HidppSessionId, &'a DispatchPlan)> {
    live.filter(|session| session.owns(input_session))
        .map(|session| (session.id(), session.dispatch()))
}

/// An exclusive request withdraws the sessions on the devices it takes, so
/// normal teardown restores their controls.
fn wanted_sessions<'a>(
    requests: &ReceiverRequestState,
    published: &'a CapturePublication,
) -> Vec<&'a DeviceCapturePlan> {
    published
        .plans()
        .iter()
        .filter(|plan| !requests.covers(&plan.target.route))
        .collect()
}

/// The plans may still differ in the pointer context they were selected for.
fn same_bindings(a: &DispatchPlan, b: &DispatchPlan) -> bool {
    let DispatchPlan {
        config_key,
        bindings,
        gesture_bindings,
        side_gesture_bindings,
        thumbwheel_sensitivity,
        invert_wheel,
        momentum,
        pointer: _,
        shift_bindings,
    } = a;
    *config_key == b.config_key
        && *bindings == b.bindings
        && *gesture_bindings == b.gesture_bindings
        && *side_gesture_bindings == b.side_gesture_bindings
        && *thumbwheel_sensitivity == b.thumbwheel_sensitivity
        && *invert_wheel == b.invert_wheel
        && *momentum == b.momentum
        && *shift_bindings == b.shift_bindings
}

fn reconcile_session(
    session: &mut RunningSession,
    wanted: Option<(&CaptureTarget, &DispatchPlan)>,
    dispatcher: &mut InputDispatcher,
) {
    // A swipe that switches desktops moves the pointer onto another window,
    // republishing an otherwise identical plan. Keep the hold so the same
    // press can chain further swipes (#1634).
    let pointer_only = wanted.is_some_and(|(_, plan)| same_bindings(session.dispatch(), plan));
    if session.reconcile_with(wanted, stop_for_target_change) == ReconcileAction::DispatchChanged {
        if !pointer_only {
            dispatcher.cancel_session(session.id());
        }
        let config_key = session.dispatch().config_key.clone();
        session.rekey(&config_key);
    }
}

/// A retiring session can still write both its original and handoff routes.
fn session_uses_route(session: &RunningSession, route: &DeviceRoute) -> bool {
    session.target().route == *route
        || matches!(session.stop_command(), Some(CaptureSessionStop::Handoff(next)) if next == route)
}

fn slot_uses_route(slot: &GestureSlot, route: &DeviceRoute) -> bool {
    match slot {
        GestureSlot::Running(session) => session_uses_route(session, route),
        GestureSlot::Recovering(recovery) => {
            recovery
                .pending_restore
                .as_ref()
                .is_some_and(|pending| match pending {
                    GestureRestore::Ready(pending) => pending.token.route() == route,
                    GestureRestore::Running { routes, .. } => routes.contains(route),
                })
        }
    }
}

/// Both publication and input reconciliation must reserve a handoff before
/// sending it to the task. A busy destination restores only the original route.
fn reconcile_slot(
    slots: &mut HashMap<PhysicalDeviceKey, GestureSlot>,
    key: &PhysicalDeviceKey,
    wanted: Option<(&CaptureTarget, &DispatchPlan)>,
    dispatcher: &mut InputDispatcher,
) {
    let wanted = wanted.filter(|(target, _)| {
        !slots
            .iter()
            .any(|(other, slot)| other != key && slot_uses_route(slot, &target.route))
    });
    if let Some(session) = slots.get_mut(key).and_then(GestureSlot::session_mut) {
        reconcile_session(session, wanted, dispatcher);
    }
}

/// A different route must be restored through the successor; the same route,
/// including a reconnect rearm, uses shutdown.
fn stop_for_target_change(
    current: &CaptureTarget,
    wanted: Option<&CaptureTarget>,
) -> CaptureSessionStop {
    match wanted {
        Some(next) if next.route != current.route => {
            CaptureSessionStop::Handoff(next.route.clone())
        }
        _ => CaptureSessionStop::Shutdown,
    }
}

/// The lease lasts as long as the restore takes. When an exclusive operation
/// already wants the device there, the session stops without that route, and the
/// manager restores through it once the operation is over.
fn lease_handoff(
    stop: CaptureSessionStop,
    receiver_access: &ReceiverAccess,
) -> (CaptureSessionStop, Option<SessionReceiverLease>) {
    let CaptureSessionStop::Handoff(route) = &stop else {
        return (stop, None);
    };
    match receiver_access.try_acquire_for_session(std::slice::from_ref(route)) {
        Some(lease) => (stop, Some(lease)),
        None => (CaptureSessionStop::Shutdown, None),
    }
}

/// Input calls this before dispatch so an event cannot slip between publishing
/// a hot action update and processing its notification.
fn reconcile_published_session(
    key: &PhysicalDeviceKey,
    slots: &mut HashMap<PhysicalDeviceKey, GestureSlot>,
    receiver_requests: &watch::Receiver<ReceiverRequestState>,
    capture_plans: &SharedCapturePlans,
    dispatcher: &mut InputDispatcher,
) {
    let published = capture_plans.borrow();
    let wanted = wanted_sessions(&receiver_requests.borrow(), &published)
        .into_iter()
        .find(|plan| plan.target.physical_key == *key)
        .map(|plan| (&plan.target, &plan.dispatch));
    reconcile_slot(slots, key, wanted, dispatcher);
}

/// Native I/O belongs to a task, never to the manager's control loop. Both
/// routes and their leases stay reserved until the task reports completion.
fn retry_pending_restores(
    slots: &mut HashMap<PhysicalDeviceKey, GestureSlot>,
    channels: &SessionChannels,
    published: &CapturePublication,
    now: Instant,
) {
    let keys: Vec<_> = slots
        .iter()
        .filter(|(_, slot)| {
            matches!(slot.recovery().and_then(|r| r.pending_restore.as_ref()),
                Some(GestureRestore::Ready(pending)) if pending.retry_at <= now)
        })
        .map(|(key, _)| key.clone())
        .collect();
    for key in keys {
        let Some(GestureSlot::Recovering(mut recovery)) = slots.remove(&key) else {
            continue;
        };
        let Some(GestureRestore::Ready(mut pending)) = recovery.pending_restore.take() else {
            slots.insert(key, GestureSlot::Recovering(recovery));
            continue;
        };
        // Routes include devices capture skips. A same-route retry keeps the
        // replacement-only policy set by a channel change.
        let elected = published
            .restore_route(&key)
            .filter(|route| *route != pending.token.route())
            .cloned();
        let mut routes = vec![pending.token.route().clone()];
        if let Some(route) = &elected {
            routes.push(route.clone());
        }
        if slots.values().any(|slot| {
            let writes = slot.session().is_some()
                || matches!(
                    slot.recovery().and_then(|r| r.pending_restore.as_ref()),
                    Some(GestureRestore::Running { .. })
                );
            writes && routes.iter().any(|route| slot_uses_route(slot, route))
        }) {
            pending.retry_at = now + RETRY_DELAY;
            recovery.pending_restore = Some(GestureRestore::Ready(pending));
            slots.insert(key, GestureSlot::Recovering(recovery));
            continue;
        }
        let Some(lease) = channels
            .access
            .receiver_access
            .try_acquire_for_session(&routes)
        else {
            recovery.pending_restore = Some(GestureRestore::Ready(pending));
            slots.insert(key, GestureSlot::Recovering(recovery));
            continue;
        };
        let id = HidppSessionId::new(key.as_ref());
        recovery.pending_restore = Some(GestureRestore::Running {
            id: id.clone(),
            routes,
        });
        slots.insert(key.clone(), GestureSlot::Recovering(recovery));
        let registry = channels.access.registry.clone();
        let events = channels.events.clone();
        tokio::spawn(async move {
            let task = tokio::spawn(async move {
                let _lease = lease;
                let outcome = match elected {
                    Some(route) => pending.token.retry_via(route, &registry).await,
                    None => pending.token.retry(&registry).await,
                };
                match outcome {
                    CaptureSessionOutcome::Restored => None,
                    CaptureSessionOutcome::RestorePending(token) => Some(token),
                }
            });
            let pending_restore = settle_capture_task(task, "gesture restore").await;
            let _ = events.send(SessionEvent::Restored(SessionDone {
                physical_key: key,
                session: id,
                pending_restore,
            }));
        });
    }
}

fn next_deadline(
    requests: &ReceiverRequestState,
    device_io_allowed: bool,
    slots: &HashMap<PhysicalDeviceKey, GestureSlot>,
    published: &CapturePublication,
) -> Option<Instant> {
    if !device_io_allowed {
        return None;
    }
    slots
        .iter()
        .filter_map(|(key, slot)| {
            let recovery = slot.recovery()?;
            let elected = published.restore_route(key);
            if elected.is_some_and(|route| requests.covers(route)) {
                return None;
            }
            match &recovery.pending_restore {
                Some(GestureRestore::Ready(pending)) => {
                    (!requests.covers(pending.token.route())).then_some(pending.retry_at)
                }
                Some(GestureRestore::Running { .. }) => None,
                None => elected.and(recovery.restart_at),
            }
        })
        .min()
}

impl GestureManagerState {
    fn new(outputs: GestureOutputs) -> Self {
        Self {
            slots: HashMap::new(),
            input_dispatcher: InputDispatcher::new(outputs),
        }
    }
}

impl CaptureManager for GestureManagerState {
    type Published = Arc<CapturePublication>;
    type Event = SessionEvent;
    type Channels = SessionChannels;

    fn deadline(
        &self,
        requests: &ReceiverRequestState,
        device_io_allowed: bool,
        published: &Self::Published,
    ) -> Option<Instant> {
        next_deadline(requests, device_io_allowed, &self.slots, published)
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

    fn reconcile(
        &mut self,
        requests: &ReceiverRequestState,
        published: &Self::Published,
        channels: &SessionChannels,
    ) -> impl Future<Output = ()> {
        let now = Instant::now();
        let wanted = wanted_sessions(requests, published);
        let keys: Vec<_> = self.slots.keys().cloned().collect();
        for key in keys {
            let wanted = wanted
                .iter()
                .find(|plan| plan.target.physical_key == key)
                .map(|plan| (&plan.target, &plan.dispatch));
            reconcile_slot(&mut self.slots, &key, wanted, &mut self.input_dispatcher);
        }
        self.slots.retain(|key, slot| {
            let Some(recovery) = slot.recovery_mut() else {
                return true;
            };
            if !published
                .plans()
                .iter()
                .any(|plan| plan.target.physical_key == *key)
            {
                recovery.restart_at = None;
            }
            !recovery.is_empty()
        });

        retry_pending_restores(&mut self.slots, channels, published, now);

        for plan in wanted {
            let key = &plan.target.physical_key;
            // Physical identity may improve after probing, and identical
            // direct devices share one route winner. Neither permits a second
            // firmware owner, even while the old key drains or owes a restore.
            if self
                .slots
                .values()
                .any(|slot| slot_uses_route(slot, &plan.target.route))
            {
                if let Some(recovery) = self.slots.get_mut(key).and_then(GestureSlot::recovery_mut)
                    && recovery.pending_restore.is_none()
                    && recovery.restart_at.is_some_and(|at| at <= now)
                {
                    // The route owner's completion, not an expired cooldown,
                    // must wake the manager before this slot can restart.
                    recovery.restart_at = None;
                }
                continue;
            }
            if self.slots.get(key).is_some_and(|slot| match slot {
                GestureSlot::Running(_) => true,
                GestureSlot::Recovering(recovery) => recovery.blocks_restart(now),
            }) {
                continue;
            }
            let Some(session_lease) = channels
                .access
                .receiver_access
                .try_acquire_for_session(std::slice::from_ref(&plan.target.route))
            else {
                self.slots.insert(
                    key.clone(),
                    GestureSlot::recovering(None, Some(now + RETRY_DELAY)),
                );
                continue;
            };
            let id = HidppSessionId::new(&plan.dispatch.config_key);
            let session = spawn_session(id, plan.clone(), session_lease, channels);
            self.slots
                .insert(key.clone(), GestureSlot::running(session));
        }
        std::future::ready(())
    }

    fn handle_session_event(
        &mut self,
        event: SessionEvent,
        device_io_allowed: bool,
        receiver_requests: &watch::Receiver<ReceiverRequestState>,
        capture_plans: &SharedCapturePlans,
    ) -> bool {
        match event {
            SessionEvent::Input(event) => {
                let key = &event.physical_key;
                if device_io_allowed {
                    reconcile_published_session(
                        key,
                        &mut self.slots,
                        receiver_requests,
                        capture_plans,
                        &mut self.input_dispatcher,
                    );
                }
                let live = self.slots.get(key).and_then(GestureSlot::session);
                let dispatch_context = dispatch_context_for(&event.session, live);
                if let Some((session, plan)) = dispatch_context {
                    self.input_dispatcher.dispatch(session, plan, event.input);
                } else {
                    self.input_dispatcher.cancel_session(&event.session);
                    debug!(
                        key = key.as_str(),
                        epoch = %event.session.epoch(),
                        "input from a stale capture session — ignored"
                    );
                }
                false
            }
            SessionEvent::Done(done) => {
                let key = &done.physical_key;
                // Completion is queued behind every input the listener
                // accepted during restoration, so cancellation cannot
                // overtake the last diverted edge.
                let now = Instant::now();
                let pending_restore = done.pending_restore.map(|token| {
                    GestureRestore::Ready(PendingRestore {
                        token,
                        retry_at: now + RETRY_DELAY,
                    })
                });
                let restart_at = device_io_allowed.then_some(now + RETRY_DELAY);
                let Some(slot) = self.slots.get_mut(key) else {
                    return false;
                };
                let Some((dispatch_session, unexpected)) =
                    slot.complete(&done.session, pending_restore, restart_at)
                else {
                    return false;
                };
                let recovery_finished = slot.recovery().is_some_and(CaptureRecovery::is_empty);
                self.input_dispatcher.cancel_session(&dispatch_session);
                if unexpected && device_io_allowed {
                    warn!(
                        key = key.as_str(),
                        "capture session ended unexpectedly, delaying re-arm"
                    );
                }
                if recovery_finished {
                    self.slots.remove(key);
                }
                true
            }
            SessionEvent::Restored(done) => {
                let Some(recovery) = self
                    .slots
                    .get_mut(&done.physical_key)
                    .and_then(GestureSlot::recovery_mut)
                else {
                    return false;
                };
                if !matches!(&recovery.pending_restore, Some(GestureRestore::Running { id, .. }) if id.same_epoch(&done.session))
                {
                    return false;
                }
                recovery.pending_restore = done.pending_restore.map(|token| {
                    GestureRestore::Ready(PendingRestore {
                        token,
                        retry_at: Instant::now() + RETRY_DELAY,
                    })
                });
                if recovery.is_empty() {
                    self.slots.remove(&done.physical_key);
                }
                true
            }
        }
    }

    async fn drain_for_shutdown(
        &mut self,
        event_rx: &mut mpsc::UnboundedReceiver<SessionEvent>,
        receiver_requests: &watch::Receiver<ReceiverRequestState>,
        capture_plans: &SharedCapturePlans,
        channels: &SessionChannels,
    ) {
        for session in self.slots.values_mut().filter_map(GestureSlot::session_mut) {
            reconcile_session(session, None, &mut self.input_dispatcher);
        }
        while self.slots.values().any(|slot| slot.session().is_some()) {
            let Some(event) = event_rx.recv().await else {
                break;
            };
            self.handle_session_event(
                event,
                channels.access.device_io.allows_io(),
                receiver_requests,
                capture_plans,
            );
        }

        for recovery in self
            .slots
            .values_mut()
            .filter_map(GestureSlot::recovery_mut)
        {
            recovery.restart_at = None;
        }
        self.expedite_pending_restores();
        if self.has_pending_restores() {
            warn!("capture watcher is waiting for pending firmware restoration before stopping");
        }
        let mut device_io = channels.access.device_io.clone();
        let mut registry_changes = channels.access.registry.subscribe();
        let mut plans = capture_plans.clone();
        let mut requests = receiver_requests.clone();
        let mut grace = RestoreGrace::default();
        // A closed suspended gate cannot prove firmware is native, and only the
        // process lifecycle bounds a terminal exit.
        while self.has_pending_restores() {
            let now = Instant::now();
            grace.track(device_io.allows_io(), now);
            if grace.is_over(now) {
                capture_manager::abandon_waiting_restores(
                    self.slots
                        .values_mut()
                        .filter_map(GestureSlot::recovery_mut),
                );
                if !self.has_pending_restores() {
                    break;
                }
            } else if device_io.allows_io() {
                // Only this publication can move a stale handoff onto the
                // route inventory still names, including a device whose
                // capture plan was withdrawn.
                retry_pending_restores(&mut self.slots, channels, &plans.borrow(), Instant::now());
            }
            let deadline = next_deadline(
                &requests.borrow(),
                device_io.allows_io(),
                &self.slots,
                &plans.borrow(),
            );
            tokio::select! {
                Some(event) = event_rx.recv() => {
                    self.handle_session_event(event, device_io.allows_io(), &requests, &plans);
                }
                Ok(()) = registry_changes.changed() => self.expedite_pending_restores(),
                Ok(()) = plans.changed() => self.expedite_pending_restores(),
                Ok(()) = requests.changed() => {},
                Some(_) = device_io.changed() => {},
                () = wait_for_deadline(deadline) => {},
                () = wait_for_deadline(grace.deadline(now)) => {},
            }
        }
    }
}

async fn manage(context: GestureManagerContext) -> ManagerCompletion {
    let GestureManagerContext {
        capture_plans,
        access,
        receiver_requests,
        outputs,
        shutdown,
    } = context;
    let (events, event_rx) = mpsc::unbounded_channel::<SessionEvent>();
    let registry_changes = access.registry.subscribe();
    let device_io = access.device_io.clone();
    // Capture sessions run as detached tasks, so an unexpected exit (a transient
    // HID++ read error, a sleep-wake glitch, brief radio loss) would otherwise go
    // unnoticed. Each session reports its completion here.
    let channels = SessionChannels {
        events,
        access,
        hook_maps: outputs.hook_maps.clone(),
    };
    capture_manager::run(
        GestureManagerState::new(outputs),
        ManagerInputs {
            channels,
            published: capture_plans,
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
    id: HidppSessionId,
    plan: DeviceCapturePlan,
    lease: SessionReceiverLease,
    channels: &SessionChannels,
) -> RunningSession {
    let DeviceCapturePlan {
        target, dispatch, ..
    } = plan;
    let physical_key = target.physical_key.clone();
    let (stop_tx, stop_rx) = oneshot::channel();
    let diverted = DivertedButtonRecord {
        hook_maps: channels.hook_maps.clone(),
        session: id.clone(),
        route: target.route.clone(),
    };
    // Tag this session's inputs with its device key so dispatch resolves them
    // against the right plan.
    let (session_tx, session_rx) = mpsc::unbounded_channel::<CapturedInput>();
    let forward_task = spawn_input_forwarder(
        physical_key.clone(),
        id.clone(),
        session_rx,
        channels.events.clone(),
        diverted.clone(),
    );
    let events = channels.events.clone();
    let done_id = id.clone();
    let done_key = physical_key;
    let session_route = target.route.clone();
    let session_spec = target.spec.clone();
    let slot = Arc::clone(&channels.access.channel);
    let registry = channels.access.registry.clone();
    let device_io = channels.access.device_io.clone();
    let receiver_access = channels.access.receiver_access.clone();
    // The session body runs in a task of its own so that even a panic in it
    // still reaches the completion report below (`settle_capture_task`).
    let session_task = tokio::spawn(async move {
        let _lease = lease;
        let (stop, shutdown) = oneshot::channel();
        let mut session = std::pin::pin!(run_capture_session(
            session_route,
            session_spec,
            CaptureHost {
                sink: session_tx,
                shutdown,
                channel_slot: slot,
                registry: &registry,
                device_io,
            },
        ));
        let outcome = tokio::select! {
            outcome = &mut session => outcome,
            requested = stop_rx => {
                let requested = requested.unwrap_or(CaptureSessionStop::Shutdown);
                let (requested, _restoring) = lease_handoff(requested, &receiver_access);
                let _ = stop.send(requested);
                session.await
            }
        };
        match outcome {
            Ok(CaptureSessionOutcome::Restored) => None,
            Ok(CaptureSessionOutcome::RestorePending(pending)) => Some(pending),
            Err(failure) => {
                let (error, pending) = failure.into_parts();
                debug!(%error, "capture session ended");
                pending
            }
        }
    });
    tokio::spawn(complete_session(
        session_task,
        forward_task,
        events,
        done_key,
        done_id,
        diverted,
    ));
    CaptureSession::active(id, target, dispatch, stop_tx)
}

#[cfg(test)]
mod tests;
