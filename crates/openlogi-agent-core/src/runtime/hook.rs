//! OS-hook capture and gesture interpretation.
//!
//! Installs the platform hook lazily, reads atomically published button maps,
//! and converts callback-thread mouse/key input into the shared action runtime.

mod diverted;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::mpsc;
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use openlogi_core::binding::{
    Action, Binding, ButtonId, GestureDirection, SwipeAccumulator, default_binding,
};
use openlogi_core::config::{KeyTrigger, PanSensitivity};
use openlogi_core::scroll::ScrollDelta;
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

/// The button maps and HID++ capture observations the OS-hook callback reads,
/// kept behind ONE lock so a config rebuild publishes one coherent snapshot. A
/// callback during a device/app switch can never combine one device's bindings
/// with another device's capture state.
#[derive(Default)]
pub struct HookMaps {
    /// Per-button immediate or threshold binding — the non-gesture dispatch path.
    pub bindings: BTreeMap<ButtonId, Binding>,
    /// Per-direction maps for the OS-hook gesture buttons (Middle/Back/Forward in
    /// gesture mode), so a hold+swipe resolves to a bound action. HID++
    /// gesture sources use the gesture watcher's separate map instead.
    pub gestures: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    /// The pointer context that selected this snapshot, or `None` for the
    /// focused policy.
    pub(crate) pointer: Option<PointerSelection>,
    /// Device whose binding maps this snapshot contains.
    pub(crate) selected_device: Option<String>,
    /// The HID++ route of `selected_device`, which names that device's
    /// capture sessions in `diverted_buttons`.
    pub(crate) selected_route: Option<DeviceRoute>,
    /// OS-hook buttons that live HID++ capture sessions have diverted,
    /// reported by the sessions themselves. These are hardware observations,
    /// not configuration, so they survive map rebuilds.
    pub(crate) diverted_buttons: DivertedButtons,
    /// The selected device's G-Shift bindings.
    pub(crate) shift_bindings: BTreeMap<ButtonId, Binding>,
    /// How fast the `Pan` hold scrolls against pointer travel.
    pub(crate) pan_sensitivity: PanSensitivity,
    /// Whether a `Pan` hold lets the pointer move natively with the drag.
    pub(crate) pan_move_pointer: bool,
    /// Devices with a G-Shift button held, set by HID++ capture. Survives map
    /// rebuilds like `diverted_buttons`.
    pub(crate) shift_held: BTreeSet<String>,
}

impl HookMaps {
    /// The held G-Shift layer's binding for `id`, which replaces the
    /// selected device's own binding and gestures for the press.
    fn shift_binding(&self, id: ButtonId) -> Option<&Binding> {
        self.selected_device
            .as_ref()
            .filter(|device| self.shift_held.contains(*device))
            .and_then(|_| self.shift_bindings.get(&id))
    }

    /// The binding for `id` and whether it is a gesture button, honouring a
    /// held G-Shift layer.
    fn press_binding(&self, id: ButtonId) -> (Option<Binding>, bool) {
        if let Some(binding) = self.shift_binding(id) {
            return (Some(binding.clone()), false);
        }
        (
            self.bindings.get(&id).cloned(),
            self.gestures.contains_key(&id),
        )
    }

    /// The pointer identity that a press of `id` carries, judged on the layer
    /// that [`Self::press_binding`] reads.
    fn pointer_press(&self, id: ButtonId) -> Option<PointerPress> {
        let pointer = self.pointer.as_ref()?;
        Some(if self.shift_binding(id).is_some() {
            pointer.unscoped_press()
        } else {
            pointer.press(id)
        })
    }

