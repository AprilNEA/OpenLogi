//! Shared action runtime for every background input source.
//!
//! [`ActionRuntime`] uniquely owns lifecycle resources, while cloneable
//! [`ActionDispatcher`] values let OS-hook and HID++ producers submit work
//! without owning worker shutdown. Source-specific hook interpretation lives
//! in [`hook`]; the button state machine remains an internal implementation.

mod button;
pub mod hook;
mod pointer;
pub mod scroll;

use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::{Arc, Mutex, PoisonError, RwLock, mpsc};
use std::time::{Duration, Instant};

use openlogi_core::app::ProcessId;
use openlogi_core::binding::{Action, Binding, ButtonId, Effect};
use openlogi_core::config::{ConfigKey, FunctionKey};
use openlogi_core::hid::HostSlot;
use tracing::{debug, info, warn};

pub use self::button::HidppSessionId;
use self::button::{
    ButtonInputHandle, ButtonRuntimeEvent, ButtonRuntimeOwner, EndReason, PressControl,
};
pub(crate) use self::button::{CaptureEpoch, PressToken};
pub(crate) use self::pointer::{FocusBinding, PointerPress, PointerSelection};
use crate::action_ring::ActionRingActivation;
use crate::dpi::DpiBeforeShift;
use crate::hardware::{
    DeviceAccess, restore_dpi_in_background, step_dpi_in_background,
    toggle_smartshift_in_background, write_pointer_speed_in_background,
};
use crate::pointer_speed::{PrecisionPress, Restore, SpeedPlace, SpeedWrite};
use crate::{DpiCycleState, DpiCycles, PointerSpeeds};
use openlogi_hid::{DeviceRoute, Dpi};

/// `None` blocks without a timeout, so an idle worker never wakes on its own:
/// whoever changes its state out of band (shutdown, generation invalidation)
/// sends an explicit wake command after publishing that change.
fn receive_command<T>(
    commands: &mpsc::Receiver<T>,
    deadline: Option<Instant>,
) -> Result<T, mpsc::RecvTimeoutError> {
    deadline.map_or_else(
        || {
            commands
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected)
        },
        |deadline| commands.recv_timeout(deadline.saturating_duration_since(Instant::now())),
    )
}

/// Bounds graceful exit when a native output handler stops returning.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(1);

struct ShutdownRequest {
    done: mpsc::SyncSender<()>,
}

fn stop_worker(
    worker: &mut Option<std::thread::JoinHandle<()>>,
    timeout: Duration,
    label: &str,
    request: impl FnOnce(ShutdownRequest) -> bool,
    wake: impl FnOnce(),
) -> bool {
    let Some(worker) = worker.take() else {
        return true;
    };
    let (done, wait) = mpsc::sync_channel(0);
    if !request(ShutdownRequest { done }) {
        let _ = worker.join();
        return false;
    }
    // Publish shutdown before waking an idle worker, or it could block again.
    wake();
    if wait.recv_timeout(timeout).is_err() {
        warn!(label, "worker did not shut down before the deadline");
        return false;
    }
    if worker.join().is_err() {
        warn!(label, "worker panicked during shutdown");
        return false;
    }
    true
}

/// Which way a keypad page action turns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageTurn {
    /// [`Action::PreviousKeypadPage`].
    Previous,
    /// [`Action::NextKeypadPage`].
    Next,
}

/// Handed to the agent's lifecycle loop, which owns the state these change.
/// `device_key` is `None` when the source does not know the pressing device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionRequest {
    /// Open the Actions Ring ([`Action::ShowActionsRing`]).
    ShowActionsRing {
        /// The pressing device.
        device_key: Option<ConfigKey>,
        /// The HID++ capture session that pressed the trigger, kept so a slot
        /// selected later acts for that session and not for a replacement.
        session: Option<HidppSessionId>,
    },
    /// A button whose press opened the Actions Ring was released.
    ActionsRingTriggerReleased,
    /// Turn the pressing keypad's binding page.
    TurnKeypadPage {
        /// The pressing device.
        device_key: Option<ConfigKey>,
        /// Which way.
        turn: PageTurn,
    },
    /// Move the pressing device to Easy-Switch `slot`
    /// ([`Action::easy_switch_host`]).
    SwitchHost {
        /// The pressing device.
        device_key: Option<ConfigKey>,
        /// Zero-based.
        slot: HostSlot,
    },
    /// The mouse broadcasts nothing for a host write, so the agent announces it
    /// and clients read the mouse's settings again instead of showing what they
    /// read before (#2425).
    SettingsWritten {
        /// The mouse written.
        route: DeviceRoute,
    },
}

/// Captured with the physical press and retained through asynchronous
/// dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ActionDispatchTarget {
    SafariProcess(ProcessId),
    /// The ordinary browser-navigation shortcut, outside Safari.
    Keyboard,
    /// Validated off the tap before output. Keystrokes from a binding that the
    /// focused application shares go where focused mode sends them. Other
    /// keystrokes need the identified hovered window to have focus. A shared
    /// binding and an unidentified target retain the frontmost Safari captured
    /// with the press, as focused mode does.
    Pointer {
        target: openlogi_hook::PointerTarget,
        focus: FocusBinding,
        fallback_safari_pid: Option<ProcessId>,
    },
}

impl ActionDispatchTarget {
    fn capture() -> Self {
        Self::for_pointer(None, openlogi_hook::frontmost_safari_pid)
    }

    fn for_pointer(
        press: Option<PointerPress>,
        capture_safari_pid: impl FnOnce() -> Option<ProcessId>,
    ) -> Self {
        let safari_pid = press
            .is_none_or(|press| {
                press.target == openlogi_hook::PointerTarget::Unavailable
                    || press.focus == FocusBinding::Shared
            })
            .then(capture_safari_pid)
            .flatten();
        match press {
            Some(PointerPress { target, focus }) => Self::Pointer {
                target,
                focus,
                fallback_safari_pid: safari_pid,
            },
            None => safari_pid.map_or(Self::Keyboard, Self::SafariProcess),
        }
    }
}
/// Held output owned by accepted press capabilities rather than by a capture
/// backend. Because every [`PressToken`] has exactly one terminal event, this
/// map gives release, cancellation, invalidation, shutdown, and unwinding one
/// RAII path.
#[derive(Default)]
struct HeldShortcuts {
    by_press: HashMap<PressToken, HeldOutput>,
}

enum HeldOutput {
    Chord(openlogi_inject::HeldChord),
    /// A button remapped to a mouse click holds that click for as long as it
    /// is pressed, so dragging with it works like the native button.
    Mouse(
        #[expect(dead_code, reason = "owned only so dropping it releases the button")]
        openlogi_inject::HeldMouseButton,
    ),
}

fn holds_output(action: &Action) -> bool {
    action.held_chord().is_some()
        || action.held_modifier().is_some()
        || matches!(action.effect(), Effect::Click(_))
}

impl HeldShortcuts {
    fn start(&mut self, press: &PressToken, action: &Action) -> bool {
        if let Some(mods) = action.held_modifier() {
            if let Some(HeldOutput::Chord(chord)) = self.by_press.get_mut(press) {
                chord.replace_modifier(mods);
            } else {
                self.by_press.insert(
                    press.clone(),
                    HeldOutput::Chord(openlogi_inject::press_hold_modifier(mods)),
                );
            }
            return true;
        }
        if let Some((combo, keys)) = action.held_chord() {
            if let Some(HeldOutput::Chord(chord)) = self.by_press.get_mut(press) {
                chord.replace(combo, keys);
            } else {
                self.by_press.insert(
                    press.clone(),
                    HeldOutput::Chord(openlogi_inject::press_hold(combo, keys)),
                );
            }
            return true;
        }
        if let Effect::Click(button) = action.effect()
            && let Some(held) = openlogi_inject::press_mouse_hold(button)
        {
            self.by_press.insert(press.clone(), HeldOutput::Mouse(held));
            return true;
        }
        false
    }

    fn end(&mut self, press: &PressToken) {
        self.by_press.remove(press);
    }
}

#[derive(Clone)]
struct ActionExecutor {
    dpi_cycle: Arc<RwLock<DpiCycles>>,
    pointer_speeds: Arc<PointerSpeeds>,
    access: DeviceAccess,
    requests: tokio::sync::mpsc::UnboundedSender<ActionRequest>,
    /// The keyboard capture watcher answers effect-cycle requests: only it
    /// knows which route a keyboard's config key sits on, so the common press
    /// path hands the cycle back there instead of writing from the runtime.
    cycles: Arc<CycleBacklightSink>,
}

type CycleForwarder = Arc<dyn Fn(&ConfigKey, &HidppSessionId) -> bool + Send + Sync>;

/// Where the action executor hands a resolved [`Action::CycleBacklightEffect`]:
/// each keyboard watcher spawn registers its own event-loop forwarder, so a
/// watcher restart replaces the registration wholesale, and a request racing
/// the restart is dropped with the run that produced it. The request carries
/// the pressing HID++ session, which the watcher checks against its slots
/// before taking a write ticket.
#[derive(Default)]
pub struct CycleBacklightSink(RwLock<Option<CycleForwarder>>);

impl CycleBacklightSink {
    /// The keyboard watcher registers this once per spawn, before its sessions
    /// start producing input.
    pub(crate) fn register(
        &self,
        forward: impl Fn(&ConfigKey, &HidppSessionId) -> bool + Send + Sync + 'static,
    ) {
        *self.0.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(forward));
    }

    /// `false` when no keyboard watcher is registered, or its event loop is
    /// gone — a cycle resolved into a dead watcher is not a write.
    fn forward(&self, device_key: &ConfigKey, session: &HidppSessionId) -> bool {
        let forward = self
            .0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        forward.is_some_and(|forward| forward(device_key, session))
    }
}

/// The ring is drawn by OpenLogi at the cursor and acts on no window, so no
/// pointer target gates it. A keypad page turn acts on the keypad alone, so no
/// window gates it either.
fn agent_request(
    action: &Action,
    device_key: Option<&ConfigKey>,
    session: Option<&HidppSessionId>,
) -> Option<ActionRequest> {
    let device_key = device_key.cloned();
    match action {
        Action::ShowActionsRing => Some(ActionRequest::ShowActionsRing {
            device_key,
            session: session.cloned(),
        }),
        Action::PreviousKeypadPage => Some(ActionRequest::TurnKeypadPage {
            device_key,
            turn: PageTurn::Previous,
        }),
        Action::NextKeypadPage => Some(ActionRequest::TurnKeypadPage {
            device_key,
            turn: PageTurn::Next,
        }),
        _ => action
            .easy_switch_host()
            .map(|slot| ActionRequest::SwitchHost { device_key, slot }),
    }
}

