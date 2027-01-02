//! Source-independent button and key lifecycle state.
//!
//! Capture backends report different raw shapes: OS hooks carry discrete
//! edges, while HID++ diverted-control reports carry complete held-control
//! snapshots. Producers normalise both into typed inputs for one worker. The
//! worker is the sole owner of active presses and emits balanced lifecycle
//! events carrying a unique [`PressToken`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock, TryLockError, mpsc};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::{Duration, Instant};

use openlogi_core::binding::{Action, Binding, ButtonId, LONG_PRESS_THRESHOLD};
use openlogi_core::config::{ConfigKey, FunctionKey};
use openlogi_hook::EventDevice;
use tracing::warn;

use super::{ActionDispatchTarget, SHUTDOWN_TIMEOUT, ShutdownRequest, stop_worker};

/// OS-hook callbacks must fail open rather than block.
const EVENT_QUEUE_CAPACITY: usize = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct CaptureEpoch(u64);

impl std::fmt::Display for CaptureEpoch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

mod worker;
use worker::run_worker;
#[cfg(test)]
use worker::{
    emit_canceled, emit_selected_long_presses, process_command, process_input,
    settle_due_long_presses, synchronize_generation,
};

/// The config namespace can hot-swap while the epoch remains the task's stable
/// input identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct HidppSessionId {
    device_key: Arc<ConfigKey>,
    epoch: CaptureEpoch,
}

static NEXT_SESSION_EPOCH: AtomicU64 = AtomicU64::new(1);

impl HidppSessionId {
    /// The epoch is allocated here rather than by the calling manager, so
    /// uniqueness holds by construction: the gesture and keyboard managers both
    /// run a session for an online bound keyboard, and manager-local counters
    /// would deterministically collide on its first sessions.
    pub(crate) fn new(device_key: &ConfigKey) -> Self {
        Self {
            device_key: Arc::new(device_key.clone()),
            epoch: CaptureEpoch(NEXT_SESSION_EPOCH.fetch_add(1, Ordering::Relaxed)),
        }
    }

    /// Makes stale-vs-current cases constructible regardless of minting order.
    #[cfg(test)]
    pub(crate) fn with_epoch(device_key: &ConfigKey, epoch: u64) -> Self {
        Self {
            device_key: Arc::new(device_key.clone()),
            epoch: CaptureEpoch(epoch),
        }
    }

    pub(crate) fn device_key(&self) -> &ConfigKey {
        &self.device_key
    }

    pub(crate) fn epoch(&self) -> CaptureEpoch {
        self.epoch
    }

    pub(crate) fn same_epoch(&self, other: &Self) -> bool {
        self.epoch == other.epoch
    }

