//! OS-hook capture and gesture interpretation.
//!
//! Installs the platform hook lazily, reads atomically published button maps,
//! and converts callback-thread mouse/key input into the shared action runtime.

mod diverted;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::mpsc;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use openlogi_core::binding::{
    Action, Binding, ButtonId, GestureDirection, SwipeAccumulator, default_binding,
};
use openlogi_core::config::{ConfigKey, FunctionKey, KeyTrigger};
use openlogi_device_registry::UsbId;
use openlogi_hid::DeviceRoute;
use openlogi_hook::{
    EventDevice, EventDisposition, Hook, HookEvent, KeyEvent, MouseEvent, source_is_remappable,
};
use tracing::{debug, info, warn};

use super::button::PressControl;
use super::scroll::ScrollInputHandle;
use super::{
    ActionDispatchTarget, ActionDispatcher, PointerPress, PointerSelection, PressToken,
    log_bound_action,
};
use crate::event_monitor::SharedEventMonitor;
use crate::flow::FlowInput;
pub(crate) use diverted::DivertedButtons;

/// One device's side of [`HookMaps`]: what its buttons do in its context.
#[derive(Default)]
pub struct DeviceHookMaps {
    /// Per-button immediate or threshold binding — the non-gesture dispatch path.
    pub bindings: BTreeMap<ButtonId, Binding>,
    /// HID++ gesture sources use the gesture watcher's separate map instead.
    pub gestures: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// `None` for the focused policy.
    pub(crate) pointer: Option<PointerSelection>,
    pub(crate) device: Option<ConfigKey>,
    pub(crate) shift_bindings: BTreeMap<ButtonId, Binding>,
}

/// Kept behind ONE lock so a config rebuild publishes one coherent snapshot. A
/// callback during a device/app switch can never combine one device's bindings
/// with another device's capture state.
#[derive(Default)]
pub struct HookMaps {
    /// For every press no entry of `others` owns.
    pub selected: DeviceHookMaps,
    /// `None` while the selected device shares its source with another mouse.
    pub(crate) selected_source: Option<UsbId>,
    /// The other mice the hook can name, by event source, so each runs its own
    /// bindings whichever one is selected.
    pub(crate) others: Vec<(UsbId, DeviceHookMaps)>,
    /// Names the selected device's capture sessions in `diverted_buttons`.
    pub(crate) selected_route: Option<DeviceRoute>,
    /// Reported by the HID++ capture sessions themselves. These are hardware
    /// observations, not configuration, so they survive map rebuilds.
    pub(crate) diverted_buttons: DivertedButtons,
    /// Set by HID++ capture. Survives map rebuilds like `diverted_buttons`.
    pub(crate) shift_held: BTreeSet<ConfigKey>,
}

impl HookMaps {
    /// The maps of the mouse `source` names, unless that is the selected device.
    fn other_maps(&self, source: Option<&EventDevice>) -> Option<&DeviceHookMaps> {
        let source = source.and_then(EventDevice::usb_id)?;
        self.others
            .iter()
            .find_map(|(other, maps)| (*other == source).then_some(maps))
    }

    fn maps_for(&self, source: Option<&EventDevice>) -> &DeviceHookMaps {
        self.other_maps(source).unwrap_or(&self.selected)
    }

    /// `None` where a press falls back to the selected device.
    fn named_device(&self, source: Option<&EventDevice>) -> Option<ConfigKey> {
        self.other_maps(source)?.device.clone()
    }

    /// Whether these maps speak for a press of `id` from `source`. Only a mouse
    /// that was told to send its G6 as button 6 owns that one, so a mouse the
    /// hook cannot name never borrows the selected device's.
    fn covers(&self, id: ButtonId, source: Option<&EventDevice>) -> bool {
        id != ButtonId::G6
            || self.other_maps(source).is_some()
            || self
                .selected_source
                .is_some_and(|selected| source.and_then(EventDevice::usb_id) == Some(selected))
    }

    fn shift_binding(&self, id: ButtonId, source: Option<&EventDevice>) -> Option<&Binding> {
        let maps = self.maps_for(source);
        maps.device
            .as_ref()
            .filter(|device| self.shift_held.contains(*device))
            .and_then(|_| maps.shift_bindings.get(&id))
    }