impl ActionExecutor {
    fn dispatch(&self, action: &Action, device_key: Option<&ConfigKey>) {
        self.dispatch_to(action, device_key, ActionDispatchTarget::capture());
    }

    /// `false` when that device is not an online mouse that `press` acts on.
    fn toggle_precision_mode(&self, device_key: Option<&ConfigKey>, press: PrecisionPress) -> bool {
        let Some((on, write)) = self.pointer_speeds.toggle_precision(device_key, press) else {
            return false;
        };
        info!(on, target = ?write.target, "precision mode toggled → writing pointer speed");
        self.write_speed(write);
        true
    }

    fn write_speed(&self, write: SpeedWrite) {
        self.write_speed_reading(write, None);
    }

    fn write_speed_reading(&self, write: SpeedWrite, before: Option<DpiBeforeShift>) {
        self.write_speed_then(write, before, || {});
    }

    fn write_preset(&self, route: &DeviceRoute, dpi: Dpi) {
        let rejected = self.preset_rejected(route.clone());
        self.write_speed_then(
            self.pointer_speeds.preset_write(route, dpi),
            None,
            move || {
                rejected(dpi);
            },
        );
    }

    /// The mouse kept its old DPI, so the cache forgets the rejected one, unless
    /// a newer choice has replaced it meanwhile. A DPI shift then reads the
    /// mouse instead.
    fn preset_rejected(&self, route: DeviceRoute) -> impl FnOnce(Dpi) + Send + 'static {
        let cycles = Arc::clone(&self.dpi_cycle);
        move |dpi| match cycles.write() {
            Ok(mut cycles) => cycles.rejected_at(&route, dpi),
            Err(e) => warn!(error = %e, "dpi_cycle lock poisoned — rejected DPI kept"),
        }
    }

    fn write_speed_then(
        &self,
        write: SpeedWrite,
        before: Option<DpiBeforeShift>,
        on_failed: impl FnOnce() + Send + 'static,
    ) {
        let speeds = Arc::clone(&self.pointer_speeds);
        let SpeedWrite {
            route,
            target,
            ticket,
            precision,
        } = write;
        let applied = self.announce_written(&route);
        let failed = self.announce_written(&route);
        write_pointer_speed_in_background(
            self.access.op(&route),
            ticket,
            target,
            precision.led(),
            before,
            move || {
                precision.applied(&speeds);
                applied();
            },
            move || {
                on_failed();
                failed();
            },
        );
    }

    /// A failed write is announced too: a timeout can follow a write the mouse
    /// took.
    fn announce_written(&self, route: &DeviceRoute) -> impl FnOnce() + Send + 'static {
        let requests = self.requests.clone();
        let route = route.clone();
        move || {
            if requests
                .send(ActionRequest::SettingsWritten { route })
                .is_err()
            {
                debug!("agent runtime unavailable — action write not announced");
            }
        }
    }

    /// Host mode may have loaded the stored profile's DPI: write the saved one
    /// again, as a reconnect does.
    fn host_mode_entered(&self, device_key: &ConfigKey) {
        let Some(write) = self.pointer_speeds.host_mode_write(device_key) else {
            return;
        };
        if let Some(dpi) = write.dpi()
            && let Ok(mut cycles) = self.dpi_cycle.write()
        {
            cycles.reapplied(device_key, dpi);
        }
        info!(target = ?write.target, "host mode entered → writing the saved DPI");
        self.write_speed(write);
    }

    fn pick_preset(
        &self,
        device_key: Option<&ConfigKey>,
        pick: impl FnOnce(&mut DpiCycleState) -> Option<(Dpi, DeviceRoute)>,
    ) -> Option<(Dpi, DeviceRoute)> {
        match self.dpi_cycle.write() {
            Ok(mut guard) => guard.state_for(device_key).and_then(pick),
            Err(e) => {
                warn!(error = %e, "dpi_cycle lock poisoned — preset skipped");
                None
            }
        }
    }

    /// When OpenLogi never set the DPI, the preset index says nothing about
    /// where the mouse is, so the write reads the mouse first and steps from
    /// that. `false` when the DPI is known, or there is no preset or mouse to
    /// step, so the plain step runs.
    fn step_dpi_from_reading(
        &self,
        device_key: Option<&ConfigKey>,
        step: fn(&mut DpiCycleState, Dpi) -> Option<(Dpi, DeviceRoute)>,
    ) -> bool {
        let unknown = self.dpi_cycle.read().ok().and_then(|cycles| {
            let key = device_key.or(cycles.selected.as_ref())?;
            let state = cycles.by_key.get(key)?;
            (state.current.is_none() && state.has_presets())
                .then(|| (key.to_owned(), state.target.clone()))
        });
        let Some((key, route)) = unknown else {
            return false;
        };
        info!("DPI preset step on a DPI OpenLogi never set → reading the mouse first");
        let SpeedPlace {
            route,
            ticket,
            precision,
        } = self.pointer_speeds.preset_place(&route);
        let cycles = Arc::clone(&self.dpi_cycle);
        let speeds = Arc::clone(&self.pointer_speeds);
        let applied = self.announce_written(&route);
        let failed = self.announce_written(&route);
        let rejected = self.preset_rejected(route.clone());
        step_dpi_in_background(
            self.access.op(&route),
            ticket,
            precision.led(),
            move |reading| {
                let mut cycles = cycles.write().ok()?;
                step(cycles.by_key.get_mut(&key)?, reading).map(|(dpi, _)| dpi)
            },
            move || {
                precision.applied(&speeds);
                applied();
            },
            move |dpi| {
                rejected(dpi);
                failed();
            },
        );
        true
    }

    fn dispatch_to(
        &self,
        action: &Action,
        device_key: Option<&ConfigKey>,
        target: ActionDispatchTarget,
    ) {
        self.dispatch_origin(action, device_key, target, None);
    }

    /// As [`Self::dispatch_to`], plus the HID++ capture session the press came
    /// from when one produced it: actions that write back to the pressing
    /// keyboard are refused once that session is no longer current.
    fn dispatch_origin(
        &self,
        action: &Action,
        device_key: Option<&ConfigKey>,
        target: ActionDispatchTarget,
        session: Option<&HidppSessionId>,
    ) {
        if let Some(request) = agent_request(action, device_key, session) {
            if self.requests.send(request).is_err() {
                warn!(action = %action.label(), "agent runtime unavailable — request ignored");
            }
            return;
        }
        let Some(target) = target.resolve(action) else {
            return;
        };

        let next = match action {
            Action::CycleDpiPresets => {
                // A mouse that scales its pointer with `0x2205` has no
                // adjustable DPI. Its DPI button is the precision-mode button
                // (MX Ergo CID 0xED), which Logi Options+ binds to precision
                // mode, so the default binding switches between the saved
                // speed and the precision speed (#1372). This check comes
                // before the presets: such a mouse can still have presets
                // saved by an older panel or by hand, and the mouse would
                // refuse those DPI writes.
                if self.toggle_precision_mode(device_key, PrecisionPress::DpiButton) {
                    return;
                }
                self.pick_preset(device_key, DpiCycleState::cycle)
            }
            Action::NextDpiPreset => {
                if self.step_dpi_from_reading(device_key, DpiCycleState::step_up_from) {
                    return;
                }
                self.pick_preset(device_key, DpiCycleState::step_up)
            }
            Action::PreviousDpiPreset => {
                if self.step_dpi_from_reading(device_key, DpiCycleState::step_down_from) {
                    return;
                }
                self.pick_preset(device_key, DpiCycleState::step_down)
            }
            Action::SetDpiPreset(i) => {
                self.pick_preset(device_key, |state| state.set(usize::from(*i)))
            }
            Action::ToggleSmartShift => {
                let target = self
                    .dpi_cycle
                    .read()
                    .ok()
                    .and_then(|cycles| cycles.target_for(device_key));
                if let Some(target) = target {
                    info!("SmartShift toggle → flipping wheel mode");
                    toggle_smartshift_in_background(self.access.op(&target));
                } else {
                    debug!("no target device — SmartShift toggle skipped");
                }
                return;
            }
            Action::TogglePrecisionMode => {
                if !self.toggle_precision_mode(device_key, PrecisionPress::Assigned) {
                    debug!("no online mouse with pointer scaling — precision toggle skipped");
                }
                return;
            }
            // Browser navigation is not a native mouse click. Preserve the
            // press-time target through queued dispatch and debounce duplicate
            // capture paths before either output.
            Action::BrowserBack | Action::BrowserForward => {
                if let Some(reservation) = browser_nav_debounce_begin(action) {
                    if dispatch_browser_navigation(
                        action,
                        target,
                        openlogi_inject::ax_navigate_browser,
                        || openlogi_inject::execute(action),
                    ) {
                        reservation.commit();
                    }
                } else {
                    info!(action = %action.label(), "browser nav debounced — duplicate dispatch path suppressed");
                }
                return;
            }
            Action::CycleBacklightEffect => {
                // The common press path delivers the cycle here once the
                // press resolves — as a short action, a pulse, or a
                // long-press action alike — so a long press sharing the key
                // with a short cycle still runs both. The write itself
                // happens in the keyboard capture watcher, which owns the
                // route, the write order, and the session identity; the
                // pressing session travels with the request so a press queued
                // across a reconnect never acts on the session that replaced
                // it. Only the keyboard watcher logs the cycle at info:
                // forwarding here merely queued the request, not found an
                // owning session.
                if let (Some(device_key), Some(session)) = (device_key, session) {
                    if !self.cycles.forward(device_key, session) {
                        warn!("no keyboard watcher — backlight effect cycle ignored");
                    }
                } else {
                    debug!(
                        action = %action.label(),
                        "backlight effect cycle outside a keyboard capture session — ignored"
                    );
                }
                return;
            }
            other => {
                openlogi_inject::execute(other);
                return;
            }
        };
        self.write_dpi_action(action, next);
    }

    /// `next` is `None` when the action had no preset to pick.
    fn write_dpi_action(&self, action: &Action, next: Option<(Dpi, DeviceRoute)>) {
        if let Some((dpi, target)) = next {
            info!(%dpi, "DPI action → writing to device");
            // Numbered with the pointer-speed writes: on a DPI mouse it
            // ends precision mode, and an older precision write must not
            // land after it.
            self.write_preset(&target, dpi);
        } else {
            info!(
                action = %action.label(),
                "no DPI presets configured for active device — press ignored"
            );
        }
    }
}

