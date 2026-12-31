//! Source-independent button and key lifecycle state.
//!
//! Capture backends report different raw shapes: OS hooks carry discrete
//! edges, while HID++ diverted-control reports carry complete held-control
//! snapshots. Producers normalise both into typed inputs for one worker. The
//! worker is the sole owner of active presses and emits balanced lifecycle
//! events carrying a unique [`PressToken`].

use std::collections::HashMap;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use openlogi_core::binding::{Action, Binding, ButtonId, LONG_PRESS_THRESHOLD};
use openlogi_hook::EventDevice;
use openlogi_inject::KeyboardModifiers;
use tracing::warn;

use super::ActionDispatchTarget;

/// OS-hook callbacks must fail open rather than block.
const EVENT_QUEUE_CAPACITY: usize = 128;
/// Bounds how long graceful process exit waits for terminal handlers.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CaptureEpoch(u64);

mod worker;
use worker::run_worker;
#[cfg(test)]
use worker::{emit_canceled, emit_selected_long_presses, process_input, settle_due_long_presses};

/// The config namespace can hot-swap while the epoch remains the task's stable
/// input identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct HidppSessionId {
    device_key: Arc<str>,
    epoch: CaptureEpoch,
}

static NEXT_SESSION_EPOCH: AtomicU64 = AtomicU64::new(1);

impl HidppSessionId {
    /// The epoch is allocated here rather than by the calling manager, so
    /// uniqueness holds by construction: the gesture and keyboard managers both
    /// run a session for an online bound keyboard, and manager-local counters
    /// would deterministically collide on its first sessions.
    pub(crate) fn new(device_key: &str) -> Self {
        Self {
            device_key: Arc::from(device_key),
            epoch: CaptureEpoch(NEXT_SESSION_EPOCH.fetch_add(1, Ordering::Relaxed)),
        }
    }

    /// Makes stale-vs-current cases constructible regardless of minting order.
    #[cfg(test)]
    pub(crate) fn with_epoch(device_key: &str, epoch: u64) -> Self {
        Self {
            device_key: Arc::from(device_key),
            epoch: CaptureEpoch(epoch),
        }
    }

    pub(crate) fn device_key(&self) -> &str {
        &self.device_key
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.0
    }

    pub(crate) fn same_epoch(&self, other: &Self) -> bool {
        self.epoch == other.epoch
    }