    /// The `bool` is whether `id` is a gesture button.
    fn press_binding(&self, id: ButtonId, source: Option<&EventDevice>) -> (Option<Binding>, bool) {
        if let Some(binding) = self.shift_binding(id, source) {
            return (Some(binding.clone()), false);
        }
        let maps = self.maps_for(source);
        (
            maps.bindings.get(&id).cloned(),
            maps.gestures.contains_key(&id),
        )
    }

    /// Judged on the layer that [`Self::press_binding`] reads.
    fn pointer_press(&self, id: ButtonId, source: Option<&EventDevice>) -> Option<PointerPress> {
        let pointer = self.maps_for(source).pointer.as_ref()?;
        Some(if self.shift_binding(id, source).is_some() {
            pointer.unscoped_press()
        } else {
            pointer.press(id)
        })
    }

    fn diverted_press(&self, id: ButtonId, source: Option<&EventDevice>) -> Option<DivertedPress> {
        match source {
            Some(source) => self
                .diverted_buttons
                .owns(source, id)
                .then_some(DivertedPress::Echo),
            None => self
                .selected_route
                .as_ref()
                .is_some_and(|route| self.diverted_buttons.diverted_on(route, id))
                .then_some(DivertedPress::OtherDevice),
        }
    }
}

/// Both edges of the press get the same disposition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DivertedPress {
    /// The OS copy of a control a capture session diverted on the same device.
    /// The session dispatches that press, so the hook must not dispatch it
    /// again (#2158). It must not pass it through either: diversion already
    /// took the control out of the native report, so this copy reaching the
    /// desktop would be a second, unbound press.
    Echo,
    /// An unattributed press of a control the selected device has diverted.
    /// None of that device's presses of it reach the OS, so another mouse sent
    /// this one and the selected device's binding is not its own (#2381). It
    /// stays native.
    OtherDevice,
}

impl DivertedPress {
    fn disposition(self) -> EventDisposition {
        match self {
            Self::Echo => EventDisposition::Suppress,
            Self::OtherDevice => EventDisposition::PassThrough,
        }
    }
}

/// Shared, atomically-published [`HookMaps`], threaded between the config owner
/// (orchestrator), the OS-hook callback, and the gesture watcher.
pub type SharedHookMaps = Arc<RwLock<HookMaps>>;

/// Unlike mouse bindings these are not per-app-profile (M1 scope — per the
/// spec's non-goals), so a single map suffices.
pub type SharedKeyboardBindings = Arc<RwLock<BTreeMap<KeyTrigger, Action>>>;

/// A gesture hold this old is presumed stale — real hold+swipe interactions
/// finish in well under a second, and only a lost button-up (with no OS
/// interrupt to end it, see [`press_transition`]) leaves one lingering.
const HOLD_STALE_AFTER: Duration = Duration::from_secs(10);

/// A swipe commits *mid-motion* like the HID++ gesture-button path in
/// `openlogi-hid`; a hold that never commits a direction is a plain click,
/// fired on release.
#[derive(Debug)]
struct GestureHold {
    started_at: Instant,
    press: PressToken,
    swipe: SwipeAccumulator,
}

impl GestureHold {
    fn new(press: PressToken, now: Instant) -> Self {
        let mut swipe = SwipeAccumulator::default();
        swipe.begin();
        Self {
            started_at: now,
            press,
            swipe,
        }
    }

    /// The `bool` is whether it was a click: `false` once a swipe committed.
    fn end(mut self) -> (PressToken, bool) {
        let was_click = self.swipe.end();
        (self.press, was_click)
    }
}