/// The hook's callback logs nothing on this path: the file appender's lock and
/// its daily rollover must not run inside the callback the hook watchdog guards
/// (#2096).
fn log_bound_action(control: &PressControl, action: &Action) {
    match control {
        PressControl::Button(button) => {
            info!(button = %button, action = %action.label(), "button → executing bound action");
        }
        PressControl::Key(key) => {
            info!(keycode = key.keycode(), action = %action.label(), "key → executing bound action");
        }
    }
}

/// Releasing the last held shift returns to the DPI config or an action last
/// set, so a preset picked during the hold stays. When OpenLogi never set one,
/// it returns to the DPI read from the mouse before the shift.
#[derive(Default)]
struct HeldDpiShifts {
    by_press: HashMap<PressToken, DeviceRoute>,
    by_device: HashMap<DeviceRoute, HeldDpiShift>,
}

struct HeldDpiShift {
    presses: usize,
    key: ConfigKey,
    route: DeviceRoute,
    before: DpiBeforeShift,
    /// The restore the shift's own write carries, from ending precision mode.
    own_restore: Option<Restore>,
}

impl HeldDpiShift {
    fn restore_to(&self, cycles: &DpiCycles) -> Option<Dpi> {
        let dpi = cycles.current(&self.key).or_else(|| self.before.get());
        if let Some(dpi) = dpi {
            self.before.set(dpi);
        }
        dpi
    }
}

impl HeldDpiShifts {
    fn start(
        &mut self,
        executor: &ActionExecutor,
        press: &PressToken,
        device_key: Option<&ConfigKey>,
    ) {
        if self.by_press.contains_key(press) {
            return;
        }
        let shift = executor.dpi_cycle.read().ok().and_then(|cycles| {
            let (key, low, route) = cycles.target_for_shift(device_key)?;
            let before = cycles.by_key[key].before_shift.clone();
            Some((key.to_owned(), low, route, cycles.current(key), before))
        });
        let Some((key, low, route, current, before)) = shift else {
            debug!("no DPI presets or target — DPI shift ignored");
            return;
        };
        let device = route.clone();
        self.by_press.insert(press.clone(), device.clone());
        if let Some(held) = self.by_device.get_mut(&device) {
            held.presses += 1;
            return;
        }
        info!(%low, "DPI shift held");
        let write = executor.pointer_speeds.preset_write(&route, low);
        let own_restore = write.precision.restore().cloned();
        // The DPI the shift starts from stays its fallback: a rejected panel
        // write during the hold clears `current`.
        let read_before = if let Some(dpi) = current {
            before.set(dpi);
            None
        } else {
            write
                .precision
                .before_shift(&executor.pointer_speeds, before.clone())
        };
        executor.write_speed_reading(write, read_before);
        self.by_device.insert(
            device,
            HeldDpiShift {
                presses: 1,
                key,
                route,
                before,
                own_restore,
            },
        );
    }

    fn end(&mut self, executor: &ActionExecutor, press: &PressToken) {
        let Some(device) = self.by_press.remove(press) else {
            return;
        };
        let Some(held) = self.by_device.get_mut(&device) else {
            return;
        };
        held.presses -= 1;
        if held.presses > 0 {
            return;
        }
        let Some(held) = self.by_device.remove(&device) else {
            return;
        };
        let Some(SpeedPlace {
            ticket, precision, ..
        }) = executor.pointer_speeds.shift_restore(
            &held.key,
            &held.route,
            held.own_restore.as_ref(),
            held.before.clone(),
        )
        else {
            // Precision mode sets the DPI now, so the reading is stale.
            held.before.clear();
            debug!("precision mode holds the DPI — DPI shift restore skipped");
            return;
        };
        let cycles = Arc::clone(&executor.dpi_cycle);
        let speeds = Arc::clone(&executor.pointer_speeds);
        let restored = executor.announce_written(&held.route);
        let failed = executor.announce_written(&held.route);
        restore_dpi_in_background(
            executor.access.op(&held.route),
            ticket,
            held.before.clone(),
            precision.led(),
            move || held.restore_to(&*cycles.read().ok()?),
            move || {
                precision.applied(&speeds);
                restored();
            },
            failed,
        );
    }
}

struct ButtonEventHandler {
    executor: ActionExecutor,
    held: HeldShortcuts,
    held_dpi: HeldDpiShifts,
    /// Presses that opened the Actions Ring as they went down. Releasing one
    /// can choose a slot; a ring a gesture or a long press opened stays open
    /// past the release that follows it.
    ring_triggers: HashSet<PressToken>,
}

impl ButtonEventHandler {
    fn new(executor: ActionExecutor) -> Self {
        Self {
            executor,
            held: HeldShortcuts::default(),
            held_dpi: HeldDpiShifts::default(),
            ring_triggers: HashSet::new(),
        }
    }

    fn handle(&mut self, event: ButtonRuntimeEvent) {
        match event {
            ButtonRuntimeEvent::Started(press) => {
                if let Some(action) = press.start_action() {
                    if press.captured_by_os_hook() {
                        log_bound_action(press.control(), action);
                    }
                    if matches!(action, Action::ShowActionsRing) {
                        self.ring_triggers.insert(press.token().clone());
                    }
                    self.start_action(press.token(), action, press.device_key(), press.target());
                }
            }
            ButtonRuntimeEvent::Triggered { press, action } => {
                if press.captured_by_os_hook() {
                    log_bound_action(press.control(), &action);
                }
                self.start_action(press.token(), &action, press.device_key(), press.target());
            }
            ButtonRuntimeEvent::Ended { press, reason } => {
                self.held.end(press.token());
                self.held_dpi.end(&self.executor, press.token());
                // A canceled press may never have been let go, so it chooses
                // nothing and the ring stays open for the pointer.
                if self.ring_triggers.remove(press.token())
                    && reason == EndReason::Released
                    && self
                        .executor
                        .requests
                        .send(ActionRequest::ActionsRingTriggerReleased)
                        .is_err()
                {
                    warn!("agent runtime unavailable — Actions Ring release ignored");
                }
                if let EndReason::Canceled(reason) = reason {
                    match press.control() {
                        PressControl::Button(button) => {
                            info!(button = %button, ?reason, "button lifecycle canceled");
                        }
                        PressControl::Key(key) => {
                            info!(keycode = key.keycode(), ?reason, "key lifecycle canceled");
                        }
                    }
                }
            }
        }
    }

    fn start_action(
        &mut self,
        press: &PressToken,
        action: &Action,
        device_key: Option<&ConfigKey>,
        target: ActionDispatchTarget,
    ) {
        if holds_output(action) && target.resolve(action).is_none() {
            return;
        }
        if matches!(action, Action::DpiShift) {
            self.held_dpi.start(&self.executor, press, device_key);
            return;
        }
        if !self.held.start(press, action) {
            self.executor
                .dispatch_origin(action, device_key, target, press.hidpp_session());
        }
    }
}

/// Runtime dependencies shared by every action source: the OS hook, HID++
/// controls, keyboard capture, and Actions Ring slot activation.
#[derive(Clone)]
pub struct ActionDispatcher {
    executor: ActionExecutor,
    buttons: ButtonInputHandle,
}

/// Keep this value in the agent's main runtime so graceful shutdown can stop
/// and join the worker after capture sources have stopped producing input.
pub struct ActionRuntime {
    dispatcher: ActionDispatcher,
    buttons: ButtonRuntimeOwner,
}

impl ActionRuntime {
    /// Build the action executor and its source-independent button worker.
    pub fn new(
        dpi_cycle: Arc<RwLock<DpiCycles>>,
        pointer_speeds: Arc<PointerSpeeds>,
        access: DeviceAccess,
        requests: tokio::sync::mpsc::UnboundedSender<ActionRequest>,
        cycles: Arc<CycleBacklightSink>,
    ) -> io::Result<Self> {
        let executor = ActionExecutor {
            dpi_cycle,
            pointer_speeds,
            access,
            requests,
            cycles,
        };
        let mut button_handler = ButtonEventHandler::new(executor.clone());
        let buttons = ButtonRuntimeOwner::spawn(move |event| button_handler.handle(event))?;
        let input = buttons.input();
        Ok(Self {
            dispatcher: ActionDispatcher {
                executor,
                buttons: input,
            },
            buttons,
        })
    }

    /// Clone the non-owning dispatcher for hooks, watchers, and the IPC server.
    #[must_use]
    pub fn dispatcher(&self) -> ActionDispatcher {
        self.dispatcher.clone()
    }

    /// Reject new button input, emit terminal cancellation, and join the worker.
    pub fn shutdown(&mut self) {
        let _ = self.buttons.shutdown();
    }
}

impl ActionDispatcher {
    pub(crate) fn host_mode_entered(&self, device_key: &ConfigKey) {
        self.executor.host_mode_entered(device_key);
    }

    /// `None` when no DPI write has reached the mouse since it connected.
    pub(crate) fn sensor_dpi(&self, device_key: &ConfigKey) -> Option<Dpi> {
        let route = self
            .executor
            .dpi_cycle
            .read()
            .ok()?
            .target_for(Some(device_key))?;
        self.executor.access.sensor_dpis.get(&route)
    }

    /// Does not block the input callback.
    pub fn dispatch(&self, action: &Action, device_key: Option<&ConfigKey>) {
        self.executor.dispatch(action, device_key);
    }

    /// Dispatches a slot chosen in an open Actions Ring. The HID++ capture
    /// session that opened the ring travels with the activation, so an action
    /// that writes back to that keyboard (for example
    /// [`Action::CycleBacklightEffect`]) is checked against the session that
    /// pressed the trigger, not whichever session replaced it while the ring
    /// stayed open.
    pub fn dispatch_activation(&self, activation: &ActionRingActivation) {
        self.executor.dispatch_origin(
            &activation.action,
            Some(&activation.device_key),
            ActionDispatchTarget::capture(),
            activation.session.as_ref(),
        );
    }

    pub(crate) fn dispatch_pointer_action(
        &self,
        action: &Action,
        device_key: Option<&ConfigKey>,
        pointer: Option<PointerPress>,
    ) {
        self.executor.dispatch_to(
            action,
            device_key,
            ActionDispatchTarget::for_pointer(pointer, openlogi_hook::frontmost_safari_pid),
        );
    }

    pub(crate) fn try_hook_button_down(
        &self,
        device: Option<&openlogi_hook::EventDevice>,
        button: ButtonId,
        binding: Option<&Binding>,
        target: ActionDispatchTarget,
    ) -> Option<PressToken> {
        self.buttons
            .try_hook_down_with_target(device, button, binding, target)
    }