    /// What a live HID++ diversion of `id` says about a press from `source`.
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

/// A press of an OS-hook button that HID++ capture has taken over somewhere.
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

/// Shared keyboard trigger→action map for the function-key remapper. Unlike
/// mouse bindings these are not per-app-profile (M1 scope — per the spec's
/// non-goals), so a single map suffices. Keyed by the config `KeyTrigger`
/// (keycode + modifiers).
pub type SharedKeyboardBindings = Arc<RwLock<BTreeMap<KeyTrigger, Action>>>;

/// A gesture hold this old, or a pan with no motion this long, is presumed
/// stale — a lost button-up (with no OS interrupt to end it, see
/// [`press_transition`]) leaves one lingering, and must not keep swallowing
/// pointer input. Panning refreshes its activity timestamp, so a long drag is
/// never mistaken for a lost release.
const HOLD_STALE_AFTER: Duration = Duration::from_secs(10);

/// Pointer travel before a pan press becomes a drag rather than a click.
const PAN_CLICK_SLOP: i32 = 4;

/// Scroll pixels of orthogonal travel required before breaking a target app's
/// scroll-container / predominant-axis latch and re-latching onto the
/// perpendicular axis. Small enough that switching from a slight vertical nudge
/// to horizontal panning feels immediate, while ignoring minor hand jitter.
const PAN_AXIS_SWITCH_TRAVEL: i32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanAxis {
    Horizontal,
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct PanFrame {
    delta: ScrollDelta,
    reset_latch: bool,
}

/// The `Pan` action's per-press parameters: configured speed, whether native
/// pointer motion also passes through, and the platform sender id of the press
/// (so a second mouse's motion cannot drive this pan).
#[derive(Clone, Copy)]
struct PanPress {
    scale: f64,
    move_pointer: bool,
    source_id: Option<u64>,
}

/// Explicit lifecycle phase of a [`PanHold`]. Every mutation goes through
/// [`PanPhase::transition`], making invalid combinations (such as scrolling
/// before crossing the click slop or tracking cross-axis travel without a
/// latched axis) unrepresentable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanPhase {
    /// Below [`PAN_CLICK_SLOP`] net displacement from the press point;
    /// releasing fires the button's native click.
    Pending { offset_x: i32, offset_y: i32 },
    /// Past click slop (so release will not click), but no scroll frame has
    /// been accepted by the worker yet.
    DraggingWithoutOutput,
    /// At least one scroll frame has been accepted, so ending the hold must
    /// send a latch-ending pulse.
    Scrolling { axis: PanAxis, cross_travel: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanTransition {
    Moved { offset_x: i32, offset_y: i32 },
    CrossedSlop,
    ScrollAccepted { axis: PanAxis, cross_travel: i32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PanTransitionError {
    AlreadyDragging,
    NotDragging,
}

impl PanPhase {
    fn transition(&mut self, event: PanTransition) -> Result<(), PanTransitionError> {
        let next = match (*self, event) {
            (Self::Pending { .. }, PanTransition::Moved { offset_x, offset_y }) => {
                Self::Pending { offset_x, offset_y }
            }
            (Self::Pending { .. }, PanTransition::CrossedSlop) => Self::DraggingWithoutOutput,
            (
                Self::DraggingWithoutOutput | Self::Scrolling { .. },
                PanTransition::ScrollAccepted { axis, cross_travel },
            ) => Self::Scrolling { axis, cross_travel },
            (
                Self::DraggingWithoutOutput | Self::Scrolling { .. },
                PanTransition::Moved { .. } | PanTransition::CrossedSlop,
            ) => return Err(PanTransitionError::AlreadyDragging),
            (Self::Pending { .. }, PanTransition::ScrollAccepted { .. }) => {
                return Err(PanTransitionError::NotDragging);
            }
        };
        *self = next;
        Ok(())
    }

    fn is_click(self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    fn emitted_scroll(self) -> bool {
        matches!(self, Self::Scrolling { .. })
    }
}

/// A scroll frame prepared by [`PanHold::plan_move`] but not yet committed to
/// [`PanPhase::Scrolling`] or sub-pixel residuals. Callers commit only after
/// the scroll worker accepts the frame, so rejected moves neither lie about
/// active scroll latches nor lose/double-count residuals.
struct PendingPanFrame {
    press: PressToken,
    frame: PanFrame,
    next_phase: PanTransition,
    next_residual_x: f64,
    next_residual_y: f64,
}

/// A pan press: pointer travel becomes scroll distance, the pointer stays
/// pinned unless `move_pointer` is set, and a release without travel becomes
/// the button's native click.
#[derive(Debug)]
struct PanHold {
    last_activity_at: Instant,
    press: PressToken,
    scroll_scale: f64,
    move_pointer: bool,
    source_id: Option<u64>,
    phase: PanPhase,
    residual_x: f64,
    residual_y: f64,
}

impl PanHold {
    fn new(
        press: PressToken,
        now: Instant,
        scroll_scale: f64,
        source_id: Option<u64>,
        move_pointer: bool,
    ) -> Self {
        Self {
            last_activity_at: now,
            press,
            scroll_scale,
            move_pointer,
            source_id,
            phase: PanPhase::Pending {
                offset_x: 0,
                offset_y: 0,
            },
            residual_x: 0.0,
            residual_y: 0.0,
        }
    }

    /// Feed pointer travel (positive right/down) and prepare a scroll frame
    /// without committing [`PanPhase::Scrolling`] until the worker accepts it.
    /// Net displacement below [`PAN_CLICK_SLOP`] from the press point stays in
    /// [`PanPhase::Pending`], so small hand jitter never swallows a click.
    fn plan_move(&mut self, dx: i32, dy: i32, now: Instant) -> Option<PendingPanFrame> {
        if dx == 0 && dy == 0 {
            return None;
        }
        self.last_activity_at = now;
        if let PanPhase::Pending { offset_x, offset_y } = self.phase {
            let next_x = offset_x.saturating_add(dx);
            let next_y = offset_y.saturating_add(dy);
            let displacement = next_x
                .saturating_abs()
                .saturating_add(next_y.saturating_abs());
            if displacement < PAN_CLICK_SLOP {
                let _ = self.phase.transition(PanTransition::Moved {
                    offset_x: next_x,
                    offset_y: next_y,
                });
                return None;
            }
            let _ = self.phase.transition(PanTransition::CrossedSlop);
        }
        // Grab panning follows the pointer on both axes. This relies on macOS's
        // raw CGEvent Axis 2 pass-through, where positive horizontal scroll moves
        // the content right/left as documented: positive x scrolls the viewport
        // left (content right), so pointer +right maps to +x, and pointer +down
        // maps to positive vertical scroll (content down). `ScrollDelta` describes
        // +x as scrolling right for the other platform adapters; a non-macOS Pan
        // implementation must normalize that x sign.
        let mut next_residual_x = self.residual_x;
        let mut next_residual_y = self.residual_y;
        let mut x = quantize_pan_axis(&mut next_residual_x, dx, self.scroll_scale);
        let mut y = quantize_pan_axis(&mut next_residual_y, dy, self.scroll_scale);
        if x == 0 && y == 0 {
            self.residual_x = next_residual_x;
            self.residual_y = next_residual_y;
            return None;
        }
        let latch = match self.phase {
            PanPhase::Scrolling { axis, cross_travel } => Some((axis, cross_travel)),
            PanPhase::Pending { .. } | PanPhase::DraggingWithoutOutput => None,
        };
        let (reset_latch, next_axis, next_cross_travel) = next_axis_latch(
            latch,
            &mut x,
            &mut y,
            &mut next_residual_x,
            &mut next_residual_y,
        );
        Some(PendingPanFrame {
            press: self.press.clone(),
            frame: PanFrame {
                delta: ScrollDelta::pixels(f64::from(x), f64::from(y)),
                reset_latch,
            },
            next_phase: PanTransition::ScrollAccepted {
                axis: next_axis,
                cross_travel: next_cross_travel,
            },
            next_residual_x,
            next_residual_y,
        })
    }

    /// Commit a frame returned by [`Self::plan_move`] once the scroll worker
    /// accepts it.
    fn commit_frame(&mut self, pending: &PendingPanFrame) {
        if self.press != pending.press {
            return;
        }
        if self.phase.transition(pending.next_phase).is_ok() {
            self.residual_x = pending.next_residual_x;
            self.residual_y = pending.next_residual_y;
        }
    }

    #[cfg(test)]
    fn moved(&mut self, dx: i32, dy: i32, now: Instant) -> Option<PanFrame> {
        let pending = self.plan_move(dx, dy, now)?;
        let frame = pending.frame;
        self.commit_frame(&pending);
        Some(frame)
    }

    fn emitted_scroll(&self) -> bool {
        self.phase.emitted_scroll()
    }

    /// A pan with no pointer activity for [`HOLD_STALE_AFTER`] has lost its
    /// button-up and must stop consuming system pointer motion.
    fn is_stale(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.last_activity_at) >= HOLD_STALE_AFTER
    }

    /// End the hold, returning its exact token and whether it was a click.
    fn end(self) -> (PressToken, bool) {
        (self.press, self.phase.is_click())
    }
}

/// Detect when a drag clearly switches between vertical and horizontal motion
/// so the scroll worker can break Chromium's / AppKit's active scroll latch
/// before posting the frame. True 2D diagonal panning never triggers resets,
/// and any minor orthogonal component deferred on the single re-latch frame is
/// carried back into its sub-pixel residual.
fn next_axis_latch(
    current: Option<(PanAxis, i32)>,
    x: &mut i32,
    y: &mut i32,
    residual_x: &mut f64,
    residual_y: &mut f64,
) -> (bool, PanAxis, i32) {
    let ax = x.saturating_abs();
    let ay = y.saturating_abs();
    let Some((axis, cross_travel)) = current else {
        let initial = if ax >= ay {
            PanAxis::Horizontal
        } else {
            PanAxis::Vertical
        };
        return (false, initial, 0);
    };
    let (same, cross, other) = match axis {
        PanAxis::Horizontal => (ax, ay, PanAxis::Vertical),
        PanAxis::Vertical => (ay, ax, PanAxis::Horizontal),
    };
    if cross >= same.saturating_mul(2) {
        let next_cross = cross_travel.saturating_add(cross);
        if next_cross >= PAN_AXIS_SWITCH_TRAVEL {
            match other {
                PanAxis::Horizontal => {
                    *residual_y += f64::from(*y);
                    *y = 0;
                }
                PanAxis::Vertical => {
                    *residual_x += f64::from(*x);
                    *x = 0;
                }
            }
            return (true, other, 0);
        }
        return (false, axis, next_cross);
    }
    (false, axis, 0)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "rounded value is clamped to the i32 range before conversion"
)]
fn quantize_pan_axis(residual: &mut f64, delta: i32, scale: f64) -> i32 {
    let exact = f64::from(delta).mul_add(scale, *residual);
    let rounded = exact
        .round()
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX));
    let output = rounded as i32;
    *residual = exact - f64::from(output);
    output
}

/// One pan motion report: `Active` means a pan is consuming the motion as
/// scroll and carries whether native pointer motion should pass through;
/// `Stale` expires a hold whose button-up was lost so the system pointer
/// cannot stay locked forever.
enum PanMotion {
    Active {
        pending: Option<PendingPanFrame>,
        move_pointer: bool,
    },
    Stale {
        press: PressToken,
    },
}

/// A gesture button's (Middle/Back/Forward) press held for a swipe. The swipe
/// detection itself is the hold's own [`SwipeAccumulator`], which commits a
/// swipe *mid-motion* like the HID++ gesture-button path in `openlogi-hid`; a
/// hold that never commits a direction is a plain click, fired on release.
/// The accumulator begins and ends with the hold that owns it.
#[derive(Debug)]
struct GestureHold {
    started_at: Instant,
    press: PressToken,
    swipe: SwipeAccumulator,
}

impl GestureHold {
    /// Hold the press the accepted lifecycle `Down` returned.
    fn new(press: PressToken, now: Instant) -> Self {
        let mut swipe = SwipeAccumulator::default();
        swipe.begin();
        Self {
            started_at: now,
            press,
            swipe,
        }
    }

    /// End the hold, returning its exact token and whether it was a click. A
    /// hold that committed a swipe returns `false`.
    fn end(mut self) -> (PressToken, bool) {
        let was_click = self.swipe.end();
        (self.press, was_click)
    }
}

/// Where a press of an OS-hook button stands on its callback thread. A button
/// with no phase recorded is up. Both edges of a press get its phase's
/// [`disposition`](Self::disposition), so the hook and the desktop never split
/// a press: a release follows its press, not the bindings in force when it
/// arrives.
#[derive(Debug)]
enum PressPhase {
    /// A gesture press whose lifecycle the runtime accepted. At most one
    /// button per thread holds: a gesture press is first admitted by
    /// [`ButtonPresses::admit_from`], which refuses it while another
    /// button's hold is live and ends one that went stale.
    HeldAsGesture { hold: GestureHold },
    /// A pan press whose pointer travel becomes scroll. Its lifecycle is
    /// accepted like a gesture hold; a release without travel dispatches the
    /// button's native click.
    HeldAsPan { hold: PanHold },
    /// A remapped press whose lifecycle the runtime accepted. Its release is
    /// suppressed too, even when moving the pointer restores a native binding
    /// before the physical release. The token is the press to cancel when
    /// attribution is lost before that release.
    Suppressed { press: PressToken },
    /// A press judged against a HID++ diversion. Its release follows the
    /// press, even if the capture session ends in between.
    Diverted(DivertedPress),
    /// A press delivered natively: unbound, bound to its own native click, or
    /// refused by the runtime.
    Passthrough,
}

impl PressPhase {
    fn disposition(&self) -> EventDisposition {
        match self {
            Self::HeldAsGesture { .. } | Self::HeldAsPan { .. } | Self::Suppressed { .. } => {
                EventDisposition::Suppress
            }
            Self::Diverted(diverted) => diverted.disposition(),
            Self::Passthrough => EventDisposition::PassThrough,
        }
    }
}

/// An input to one button's [`PressPhase`].
enum PressEvent {
    /// The button went down, and the hook gave the press this phase.
    Pressed(PressPhase),
    /// The button came up.
    Released,
    /// The OS dropped input, possibly a release with it.
    CaptureInterrupted,
}

/// What a [`PressEvent`] does to a button's recorded phase.
#[derive(Debug)]
enum NextPhase {
    /// The phase stays as recorded.
    Keep,
    /// The button is up; a release hands its press back for the I/O that ends it.
    Up,
    /// The button enters this phase.
    Enter(PressPhase),
}

/// The per-button press machine: what `event` does to a button whose recorded
/// phase is `phase` (`None`: up). Pure and total; [`ButtonPresses`] applies it
/// and the hook performs the I/O.
fn press_transition(phase: Option<&PressPhase>, event: PressEvent) -> NextPhase {
    match (phase, event) {
        // A button cannot be pressed while it is down, so a phase still
        // recorded here belongs to a press whose release was lost. The new
        // press replaces it. Kept beside the new press, a stale hold would
        // claim its release — suppressing it even when the press went native,
        // a stuck button — and turn its motion into phantom swipes.
        (_, PressEvent::Pressed(next)) => NextPhase::Enter(next),
        // A release ends its press. An interrupt ends a hold: it may have
        // dropped the hold's release, and a hold left behind turns the next
        // stray pointer move into a phantom swipe.
        (_, PressEvent::Released)
        | (
            Some(PressPhase::HeldAsGesture { .. } | PressPhase::HeldAsPan { .. }),
            PressEvent::CaptureInterrupted,
        ) => NextPhase::Up,
        // Any other press keeps its disposition for a release that still comes.
        (_, PressEvent::CaptureInterrupted) => NextPhase::Keep,
    }
}

/// The admission of a gesture press to its thread's one hold.
enum HoldAdmission {
    Begin,
    /// Begin after ending another button's stale hold, whose press this is.
    Replace(PressToken),
    Refuse,
}

/// A button and the device attributed to its press. macOS's one tap thread
/// sees every mouse, so two devices pressing the same button stay apart.
type PressKey = (ButtonId, Option<EventDevice>);

/// The [`PressPhase`] of every OS-hook button down on one callback thread.
#[derive(Default)]
struct ButtonPresses {
    phases: HashMap<PressKey, PressPhase>,
}

impl ButtonPresses {
    /// Record an unattributed press of `id`. Tests drive the machine without a
    /// device; the hook itself calls [`Self::press_at`].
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

    /// Release an unattributed press of `id`.
    #[cfg(test)]
    fn release(&mut self, id: ButtonId) -> Option<PressPhase> {
        self.release_at(id, None)
    }

    fn release_at(&mut self, id: ButtonId, source: Option<&EventDevice>) -> Option<PressPhase> {
        self.apply((id, source.cloned()), PressEvent::Released)
    }

    /// Drop `source`'s press of `id`. Used when that device's release can no
    /// longer be recognized. A suppressed press carries its token in the phase.
    fn take_source(&mut self, id: ButtonId, source: &EventDevice) -> Option<PressPhase> {
        self.phases.remove(&(id, Some(source.clone())))
    }

    /// The OS interrupted capture: a hold ends without firing anything.
    /// Returns `true` when an active pan drag was interrupted so the caller can
    /// release any browser/OS scroll latch it left open.
    fn interrupt(&mut self) -> bool {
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
        let mut had_dragged_pan = false;
        for key in ended {
            if matches!(
                self.phases.remove(&key),
                Some(PressPhase::HeldAsPan { hold }) if hold.emitted_scroll()
            ) {
                had_dragged_pan = true;
            }
        }
        had_dragged_pan
    }

    /// Apply `event` to `key`, returning the phase it ended or displaced.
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

    /// Admit a gesture press of `id` from `source` to the hold. With several
    /// gesture buttons the first live hold wins, so a second button — or the
    /// same button from another device — cannot hijack accumulated motion.
    /// The caller obtains a fresh [`PressToken`] only after this admission step.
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
        let other = self.phases.iter().find_map(|(&(button, ref held), phase)| {
            let (press, last_activity_at) = match phase {
                PressPhase::HeldAsGesture { hold } => (&hold.press, hold.started_at),
                PressPhase::HeldAsPan { hold } => (&hold.press, hold.last_activity_at),
                _ => return None,
            };
            (button != id || held.as_ref() != source)
                .then(|| (button, held.clone(), press.clone(), last_activity_at))
        });
        let Some((button, held, stale, last_activity_at)) = other else {
            return HoldAdmission::Begin;
        };
        if now.saturating_duration_since(last_activity_at) < HOLD_STALE_AFTER {
            return HoldAdmission::Refuse;
        }
        self.phases.remove(&(button, held));
        HoldAdmission::Replace(stale)
    }

    /// Feed a pointer-move delta into the hold, tagging a committed swipe with
    /// its exact press token and held button. Returns `None` while still too
    /// short, already fired, or not holding.
    fn accumulate(&mut self, dx: i32, dy: i32) -> Option<(PressToken, ButtonId, GestureDirection)> {
        let (button, hold) =
            self.phases
                .iter_mut()
                .find_map(|(&(button, _), phase)| match phase {
                    PressPhase::HeldAsGesture { hold } => Some((button, hold)),
                    _ => None,
                })?;
        hold.swipe
            .accumulate(dx, dy)
            .map(|dir| (hold.press.clone(), button, dir))
    }

    /// Feed pointer travel into the live pan hold, if any. `Active` means the
    /// motion was consumed as scroll and carries whether native pointer motion
    /// should pass through; `Stale` expires a hold whose button-up was lost so
    /// the system pointer cannot stay locked forever.
    fn pan_moved(&mut self, dx: i32, dy: i32, source_id: Option<u64>) -> Option<PanMotion> {
        let now = Instant::now();
        let stale = self.phases.iter().find_map(|(key, phase)| match phase {
            PressPhase::HeldAsPan { hold } if hold.is_stale(now) => Some(key.clone()),
            _ => None,
        });
        if let Some(key) = stale {
            let Some(PressPhase::HeldAsPan { hold }) = self.phases.remove(&key) else {
                return None;
            };
            return Some(PanMotion::Stale { press: hold.press });
        }
        let hold = self.phases.values_mut().find_map(|phase| match phase {
            PressPhase::HeldAsPan { hold } => Some(hold),
            _ => None,
        })?;
        if let (Some(held), Some(moved)) = (hold.source_id, source_id)
            && held != moved
        {
            return None;
        }
        Some(PanMotion::Active {
            pending: hold.plan_move(dx, dy, now),
            move_pointer: hold.move_pointer,
        })
    }

    fn commit_pan_frame(&mut self, pending: &PendingPanFrame) {
        if let Some(hold) = self.phases.values_mut().find_map(|phase| match phase {
            PressPhase::HeldAsPan { hold } => Some(hold),
            _ => None,
        }) {
            hold.commit_frame(pending);
        }
    }
}

thread_local! {
    /// The OS-hook button presses of one hook-callback thread: the single
    /// macOS tap thread, or — on Linux — one thread per device, so two mice
    /// never share a hold (a press on one can't hijack the other's swipe).
    /// Thread-local rather than a shared `Mutex` keeps the hot path lock-free and
    /// free of cross-thread contention on the freeze-sensitive callback.
    static PRESSES: RefCell<ButtonPresses> = RefCell::new(ButtonPresses::default());
    /// Function keys whose held action owns an accepted lifecycle. Repeated
    /// key-down events are auto-repeat, not replacement presses; their first
    /// matching key-up ends the lifecycle. A button's repeated press is the
    /// opposite, a lost release, which is why keys stay out of `PRESSES`.
    static HELD_KEYS: RefCell<HashSet<u16>> = RefCell::new(HashSet::new());
}

/// Whether a button event's physical source may be remapped/suppressed.
///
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
        // macOS uses one global tap, so an unattributed event must fail closed.
        None => !cfg!(target_os = "macos"),
    }
}