/// A button with no phase recorded is up. Both edges of a press get its phase's
/// [`disposition`](Self::disposition), so the hook and the desktop never split
/// a press: a release follows its press, not the bindings in force when it
/// arrives.
#[derive(Debug)]
enum PressPhase {
    /// At most one button per thread holds: a gesture press is first admitted by
    /// [`ButtonPresses::admit_from`], which refuses it while another
    /// button's hold is live and ends one that went stale.
    HeldAsGesture { hold: GestureHold },
    /// The release is suppressed too, even when moving the pointer restores a
    /// native binding before the physical release. The token is the press to
    /// cancel when attribution is lost before that release.
    Suppressed { press: PressToken },
    /// The release follows the press, even if the capture session ends in
    /// between.
    Diverted(DivertedPress),
    /// Unbound, bound to its own native click, or refused by the runtime.
    Passthrough,
}

impl PressPhase {
    fn disposition(&self) -> EventDisposition {
        match self {
            Self::HeldAsGesture { .. } | Self::Suppressed { .. } => EventDisposition::Suppress,
            Self::Diverted(diverted) => diverted.disposition(),
            Self::Passthrough => EventDisposition::PassThrough,
        }
    }
}

enum PressEvent {
    Pressed(PressPhase),
    Released,
    /// The OS dropped input, possibly a release with it.
    CaptureInterrupted,
}

#[derive(Debug)]
enum NextPhase {
    Keep,
    /// A release hands its press back for the I/O that ends it.
    Up,
    Enter(PressPhase),
}

/// A `phase` of `None` is up. Pure and total; [`ButtonPresses`] applies it and
/// the hook performs the I/O.
fn press_transition(phase: Option<&PressPhase>, event: PressEvent) -> NextPhase {
    match (phase, event) {
        // A button cannot be pressed while it is down, so a phase still
        // recorded here belongs to a press whose release was lost. The new
        // press replaces it. Kept beside the new press, a stale hold would
        // claim its release — suppressing it even when the press went native,
        // a stuck button — and turn its motion into phantom swipes.
        (_, PressEvent::Pressed(next)) => NextPhase::Enter(next),
        // An interrupt ends a hold: it may have dropped the hold's release, and
        // a hold left behind turns the next stray pointer move into a phantom
        // swipe.
        (_, PressEvent::Released)
        | (Some(PressPhase::HeldAsGesture { .. }), PressEvent::CaptureInterrupted) => NextPhase::Up,
        // Any other press keeps its disposition for a release that still comes.
        (_, PressEvent::CaptureInterrupted) => NextPhase::Keep,
    }
}

enum HoldAdmission {
    Begin,
    /// Begin after ending another button's stale hold, whose press this is.
    Replace(PressToken),
    Refuse,
}

/// macOS's one tap thread sees every mouse, so two devices pressing the same
/// button stay apart.
type PressKey = (ButtonId, Option<EventDevice>);

#[derive(Default)]
struct ButtonPresses {
    phases: HashMap<PressKey, PressPhase>,
}

impl ButtonPresses {
    #[cfg(test)]
    fn press(&mut self, id: ButtonId, phase: PressPhase) -> Option<PressPhase> {
        self.press_at(id, None, phase)
    }

    fn press_at(
        &mut self,
        id: ButtonId,
        source: Option<&EventDevice>,
        phase: PressPhase,
    ) -> Option<PressPhase> {
        self.apply((id, source.cloned()), PressEvent::Pressed(phase))
    }

    #[cfg(test)]
    fn release(&mut self, id: ButtonId) -> Option<PressPhase> {
        self.release_at(id, None)
    }

    fn release_at(&mut self, id: ButtonId, source: Option<&EventDevice>) -> Option<PressPhase> {
        self.apply((id, source.cloned()), PressEvent::Released)
    }

    /// For when that device's release can no longer be recognized.
    fn take_source(&mut self, id: ButtonId, source: &EventDevice) -> Option<PressPhase> {
        self.phases.remove(&(id, Some(source.clone())))
    }

    fn interrupt(&mut self) {
        let ended: Vec<PressKey> = self
            .phases
            .iter()
            .filter_map(|(key, phase)| {
                let keep = matches!(
                    press_transition(Some(phase), PressEvent::CaptureInterrupted),
                    NextPhase::Keep
                );
                (!keep).then_some(key.clone())
            })
            .collect();
        for key in ended {
            self.phases.remove(&key);
        }
    }