    /// Managers cancel the old action lifecycle before calling this.
    pub(crate) fn rekey(&mut self, device_key: &str) {
        self.device_key = Arc::from(device_key);
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum ButtonSource {
    /// Linux has one callback thread per grabbed device; macOS and Windows
    /// expose one global callback thread, so the event's attributed device
    /// keeps two mice pressing the same button from replacing each other.
    OsHook(ThreadId, Option<EventDevice>),
    Hidpp(HidppSessionId),
}

impl ButtonSource {
    fn current_hook() -> Self {
        Self::hook_device(None)
    }

    fn hook_device(device: Option<&EventDevice>) -> Self {
        Self::OsHook(thread::current().id(), device.cloned())
    }

    fn device_key(&self) -> Option<&str> {
        match self {
            Self::OsHook(..) => None,
            Self::Hidpp(session) => Some(session.device_key()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PressControl {
    Button(ButtonId),
    /// Platform-neutral macOS keycode.
    Key(u16),
}

impl PressControl {
    /// What a shortcut this control presses does with the modifiers held on
    /// the keyboard. A key matched its trigger by them, a button did not.
    pub(crate) const fn keyboard_modifiers(&self) -> KeyboardModifiers {
        match self {
            Self::Button(_) => KeyboardModifiers::Join,
            Self::Key(_) => KeyboardModifiers::Omit,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct PressKey {
    source: ButtonSource,
    control: PressControl,
}

impl PressKey {
    fn new(source: ButtonSource, button: ButtonId) -> Self {
        Self {
            source,
            control: PressControl::Button(button),
        }
    }

    fn for_key(source: ButtonSource, keycode: u16) -> Self {
        Self {
            source,
            control: PressControl::Key(keycode),
        }
    }
}

/// A restart of the same key gets a new id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PressId(u64);

/// Capability used to run a gesture action only while its originating press
/// remains active. Future timers and repeat workers can use the same token to
/// reject work scheduled by a superseded press.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PressToken {
    id: PressId,
    key: PressKey,
    generation: u64,
}

impl PressToken {
    /// The physical control whose press this token identifies.
    pub(crate) fn control(&self) -> &PressControl {
        &self.key.control
    }
}

#[cfg(test)]
impl PressToken {
    pub(crate) fn hook_for_test(id: u64, button: ButtonId) -> Self {
        Self {
            id: PressId(id),
            key: PressKey::new(ButtonSource::current_hook(), button),
            generation: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ActivePress {
    token: PressToken,
    behavior: PressBehavior,
    target: ActionDispatchTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum PressBehavior {
    /// Gesture lifecycles dispatch their semantic action separately.
    LifecycleOnly,
    Immediate(Action),
    LongPressPending {
        short: Action,
        long: Action,
        deadline: Instant,
    },
    /// Release must not also fire the short action.
    LongPressFired,
    WheelHoldPending {
        click: Action,
    },
    /// The wheel moved during the press, which made it a virtual thumb wheel;
    /// release fires nothing.
    WheelHoldScrolled,
}

impl PressBehavior {
    fn new(binding: Option<&Binding>, pressed_at: Instant) -> Self {
        match binding {
            None => Self::LifecycleOnly,
            Some(Binding::Single(action)) => Self::Immediate(action.clone()),
            Some(binding @ Binding::Gesture(_)) => Self::Immediate(binding.click_action()),
            Some(Binding::LongPress(binding)) => Self::LongPressPending {
                short: binding.short().clone(),
                long: binding.long().clone(),
                deadline: pressed_at + LONG_PRESS_THRESHOLD,
            },
            Some(Binding::WheelHold(binding)) => Self::WheelHoldPending {
                click: binding.click().clone(),
            },
        }
    }

    fn deadline(&self) -> Option<Instant> {
        match self {
            Self::LongPressPending { deadline, .. } => Some(*deadline),
            Self::LifecycleOnly
            | Self::Immediate(_)
            | Self::LongPressFired
            | Self::WheelHoldPending { .. }
            | Self::WheelHoldScrolled => None,
        }
    }

    fn start_action(&self) -> Option<&Action> {
        match self {
            Self::Immediate(action) => Some(action),
            Self::LifecycleOnly
            | Self::LongPressPending { .. }
            | Self::LongPressFired
            | Self::WheelHoldPending { .. }
            | Self::WheelHoldScrolled => None,
        }
    }

    fn release_action(&self) -> Option<&Action> {
        match self {
            Self::LongPressPending { short, .. } => Some(short),
            Self::WheelHoldPending { click } => Some(click),
            Self::LifecycleOnly
            | Self::Immediate(_)
            | Self::LongPressFired
            | Self::WheelHoldScrolled => None,
        }
    }

    fn wheel_moved(&mut self) {
        if matches!(self, Self::WheelHoldPending { .. }) {
            *self = Self::WheelHoldScrolled;
        }
    }

    fn fire_long(&mut self, now: Instant) -> Option<Action> {
        let Self::LongPressPending { long, deadline, .. } = self else {
            return None;
        };
        if now < *deadline {
            return None;
        }
        let action = long.clone();
        *self = Self::LongPressFired;
        Some(action)
    }
}

impl ActivePress {
    pub(crate) fn token(&self) -> &PressToken {
        &self.token
    }

    pub(crate) fn control(&self) -> &PressControl {
        self.token.control()
    }

    pub(crate) fn device_key(&self) -> Option<&str> {
        self.token.key.source.device_key()
    }

    pub(crate) fn captured_by_os_hook(&self) -> bool {
        matches!(self.token.key.source, ButtonSource::OsHook(..))
    }

    pub(crate) fn start_action(&self) -> Option<&Action> {
        self.behavior.start_action()
    }

    pub(crate) fn target(&self) -> ActionDispatchTarget {
        self.target
    }

    fn release_action(&self) -> Option<&Action> {
        self.behavior.release_action()
    }

    fn fire_long(&mut self, now: Instant) -> Option<Action> {
        self.behavior.fire_long(now)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CancelReason {
    /// A duplicate `Down` proved that the previous release was lost.
    RepeatedDown,
    /// A gesture hold aged out before another control took ownership.
    StaleHold,
    /// The capture source stopped or could no longer guarantee its release.
    SourceEnded,
    /// Bindings, profiles, or queue generation changed under the press.
    Invalidated,
    Shutdown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EndReason {
    Released,
    Canceled(CancelReason),
}

pub(crate) enum ButtonRuntimeEvent {
    Started(ActivePress),
    Ended {
        press: ActivePress,
        reason: EndReason,
    },
    Triggered {
        press: ActivePress,
        action: Action,
    },
}

/// Inputs cannot represent `Up + action` or a source-authored `Cancel`.
enum ButtonInput {
    Down(ActivePress),
    Up { key: PressKey, released_at: Instant },
    Pulse(ActivePress),
    TriggerWhilePressed { token: PressToken, action: Action },
    WheelWhilePressed { token: PressToken },
}

enum ButtonCommand {
    Input { generation: u64, input: ButtonInput },
    CancelStalePress(PressToken),
    CancelSource(ButtonSource),
    CancelHookThread(ThreadId),
    CancelGKeys(ButtonSource),
    CancelHooks,
    CancelPointerExcept(openlogi_hook::PointerTarget),
    Wake,
}

struct ShutdownRequest {
    done: mpsc::SyncSender<()>,
}

#[derive(Default)]
struct ButtonState {
    active: HashMap<PressKey, ActivePress>,
}

impl ButtonState {
    fn press(&mut self, press: ActivePress) -> Option<ActivePress> {
        self.active.insert(press.token.key.clone(), press)
    }

    fn release(&mut self, key: &PressKey) -> Option<ActivePress> {
        self.active.remove(key)
    }

    fn active(&self, token: &PressToken) -> Option<&ActivePress> {
        self.active
            .get(&token.key)
            .filter(|press| press.token.id == token.id)
    }

    fn cancel_press(&mut self, token: &PressToken) -> Option<ActivePress> {
        self.active(token)?;
        self.active.remove(&token.key)
    }

    fn wheel_moved(&mut self, token: &PressToken) {
        if let Some(press) = self.active.get_mut(&token.key)
            && press.token == *token
        {
            press.behavior.wheel_moved();
        }
    }

    fn cancel_source(&mut self, source: &ButtonSource) -> Vec<ActivePress> {
        self.cancel_where(|key| key.source == *source)
    }

    fn cancel_hook_thread(&mut self, thread: ThreadId) -> Vec<ActivePress> {
        self.cancel_where(
            |key| matches!(key.source, ButtonSource::OsHook(owner, _) if owner == thread),
        )
    }

    /// G-key presses belong to the M profile that was active when they went
    /// down, and another profile's release must not end them.
    fn cancel_g_keys(&mut self, source: &ButtonSource) -> Vec<ActivePress> {
        self.cancel_where(|key| {
            key.source == *source && matches!(key.control, PressControl::Button(ButtonId::GKey(_)))
        })
    }

    fn cancel_hooks(&mut self) -> Vec<ActivePress> {
        self.cancel_where(|key| matches!(key.source, ButtonSource::OsHook(..)))
    }

    fn cancel_all(&mut self) -> Vec<ActivePress> {
        self.active.drain().map(|(_, press)| press).collect()
    }

    fn cancel_pointer_except(&mut self, current: openlogi_hook::PointerTarget) -> Vec<ActivePress> {
        // A lifecycle-only press (a gesture hold) holds no output, and its own
        // swipe may be what changed the hovered window (Next Desktop). Follow
        // the pointer instead of canceling, so one hold can chain swipes; the
        // press-time focus fallback stays with it.
        for press in self.active.values_mut() {
            if press.behavior == PressBehavior::LifecycleOnly
                && let ActionDispatchTarget::Pointer { target, .. } = &mut press.target
            {
                *target = current;
            }
        }
        self.active.extract_if(|_, press| matches!(press.target, ActionDispatchTarget::Pointer { target, .. } if target != current))
            .map(|(_, press)| press)
            .collect()
    }

    fn fire_selected_long_presses(
        &mut self,
        tokens: &[PressToken],
        now: Instant,
    ) -> Vec<(ActivePress, Action)> {
        tokens
            .iter()
            .filter_map(|token| {
                let press = self.active.get_mut(&token.key)?;
                if press.token != *token {
                    return None;
                }
                press.fire_long(now).map(|action| (press.clone(), action))
            })
            .collect()
    }

    /// The only reason the worker has to wake without a command.
    fn next_deadline(&self) -> Option<Instant> {
        self.active
            .values()
            .filter_map(|press| press.behavior.deadline())
            .min()
    }

    fn has_due_long_press(&self, now: Instant) -> bool {
        self.next_deadline().is_some_and(|deadline| deadline <= now)
    }

    fn due_long_presses(&self, now: Instant) -> Vec<PressToken> {
        self.active
            .values()
            .filter(|press| {
                press
                    .behavior
                    .deadline()
                    .is_some_and(|deadline| deadline <= now)
            })
            .map(|press| press.token.clone())
            .collect()
    }

    fn cancel_where(&mut self, matches: impl Fn(&PressKey) -> bool) -> Vec<ActivePress> {
        let keys: Vec<PressKey> = self
            .active
            .keys()
            .filter(|key| matches(key))
            .cloned()
            .collect();
        keys.into_iter()
            .filter_map(|key| self.active.remove(&key))
            .collect()
    }
}

/// Non-blocking producer cloned into capture callbacks and watcher tasks.
#[derive(Clone)]
pub(crate) struct ButtonInputHandle {
    events: mpsc::SyncSender<ButtonCommand>,
    generation: Arc<AtomicU64>,
    accepting: Arc<AtomicBool>,
    next_press: Arc<AtomicU64>,
}

impl ButtonInputHandle {
    #[cfg(test)]
    pub(crate) fn try_hook_down(
        &self,
        button: ButtonId,
        binding: Option<&Binding>,
    ) -> Option<PressToken> {
        self.try_hook_down_with_target(None, button, binding, ActionDispatchTarget::capture())
    }

    pub(crate) fn try_hook_down_with_target(
        &self,
        device: Option<&EventDevice>,
        button: ButtonId,
        binding: Option<&Binding>,
        target: ActionDispatchTarget,
    ) -> Option<PressToken> {
        self.try_down(ButtonSource::hook_device(device), button, binding, target)
    }

    pub(crate) fn try_hook_up(&self, device: Option<&EventDevice>, button: ButtonId) -> bool {
        self.try_up(ButtonSource::hook_device(device), button)
    }

    pub(crate) fn try_hook_key_down(
        &self,
        keycode: u16,
        action: &Action,
        target: ActionDispatchTarget,
    ) -> Option<PressToken> {
        let generation = self.generation.load(Ordering::Acquire);
        let press = self.new_press(
            PressKey::for_key(ButtonSource::current_hook(), keycode),
            PressBehavior::Immediate(action.clone()),
            generation,
            target,
        );
        let token = press.token.clone();
        self.try_input(generation, ButtonInput::Down(press))
            .then_some(token)
    }

    pub(crate) fn try_hook_key_up(&self, keycode: u16) -> bool {
        let generation = self.generation.load(Ordering::Acquire);
        self.try_input(
            generation,
            ButtonInput::Up {
                key: PressKey::for_key(ButtonSource::current_hook(), keycode),
                released_at: Instant::now(),
            },
        )
    }

    pub(crate) fn cancel_hook_thread(&self) {
        self.try_command(ButtonCommand::CancelHookThread(thread::current().id()));
    }

    pub(crate) fn cancel_hooks(&self) {
        self.try_command(ButtonCommand::CancelHooks);
    }

    pub(crate) fn cancel_pointer_except(&self, current: openlogi_hook::PointerTarget) {
        self.try_command(ButtonCommand::CancelPointerExcept(current));
    }

    pub(crate) fn try_hidpp_down(
        &self,
        session: &HidppSessionId,
        button: ButtonId,
        binding: Option<&Binding>,
        target: ActionDispatchTarget,
    ) -> Option<PressToken> {
        self.try_down(
            ButtonSource::Hidpp(session.clone()),
            button,
            binding,
            target,
        )
    }

    pub(crate) fn try_hidpp_up(&self, session: &HidppSessionId, button: ButtonId) -> bool {
        self.try_up(ButtonSource::Hidpp(session.clone()), button)
    }

    pub(crate) fn try_hidpp_pulse(
        &self,
        session: &HidppSessionId,
        button: ButtonId,
        binding: Option<&Binding>,
        target: ActionDispatchTarget,
    ) -> bool {
        let generation = self.generation.load(Ordering::Acquire);
        let press = self.new_press(
            PressKey::new(ButtonSource::Hidpp(session.clone()), button),
            PressBehavior::new(binding, Instant::now()),
            generation,
            target,
        );
        self.try_input(generation, ButtonInput::Pulse(press))
    }

    pub(crate) fn try_trigger_while_pressed(&self, token: &PressToken, action: &Action) -> bool {
        let generation = self.generation.load(Ordering::Acquire);
        if token.generation != generation {
            return false;
        }
        self.try_input(
            generation,
            ButtonInput::TriggerWhilePressed {
                token: token.clone(),
                action: action.clone(),
            },
        )
    }

    pub(crate) fn try_wheel_while_pressed(&self, token: &PressToken) -> bool {
        let generation = self.generation.load(Ordering::Acquire);
        if token.generation != generation {
            return false;
        }
        self.try_input(
            generation,
            ButtonInput::WheelWhilePressed {
                token: token.clone(),
            },
        )
    }

    pub(crate) fn cancel_stale_press(&self, token: &PressToken) {
        self.try_command(ButtonCommand::CancelStalePress(token.clone()));
    }

    pub(crate) fn cancel_hidpp_session(&self, session: &HidppSessionId) {
        self.try_command(ButtonCommand::CancelSource(ButtonSource::Hidpp(
            session.clone(),
        )));
    }

    pub(crate) fn cancel_hidpp_g_keys(&self, session: &HidppSessionId) {
        self.try_command(ButtonCommand::CancelGKeys(ButtonSource::Hidpp(
            session.clone(),
        )));
    }

    pub(crate) fn invalidate_all(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.wake();
    }

    /// A full queue drops the wake harmlessly: the worker is not blocked then,
    /// and it re-reads state published outside its queue between commands.
    fn wake(&self) {
        let _ = self.events.try_send(ButtonCommand::Wake);
    }

    fn try_down(
        &self,
        source: ButtonSource,
        button: ButtonId,
        binding: Option<&Binding>,
        target: ActionDispatchTarget,
    ) -> Option<PressToken> {
        let generation = self.generation.load(Ordering::Acquire);
        let press = self.new_press(
            PressKey::new(source, button),
            PressBehavior::new(binding, Instant::now()),
            generation,
            target,
        );
        let token = press.token.clone();
        self.try_input(generation, ButtonInput::Down(press))
            .then_some(token)
    }

    fn try_up(&self, source: ButtonSource, button: ButtonId) -> bool {
        let generation = self.generation.load(Ordering::Acquire);
        self.try_input(
            generation,
            ButtonInput::Up {
                key: PressKey::new(source, button),
                released_at: Instant::now(),
            },
        )
    }

    fn new_press(
        &self,
        key: PressKey,
        behavior: PressBehavior,
        generation: u64,
        target: ActionDispatchTarget,
    ) -> ActivePress {
        let id = PressId(self.next_press.fetch_add(1, Ordering::Relaxed));
        ActivePress {
            token: PressToken {
                id,
                key,
                generation,
            },
            behavior,
            target,
        }
    }

    fn try_input(&self, generation: u64, input: ButtonInput) -> bool {
        if !self.accepting.load(Ordering::Acquire) {
            return false;
        }
        self.try_command(ButtonCommand::Input { generation, input })
    }

    fn try_command(&self, command: ButtonCommand) -> bool {
        match self.events.try_send(command) {
            Ok(()) => true,
            Err(mpsc::TrySendError::Full(_)) => {
                self.invalidate_after_dropped_command();
                false
            }
            Err(mpsc::TrySendError::Disconnected(_)) => {
                warn!("button lifecycle worker unavailable — event ignored");
                false
            }
        }
    }

    /// A dropped command may have been a release, so every active press is
    /// invalidated. The worker can drain the full queue and block before the
    /// generation changes, so the change needs its wake like any other.
    fn invalidate_after_dropped_command(&self) {
        self.invalidate_all();
        warn!("button lifecycle queue full — invalidating active presses");
    }

    fn stop_accepting(&self) {
        self.accepting.store(false, Ordering::Release);
    }
}

pub(crate) struct ButtonRuntimeOwner {
    input: ButtonInputHandle,
    shutdown: mpsc::Sender<ShutdownRequest>,
    worker: Option<JoinHandle<()>>,
}

impl ButtonRuntimeOwner {
    pub(crate) fn spawn(
        mut on_event: impl FnMut(ButtonRuntimeEvent) + Send + 'static,
    ) -> io::Result<Self> {
        let (events, event_rx) = mpsc::sync_channel(EVENT_QUEUE_CAPACITY);
        let (shutdown, shutdown_rx) = mpsc::channel();
        let generation = Arc::new(AtomicU64::new(0));
        let input = ButtonInputHandle {
            events,
            generation: Arc::clone(&generation),
            accepting: Arc::new(AtomicBool::new(true)),
            next_press: Arc::new(AtomicU64::new(1)),
        };
        let worker = thread::Builder::new()
            .name("openlogi-buttons".into())
            .spawn(move || run_worker(&event_rx, &shutdown_rx, &generation, &mut on_event))?;
        Ok(Self {
            input,
            shutdown,
            worker: Some(worker),
        })
    }

    pub(crate) fn input(&self) -> ButtonInputHandle {
        self.input.clone()
    }

    pub(crate) fn shutdown(&mut self) -> bool {
        self.shutdown_with_timeout(SHUTDOWN_TIMEOUT)
    }

    fn shutdown_with_timeout(&mut self, timeout: Duration) -> bool {
        let Some(worker) = self.worker.take() else {
            return true;
        };
        self.input.stop_accepting();
        let (done, wait) = mpsc::sync_channel(0);
        if self.shutdown.send(ShutdownRequest { done }).is_err() {
            let _ = worker.join();
            return false;
        }
        // Send the wake only after the shutdown request is visible. Otherwise
        // an idle worker could consume it first and block again on `events`.
        self.input.wake();
        if wait.recv_timeout(timeout).is_err() {
            warn!("button lifecycle worker did not shut down before the deadline");
            // Dropping a JoinHandle detaches the worker; the queued request
            // still makes it exit if the current terminal handler returns.
            return false;
        }
        if worker.join().is_err() {
            warn!("button lifecycle worker panicked during shutdown");
            return false;
        }
        true
    }
}

impl Drop for ButtonRuntimeOwner {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests;