    pub(crate) fn try_hook_button_up(
        &self,
        device: Option<&openlogi_hook::EventDevice>,
        button: ButtonId,
    ) -> bool {
        self.buttons.try_hook_up(device, button)
    }

    pub(crate) fn try_hook_key_down(
        &self,
        key: FunctionKey,
        action: &Action,
        target: ActionDispatchTarget,
    ) -> bool {
        self.buttons
            .try_hook_key_down(key, action, target)
            .is_some()
    }

    pub(crate) fn try_hook_key_up(&self, key: FunctionKey) -> bool {
        self.buttons.try_hook_key_up(key)
    }

    pub(crate) fn try_dispatch_while_pressed(&self, press: &PressToken, action: &Action) -> bool {
        self.buttons.try_trigger_while_pressed(press, action)
    }

    pub(crate) fn press_is_current(&self, press: &PressToken) -> bool {
        self.buttons.is_current(press)
    }

    /// Keeps a hold button's release from also firing its click.
    pub(crate) fn try_hold_used_while_pressed(&self, press: &PressToken) -> bool {
        self.buttons.try_hold_used_while_pressed(press)
    }

    /// End a gesture hold whose release was lost before another button takes
    /// over the thread-local gesture accumulator.
    fn cancel_stale_hook_press(&self, press: &PressToken) {
        self.buttons.cancel_stale_press(press);
    }

    /// The terminal edge for [`openlogi_hook::MouseEvent::CaptureInterrupted`].
    pub(crate) fn cancel_hook_thread_buttons(&self) {
        self.buttons.cancel_hook_thread();
    }

    pub(crate) fn try_hidpp_button_down(
        &self,
        session: &HidppSessionId,
        button: ButtonId,
        binding: Option<&Binding>,
        pointer: Option<PointerPress>,
    ) -> Option<PressToken> {
        self.buttons.try_hidpp_down(
            session,
            button,
            binding,
            ActionDispatchTarget::for_pointer(pointer, openlogi_hook::frontmost_safari_pid),
        )
    }

    pub(crate) fn try_hidpp_button_up(&self, session: &HidppSessionId, button: ButtonId) -> bool {
        self.buttons.try_hidpp_up(session, button)
    }

    /// For firmware reports that expose no physical release edge.
    pub(crate) fn dispatch_hidpp_button_pulse(
        &self,
        session: &HidppSessionId,
        button: ButtonId,
        binding: Option<&Binding>,
        pointer: Option<PointerPress>,
    ) {
        self.buttons.try_hidpp_pulse(
            session,
            button,
            binding,
            ActionDispatchTarget::for_pointer(pointer, openlogi_hook::frontmost_safari_pid),
        );
    }

    pub(crate) fn cancel_hidpp_session(&self, session: &HidppSessionId) {
        self.buttons.cancel_hidpp_session(session);
    }

    pub(crate) fn cancel_hidpp_g_keys(&self, session: &HidppSessionId) {
        self.buttons.cancel_hidpp_g_keys(session);
    }

    /// Events already queued under the old generation are ignored even if they
    /// arrive after this call's wake-up.
    pub fn cancel_all_buttons(&self) {
        self.buttons.invalidate_all();
    }

    /// Keyboard and explicitly focus-scoped holds keep their own lifecycles.
    /// Preserve presses already admitted against the newly published target.
    pub fn cancel_pointer_buttons_except(&self, current: openlogi_hook::PointerTarget) {
        self.buttons.cancel_pointer_except(current);
    }

    /// HID++ capture does not depend on Accessibility and remains active when the
    /// native hook stops.
    pub fn cancel_hook_buttons(&self) {
        self.buttons.cancel_hooks();
    }
}

/// Per direction, and shared across OS-hook and HID++ capture paths.
const BROWSER_NAV_DEBOUNCE: Duration = Duration::from_millis(150);

static BROWSER_NAV_LAST: Mutex<BrowserNavDebounce> = Mutex::new(BrowserNavDebounce {
    back: None,
    forward: None,
});

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BrowserNavDirection {
    Back,
    Forward,
}

#[derive(Default)]
struct BrowserNavDebounce {
    back: Option<Instant>,
    forward: Option<Instant>,
}

impl BrowserNavDebounce {
    fn slot(&mut self, direction: BrowserNavDirection) -> &mut Option<Instant> {
        match direction {
            BrowserNavDirection::Back => &mut self.back,
            BrowserNavDirection::Forward => &mut self.forward,
        }
    }
}

struct BrowserNavDebounceReservation {
    direction: BrowserNavDirection,
    timestamp: Option<Instant>,
}

impl BrowserNavDebounceReservation {
    fn commit(mut self) {
        let mut last = BROWSER_NAV_LAST
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let slot = last.slot(self.direction);
        if *slot == self.timestamp.take() {
            // AX may take longer than the debounce interval. Start that interval
            // at completion, before the button worker dequeues a duplicate path.
            *slot = Some(Instant::now());
        }
    }
}

impl Drop for BrowserNavDebounceReservation {
    fn drop(&mut self) {
        if let Some(timestamp) = self.timestamp {
            let mut last = BROWSER_NAV_LAST
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let slot = last.slot(self.direction);
            if *slot == Some(timestamp) {
                *slot = None;
            }
        }
    }
}

fn browser_nav_debounce_begin(action: &Action) -> Option<BrowserNavDebounceReservation> {
    let mut last = BROWSER_NAV_LAST
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    let direction = if matches!(action, Action::BrowserForward) {
        BrowserNavDirection::Forward
    } else {
        BrowserNavDirection::Back
    };
    let slot = last.slot(direction);
    let now = Instant::now();
    let fire = slot.is_none_or(|time| now.duration_since(time) >= BROWSER_NAV_DEBOUNCE);
    if fire {
        *slot = Some(now);
        Some(BrowserNavDebounceReservation {
            direction,
            timestamp: Some(now),
        })
    } else {
        None
    }
}