    fn apply(&mut self, key: PressKey, event: PressEvent) -> Option<PressPhase> {
        match press_transition(self.phases.get(&key), event) {
            NextPhase::Keep => None,
            NextPhase::Up => self.phases.remove(&key),
            NextPhase::Enter(phase) => self.phases.insert(key, phase),
        }
    }

    #[cfg(test)]
    fn admit_gesture(&mut self, id: ButtonId, now: Instant) -> HoldAdmission {
        self.admit_from(id, None, now)
    }

    /// With several gesture buttons the first live hold wins, so a second
    /// button — or the same button from another device — cannot hijack
    /// accumulated motion. The caller obtains a fresh [`PressToken`] only after
    /// this admission step.
    ///
    /// Two presses recover a hold whose button-up was lost (nothing else ever
    /// clears it when the OS drops a release without an interrupt): a re-press
    /// of the held button by the same device, whose new phase replaces the
    /// hold, and any press once the hold has aged past [`HOLD_STALE_AFTER`],
    /// without which every other gesture button would stay refused indefinitely.
    fn admit_from(
        &mut self,
        id: ButtonId,
        source: Option<&EventDevice>,
        now: Instant,
    ) -> HoldAdmission {
        let other = self
            .phases
            .iter()
            .find_map(|(&(button, ref held), phase)| match phase {
                PressPhase::HeldAsGesture { hold } if button != id || held.as_ref() != source => {
                    Some((button, held.clone(), hold.press.clone(), hold.started_at))
                }
                _ => None,
            });
        let Some((button, held, stale, started_at)) = other else {
            return HoldAdmission::Begin;
        };
        if now.saturating_duration_since(started_at) < HOLD_STALE_AFTER {
            return HoldAdmission::Refuse;
        }
        self.phases.remove(&(button, held));
        HoldAdmission::Replace(stale)
    }

    /// `None` while still too short, already fired, or not holding.
    ///
    /// A swipe belongs to the hand on the button, so motion from another mouse
    /// is left out. Motion or a press nobody can name still counts.
    fn accumulate(
        &mut self,
        dx: i32,
        dy: i32,
        source: Option<&EventDevice>,
    ) -> Option<(PressToken, PressKey, GestureDirection)> {
        let (key, hold) = self
            .phases
            .iter_mut()
            .find_map(|(key, phase)| match phase {
                PressPhase::HeldAsGesture { hold } => Some((key, hold)),
                _ => None,
            })?;
        if from_another_mouse(key, source) {
            return None;
        }
        hold.swipe
            .accumulate(dx, dy)
            .map(|dir| (hold.press.clone(), key.clone(), dir))
    }

    /// Whether motion from `source` leaves the pointer where it is: the DPI
    /// button is held for a gesture on that mouse, as the MX mice keep the
    /// pointer still by diverting their motion over HID++.
    ///
    /// A hold has no time limit here, long as some last. A lost button-up
    /// cannot strand the pointer: once the OS reports every button up, the
    /// hook says its capture was interrupted, which ends the hold.
    fn holds_pointer(&self, source: Option<&EventDevice>) -> bool {
        self.phases.iter().any(|(key, phase)| {
            matches!(phase, PressPhase::HeldAsGesture { .. })
                && key.0 == ButtonId::G6
                && !from_another_mouse(key, source)
        })
    }
}

/// Whether motion from `source` certainly comes from a mouse other than the
/// one `held` was pressed on.
fn from_another_mouse(held: &PressKey, source: Option<&EventDevice>) -> bool {
    held.1
        .as_ref()
        .zip(source)
        .is_some_and(|(held, moved)| held.differs_from(moved))
}

thread_local! {
    /// One per hook-callback thread: the single macOS tap thread, or — on
    /// Linux — one thread per device, so two mice never share a hold (a press
    /// on one can't hijack the other's swipe). Thread-local rather than a
    /// shared `Mutex` keeps the hot path lock-free and free of cross-thread
    /// contention on the freeze-sensitive callback.
    static PRESSES: RefCell<ButtonPresses> = RefCell::new(ButtonPresses::default());
    /// Repeated key-down events are auto-repeat, not replacement presses; their
    /// first matching key-up ends the lifecycle. A button's repeated press is
    /// the opposite, a lost release, which is why keys stay out of `PRESSES`.
    static KEY_PRESSES: RefCell<HashMap<FunctionKey, KeyPress>> = RefCell::new(HashMap::new());
}