/// Whether a wheel event may be replaced by host-side smooth output.
///
/// Native trackpad/pixel gestures always stay untouched. macOS additionally
/// requires a known Logitech sender; Linux and Windows perform device
/// selection before this callback and therefore admit their unattributed
/// wheel events through the same policy as button remapping.
fn scroll_source_may_intercept(from_trackpad: bool, device: Option<&EventDevice>) -> bool {
    !from_trackpad && button_source_may_remap(device)
}

/// Off-thread worker for bound actions so the tap callback never injects input
/// or writes a log line. The control is carried only for that log line.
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

/// Queue a bound action without blocking the tap callback. Returns `false` if
/// the queue is full (caller should fail open and pass the physical event).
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

/// One button edge as the OS hook saw it: identity, press state, attribution,
/// source id for Pan matching, and any senderless releases that invalidate
/// other holds from the same device.
#[derive(Clone, Copy)]
struct ButtonInput<'a> {
    id: ButtonId,
    pressed: bool,
    device: Option<&'a EventDevice>,
    source_id: Option<u64>,
    invalidated_sources: &'a [EventDevice],
}

/// Remap path for Middle/Back/Forward. Must stay lock-light and non-blocking.
fn handle_button(
    input: ButtonInput<'_>,
    hooks: &SharedHookMaps,
    dispatcher: &ActionDispatcher,
    scroll: Option<&ScrollInputHandle>,
    capture_safari_pid: impl FnOnce() -> Option<i32>,
) -> EventDisposition {
    let ButtonInput {
        id,
        pressed,
        device,
        source_id,
        invalidated_sources,
    } = input;
    // Primary L/R always pass through (suppressing them would brick the mouse).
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
            Some(PressPhase::HeldAsPan { hold }) => {
                cancel_abandoned_pan(&hold, dispatcher, scroll);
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
        return end_press(id, device, released, hooks, dispatcher, scroll);
    }
    // `try_read` only: a blocking read on the tap thread freezes every pointer
    // event while a config rebuild holds the write lock. Fail open if unavailable.
    let (binding, is_gesture, pointer, diverted, pan_press) = hooks.try_read().map_or_else(
        |_| {
            (
                None,
                false,
                None,
                None,
                PanPress {
                    scale: PanSensitivity::DEFAULT.scroll_multiplier(),
                    move_pointer: false,
                    source_id,
                },
            )
        },
        |maps| {
            let (binding, is_gesture) = maps.press_binding(id);
            (
                binding,
                is_gesture,
                maps.pointer_press(id),
                maps.diverted_press(id, device),
                PanPress {
                    scale: maps.pan_sensitivity.scroll_multiplier(),
                    move_pointer: maps.pan_move_pointer,
                    source_id,
                },
            )
        },
    );
    let phase = match diverted {
        Some(diverted) => PressPhase::Diverted(diverted),
        None => start_press(
            id,
            device,
            binding,
            is_gesture,
            pan_press,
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
        PressPhase::HeldAsGesture { .. }
            | PressPhase::HeldAsPan { .. }
            | PressPhase::Suppressed { .. }
    );
    let displaced = PRESSES.with_borrow_mut(|presses| presses.press_at(id, device, phase));
    if !restarted {
        match displaced {
            Some(PressPhase::HeldAsGesture { hold }) => {
                dispatcher.cancel_stale_hook_press(&hold.press);
            }
            Some(PressPhase::HeldAsPan { hold }) => {
                cancel_abandoned_pan(&hold, dispatcher, scroll);
            }
            _ => {}
        }
    }
    disposition
}

/// Cancel an interrupted/displaced pan hold and flush any active browser/OS
/// scroll latch it opened.
fn cancel_abandoned_pan(
    hold: &PanHold,
    dispatcher: &ActionDispatcher,
    scroll: Option<&ScrollInputHandle>,
) {
    if hold.emitted_scroll()
        && let Some(scroll) = scroll
    {
        let _ = scroll.try_hook_pan_end();
    }
    dispatcher.cancel_stale_hook_press(&hold.press);
}

/// Outcome of trying to claim the thread's one-hold slot. Distinguishes a
/// competing live hold (`Refused`, where a gesture falls through to its click)
/// from a full/unavailable button queue (`Unavailable`, which fails open).
enum HoldAttempt {
    Admitted(PressToken),
    Refused,
    Unavailable,
}

/// Admit one hold press into the thread's one-hold slot, cancelling a stale
/// predecessor.
fn admit_hold(
    id: ButtonId,
    device: Option<&EventDevice>,
    target: ActionDispatchTarget,
    dispatcher: &ActionDispatcher,
    now: Instant,
) -> HoldAttempt {
    match PRESSES.with_borrow_mut(|presses| presses.admit_from(id, device, now)) {
        HoldAdmission::Refuse => HoldAttempt::Refused,
        HoldAdmission::Replace(stale) => {
            dispatcher.cancel_stale_hook_press(&stale);
            dispatcher
                .try_hook_button_down(device, id, None, target)
                .map_or(HoldAttempt::Unavailable, HoldAttempt::Admitted)
        }
        HoldAdmission::Begin => dispatcher
            .try_hook_button_down(device, id, None, target)
            .map_or(HoldAttempt::Unavailable, HoldAttempt::Admitted),
    }
}

/// Offer a press the hook may remap to the runtime, returning the phase it
/// enters.
fn start_press(
    id: ButtonId,
    device: Option<&EventDevice>,
    binding: Option<Binding>,
    is_gesture: bool,
    pan: PanPress,
    target: ActionDispatchTarget,
    dispatcher: &ActionDispatcher,
) -> PressPhase {
    if binding.as_ref().is_some_and(Binding::is_pan) {
        if !cfg!(target_os = "macos") {
            // Panning is currently a macOS hook feature; elsewhere the press
            // stays native rather than pinning the pointer without scrolling.
            return PressPhase::Passthrough;
        }
        // Pan shares the one-hold-per-thread admission with gestures: a second
        // hold cannot hijack this press's pointer travel.
        let now = Instant::now();
        let HoldAttempt::Admitted(press) = admit_hold(id, device, target, dispatcher, now) else {
            return PressPhase::Passthrough;
        };
        return PressPhase::HeldAsPan {
            hold: PanHold::new(press, now, pan.scale, pan.source_id, pan.move_pointer),
        };
    }
    if is_gesture {
        // A refused admission — a second gesture button, or the same button
        // from another device, pressed mid-hold — falls through to the
        // single-action path: the first hold wins and this press still means
        // its plain click.
        let now = Instant::now();
        match admit_hold(id, device, target, dispatcher, now) {
            HoldAttempt::Admitted(press) => {
                return PressPhase::HeldAsGesture {
                    hold: GestureHold::new(press, now),
                };
            }
            HoldAttempt::Unavailable => return PressPhase::Passthrough,
            HoldAttempt::Refused => {}
        }
    }
    let accepted = binding.and_then(|binding| {
        (!binding_is_native_click(id, &binding))
            .then(|| dispatcher.try_hook_button_down(device, id, Some(&binding), target))
            .flatten()
    });
    if let Some(press) = accepted {
        PressPhase::Suppressed { press }
    } else {
        PressPhase::Passthrough
    }
}

/// Finish the release of `id`, whose press was `released`: give it that
/// press's disposition and end the lifecycle the runtime accepted for it.
fn end_press(
    id: ButtonId,
    device: Option<&EventDevice>,
    released: Option<PressPhase>,
    hooks: &SharedHookMaps,
    dispatcher: &ActionDispatcher,
    scroll: Option<&ScrollInputHandle>,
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
                    .map(|m| resolve_gesture_click(&m.gestures, id));
                if let Some(action) = action {
                    dispatcher.try_dispatch_while_pressed(&press, &action);
                }
            }
            dispatcher.try_hook_button_up(device, id);
        }
        PressPhase::HeldAsPan { hold } => {
            let emitted_scroll = hold.emitted_scroll();
            let (press, was_click) = hold.end();
            if was_click {
                dispatcher.try_dispatch_while_pressed(&press, &default_binding(id));
            } else if emitted_scroll && let Some(scroll) = scroll {
                let _ = scroll.try_hook_pan_end();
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

/// Whether the hook should let the press through natively. A long press
/// always needs the runtime to time it. A wheel-hold binding reaching the hook
/// was not armed over HID++ (no raw-wheel diversion), so it degrades to its
/// click, which stays native when that is the button's own action.
fn binding_is_native_click(id: ButtonId, binding: &Binding) -> bool {
    !matches!(binding, Binding::LongPress(_)) && is_native_click(id, &binding.click_action())
}

/// Suppress only input accepted by an off-thread runtime. Rejected input must
/// fail open so the hook never swallows an edge it could not dispatch.
fn queued_event_disposition(queued: bool) -> EventDisposition {
    if queued {
        EventDisposition::Suppress
    } else {
        EventDisposition::PassThrough
    }
}

/// Feed an in-progress hold. A pan consumes remappable Logitech motion as
/// scroll and pins the pointer unless `pan_move_pointer` is set, in which case
/// the native movement passes through too; trackpad/other-device motion and
/// gestures pass through.
fn handle_moved(
    delta_x: i32,
    delta_y: i32,
    remappable: bool,
    source_id: Option<u64>,
    hooks: &SharedHookMaps,
    dispatcher: &ActionDispatcher,
    scroll: Option<&ScrollInputHandle>,
) -> EventDisposition {
    if remappable {
        match PRESSES.with_borrow_mut(|presses| presses.pan_moved(delta_x, delta_y, source_id)) {
            Some(PanMotion::Active {
                pending,
                move_pointer,
            }) => {
                if let Some(pending) = pending {
                    let queued = scroll.is_some_and(|scroll| {
                        scroll.try_hook_pan_scroll(pending.frame.delta, pending.frame.reset_latch)
                    });
                    if !queued {
                        return EventDisposition::PassThrough;
                    }
                    PRESSES.with_borrow_mut(|presses| presses.commit_pan_frame(&pending));
                }
                return if move_pointer {
                    EventDisposition::PassThrough
                } else {
                    EventDisposition::Suppress
                };
            }
            Some(PanMotion::Stale { press }) => {
                dispatcher.cancel_stale_hook_press(&press);
            }
            None => {}
        }
    }
    let commit = PRESSES.with_borrow_mut(|presses| presses.accumulate(delta_x, delta_y));
    if let Some((press, button, dir)) = commit {
        let action = hooks.try_read().ok().map(|m| {
            m.gestures
                .get(&button)
                .and_then(|dirs| dirs.get(&dir).cloned())
                .unwrap_or_else(|| resolve_gesture_click(&m.gestures, button))
        });
        if let Some(action) = action {
            debug!(button = %button, ?dir, "gesture swipe committed");
            dispatcher.try_dispatch_while_pressed(&press, &action);
        }
    }
    EventDisposition::PassThrough
}

/// Remap one function-key edge without blocking the hook callback.
fn handle_key(
    event: KeyEvent,
    bindings: &SharedKeyboardBindings,
    action_tx: &mpsc::SyncSender<QueuedAction>,
    dispatcher: &ActionDispatcher,
    capture_target: impl FnOnce() -> ActionDispatchTarget,
) -> EventDisposition {
    let KeyEvent {
        keycode,
        pressed,
        modifiers,
    } = event;
    if !pressed {
        return HELD_KEYS.with_borrow_mut(|keys| {
            if keys.remove(&keycode) {
                queued_event_disposition(dispatcher.try_hook_key_up(keycode))
            } else {
                EventDisposition::PassThrough
            }
        });
    }
    if HELD_KEYS.with_borrow(|keys| keys.contains(&keycode)) {
        return EventDisposition::Suppress;
    }
    let trigger = KeyTrigger { keycode, modifiers };
    let Some(action) = bindings
        .try_read()
        .ok()
        .and_then(|map| map.get(&trigger).cloned())
    else {
        return EventDisposition::PassThrough;
    };
    // The hook cannot say which keyboard sent the key, and the selected
    // device is not a stand-in for it.
    if action.needs_firing_device() {
        info!(keycode, action = %action.label(), "key bound to a device-scoped action — passing through");
        return EventDisposition::PassThrough;
    }

    let action_target = capture_target();
    let queued = if action.is_held() {
        let queued = dispatcher.try_hook_key_down(keycode, &action, action_target);
        if queued {
            HELD_KEYS.with_borrow_mut(|keys| {
                keys.insert(keycode);
            });
        }
        queued
    } else {
        try_queue_action(action_tx, action, action_target, PressControl::Key(keycode))
    };
    queued_event_disposition(queued)
}

/// Attempt to start the OS hook. Returns `None` if Accessibility is not
/// granted or on an unsupported platform — the app continues without crashing.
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

    // The per-hold pointer accumulator lives in the thread-local `PRESSES`;
    // the callback must never block — see the freeze-hazard note in `macos.rs`.
    let result = Hook::start(move |event| match event {
        HookEvent::Mouse(event) => {
            monitor.record(&event);
            match event {
                MouseEvent::Button {
                    id,
                    pressed,
                    device,
                    source_id,
                    invalidated_sources,
                } => handle_button(
                    ButtonInput {
                        id,
                        pressed,
                        device: device.as_ref(),
                        source_id,
                        invalidated_sources: &invalidated_sources,
                    },
                    &hooks,
                    &dispatcher,
                    Some(&scroll),
                    openlogi_hook::frontmost_safari_pid,
                ),
                MouseEvent::Moved {
                    delta_x,
                    delta_y,
                    remappable,
                    source_id,
                } => {
                    let disposition = handle_moved(
                        delta_x,
                        delta_y,
                        remappable,
                        source_id,
                        &hooks,
                        &dispatcher,
                        Some(&scroll),
                    );
                    if disposition == EventDisposition::PassThrough {
                        flow.moved();
                    }
                    disposition
                }
                MouseEvent::CaptureInterrupted => {
                    let had_dragged_pan = PRESSES.with_borrow_mut(ButtonPresses::interrupt);
                    HELD_KEYS.with_borrow_mut(HashSet::clear);
                    dispatcher.cancel_hook_thread_buttons();
                    scroll.cancel_hooks();
                    if had_dragged_pan {
                        let _ = scroll.try_hook_pan_end();
                    }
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
        // Function-key remapper: ordinary actions remain one-shot, while a
        // held chord or held modifiers enter the same down/up/cancel
        // lifecycle as a mouse button. The active set pairs key-up even if
        // modifier state or config changes while the key is down.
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

/// The action a gesture button's plain (no-swipe) click should fire: its
/// explicit [`GestureDirection::Click`] entry — honoring an explicit
/// [`Action::None`] ("Do Nothing") — or the button's [`default_binding`] when
/// the gesture map has no `Click` key (a sparse / hand-edited map, or the button
/// left the gesture set mid-hold). The fallback guarantees a gesture button's
/// suppressed press is never swallowed into nothing.
fn resolve_gesture_click(
    gestures: &BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    id: ButtonId,
) -> Action {
    gestures
        .get(&id)
        .and_then(|m| m.get(&GestureDirection::Click).cloned())
        .unwrap_or_else(|| default_binding(id))
}

/// Whether `action` is just `id`'s own native event — i.e. the button is mapped
/// to the very click (or extra-button press) it already produces. In that case
/// the hook should pass the event through to the OS rather than suppress and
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