fn dispatch_browser_navigation(
    action: &Action,
    target: ActionDispatchTarget,
    ax_navigate: impl FnOnce(ProcessId, bool) -> bool,
    keyboard: impl FnOnce(),
) -> bool {
    match target {
        ActionDispatchTarget::SafariProcess(pid) => {
            let navigated = ax_navigate(pid, matches!(action, Action::BrowserForward));
            if !navigated {
                info!(%pid, action = %action.label(), "captured Safari navigation unavailable — keyboard fallback suppressed");
            }
            navigated
        }
        ActionDispatchTarget::Keyboard => {
            keyboard();
            true
        }
        ActionDispatchTarget::Pointer { .. } => {
            unreachable!("pointer targets resolve before navigation")
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use openlogi_core::binding::MouseButton;

    use super::*;

    static BROWSER_NAV_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn executor_with(pointer_speeds: Arc<PointerSpeeds>) -> ActionExecutor {
        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let (requests, _requests_rx) = tokio::sync::mpsc::unbounded_channel();
        ActionExecutor {
            dpi_cycle: Arc::default(),
            pointer_speeds,
            access: DeviceAccess {
                device_io,
                ..crate::test_support::device_access()
            },
            requests,
            cycles: Arc::default(),
        }
    }

    /// The MX Ergo's precision button keeps its default Cycle DPI Presets
    /// binding, so each press switches precision mode instead of being dropped
    /// (#1372).
    #[test]
    fn cycle_dpi_presets_toggles_precision_mode_on_a_scaled_mouse() {
        let pointer_speeds = Arc::new(PointerSpeeds::default());
        pointer_speeds.publish(
            None,
            [crate::pointer_speed::SpeedMouse {
                key: ConfigKey::legacy_model("ergo"),
                route: openlogi_core::hid::DeviceRoute::Unifying {
                    receiver_uid: "UNIFYING".into(),
                    slot: 1,
                },
                saved: crate::pointer_speed::SavedSpeed::Scaled(None),
            }],
        );
        let executor = executor_with(pointer_speeds.clone());

        executor.dispatch(
            &Action::CycleDpiPresets,
            Some(&ConfigKey::legacy_model("ergo")),
        );
        assert!(pointer_speeds.precision(&ConfigKey::legacy_model("ergo")));
        executor.dispatch(
            &Action::CycleDpiPresets,
            Some(&ConfigKey::legacy_model("ergo")),
        );
        assert!(!pointer_speeds.precision(&ConfigKey::legacy_model("ergo")));

        executor.dispatch(
            &Action::CycleDpiPresets,
            Some(&ConfigKey::legacy_model("master")),
        );
        assert!(!pointer_speeds.precision(&ConfigKey::legacy_model("master")));
    }

    /// An older panel or a hand edit can save presets for a scaled mouse, which
    /// has no DPI to write them to.
    #[test]
    fn cycle_dpi_presets_prefers_precision_mode_over_saved_presets() {
        let route = openlogi_core::hid::DeviceRoute::Unifying {
            receiver_uid: "UNIFYING".into(),
            slot: 1,
        };
        let pointer_speeds = Arc::new(PointerSpeeds::default());
        pointer_speeds.publish(
            None,
            [crate::pointer_speed::SpeedMouse {
                key: ConfigKey::legacy_model("ergo"),
                route: route.clone(),
                saved: crate::pointer_speed::SavedSpeed::Scaled(None),
            }],
        );
        let mut executor = executor_with(pointer_speeds.clone());
        let mut cycles = DpiCycles::default();
        cycles.by_key.insert(
            ConfigKey::legacy_model("ergo"),
            DpiCycleState::new(
                vec![
                    openlogi_core::hid::Dpi::new(800),
                    openlogi_core::hid::Dpi::new(1600),
                ],
                route,
            ),
        );
        executor.dpi_cycle = Arc::new(RwLock::new(cycles));

        executor.dispatch(
            &Action::CycleDpiPresets,
            Some(&ConfigKey::legacy_model("ergo")),
        );

        assert!(pointer_speeds.precision(&ConfigKey::legacy_model("ergo")));
        let cycles = executor.dpi_cycle.read().expect("dpi_cycle lock");
        assert_eq!(
            cycles.by_key["ergo"].index(),
            Some(0),
            "the presets did not cycle"
        );
    }

    /// A DPI mouse has DPI to cycle, so its DPI button keeps cycling the
    /// presets (#1931).
    #[test]
    fn a_dpi_mouse_cycles_its_presets_and_a_preset_ends_precision_mode() {
        let route = openlogi_core::hid::DeviceRoute::Unifying {
            receiver_uid: "UNIFYING".into(),
            slot: 2,
        };
        let pointer_speeds = Arc::new(PointerSpeeds::default());
        pointer_speeds.publish(
            None,
            [crate::pointer_speed::SpeedMouse {
                key: ConfigKey::legacy_model("master"),
                route: route.clone(),
                saved: crate::pointer_speed::SavedSpeed::Dpi(None),
            }],
        );
        let mut executor = executor_with(pointer_speeds.clone());
        let mut cycles = DpiCycles::default();
        cycles.by_key.insert(
            ConfigKey::legacy_model("master"),
            DpiCycleState::new(
                vec![
                    openlogi_core::hid::Dpi::new(800),
                    openlogi_core::hid::Dpi::new(1600),
                ],
                route,
            ),
        );
        executor.dpi_cycle = Arc::new(RwLock::new(cycles));

        executor.dispatch(
            &Action::TogglePrecisionMode,
            Some(&ConfigKey::legacy_model("master")),
        );
        assert!(pointer_speeds.precision(&ConfigKey::legacy_model("master")));

        executor.dispatch(
            &Action::CycleDpiPresets,
            Some(&ConfigKey::legacy_model("master")),
        );
        assert!(!pointer_speeds.precision(&ConfigKey::legacy_model("master")));
        // No mouse answers in this test, so the preset write never lands
        // and the restore stays owed.
        assert!(pointer_speeds.restore_pending(&ConfigKey::legacy_model("master")));
        let cycles = executor.dpi_cycle.read().expect("dpi_cycle lock");
        assert_eq!(
            cycles.by_key["master"].index(),
            Some(1),
            "the presets cycled"
        );
    }

    #[test]
    fn ring_trigger_reaches_the_ring_over_an_unavailable_pointer_target() {
        // The second press that toggles the ring closed lands on the ring's
        // own overlay window, which the pointer hit test reports as
        // unavailable.
        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let (requests, mut ring_rx) = tokio::sync::mpsc::unbounded_channel();
        let executor = ActionExecutor {
            dpi_cycle: Arc::default(),
            pointer_speeds: Arc::default(),
            access: DeviceAccess {
                device_io,
                ..crate::test_support::device_access()
            },
            requests,
            cycles: Arc::default(),
        };

        executor.dispatch_to(
            &Action::ShowActionsRing,
            Some(&ConfigKey::legacy_model("mouse")),
            ActionDispatchTarget::for_pointer(
                Some(PointerPress::distinct(
                    openlogi_hook::PointerTarget::Unavailable,
                )),
                || None,
            ),
        );

        assert_eq!(
            ring_rx.try_recv(),
            Ok(ActionRequest::ShowActionsRing {
                device_key: Some(ConfigKey::legacy_model("mouse")),
                session: None,
            })
        );
    }

    #[test]
    fn a_ring_trigger_reports_its_release_unless_canceled() {
        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        let mut runtime = ActionRuntime::new(
            Arc::default(),
            Arc::default(),
            DeviceAccess {
                device_io,
                ..crate::test_support::device_access()
            },
            requests,
            Arc::default(),
        )
        .expect("the button worker must start");
        let buttons = runtime.dispatcher().buttons;
        let ring = Binding::Single(Action::ShowActionsRing);
        let opened = ActionRequest::ShowActionsRing {
            device_key: None,
            session: None,
        };

        buttons
            .try_hook_down(ButtonId::MiddleClick, Some(&ring))
            .expect("the press must be accepted");
        assert!(buttons.try_hook_up(None, ButtonId::MiddleClick));
        assert_eq!(received.blocking_recv(), Some(opened.clone()));
        assert_eq!(
            received.blocking_recv(),
            Some(ActionRequest::ActionsRingTriggerReleased)
        );

        buttons
            .try_hook_down(ButtonId::MiddleClick, Some(&ring))
            .expect("the press must be accepted");
        buttons.cancel_hook_thread();
        assert_eq!(received.blocking_recv(), Some(opened));
        runtime.shutdown();
        assert!(
            received.try_recv().is_err(),
            "a canceled trigger must not report a release"
        );
    }

    #[test]
    fn page_actions_reach_the_agent_as_page_turns() {
        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        let executor = ActionExecutor {
            dpi_cycle: Arc::default(),
            pointer_speeds: Arc::default(),
            access: DeviceAccess {
                device_io,
                ..crate::test_support::device_access()
            },
            requests,
            cycles: Arc::default(),
        };
        let unavailable = || {
            ActionDispatchTarget::for_pointer(
                Some(PointerPress::distinct(
                    openlogi_hook::PointerTarget::Unavailable,
                )),
                || None,
            )
        };

        executor.dispatch_to(
            &Action::NextKeypadPage,
            Some(&ConfigKey::legacy_model("keypad")),
            unavailable(),
        );
        executor.dispatch_to(
            &Action::PreviousKeypadPage,
            Some(&ConfigKey::legacy_model("keypad")),
            unavailable(),
        );

        for turn in [PageTurn::Next, PageTurn::Previous] {
            assert_eq!(
                received.try_recv(),
                Ok(ActionRequest::TurnKeypadPage {
                    device_key: Some(ConfigKey::legacy_model("keypad")),
                    turn,
                })
            );
        }
    }

    #[test]
    fn instantaneous_actions_do_not_enter_held_state() {
        let press = PressToken::hook_for_test(1, ButtonId::Back);
        let mut held = HeldShortcuts::default();

        assert!(!held.start(&press, &Action::Copy));
        held.end(&press);
    }

    /// A resolved effect cycle takes the common press path in both
    /// placements: a short binding cycles at key-down, and a long-press
    /// binding cycles when its threshold fires. The key interception this
    /// replaced bypassed the press timer, so a long press sharing the key
    /// with a short cycle never ran.
    #[test]
    fn a_backlight_cycle_resolves_in_short_and_long_placements() {
        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let (requests, _received) = tokio::sync::mpsc::unbounded_channel();
        let cycles = Arc::new(CycleBacklightSink::default());
        let resolved = Arc::new(Mutex::new(Vec::<ConfigKey>::new()));
        cycles.register({
            let resolved = Arc::clone(&resolved);
            move |config_key, _session| {
                resolved
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(config_key.clone());
                true
            }
        });
        let wait_for = |resolved: &Mutex<Vec<ConfigKey>>, expected: usize| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while resolved.lock().unwrap().len() < expected && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        };
        let mut runtime = ActionRuntime::new(
            Arc::default(),
            Arc::default(),
            DeviceAccess {
                device_io,
                ..crate::test_support::device_access()
            },
            requests,
            Arc::clone(&cycles),
        )
        .expect("the button worker must start");
        let buttons = runtime.dispatcher().buttons;
        let keyboard = ConfigKey::legacy_model("keyboard");
        let session = HidppSessionId::new(&keyboard);

        // Short placement: the cycle resolves at key-down.
        let short = Binding::Single(Action::CycleBacklightEffect);
        buttons.try_hidpp_down(
            &session,
            ButtonId::Back,
            Some(&short),
            ActionDispatchTarget::capture(),
        );
        wait_for(&resolved, 1);
        assert_eq!(
            resolved.lock().unwrap().as_slice(),
            std::slice::from_ref(&keyboard),
            "a short cycle resolves at key-down"
        );
        assert!(buttons.try_hidpp_up(&session, ButtonId::Back));

        // Long placement: the cycle resolves when the threshold fires, not
        // at key-down. `None` keeps the short action free of OS injection;
        // the placement is what this pins.
        resolved.lock().unwrap().clear();
        let long = openlogi_core::binding::LongPressBinding::new(
            Action::None,
            Action::CycleBacklightEffect,
        );
        let held = Binding::LongPress(long);
        buttons.try_hidpp_down(
            &session,
            ButtonId::Forward,
            Some(&held),
            ActionDispatchTarget::capture(),
        );
        std::thread::sleep(Duration::from_millis(100));
        assert!(
            resolved.lock().unwrap().is_empty(),
            "a long-press cycle waits for its threshold"
        );
        wait_for(&resolved, 1);
        assert_eq!(
            resolved.lock().unwrap().as_slice(),
            [keyboard],
            "a long-press cycle resolves at its threshold"
        );
        assert!(buttons.try_hidpp_up(&session, ButtonId::Forward));
        runtime.shutdown();
    }

    /// A keyboard slot can open the Actions Ring whose slot cycles the
    /// backlight. The ring outlives the press that opened it, so the keyboard's
    /// capture session must travel from the press through the activation; a
    /// cycle without it is dropped as origin-less and the ring does nothing.
    #[tokio::test]
    async fn keyboard_ring_activation_preserves_cycle_origin() {
        use openlogi_core::binding::{ActionRingConfig, ActionRingSlot, RingAction};

        use crate::action_ring::{ActionRingManager, ActionRingSessionSpec};

        let (_signal, device_io) = openlogi_hid::device_io_channel();
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        let cycles = Arc::new(CycleBacklightSink::default());
        let forwarded = Arc::new(Mutex::new(Vec::<(ConfigKey, HidppSessionId)>::new()));
        cycles.register({
            let forwarded = Arc::clone(&forwarded);
            move |config_key, session| {
                forwarded
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((config_key.clone(), session.clone()));
                true
            }
        });
        let mut runtime = ActionRuntime::new(
            Arc::default(),
            Arc::default(),
            DeviceAccess {
                device_io,
                ..crate::test_support::device_access()
            },
            requests,
            Arc::clone(&cycles),
        )
        .expect("the button worker must start");
        let dispatcher = runtime.dispatcher();
        let keyboard = ConfigKey::legacy_model("keyboard");
        let session = HidppSessionId::new(&keyboard);
        let trigger = Binding::Single(Action::ShowActionsRing);

        dispatcher.buttons.try_hidpp_down(
            &session,
            ButtonId::Back,
            Some(&trigger),
            ActionDispatchTarget::capture(),
        );
        let opened = tokio::time::timeout(Duration::from_secs(5), received.recv())
            .await
            .expect("the keyboard press must open the ring in time")
            .expect("the keyboard press must open the ring");
        let ActionRequest::ShowActionsRing {
            device_key,
            session: opened_session,
        } = opened
        else {
            panic!("the press must ask for the ring, got {opened:?}");
        };
        assert_eq!(device_key.as_ref(), Some(&keyboard));
        assert_eq!(
            opened_session.as_ref(),
            Some(&session),
            "the request keeps the pressing session"
        );
        assert!(dispatcher.buttons.try_hidpp_up(&session, ButtonId::Back));
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(5), received.recv())
                .await
                .expect("the ring trigger release must arrive in time"),
            Some(ActionRequest::ActionsRingTriggerReleased)
        );

        let mut layout = ActionRingConfig::default().default;
        layout.set_action(
            ActionRingSlot::Top,
            Some(
                RingAction::new(Action::CycleBacklightEffect)
                    .expect("the cycle is a valid ring action"),
            ),
        );
        let ring = ActionRingManager::default();
        let invocation = ring.begin(ActionRingSessionSpec {
            device_key: device_key.expect("the press carried a device"),
            session: opened_session,
            haptic_route: None,
            layout,
            language: None,
            size: openlogi_core::binding::ActionRingSize::default(),
        });
        let activation = ring
            .activate(invocation.session_id, ActionRingSlot::Top)
            .expect("the slot activates");
        dispatcher.dispatch_activation(&activation);

        assert_eq!(
            forwarded.lock().expect("forwarded lock").as_slice(),
            [(keyboard, session)],
            "the slot's cycle runs against the keyboard session that opened the ring"
        );
        runtime.shutdown();
    }

    #[test]
    fn overlapping_mouse_holds_release_with_their_last_owner() {
        let recorder = openlogi_inject::record_mouse_edges();
        let mut held = HeldShortcuts::default();
        let forward = PressToken::hook_for_test(1, ButtonId::Forward);
        let wheel = PressToken::hook_for_test(2, ButtonId::MiddleClick);

        assert!(held.start(&forward, &Action::MiddleClick));
        assert!(held.start(&wheel, &Action::MiddleClick));
        assert_eq!(
            recorder.edges(),
            vec![openlogi_inject::MouseEdge::Down(MouseButton::Middle)]
        );

        held.end(&forward);
        assert_eq!(
            recorder.edges(),
            vec![openlogi_inject::MouseEdge::Down(MouseButton::Middle)]
        );
        held.end(&wheel);
        assert_eq!(
            recorder.edges(),
            vec![
                openlogi_inject::MouseEdge::Down(MouseButton::Middle),
                openlogi_inject::MouseEdge::Up(MouseButton::Middle),
            ]
        );
    }

    #[test]
    fn replacing_a_held_mouse_click_releases_the_button_it_replaces() {
        let recorder = openlogi_inject::record_mouse_edges();
        let mut held = HeldShortcuts::default();
        let press = PressToken::hook_for_test(1, ButtonId::Forward);

        assert!(held.start(&press, &Action::MiddleClick));
        assert!(held.start(&press, &Action::LeftClick));

        assert_eq!(
            recorder.edges(),
            vec![
                openlogi_inject::MouseEdge::Down(MouseButton::Middle),
                openlogi_inject::MouseEdge::Down(MouseButton::Left),
                openlogi_inject::MouseEdge::Up(MouseButton::Middle),
            ]
        );
        held.end(&press);
        assert_eq!(
            recorder.edges(),
            vec![
                openlogi_inject::MouseEdge::Down(MouseButton::Middle),
                openlogi_inject::MouseEdge::Down(MouseButton::Left),
                openlogi_inject::MouseEdge::Up(MouseButton::Middle),
                openlogi_inject::MouseEdge::Up(MouseButton::Left),
            ]
        );
    }

    /// Dropping the map is the path shutdown and unwinding take.
    #[test]
    fn releasing_or_dropping_a_held_mouse_click_posts_the_up_edge() {
        let recorder = openlogi_inject::record_mouse_edges();
        let press = PressToken::hook_for_test(1, ButtonId::Forward);
        let mut held = HeldShortcuts::default();

        assert!(held.start(&press, &Action::MiddleClick));
        held.end(&press);
        {
            let mut canceled = HeldShortcuts::default();
            assert!(canceled.start(&press, &Action::MiddleClick));
        }

        assert_eq!(
            recorder.edges(),
            vec![
                openlogi_inject::MouseEdge::Down(MouseButton::Middle),
                openlogi_inject::MouseEdge::Up(MouseButton::Middle),
                openlogi_inject::MouseEdge::Down(MouseButton::Middle),
                openlogi_inject::MouseEdge::Up(MouseButton::Middle),
            ]
        );
    }

    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    #[test]
    fn mouse_clicks_stay_one_shot_where_held_output_is_absent() {
        let press = PressToken::hook_for_test(1, ButtonId::Forward);
        let mut held = HeldShortcuts::default();

        assert!(!held.start(&press, &Action::MiddleClick));
        held.end(&press);
    }

    fn dpi_shift_executor(current: Option<Dpi>) -> ActionExecutor {
        let mut cycles = DpiCycles::default();
        let mut state = DpiCycleState::new(
            vec![Dpi::new(400), Dpi::new(1600)],
            DeviceRoute::Bolt {
                receiver_uid: "AA00".into(),
                slot: 1,
            },
        );
        state.current = current;
        cycles
            .by_key
            .insert(ConfigKey::legacy_model("mouse"), state);
        let mut executor = executor_with(Arc::default());
        executor.dpi_cycle = Arc::new(RwLock::new(cycles));
        executor
    }

    /// The mouse answers at 800 DPI; `accept` says whether it takes each DPI
    /// write.
    async fn answered_dpi_executor(
        current: Option<Dpi>,
        accept: impl Fn() -> bool + Send + Sync + 'static,
    ) -> (
        ActionExecutor,
        tokio::sync::mpsc::UnboundedReceiver<ActionRequest>,
        DeviceRoute,
    ) {
        let mut executor = dpi_shift_executor(current);
        let route = executor.dpi_cycle.read().unwrap().by_key["mouse"]
            .target
            .clone();
        crate::test_support::publish_dpi_mouse(&executor.access.registry, route.clone(), accept)
            .await;
        let (requests, received) = tokio::sync::mpsc::unbounded_channel();
        executor.requests = requests;
        (executor, received, route)
    }

    async fn next_request(
        received: &mut tokio::sync::mpsc::UnboundedReceiver<ActionRequest>,
    ) -> ActionRequest {
        tokio::time::timeout(std::time::Duration::from_secs(5), received.recv())
            .await
            .expect("the write settles")
            .expect("the executor still holds its sender")
    }

    /// Without the announcement the GUI shows the DPI from before (#2425).
    #[tokio::test]
    async fn a_dpi_preset_write_is_announced_once_it_settles() {
        for accept in [true, false] {
            let (executor, mut received, route) =
                answered_dpi_executor(Some(Dpi::new(400)), move || accept).await;

            executor.dispatch(
                &Action::CycleDpiPresets,
                Some(&ConfigKey::legacy_model("mouse")),
            );

            assert_eq!(
                next_request(&mut received).await,
                ActionRequest::SettingsWritten { route },
                "accepted: {accept}"
            );
        }
    }

    #[tokio::test]
    async fn a_dpi_step_from_the_mouse_reading_is_announced() {
        let (executor, mut received, route) = answered_dpi_executor(None, || true).await;

        executor.dispatch(
            &Action::NextDpiPreset,
            Some(&ConfigKey::legacy_model("mouse")),
        );

        assert_eq!(
            next_request(&mut received).await,
            ActionRequest::SettingsWritten { route }
        );
    }

    #[tokio::test]
    async fn a_dpi_shift_and_its_restore_are_announced() {
        for restore_lands in [true, false] {
            // The shift's write lands; the restore is the second write.
            let writes = Arc::new(AtomicUsize::new(0));
            let counted = Arc::clone(&writes);
            let (executor, mut received, route) = answered_dpi_executor(None, move || {
                counted.fetch_add(1, Ordering::SeqCst) == 0 || restore_lands
            })
            .await;
            // The mouse lists only 800 and 1600, so the shift goes to 800.
            executor.dpi_cycle.write().unwrap().by_key.insert(
                ConfigKey::legacy_model("mouse"),
                DpiCycleState::new(vec![Dpi::new(800), Dpi::new(1600)], route.clone()),
            );
            let press = PressToken::hook_for_test(1, ButtonId::G6);
            let mut held = HeldDpiShifts::default();

            held.start(&executor, &press, Some(&ConfigKey::legacy_model("mouse")));
            assert_eq!(
                next_request(&mut received).await,
                ActionRequest::SettingsWritten {
                    route: route.clone()
                }
            );
            held.end(&executor, &press);
            assert_eq!(
                next_request(&mut received).await,
                ActionRequest::SettingsWritten { route },
                "restore lands: {restore_lands}"
            );
            assert_eq!(
                writes.load(Ordering::SeqCst),
                2,
                "both writes reach the mouse"
            );
        }
    }

    fn publish_speed_mouse(executor: &ActionExecutor, route: &DeviceRoute) {
        executor.pointer_speeds.publish(
            None,
            [crate::pointer_speed::SpeedMouse {
                key: ConfigKey::legacy_model("mouse"),
                route: route.clone(),
                saved: crate::pointer_speed::SavedSpeed::Dpi(Some(Dpi::new(1600))),
            }],
        );
    }

    /// Neither changes the DPI that config or an action last chose.
    #[tokio::test]
    async fn precision_mode_and_a_held_dpi_shift_change_the_sensor_dpi() {
        let (executor, mut received, route) = answered_dpi_executor(None, || true).await;
        let key = ConfigKey::legacy_model("mouse");
        // The mouse lists only 800 and 1600.
        let mut state = DpiCycleState::new(vec![Dpi::new(800), Dpi::new(1600)], route.clone());
        state.reapplied(Dpi::new(1600));
        executor
            .dpi_cycle
            .write()
            .unwrap()
            .by_key
            .insert(key.clone(), state);
        publish_speed_mouse(&executor, &route);
        let sensor = |executor: &ActionExecutor| executor.access.sensor_dpis.get(&route);

        for expected in [800, 1600] {
            executor.dispatch(&Action::TogglePrecisionMode, Some(&key));
            next_request(&mut received).await;
            assert_eq!(sensor(&executor), Some(Dpi::new(expected)), "precision");
        }

        let press = PressToken::hook_for_test(1, ButtonId::G6);
        let mut held = HeldDpiShifts::default();
        held.start(&executor, &press, Some(&key));
        next_request(&mut received).await;
        assert_eq!(sensor(&executor), Some(Dpi::new(800)), "shift held");
        held.end(&executor, &press);
        next_request(&mut received).await;
        assert_eq!(sensor(&executor), Some(Dpi::new(1600)), "shift released");
    }

    #[tokio::test]
    async fn a_shift_from_unsaved_precision_restores_the_sensor_default() {
        for quick in [false, true] {
            let mut executor = dpi_shift_executor(None);
            let key = ConfigKey::legacy_model("mouse");
            let route = executor.dpi_cycle.read().unwrap().by_key["mouse"]
                .target
                .clone();
            let mouse = crate::test_support::dpi_mouse(|| true);
            openlogi_device::test_support::publish_scripted_channel(
                &executor.access.registry,
                "default-dpi",
                route.clone(),
                move |request| {
                    let mut response = mouse(request)?;
                    if request[2] == 0 && request[3] >> 4 == 0 && request[4..6] == [0x22, 0x01] {
                        response[6] = 1;
                    }
                    if request[2] == 4 && request[3] >> 4 == 2 {
                        response[7..9].copy_from_slice(&1600u16.to_be_bytes());
                    }
                    Some(response)
                },
            )
            .await;
            executor.pointer_speeds.publish(
                None,
                [crate::pointer_speed::SpeedMouse {
                    key: key.clone(),
                    route: route.clone(),
                    saved: crate::pointer_speed::SavedSpeed::Dpi(None),
                }],
            );
            executor.dpi_cycle.write().unwrap().by_key.insert(
                key.clone(),
                DpiCycleState::new(vec![Dpi::new(800), Dpi::new(1600)], route.clone()),
            );
            let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
            executor.requests = requests;
            executor.dispatch(&Action::TogglePrecisionMode, Some(&key));
            next_request(&mut received).await;
            assert_eq!(executor.access.sensor_dpis.get(&route), Some(Dpi::new(800)));

            let blocked = if quick {
                Some(
                    executor
                        .access
                        .receiver_access
                        .acquire_exclusive(crate::receiver_access::ExclusiveAccessReason::Pairing)
                        .await,
                )
            } else {
                None
            };
            let press = PressToken::hook_for_test(1, ButtonId::G6);
            let mut held = HeldDpiShifts::default();
            held.start(&executor, &press, Some(&key));
            if !quick {
                next_request(&mut received).await;
            }
            held.end(&executor, &press);
            drop(blocked);
            next_request(&mut received).await;
            assert_eq!(
                executor.access.sensor_dpis.get(&route),
                Some(Dpi::new(1600)),
                "quick: {quick}"
            );
        }
    }

    #[tokio::test]
    async fn a_failed_shift_restore_is_reapplied_after_reconnection() {
        let writes = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&writes);
        let (executor, mut received, route) = answered_dpi_executor(None, move || {
            !matches!(counted.fetch_add(1, Ordering::SeqCst), 1 | 3)
        })
        .await;
        let key = ConfigKey::legacy_model("mouse");
        executor.pointer_speeds.publish(
            None,
            [crate::pointer_speed::SpeedMouse {
                key: key.clone(),
                route: route.clone(),
                saved: crate::pointer_speed::SavedSpeed::Dpi(None),
            }],
        );
        executor.dpi_cycle.write().unwrap().by_key.insert(
            key.clone(),
            DpiCycleState::new(vec![Dpi::new(800), Dpi::new(1600)], route.clone()),
        );
        executor
            .access
            .sensor_dpis
            .write(
                &executor.access.registry.lookup(&route).unwrap(),
                openlogi_hid::DpiTarget::Value(Dpi::new(1600)),
            )
            .await
            .unwrap();
        writes.store(0, Ordering::SeqCst);
        let press = PressToken::hook_for_test(1, ButtonId::G6);
        let mut held = HeldDpiShifts::default();
        for _ in 0..2 {
            held.start(&executor, &press, Some(&key));
            next_request(&mut received).await;
            assert_eq!(executor.access.sensor_dpis.get(&route), Some(Dpi::new(800)));
            held.end(&executor, &press);
            next_request(&mut received).await;
        }
        executor.dpi_cycle.write().unwrap().reconnected(&key);
        executor.access.sensor_dpis.reconnected(&route);
        let restore = executor
            .pointer_speeds
            .reapply(&key, &route, crate::pointer_speed::SavedSpeed::Dpi(None))
            .expect("the failed release still owes its restore");
        assert_eq!(
            restore.dpi(),
            Some(Dpi::new(1600)),
            "the pre-shift reading survives reconnect"
        );
        executor.write_speed(restore);
        next_request(&mut received).await;
        assert_eq!(writes.load(Ordering::SeqCst), 5);
        assert!(!executor.pointer_speeds.restore_pending(&key));
        assert_eq!(
            executor.access.sensor_dpis.get(&route),
            Some(Dpi::new(1600))
        );
    }

    /// A lost LED reply holds the write open for seconds after the sensor changed.
    #[tokio::test]
    async fn the_sensor_dpi_is_known_before_the_led_answers() {
        const LED_LOOKUP: [u8; 2] = [0x13, 0x00];
        let mut executor = dpi_shift_executor(None);
        let route = executor.dpi_cycle.read().unwrap().by_key["mouse"]
            .target
            .clone();
        let mouse = crate::test_support::dpi_mouse(|| true);
        crate::test_support::in_time(
            "publishing the mouse",
            openlogi_device::test_support::publish_scripted_channel(
                &executor.access.registry,
                "silent-led",
                route.clone(),
                move |request| {
                    let lookup = request[2] == 0 && request[3] >> 4 == 0;
                    if lookup && request[4..6] == LED_LOOKUP {
                        return None;
                    }
                    mouse(request)
                },
            ),
        )
        .await;
        let (requests, mut received) = tokio::sync::mpsc::unbounded_channel();
        executor.requests = requests;
        publish_speed_mouse(&executor, &route);

        executor.dispatch(
            &Action::TogglePrecisionMode,
            Some(&ConfigKey::legacy_model("mouse")),
        );

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while executor.access.sensor_dpis.get(&route) != Some(Dpi::new(800)) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the DPI is known while the LED is silent");
        assert!(
            received.try_recv().is_err(),
            "the write still waits for the LED"
        );
    }

    #[test]
    fn a_dpi_step_reads_the_mouse_only_while_its_dpi_is_unknown() {
        let unknown = dpi_shift_executor(None);
        assert!(unknown.step_dpi_from_reading(
            Some(&ConfigKey::legacy_model("mouse")),
            DpiCycleState::step_up_from
        ));
        assert!(unknown.step_dpi_from_reading(
            Some(&ConfigKey::legacy_model("mouse")),
            DpiCycleState::step_down_from
        ));
        assert!(!unknown.step_dpi_from_reading(
            Some(&ConfigKey::legacy_model("missing")),
            DpiCycleState::step_up_from
        ));

        let known = dpi_shift_executor(Some(Dpi::new(1600)));
        assert!(!known.step_dpi_from_reading(
            Some(&ConfigKey::legacy_model("mouse")),
            DpiCycleState::step_up_from
        ));
    }

    /// A preset step caches its DPI when the write is requested. When the mouse
    /// rejects it, the next DPI shift must not return to that DPI.
    #[test]
    fn a_rejected_preset_step_leaves_the_dpi_shift_returning_to_the_old_dpi() {
        let executor = dpi_shift_executor(Some(Dpi::new(400)));
        let route = DeviceRoute::Bolt {
            receiver_uid: "AA00".into(),
            slot: 1,
        };
        let stepped = executor.pick_preset(
            Some(&ConfigKey::legacy_model("mouse")),
            DpiCycleState::step_up,
        );
        assert_eq!(stepped.map(|(dpi, _)| dpi), Some(Dpi::new(1600)));
        executor.preset_rejected(route)(Dpi::new(1600));
        assert_eq!(
            executor
                .dpi_cycle
                .read()
                .unwrap()
                .current(&ConfigKey::legacy_model("mouse")),
            None
        );

        let press = PressToken::hook_for_test(1, ButtonId::G6);
        let mut held = HeldDpiShifts::default();
        held.start(&executor, &press, Some(&ConfigKey::legacy_model("mouse")));
        let shift = held.by_device.values().next().unwrap();
        // What the shift's own write reads from the mouse, which kept 400.
        shift.before.set(Dpi::new(400));
        let cycles = executor.dpi_cycle.read().unwrap();
        assert_eq!(shift.restore_to(&cycles), Some(Dpi::new(400)));
    }

    #[test]
    fn a_rejected_preset_step_keeps_a_newer_pick() {
        let executor = dpi_shift_executor(Some(Dpi::new(400)));
        let route = DeviceRoute::Bolt {
            receiver_uid: "AA00".into(),
            slot: 1,
        };
        executor.pick_preset(
            Some(&ConfigKey::legacy_model("mouse")),
            DpiCycleState::step_up,
        );
        executor.pick_preset(
            Some(&ConfigKey::legacy_model("mouse")),
            DpiCycleState::step_down,
        );
        executor.preset_rejected(route)(Dpi::new(1600));
        assert_eq!(
            executor
                .dpi_cycle
                .read()
                .unwrap()
                .current(&ConfigKey::legacy_model("mouse")),
            Some(Dpi::new(400))
        );
    }

    #[test]
    fn dpi_shift_ends_only_with_the_last_held_press() {
        let executor = dpi_shift_executor(Some(Dpi::new(1200)));
        let (first, second) = (
            PressToken::hook_for_test(1, ButtonId::G6),
            PressToken::hook_for_test(2, ButtonId::G7),
        );
        let mut held = HeldDpiShifts::default();
        held.start(&executor, &first, Some(&ConfigKey::legacy_model("mouse")));
        held.start(&executor, &second, Some(&ConfigKey::legacy_model("mouse")));
        held.end(&executor, &first);
        assert_eq!(held.by_device.values().next().map(|h| h.presses), Some(1));
        held.end(&executor, &second);
        assert!(held.by_device.is_empty() && held.by_press.is_empty());
    }

    /// A press right after a release can supersede the pending restore while
    /// the sensor is still at the shifted DPI, so it must not read again.
    #[test]
    fn dpi_shift_keeps_its_reading_until_a_restore_is_written() {
        let executor = dpi_shift_executor(None);
        let (first, second) = (
            PressToken::hook_for_test(1, ButtonId::G6),
            PressToken::hook_for_test(2, ButtonId::G6),
        );
        let mut held = HeldDpiShifts::default();
        held.start(&executor, &first, Some(&ConfigKey::legacy_model("mouse")));
        let before = held.by_device.values().next().unwrap().before.clone();
        before.set(Dpi::new(1200));
        held.end(&executor, &first);

        held.start(&executor, &second, Some(&ConfigKey::legacy_model("mouse")));
        let again = &held.by_device.values().next().unwrap().before;
        assert_eq!(again.get(), Some(Dpi::new(1200)));
        before.clear();
        assert_eq!(again.get(), None, "a written restore forgets the reading");
    }

    /// A failed restore keeps the reading, but a reconnect puts the mouse at
    /// its onboard DPI, so the next hold must read it again.
    #[test]
    fn a_dpi_shift_after_a_reconnect_reads_the_mouse_again() {
        let executor = dpi_shift_executor(None);
        let press = PressToken::hook_for_test(1, ButtonId::G6);
        executor.dpi_cycle.read().unwrap().by_key["mouse"]
            .before_shift
            .set(Dpi::new(1200));
        executor
            .dpi_cycle
            .write()
            .unwrap()
            .reconnected(&ConfigKey::legacy_model("mouse"));

        let mut held = HeldDpiShifts::default();
        held.start(&executor, &press, Some(&ConfigKey::legacy_model("mouse")));
        assert_eq!(held.by_device.values().next().unwrap().before.get(), None);
    }

    #[test]
    fn a_rejected_panel_dpi_during_a_shift_still_returns_to_the_start() {
        let executor = dpi_shift_executor(Some(Dpi::new(1200)));
        let press = PressToken::hook_for_test(1, ButtonId::G6);
        let mut held = HeldDpiShifts::default();
        held.start(&executor, &press, Some(&ConfigKey::legacy_model("mouse")));

        let route = DeviceRoute::Bolt {
            receiver_uid: "AA00".into(),
            slot: 1,
        };
        let mut cycles = executor.dpi_cycle.write().unwrap();
        cycles.reapplied_at(&route, Dpi::new(1600));
        cycles.rejected_at(&route, Dpi::new(1600));
        let shift = held.by_device.values().next().unwrap();
        assert_eq!(shift.restore_to(&cycles), Some(Dpi::new(1200)));
    }

    #[test]
    fn dpi_shift_returns_to_the_dpi_last_set_or_else_the_one_it_read() {
        let mut cycles = DpiCycles::default();
        cycles.by_key.insert(
            ConfigKey::legacy_model("mouse"),
            DpiCycleState::new(
                vec![Dpi::new(400), Dpi::new(1600)],
                DeviceRoute::Bolt {
                    receiver_uid: "AA00".into(),
                    slot: 1,
                },
            ),
        );
        let held = HeldDpiShift {
            presses: 1,
            key: ConfigKey::legacy_model("mouse"),
            route: DeviceRoute::Bolt {
                receiver_uid: "AA00".into(),
                slot: 1,
            },
            before: DpiBeforeShift::default(),
            own_restore: None,
        };
        // Never set and not read yet: a preset is not the DPI to return to.
        assert_eq!(held.restore_to(&cycles), None);
        held.before.set(Dpi::new(1200));
        assert_eq!(held.restore_to(&cycles), Some(Dpi::new(1200)));
        cycles
            .state_for(Some(&ConfigKey::legacy_model("mouse")))
            .unwrap()
            .step_up();
        assert_eq!(held.restore_to(&cycles), Some(Dpi::new(1600)));
    }

    /// Precision mode's write may still be waiting, so the release writes
    /// nothing after it.
    #[test]
    fn dpi_shift_release_leaves_precision_mode_alone() {
        let speeds = Arc::new(PointerSpeeds::default());
        speeds.publish(
            None,
            [crate::pointer_speed::SpeedMouse {
                key: ConfigKey::legacy_model("mouse"),
                route: DeviceRoute::Bolt {
                    receiver_uid: "AA00".into(),
                    slot: 1,
                },
                saved: crate::pointer_speed::SavedSpeed::Dpi(Some(Dpi::new(1600))),
            }],
        );
        let mut executor = dpi_shift_executor(None);
        executor.pointer_speeds = Arc::clone(&speeds);
        let press = PressToken::hook_for_test(1, ButtonId::G7);
        let mut held = HeldDpiShifts::default();
        held.start(&executor, &press, Some(&ConfigKey::legacy_model("mouse")));
        let before = held.by_device.values().next().unwrap().before.clone();
        before.set(Dpi::new(1200));
        let (on, _) = speeds
            .toggle_precision(
                Some(&ConfigKey::legacy_model("mouse")),
                PrecisionPress::Assigned,
            )
            .expect("a DPI mouse toggles precision mode");
        assert!(on);

        held.end(&executor, &press);
        assert!(held.by_device.is_empty());
        assert_eq!(before.get(), None, "the reading goes with the restore");
    }

    /// A quick press while precision mode is on: the shift's own low write ended
    /// the mode and still waits when the press ends.
    #[test]
    fn a_quick_dpi_shift_in_precision_mode_still_restores() {
        let speeds = Arc::new(PointerSpeeds::default());
        speeds.publish(
            None,
            [crate::pointer_speed::SpeedMouse {
                key: ConfigKey::legacy_model("mouse"),
                route: DeviceRoute::Bolt {
                    receiver_uid: "AA00".into(),
                    slot: 1,
                },
                saved: crate::pointer_speed::SavedSpeed::Dpi(Some(Dpi::new(1600))),
            }],
        );
        speeds
            .toggle_precision(
                Some(&ConfigKey::legacy_model("mouse")),
                PrecisionPress::Assigned,
            )
            .expect("precision on");
        let mut executor = dpi_shift_executor(None);
        executor.pointer_speeds = Arc::clone(&speeds);
        let press = PressToken::hook_for_test(1, ButtonId::G7);
        let mut held = HeldDpiShifts::default();
        held.start(&executor, &press, Some(&ConfigKey::legacy_model("mouse")));
        let before = held.by_device.values().next().unwrap().before.clone();
        before.set(Dpi::new(1200));

        held.end(&executor, &press);
        assert!(held.by_device.is_empty());
        assert_eq!(
            before.get(),
            Some(Dpi::new(1200)),
            "the release restores, so it keeps the reading until it lands"
        );
    }

    #[test]
    fn entering_host_mode_writes_the_saved_dpi_again() {
        let speeds = Arc::new(PointerSpeeds::default());
        speeds.publish(
            None,
            [crate::pointer_speed::SpeedMouse {
                key: ConfigKey::legacy_model("mouse"),
                route: DeviceRoute::Bolt {
                    receiver_uid: "AA00".into(),
                    slot: 1,
                },
                saved: crate::pointer_speed::SavedSpeed::Dpi(Some(Dpi::new(1600))),
            }],
        );
        let mut executor = dpi_shift_executor(Some(Dpi::new(400)));
        executor.pointer_speeds = speeds;

        executor.host_mode_entered(&ConfigKey::legacy_model("mouse"));
        let cycles = executor.dpi_cycle.read().expect("dpi_cycle lock");
        assert_eq!(
            cycles.current(&ConfigKey::legacy_model("mouse")),
            Some(Dpi::new(1600))
        );
    }

    #[test]
    fn captured_safari_navigation_keeps_press_time_pid_and_never_falls_back() {
        for (action, forward) in [(Action::BrowserBack, false), (Action::BrowserForward, true)] {
            for navigated in [false, true] {
                let mut pid_and_direction = None;
                let mut keyboard = false;
                assert_eq!(
                    dispatch_browser_navigation(
                        &action,
                        ActionDispatchTarget::SafariProcess(ProcessId::new(417).unwrap()),
                        |pid, direction| {
                            pid_and_direction = Some((pid, direction));
                            navigated
                        },
                        || keyboard = true,
                    ),
                    navigated
                );
                assert_eq!(
                    pid_and_direction,
                    Some((ProcessId::new(417).unwrap(), forward))
                );
                assert!(!keyboard);
            }
        }
    }

    #[test]
    fn keyboard_navigation_never_reinterprets_a_later_safari_focus() {
        let mut ax_called = false;
        let mut keyboard = false;

        assert!(dispatch_browser_navigation(
            &Action::BrowserForward,
            ActionDispatchTarget::Keyboard,
            |_, _| {
                ax_called = true;
                true
            },
            || keyboard = true,
        ));

        assert!(!ax_called);
        assert!(keyboard);
    }

    #[test]
    fn browser_navigation_debounce_is_per_direction_and_expires() {
        let _guard = BROWSER_NAV_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        *BROWSER_NAV_LAST
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = BrowserNavDebounce {
            back: Some(now),
            forward: None,
        };

        assert!(browser_nav_debounce_begin(&Action::BrowserBack).is_none());
        assert!(browser_nav_debounce_begin(&Action::BrowserForward).is_some());

        let expired = Instant::now()
            .checked_sub(BROWSER_NAV_DEBOUNCE)
            .expect("the debounce interval fits before the current instant");
        BROWSER_NAV_LAST
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .back = Some(expired);

        assert!(browser_nav_debounce_begin(&Action::BrowserBack).is_some());
    }

    #[test]
    fn slow_successful_navigation_still_debounces_the_queued_duplicate() {
        let _guard = BROWSER_NAV_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let started = Instant::now()
            .checked_sub(BROWSER_NAV_DEBOUNCE * 2)
            .expect("the simulated AX duration fits before the current instant");
        *BROWSER_NAV_LAST
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = BrowserNavDebounce {
            back: None,
            forward: Some(started),
        };

        BrowserNavDebounceReservation {
            direction: BrowserNavDirection::Forward,
            timestamp: Some(started),
        }
        .commit();

        assert!(browser_nav_debounce_begin(&Action::BrowserForward).is_none());
        assert!(browser_nav_debounce_begin(&Action::BrowserBack).is_some());
    }

    #[test]
    fn failed_captured_navigation_releases_its_debounce_reservation() {
        let _guard = BROWSER_NAV_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *BROWSER_NAV_LAST
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = BrowserNavDebounce::default();
        let reservation = browser_nav_debounce_begin(&Action::BrowserBack)
            .expect("the first attempt should reserve the direction");

        assert!(!dispatch_browser_navigation(
            &Action::BrowserBack,
            ActionDispatchTarget::SafariProcess(ProcessId::new(417).unwrap()),
            |_, _| false,
            || panic!("stale Safari targets must not fall back"),
        ));
        drop(reservation);

        assert!(browser_nav_debounce_begin(&Action::BrowserBack).is_some());
    }

    #[test]
    fn canceling_a_failed_attempt_never_clears_a_newer_reservation() {
        let _guard = BROWSER_NAV_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let original = Instant::now();
        let newer = original + Duration::from_millis(1);
        *BROWSER_NAV_LAST
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = BrowserNavDebounce {
            back: Some(newer),
            forward: None,
        };
        drop(BrowserNavDebounceReservation {
            direction: BrowserNavDirection::Back,
            timestamp: Some(original),
        });

        assert_eq!(
            BROWSER_NAV_LAST
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .back,
            Some(newer)
        );
    }
}