#[derive(Clone)]
enum KeyPress {
    Passthrough,
    Queued(QueuedAction),
    Held,
}

impl KeyPress {
    fn disposition(&self) -> EventDisposition {
        match self {
            Self::Passthrough => EventDisposition::PassThrough,
            Self::Queued(_) | Self::Held => EventDisposition::Suppress,
        }
    }
}

/// macOS fails closed because its hook is global: only a known Logitech,
/// non-trackpad source may be suppressed. Bluetooth-direct Back/Forward
/// gestures are captured through their device-specific HID++ session instead
/// of weakening this policy. Linux and Windows keep an unavailable source
/// eligible. Windows never names one, so a press there reads the selected
/// device's bindings whichever mouse sent it, unless
/// [`DivertedPress::OtherDevice`] rules that device out.
fn button_source_may_remap(device: Option<&EventDevice>) -> bool {
    match device {
        Some(d) => source_is_remappable(Some(d)),
        // Linux/Windows restrict which devices the hook attaches to upstream.
        None => !cfg!(target_os = "macos"),
    }
}

fn scroll_source_may_intercept(from_trackpad: bool, device: Option<&EventDevice>) -> bool {
    !from_trackpad && button_source_may_remap(device)
}

/// Off-thread so the tap callback never injects input or writes a log line. The
/// control is carried only for that log line.
type QueuedAction = (Action, ActionDispatchTarget, PressControl);

fn spawn_action_worker(dispatcher: ActionDispatcher) -> mpsc::SyncSender<QueuedAction> {
    let (tx, rx) = mpsc::sync_channel::<QueuedAction>(64);
    let _ = thread::Builder::new()
        .name("openlogi-action".into())
        .spawn(move || {
            while let Ok((action, target, control)) = rx.recv() {
                log_bound_action(&control, &action);
                dispatcher.executor.dispatch_to(&action, None, target);
            }
        });
    tx
}

/// `false` if the queue is full. A first down fails open; a repeat keeps the
/// first down's disposition so the application still receives balanced edges.
fn try_queue_action(
    tx: &mpsc::SyncSender<QueuedAction>,
    action: Action,
    target: ActionDispatchTarget,
    control: PressControl,
) -> bool {
    if tx.try_send((action, target, control)).is_err() {
        warn!("action queue full — dropping bound action to keep the input hook live");
        false
    } else {
        true
    }
}