    /// Managers cancel the old action lifecycle before calling this.
    pub(crate) fn rekey(&mut self, device_key: &ConfigKey) {
        self.device_key = Arc::new(device_key.clone());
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

    fn device_key(&self) -> Option<&ConfigKey> {
        match self {
            Self::OsHook(..) => None,
            Self::Hidpp(session) => Some(session.device_key()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum PressControl {
    Button(ButtonId),
    Key(FunctionKey),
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

    fn for_key(source: ButtonSource, key: FunctionKey) -> Self {
        Self {
            source,
            control: PressControl::Key(key),
        }
    }
}

/// A restart of the same key gets a new id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PressId(u64);

/// Which binding layer a button press resolved against when it went down.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PressLayer {
    /// The button's ordinary binding or gesture map.
    #[default]
    Normal,
    /// The button's G-Shift secondary binding.
    Shifted,
}

/// Per-control selective invalidation epochs, kept separate from the global
/// generation so profile switches can cancel only changed buttons immediately
/// without disturbing unrelated holds (#2835).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct ControlGeneration {
    device: u64,
    session: u64,
}

#[derive(Default)]
struct ControlEpochs {
    hook: HashMap<(ButtonId, PressLayer), u64>,
    device: HashMap<(ConfigKey, ButtonId, PressLayer), u64>,
    session: HashMap<(CaptureEpoch, ButtonId, PressLayer), u64>,
}

impl ControlEpochs {
    fn for_control(&self, key: &PressKey, layer: PressLayer) -> ControlGeneration {
        let PressControl::Button(button) = key.control else {
            return ControlGeneration::default();
        };
        match &key.source {
            ButtonSource::OsHook(..) => ControlGeneration {
                device: self.hook.get(&(button, layer)).copied().unwrap_or(0),
                session: 0,
            },
            ButtonSource::Hidpp(session) => ControlGeneration {
                device: self
                    .device
                    .get(&(session.device_key().clone(), button, layer))
                    .copied()
                    .unwrap_or(0),
                session: self
                    .session
                    .get(&(session.epoch(), button, layer))
                    .copied()
                    .unwrap_or(0),
            },
        }
    }
}

/// Shared global and per-control generations.
///
/// Writers update `controls` before incrementing `selective_version` with
/// `Release`; readers check `selective_version` with `Acquire` before touching
/// `controls`, so the common path stays lock-free and selective invalidations
/// become visible synchronously. OS-hook callbacks use [`Self::try_control_for`]
/// so a concurrent writer can never block a native event tap.
#[derive(Default)]
struct SharedGenerations {
    global: AtomicU64,
    selective_version: AtomicU64,
    controls: RwLock<ControlEpochs>,
}

impl SharedGenerations {
    fn global(&self) -> u64 {
        self.global.load(Ordering::Acquire)
    }

    fn selective_version(&self) -> u64 {
        self.selective_version.load(Ordering::Acquire)
    }

    fn try_control_for(&self, key: &PressKey, layer: PressLayer) -> Option<ControlGeneration> {
        if !matches!(key.control, PressControl::Button(_))
            || self.selective_version.load(Ordering::Acquire) == 0
        {
            return Some(ControlGeneration::default());
        }
        match self.controls.try_read() {
            Ok(epochs) => Some(epochs.for_control(key, layer)),
            Err(TryLockError::Poisoned(poisoned)) => {
                Some(poisoned.into_inner().for_control(key, layer))
            }
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn control_for(&self, key: &PressKey, layer: PressLayer) -> ControlGeneration {
        if !matches!(key.control, PressControl::Button(_))
            || self.selective_version.load(Ordering::Acquire) == 0
        {
            return ControlGeneration::default();
        }
        self.controls
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .for_control(key, layer)
    }

    fn try_snapshot_for(
        &self,
        key: &PressKey,
        layer: PressLayer,
    ) -> Option<(u64, ControlGeneration)> {
        let global = self.global();
        let control = self.try_control_for(key, layer)?;
        Some((global, control))
    }

    fn snapshot_for(&self, key: &PressKey, layer: PressLayer) -> (u64, ControlGeneration) {
        (self.global(), self.control_for(key, layer))
    }

    fn is_token_current(&self, token: &PressToken) -> bool {
        token.generation == self.global()
            && token.control_generation == self.control_for(&token.key, token.layer)
    }

    /// Non-blocking check for OS-hook trigger paths: rejects immediately when
    /// uncontended epochs prove staleness, and lets the worker settle on write
    /// contention so the tap callback never blocks.
    fn try_is_token_current_or_contended(&self, token: &PressToken) -> bool {
        token.generation == self.global()
            && self
                .try_control_for(&token.key, token.layer)
                .is_none_or(|current| current == token.control_generation)
    }

    fn input_is_current(&self, state: &ButtonState, input: &ButtonInput) -> bool {
        match input {
            ButtonInput::Down(press) | ButtonInput::Pulse(press) => {
                self.is_token_current(&press.token)
            }
            // `try_up` stays lock-free on the producer thread, so the worker
            // validates the active press's token before releasing it.
            ButtonInput::Up { key, .. } => state
                .active_for_key(key)
                .is_none_or(|press| self.is_token_current(&press.token)),
            ButtonInput::TriggerWhilePressed { token, .. }
            | ButtonInput::HoldUsedWhilePressed { token } => self.is_token_current(token),
        }
    }

    fn invalidate_all(&self) {
        self.global.fetch_add(1, Ordering::AcqRel);
    }

    fn invalidate_app_switch(&self, invalidation: &AppSwitchInvalidation) {
        if invalidation.is_empty() {
            return;
        }
        let mut epochs = self
            .controls
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for &(button, layer) in &invalidation.hook_buttons {
            *epochs.hook.entry((button, layer)).or_insert(0) += 1;
        }
        for (device_key, buttons) in &invalidation.device_buttons {
            for &(button, layer) in buttons {
                *epochs
                    .device
                    .entry((device_key.clone(), button, layer))
                    .or_insert(0) += 1;
            }
        }
        drop(epochs);
        self.selective_version.fetch_add(1, Ordering::Release);
    }

    fn invalidate_hidpp_buttons(
        &self,
        session: &HidppSessionId,
        buttons: &BTreeSet<(ButtonId, PressLayer)>,
    ) {
        if buttons.is_empty() {
            return;
        }
        let mut epochs = self
            .controls
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        for &(button, layer) in buttons {
            *epochs
                .session
                .entry((session.epoch(), button, layer))
                .or_insert(0) += 1;
        }
        drop(epochs);
        self.selective_version.fetch_add(1, Ordering::Release);
    }

    fn cancel_stale_controls(&self, state: &mut ButtonState) -> Vec<ActivePress> {
        let epochs = self.controls.read().unwrap_or_else(PoisonError::into_inner);
        state
            .active
            .extract_if(|key, press| {
                epochs.for_control(key, press.token.layer) != press.token.control_generation
            })
            .map(|(_, press)| press)
            .collect()
    }

    fn clear_session(&self, session: &HidppSessionId) {
        if self.selective_version.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut epochs = self
            .controls
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        epochs
            .session
            .retain(|(epoch, _, _), _| *epoch != session.epoch());
    }
}

/// Capability used to run a gesture action only while its originating press
/// remains active. Future timers and repeat workers can use the same token to
/// reject work scheduled by a superseded press.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) struct PressToken {
    id: PressId,
    key: PressKey,
    layer: PressLayer,
    generation: u64,
    control_generation: ControlGeneration,
}

impl PressToken {
    pub(crate) fn layer(&self) -> PressLayer {
        self.layer
    }
}

#[cfg(test)]
impl PressToken {
    pub(crate) fn hook_for_test(id: u64, button: ButtonId) -> Self {
        Self {
            id: PressId(id),
            key: PressKey::new(ButtonSource::current_hook(), button),
            layer: PressLayer::Normal,
            generation: 0,
            control_generation: ControlGeneration::default(),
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
    /// A wheel-hold or drag-hold press that has not been used yet.
    HoldPending {
        click: Action,
    },
    /// The hold was used, as a virtual thumb wheel or a trackpad drag, so
    /// release fires nothing.
    HoldUsed,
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
            Some(Binding::WheelHold(binding)) => Self::HoldPending {
                click: binding.click().clone(),
            },
            Some(Binding::DragHold(binding)) => Self::HoldPending {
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
            | Self::HoldPending { .. }
            | Self::HoldUsed => None,
        }
    }

    fn start_action(&self) -> Option<&Action> {
        match self {
            Self::Immediate(action) => Some(action),
            Self::LifecycleOnly
            | Self::LongPressPending { .. }
            | Self::LongPressFired
            | Self::HoldPending { .. }
            | Self::HoldUsed => None,
        }
    }

    fn release_action(&self) -> Option<&Action> {
        match self {
            Self::LongPressPending { short, .. } => Some(short),
            Self::HoldPending { click } => Some(click),
            Self::LifecycleOnly | Self::Immediate(_) | Self::LongPressFired | Self::HoldUsed => {
                None
            }
        }
    }

    fn hold_used(&mut self) {
        if matches!(self, Self::HoldPending { .. }) {
            *self = Self::HoldUsed;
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
        &self.token.key.control
    }

    pub(crate) fn device_key(&self) -> Option<&ConfigKey> {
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
    HoldUsedWhilePressed { token: PressToken },
}

/// Controls whose effective binding changed when the foreground application
/// switched, so active presses on those `(button, layer)` pairs can be canceled
/// without interrupting unrelated holds (such as a gesture button or an
/// unshifted press that shares the same binding across both profiles, #2835).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AppSwitchInvalidation {
    hook_buttons: BTreeSet<(ButtonId, PressLayer)>,
    device_buttons: BTreeMap<ConfigKey, BTreeSet<(ButtonId, PressLayer)>>,
}

impl AppSwitchInvalidation {
    pub(crate) fn new(
        hook_buttons: BTreeSet<(ButtonId, PressLayer)>,
        mut device_buttons: BTreeMap<ConfigKey, BTreeSet<(ButtonId, PressLayer)>>,
    ) -> Self {
        device_buttons.retain(|_, buttons| !buttons.is_empty());
        Self {
            hook_buttons,
            device_buttons,
        }
    }

    /// Whether no button binding changed for any source.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hook_buttons.is_empty() && self.device_buttons.is_empty()
    }

    /// Whether an OS-hook press of `button` on `layer` must be canceled.
    #[must_use]
    pub fn cancels_hook(&self, button: ButtonId, layer: PressLayer) -> bool {
        self.hook_buttons.contains(&(button, layer))
    }

    /// Whether a HID++ press of `button` on `device_key` and `layer` must be canceled.
    #[must_use]
    pub fn cancels_device(
        &self,
        device_key: &ConfigKey,
        button: ButtonId,
        layer: PressLayer,
    ) -> bool {
        self.device_buttons
            .get(device_key)
            .is_some_and(|buttons| buttons.contains(&(button, layer)))
    }
}

enum ButtonCommand {
    Input { generation: u64, input: ButtonInput },
    CancelStalePress(PressToken),
    CancelSource(ButtonSource),
    EndHidppSession(HidppSessionId),
    CancelHookThread(ThreadId),
    CancelGKeys(ButtonSource),
    CancelHooks,
    CancelPointerExcept(openlogi_hook::PointerTarget),
    Wake,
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

    fn active_for_key(&self, key: &PressKey) -> Option<&ActivePress> {
        self.active.get(key)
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

    fn hold_used(&mut self, token: &PressToken) {
        if let Some(press) = self.active.get_mut(&token.key)
            && press.token == *token
        {
            press.behavior.hold_used();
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
        // press-time focus fallback stays with it. A hold already used (a
        // drag hold mid-swipe, a wheel hold that scrolled) owes no output
        // either, and a drag through Spaces moves the window under it.
        for press in self.active.values_mut() {
            if matches!(
                press.behavior,
                PressBehavior::LifecycleOnly | PressBehavior::HoldUsed
            ) && let ActionDispatchTarget::Pointer { target, .. } = &mut press.target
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
    generations: Arc<SharedGenerations>,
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
        self.try_hook_down_with_target(
            None,
            button,
            binding,
            PressLayer::Normal,
            ActionDispatchTarget::capture(),
        )
    }

    #[cfg(test)]
    pub(crate) fn try_hook_down_on_layer(
        &self,
        button: ButtonId,
        binding: Option<&Binding>,
        layer: PressLayer,
    ) -> Option<PressToken> {
        self.try_hook_down_with_target(
            None,
            button,
            binding,
            layer,
            ActionDispatchTarget::capture(),
        )
    }

    pub(crate) fn try_hook_down_with_target(
        &self,
        device: Option<&EventDevice>,
        button: ButtonId,
        binding: Option<&Binding>,
        layer: PressLayer,
        target: ActionDispatchTarget,
    ) -> Option<PressToken> {
        self.try_press_nonblocking(
            PressKey::new(ButtonSource::hook_device(device), button),
            layer,
            PressBehavior::new(binding, Instant::now()),
            target,
            ButtonInput::Down,
        )
    }

    pub(crate) fn try_hook_up(&self, device: Option<&EventDevice>, button: ButtonId) -> bool {
        self.try_up(PressKey::new(ButtonSource::hook_device(device), button))
    }

    pub(crate) fn try_hook_key_down(
        &self,
        key: FunctionKey,
        action: &Action,
        target: ActionDispatchTarget,
    ) -> Option<PressToken> {
        self.try_press_nonblocking(
            PressKey::for_key(ButtonSource::current_hook(), key),
            PressLayer::Normal,
            PressBehavior::Immediate(action.clone()),
            target,
            ButtonInput::Down,
        )
    }

    pub(crate) fn try_hook_key_up(&self, key: FunctionKey) -> bool {
        self.try_up(PressKey::for_key(ButtonSource::current_hook(), key))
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
        layer: PressLayer,
        target: ActionDispatchTarget,
    ) -> Option<PressToken> {
        self.try_press(
            PressKey::new(ButtonSource::Hidpp(session.clone()), button),
            layer,
            PressBehavior::new(binding, Instant::now()),
            target,
            ButtonInput::Down,
        )
    }

    pub(crate) fn try_hidpp_up(&self, session: &HidppSessionId, button: ButtonId) -> bool {
        self.try_up(PressKey::new(ButtonSource::Hidpp(session.clone()), button))
    }

    pub(crate) fn try_hidpp_pulse(
        &self,
        session: &HidppSessionId,
        button: ButtonId,
        binding: Option<&Binding>,
        target: ActionDispatchTarget,
    ) -> bool {
        self.try_press(
            PressKey::new(ButtonSource::Hidpp(session.clone()), button),
            PressLayer::Normal,
            PressBehavior::new(binding, Instant::now()),
            target,
            ButtonInput::Pulse,
        )
        .is_some()
    }

    pub(crate) fn try_trigger_while_pressed(&self, token: &PressToken, action: &Action) -> bool {
        if !self.generations.try_is_token_current_or_contended(token) {
            return false;
        }
        self.try_input(
            token.generation,
            ButtonInput::TriggerWhilePressed {
                token: token.clone(),
                action: action.clone(),
            },
        )
    }

    /// A binding, profile or capture-owner change since the press ends its
    /// generation.
    pub(crate) fn is_current(&self, token: &PressToken) -> bool {
        self.generations.is_token_current(token)
    }

    pub(crate) fn try_hold_used_while_pressed(&self, token: &PressToken) -> bool {
        if !self.generations.is_token_current(token) {
            return false;
        }
        self.try_input(
            token.generation,
            ButtonInput::HoldUsedWhilePressed {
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

    /// Called once a capture session has finished and can produce no further
    /// inputs on `session.epoch()`, so its per-session selective epochs can be
    /// reclaimed safely.
    pub(crate) fn end_hidpp_session(&self, session: &HidppSessionId) {
        self.try_command(ButtonCommand::EndHidppSession(session.clone()));
    }

    pub(crate) fn cancel_hidpp_buttons(
        &self,
        session: &HidppSessionId,
        buttons: &BTreeSet<(ButtonId, PressLayer)>,
    ) {
        if buttons.is_empty() {
            return;
        }
        self.generations.invalidate_hidpp_buttons(session, buttons);
        self.wake();
    }

    pub(crate) fn cancel_app_switch(&self, invalidation: &AppSwitchInvalidation) {
        if invalidation.is_empty() {
            return;
        }
        self.generations.invalidate_app_switch(invalidation);
        self.wake();
    }

    pub(crate) fn cancel_hidpp_g_keys(&self, session: &HidppSessionId) {
        self.try_command(ButtonCommand::CancelGKeys(ButtonSource::Hidpp(
            session.clone(),
        )));
    }

    pub(crate) fn invalidate_all(&self) {
        self.generations.invalidate_all();
        self.wake();
    }

    /// A full queue drops the wake harmlessly: the worker is not blocked then,
    /// and it re-reads state published outside its queue between commands.
    fn wake(&self) {
        let _ = self.events.try_send(ButtonCommand::Wake);
    }

    fn try_press_nonblocking(
        &self,
        key: PressKey,
        layer: PressLayer,
        behavior: PressBehavior,
        target: ActionDispatchTarget,
        input: fn(ActivePress) -> ButtonInput,
    ) -> Option<PressToken> {
        let (generation, control_generation) = self.generations.try_snapshot_for(&key, layer)?;
        let press = self.new_press(key, layer, behavior, generation, control_generation, target);
        let token = press.token.clone();
        self.try_input(generation, input(press)).then_some(token)
    }

    fn try_press(
        &self,
        key: PressKey,
        layer: PressLayer,
        behavior: PressBehavior,
        target: ActionDispatchTarget,
        input: fn(ActivePress) -> ButtonInput,
    ) -> Option<PressToken> {
        let (generation, control_generation) = self.generations.snapshot_for(&key, layer);
        let press = self.new_press(key, layer, behavior, generation, control_generation, target);
        let token = press.token.clone();
        self.try_input(generation, input(press)).then_some(token)
    }

    fn try_up(&self, key: PressKey) -> bool {
        let generation = self.generations.global();
        self.try_input(
            generation,
            ButtonInput::Up {
                key,
                released_at: Instant::now(),
            },
        )
    }

    fn new_press(
        &self,
        key: PressKey,
        layer: PressLayer,
        behavior: PressBehavior,
        generation: u64,
        control_generation: ControlGeneration,
        target: ActionDispatchTarget,
    ) -> ActivePress {
        let id = PressId(self.next_press.fetch_add(1, Ordering::Relaxed));
        ActivePress {
            token: PressToken {
                id,
                key,
                layer,
                generation,
                control_generation,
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
        let generations = Arc::new(SharedGenerations::default());
        let input = ButtonInputHandle {
            events,
            generations: Arc::clone(&generations),
            accepting: Arc::new(AtomicBool::new(true)),
            next_press: Arc::new(AtomicU64::new(1)),
        };
        let worker = thread::Builder::new()
            .name("openlogi-buttons".into())
            .spawn(move || run_worker(&event_rx, &shutdown_rx, &generations, &mut on_event))?;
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
        self.input.stop_accepting();
        stop_worker(
            &mut self.worker,
            timeout,
            "button lifecycle",
            |request| self.shutdown.send(request).is_ok(),
            || self.input.wake(),
        )
    }
}

impl Drop for ButtonRuntimeOwner {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests;