/// Must stay lock-light and non-blocking.
fn handle_button(
    id: ButtonId,
    pressed: bool,
    device: Option<&EventDevice>,
    invalidated_sources: &[EventDevice],
    hooks: &SharedHookMaps,
    dispatcher: &ActionDispatcher,
    capture_safari_pid: impl FnOnce() -> Option<openlogi_core::app::ProcessId>,
) -> EventDisposition {
    // Suppressing primary L/R would brick the mouse.
    if !id.is_os_hook_button() {
        return EventDisposition::PassThrough;
    }
    // An attributed press can lose its attribution mid-press (its holder became
    // unreadable, was unplugged, or its release was ambiguous). The release that
    // would end that press never arrives as that device's, so cancel only that
    // device's hold or binding.
    for source in invalidated_sources {
        let phase = PRESSES.with_borrow_mut(|presses| presses.take_source(id, source));
        match phase {
            Some(PressPhase::HeldAsGesture { hold }) => {
                dispatcher.cancel_stale_hook_press(&hold.press);
            }
            Some(PressPhase::Suppressed { press }) => {
                dispatcher.cancel_stale_hook_press(&press);
            }
            _ => {}
        }
    }
    if !button_source_may_remap(device) {
        return EventDisposition::PassThrough;
    }
    if !pressed {
        // Drop the PRESSES borrow before any queueing (re-entrancy freeze hazard).
        let released = PRESSES.with_borrow_mut(|presses| presses.release_at(id, device));
        return end_press(id, device, released, hooks, dispatcher);
    }
    // `try_read` only: a blocking read on the tap thread freezes every pointer
    // event while a config rebuild holds the write lock. Fail open if unavailable.
    let (binding, is_gesture, pointer, diverted, device_key) =
        hooks
            .try_read()
            .map_or((None, false, None, None, None), |maps| {
                if !maps.covers(id, device) {
                    return (None, false, None, None, None);
                }
                let (binding, is_gesture) = maps.press_binding(id, device);
                (
                    binding,
                    is_gesture,
                    maps.pointer_press(id, device),
                    maps.diverted_press(id, device),
                    maps.named_device(device),
                )
            });
    let phase = match diverted {
        Some(diverted) => PressPhase::Diverted(diverted),
        None => start_press(
            id,
            device,
            device_key,
            binding,
            is_gesture,
            ActionDispatchTarget::for_pointer(pointer, capture_safari_pid),
            dispatcher,
        ),
    };
    let disposition = phase.disposition();
    // A lifecycle the runtime accepted for this press replaces a lost one on
    // the same button from the same device. Any other press must end a
    // displaced hold's lifecycle itself, or a shortcut it holds stays down.
    let restarted = matches!(
        phase,
        PressPhase::HeldAsGesture { .. } | PressPhase::Suppressed { .. }
    );
    let displaced = PRESSES.with_borrow_mut(|presses| presses.press_at(id, device, phase));
    if !restarted {
        match displaced {
            Some(PressPhase::HeldAsGesture { hold }) => {
                dispatcher.cancel_stale_hook_press(&hold.press);
            }
            Some(PressPhase::Suppressed { press }) => {
                dispatcher.cancel_stale_hook_press(&press);
            }
            _ => {}
        }
    }
    disposition
}

fn start_press(
    id: ButtonId,
    device: Option<&EventDevice>,
    device_key: Option<ConfigKey>,
    binding: Option<Binding>,
    is_gesture: bool,
    target: ActionDispatchTarget,
    dispatcher: &ActionDispatcher,
) -> PressPhase {
    if is_gesture {
        // A refused admission — a second gesture button, or the same button
        // from another device, pressed mid-hold — falls through to the
        // single-action path: the first hold wins and this press still means
        // its plain click.
        let now = Instant::now();
        match PRESSES.with_borrow_mut(|presses| presses.admit_from(id, device, now)) {
            HoldAdmission::Refuse => {}
            admission => {
                if let HoldAdmission::Replace(stale) = &admission {
                    dispatcher.cancel_stale_hook_press(stale);
                }
                return dispatcher
                    .try_hook_button_down(device, device_key, id, None, target)
                    .map_or(PressPhase::Passthrough, |press| PressPhase::HeldAsGesture {
                        hold: GestureHold::new(press, now),
                    });
            }
        }
    }
    let accepted = binding.and_then(|binding| {
        (!binding_is_native_click(id, &binding))
            .then(|| {
                dispatcher.try_hook_button_down(device, device_key, id, Some(&binding), target)
            })
            .flatten()
    });
    if let Some(press) = accepted {
        PressPhase::Suppressed { press }
    } else {
        PressPhase::Passthrough
    }
}

fn end_press(
    id: ButtonId,
    device: Option<&EventDevice>,
    released: Option<PressPhase>,
    hooks: &SharedHookMaps,
    dispatcher: &ActionDispatcher,
) -> EventDisposition {
    let Some(phase) = released else {
        return EventDisposition::PassThrough;
    };
    let disposition = phase.disposition();
    match phase {
        PressPhase::HeldAsGesture { hold } => {
            let (press, was_click) = hold.end();
            if was_click {
                let action = hooks
                    .try_read()
                    .ok()
                    .map(|m| resolve_gesture_click(&m.maps_for(device).gestures, id));
                if let Some(action) = action {
                    dispatcher.try_dispatch_while_pressed(&press, &action);
                }
            }
            dispatcher.try_hook_button_up(device, id);
        }
        PressPhase::Suppressed { .. } => {
            dispatcher.try_hook_button_up(device, id);
        }
        PressPhase::Diverted(_) | PressPhase::Passthrough => {}
    }
    disposition
}

/// A long press always needs the runtime to time it. A wheel-hold binding
/// reaching the hook was not armed over HID++ (no raw-wheel diversion), so it
/// degrades to its click, which stays native when that is the button's own
/// action.
fn binding_is_native_click(id: ButtonId, binding: &Binding) -> bool {
    !matches!(binding, Binding::LongPress(_)) && is_native_click(id, &binding.click_action())
}

/// Rejected input must fail open so the hook never swallows an edge it could
/// not dispatch.
fn queued_event_disposition(queued: bool) -> EventDisposition {
    if queued {
        EventDisposition::Suppress
    } else {
        EventDisposition::PassThrough
    }
}

/// Motion passes through so the cursor moves, unless
/// [`ButtonPresses::holds_pointer`] keeps it still.
fn handle_moved(
    delta_x: i32,
    delta_y: i32,
    source: Option<&EventDevice>,
    hooks: &SharedHookMaps,
    dispatcher: &ActionDispatcher,
) -> EventDisposition {
    let (held, commit) = PRESSES.with_borrow_mut(|presses| {
        (
            presses.holds_pointer(source),
            presses.accumulate(delta_x, delta_y, source),
        )
    });
    if let Some((press, (button, source), dir)) = commit {
        let action = hooks.try_read().ok().and_then(|m| {
            let gestures = &m.maps_for(source.as_ref()).gestures;
            gestures.get(&button).map_or_else(
                || Some(resolve_gesture_click(gestures, button)),
                |directions| directions.get(&dir).cloned(),
            )
        });
        if let Some(action) = action {
            debug!(button = %button, ?dir, "gesture swipe committed");
            dispatcher.try_dispatch_while_pressed(&press, &action);
        }
    }
    if held {
        EventDisposition::Suppress
    } else {
        EventDisposition::PassThrough
    }
}

fn handle_key(
    event: KeyEvent,
    bindings: &SharedKeyboardBindings,
    action_tx: &mpsc::SyncSender<QueuedAction>,
    dispatcher: &ActionDispatcher,
    capture_target: impl FnOnce() -> ActionDispatchTarget,
) -> EventDisposition {
    let KeyEvent {
        key,
        pressed,
        modifiers,
    } = event;
    if !pressed {
        let phase = KEY_PRESSES.with_borrow_mut(|keys| keys.remove(&key));
        return phase.map_or(EventDisposition::PassThrough, |phase| {
            if matches!(phase, KeyPress::Held) {
                dispatcher.try_hook_key_up(key);
            }
            phase.disposition()
        });
    }
    let repeated = KEY_PRESSES.with_borrow(|keys| keys.get(&key).cloned());
    if let Some(phase) = repeated {
        if let KeyPress::Queued((action, target, control)) = &phase {
            try_queue_action(action_tx, action.clone(), *target, control.clone());
        }
        return phase.disposition();
    }
    let trigger = KeyTrigger { key, modifiers };
    let action = bindings
        .try_read()
        .ok()
        .and_then(|map| map.get(&trigger).cloned());
    // The hook cannot say which keyboard sent the key, and the selected
    // device is not a stand-in for it.
    let phase = match action {
        Some(action) if action.needs_firing_device() => {
            info!(keycode = key.keycode(), action = %action.label(), "key bound to a device-scoped action — passing through");
            KeyPress::Passthrough
        }
        Some(action) => {
            let target = capture_target();
            if action.is_held() {
                if dispatcher.try_hook_key_down(key, &action, target) {
                    KeyPress::Held
                } else {
                    KeyPress::Passthrough
                }
            } else if try_queue_action(action_tx, action.clone(), target, PressControl::Key(key)) {
                KeyPress::Queued((action, target, PressControl::Key(key)))
            } else {
                KeyPress::Passthrough
            }
        }
        None => KeyPress::Passthrough,
    };
    let disposition = phase.disposition();
    KEY_PRESSES.with_borrow_mut(|keys| keys.insert(key, phase));
    disposition
}

/// `None` if Accessibility is not granted or on an unsupported platform — the
/// app continues without crashing.
pub fn start(
    hooks: SharedHookMaps,
    keyboard_bindings: SharedKeyboardBindings,
    dispatcher: ActionDispatcher,
    scroll: ScrollInputHandle,
    monitor: SharedEventMonitor,
    flow: FlowInput,
) -> Option<Hook> {
    if !Hook::has_accessibility() {
        warn!(
            "Accessibility not granted — events will not be captured. \
             Open System Settings → Privacy & Security → Accessibility."
        );
        return None;
    }

    // Actions never run on the tap callback thread (HID CGEventTap freeze hazard).
    let action_tx = spawn_action_worker(dispatcher.clone());

    // The callback must never block — see `crates/openlogi-hook/AGENTS.md`.
    let result = Hook::start(move |event| match event {
        HookEvent::Mouse(event) => {
            monitor.record(&event);
            match event {
                MouseEvent::Button {
                    id,
                    pressed,
                    device,
                    invalidated_sources,
                } => handle_button(
                    id,
                    pressed,
                    device.as_ref(),
                    &invalidated_sources,
                    &hooks,
                    &dispatcher,
                    openlogi_hook::frontmost_safari_pid,
                ),
                MouseEvent::Moved {
                    delta_x,
                    delta_y,
                    device,
                } => {
                    flow.moved();
                    handle_moved(delta_x, delta_y, device.as_ref(), &hooks, &dispatcher)
                }
                MouseEvent::CaptureInterrupted => {
                    PRESSES.with_borrow_mut(ButtonPresses::interrupt);
                    KEY_PRESSES.with_borrow_mut(HashMap::clear);
                    dispatcher.cancel_hook_thread_buttons();
                    scroll.cancel_hooks();
                    EventDisposition::PassThrough
                }
                MouseEvent::Scroll {
                    delta,
                    from_trackpad,
                    device,
                } => {
                    // No thumb-wheel binding is resolved here. A rebound thumb
                    // wheel is diverted over `0x2150`, so its HID++ capture
                    // session dispatches it and the wheel sends no native
                    // ticks. A native horizontal tick therefore comes from
                    // another source, such as a touchpad pan or RDP input
                    // (#2242, #1708), which the hook cannot attribute.
                    if scroll_source_may_intercept(from_trackpad, device.as_ref()) {
                        return queued_event_disposition(scroll.try_hook_scroll(delta));
                    }
                    EventDisposition::PassThrough
                }
            }
        }
        // The active set pairs key-up even if modifier state or config changes
        // while the key is down.
        HookEvent::Key(event) => handle_key(
            event,
            &keyboard_bindings,
            &action_tx,
            &dispatcher,
            ActionDispatchTarget::capture,
        ),
    });

    match result {
        Ok(hook) => {
            info!("OS input hook installed");
            Some(hook)
        }
        Err(e) => {
            warn!(error = %e, "could not install OS input hook — events will not be captured");
            None
        }
    }
}

/// The gesture map can lack a `Click` key (a sparse / hand-edited map, or the
/// button left the gesture set mid-hold). The fallback guarantees a gesture
/// button's suppressed press is never swallowed into nothing.
fn resolve_gesture_click(
    gestures: &BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    id: ButtonId,
) -> Action {
    gestures
        .get(&id)
        .and_then(|m| m.get(&GestureDirection::Click).cloned())
        .unwrap_or_else(|| default_binding(id))
}

/// The hook passes such an event through to the OS rather than suppress and
/// re-synthesise it. For Back/Forward this keeps the genuine hardware button
/// 4/5 intact instead of round-tripping it through synthesis.
fn is_native_click(id: ButtonId, action: &Action) -> bool {
    matches!(
        (id, action),
        (ButtonId::LeftClick, Action::LeftClick)
            | (ButtonId::RightClick, Action::RightClick)
            | (ButtonId::MiddleClick, Action::MiddleClick)
            | (ButtonId::Back, Action::MouseBack)
            | (ButtonId::Forward, Action::MouseForward)
    )
}

#[cfg(test)]
mod tests;
