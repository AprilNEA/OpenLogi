//! Resolve captured HID++ inputs against the active per-device plan.

mod held;
mod wheel;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::num::NonZeroU8;
use std::time::Instant;

use openlogi_core::binding::{Action, Binding, ButtonId, HeldWheel, default_binding};
use openlogi_core::config::ThumbwheelSensitivity;
use openlogi_core::scroll::ScrollDelta;
use openlogi_hid::CapturedInput;
use openlogi_hid::thumbwheel::WheelResolution;
use tracing::debug;

use self::held::{DragStart, HeldInteractions, Motion};
pub(crate) use self::held::{LiveDrags, SharedDragOutput};
use self::wheel::{ScrollScale, WheelAccumulators, WheelOutput, WheelRotation};
use super::GestureOutputs;
use crate::capture_plan::DispatchPlan;
use crate::runtime::hook::SharedHookMaps;
use crate::runtime::{HidppSessionId, PointerPress, PressLayer};

/// A binding or sensitivity update clears accumulated state without cycling an
/// unchanged HID++ diversion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WheelConfiguration {
    up: Action,
    down: Action,
    sensitivity: ThumbwheelSensitivity,
}

impl WheelConfiguration {
    pub(super) fn for_plan(plan: &DispatchPlan) -> Self {
        let action = |button| {
            plan.bindings
                .get(&button)
                .map_or_else(|| default_binding(button), Binding::click_action)
        };
        Self {
            up: action(ButtonId::ThumbwheelScrollUp),
            down: action(ButtonId::ThumbwheelScrollDown),
            sensitivity: plan.thumbwheel_sensitivity,
        }
    }

    fn action(&self, rotation: WheelRotation) -> &Action {
        match rotation.button() {
            ButtonId::ThumbwheelScrollUp => &self.up,
            ButtonId::ThumbwheelScrollDown => &self.down,
            _ => unreachable!("wheel rotations only map to thumb-wheel directions"),
        }
    }
}

/// Keying by session rather than device prevents a replacement epoch from
/// inheriting progress or having its state removed by a stale completion from
/// the previous epoch.
#[derive(Default)]
struct SessionWheels(HashMap<HidppSessionId, WheelAccumulators>);

impl SessionWheels {
    fn for_session(&mut self, session: &HidppSessionId) -> &mut WheelAccumulators {
        self.0.entry(session.clone()).or_default()
    }

    fn cancel_session(&mut self, session: &HidppSessionId) {
        self.0.remove(session);
    }
}

pub(super) struct InputDispatcher {
    hook_maps: SharedHookMaps,
    outputs: GestureOutputs,
    wheels: SessionWheels,
    /// Presses whose hold matters — gesture sources, wheel holds, drag
    /// holds — correlated with the exact press token the shared button
    /// runtime admitted, which stays the authority on whether it is active.
    held: HeldInteractions,
    shift_held: HeldShift,
}

impl InputDispatcher {
    pub(super) fn new(outputs: GestureOutputs) -> Self {
        Self {
            hook_maps: outputs.hook_maps.clone(),
            outputs,
            wheels: SessionWheels::default(),
            held: HeldInteractions::default(),
            shift_held: HeldShift::default(),
        }
    }

    #[cfg(test)]
    pub(super) fn holds_gesture_press(&self, session: &HidppSessionId, button: ButtonId) -> bool {
        self.held.token(session, button).is_some()
    }

    #[cfg(test)]
    pub(super) fn held_token(
        &self,
        session: &HidppSessionId,
        button: ButtonId,
    ) -> Option<crate::runtime::PressToken> {
        self.held.token(session, button).cloned()
    }

    pub(super) fn cancel_session(&mut self, session: &HidppSessionId) {
        self.outputs.cancel_session(session);
        self.wheels.cancel_session(session);
        self.held.cancel_session(session);
        self.shift_held.0.remove(session);
        self.publish_shift(session);
    }

    /// Called once a capture session has finished and can produce no more
    /// inputs, so its per-session selective epochs can also be reclaimed.
    pub(super) fn end_session(&mut self, session: &HidppSessionId) {
        self.outputs.end_session(session);
        self.wheels.cancel_session(session);
        self.held.cancel_session(session);
        self.shift_held.0.remove(session);
        self.publish_shift(session);
    }

    /// Cancels only the held controls, running drag glides, and wheel state
    /// whose effective dispatch changed between `previous` and `next`, keeping
    /// unrelated holds alive across per-app profile switches (#1634, #2835).
    pub(super) fn reconcile_dispatch(
        &mut self,
        session: &HidppSessionId,
        previous: &DispatchPlan,
        next: &DispatchPlan,
    ) {
        let wheel_changed =
            WheelConfiguration::for_plan(previous) != WheelConfiguration::for_plan(next);
        if wheel_changed {
            self.wheels.cancel_session(session);
        }
        if wheel_changed
            || previous.invert_wheel != next.invert_wheel
            || previous.momentum != next.momentum
        {
            self.outputs.scroll.cancel_hidpp_session(session);
        }

        let shift_before = self.shift_held.active(session);
        if self.shift_held.retain_gshift(session, next) {
            self.publish_shift(session);
        }
        let shift_after = self.shift_held.active(session);

        let mut changed = BTreeSet::new();
        for button in dispatch_buttons(previous).chain(dispatch_buttons(next)) {
            if normal_dispatch_changed(previous, next, button) {
                changed.insert((button, PressLayer::Normal));
            }
            if shifted_dispatch_changed(previous, next, button, shift_before, shift_after) {
                changed.insert((button, PressLayer::Shifted));
            }
        }
        if !changed.is_empty() {
            for &(button, layer) in &changed {
                self.held.cancel_control(session, button, layer);
            }
            self.outputs.actions.cancel_hidpp_buttons(session, &changed);
        }
    }

    /// Lets the OS hook's gesture buttons resolve the shifted layer too.
    fn publish_shift(&self, session: &HidppSessionId) {
        let key = session.device_key();
        if let Ok(mut maps) = self.hook_maps.write() {
            if self.shift_held.active(session) {
                maps.shift_held.insert(key.to_owned());
            } else {
                maps.shift_held.remove(key);
            }
        }
    }

    /// `true` when `button` is bound to G-Shift.
    fn start_gshift(
        &mut self,
        session: &HidppSessionId,
        plan: &DispatchPlan,
        button: ButtonId,
    ) -> bool {
        let is_shift = plan.bindings.get(&button).is_some_and(Binding::is_gshift);
        if is_shift {
            debug!(key = %session.device_key(), ?button, "G-Shift held");
            self.shift_held.press(session, button);
            self.publish_shift(session);
        }
        is_shift
    }

    fn end_gshift(&mut self, session: &HidppSessionId, button: ButtonId) -> bool {
        let released = self.shift_held.release(session, button);
        if released {
            self.publish_shift(session);
        }
        released
    }

    /// A gesture source has no binding: its click/swipe map owns the press.
    fn binding_for<'p>(
        &self,
        session: &HidppSessionId,
        plan: &'p DispatchPlan,
        button: ButtonId,
        is_gesture: bool,
    ) -> (Option<&'p Binding>, PressLayer, Option<PointerPress>) {
        let shifted = !is_gesture && self.shift_held.active(session);
        let shifted_binding = shift_binding(plan, button, shifted);
        let layer = if shifted_binding.is_some() {
            PressLayer::Shifted
        } else {
            PressLayer::Normal
        };
        let pointer = plan.pointer.as_ref().map(|pointer| {
            if shifted_binding.is_some() {
                pointer.unscoped_press()
            } else {
                pointer.press(button)
            }
        });
        let binding = (!is_gesture)
            .then(|| shifted_binding.or_else(|| plan.bindings.get(&button)))
            .flatten();
        (binding, layer, pointer)
    }

    pub(super) fn dispatch(
        &mut self,
        session: &HidppSessionId,
        plan: &DispatchPlan,
        input: CapturedInput,
    ) {
        let key = session.device_key();
        match input {
            CapturedInput::Gesture(button, direction) => {
                let Some(press) = self.held.token(session, button) else {
                    debug!(%key, %button, ?direction, "gesture from a canceled button lifecycle — ignored");
                    return;
                };
                if let Some(action) = plan
                    .gesture_bindings
                    .get(&button)
                    .or_else(|| plan.side_gesture_bindings.get(&button))
                    .and_then(|map| map.get(&direction))
                {
                    debug!(%key, %button, ?direction, action = %action.label(), "gesture → action");
                    if !self
                        .outputs
                        .actions
                        .try_dispatch_while_pressed(press, action)
                    {
                        debug!(%key, %button, ?direction, "gesture press no longer active — ignored");
                    }
                } else {
                    debug!(%key, %button, ?direction, "gesture with no binding — ignored");
                }
            }
            CapturedInput::ButtonDown(button) => {
                if self.start_gshift(session, plan, button) {
                    return;
                }
                // A raw-XY gesture source owns its click/swipe map; its physical
                // lifecycle is still tracked, but it must not also fire the
                // single-action projection on down.
                let is_gesture = plan.gesture_bindings.contains_key(&button)
                    || plan.side_gesture_bindings.contains_key(&button);
                let (binding, layer, pointer) = self.binding_for(session, plan, button, is_gesture);
                let tracks_hold = is_gesture
                    || binding
                        .is_some_and(|binding| binding.is_wheel_hold() || binding.is_drag_hold());
                if let Some(binding) = binding {
                    debug!(%key, ?button, action = %binding.click_action().label(), "HID++ button → binding");
                } else {
                    debug!(%key, ?button, "HID++ button with no binding — ignored");
                }
                let press = self
                    .outputs
                    .actions
                    .try_hidpp_button_down(session, button, binding, layer, pointer);
                if tracks_hold {
                    let dpi = self.outputs.actions.sensor_dpi(key);
                    let drag = match binding {
                        Some(Binding::DragHold(hold)) => Some(DragStart::new(hold.drag(), dpi)),
                        _ => None,
                    };
                    if let Some(press) = press {
                        self.held.start(session, button, press, drag);
                    } else {
                        self.held.forget(session, button);
                    }
                }
            }
            CapturedInput::ButtonUp(button) => {
                if self.end_gshift(session, button) {
                    return;
                }
                // The up edge carries no report time; it is handled in arrival
                // order, after every motion before it.
                self.held.release(session, button, Instant::now());
                self.outputs.actions.try_hidpp_button_up(session, button);
            }
            CapturedInput::ButtonPulse(button) => {
                if button == ButtonId::Thumbwheel && self.held.drag_held(session) {
                    debug!(%key, "thumb-wheel tap during a drag hold — ignored");
                    return;
                }
                self.dispatch_button_pulse(session, plan, button);
            }
            CapturedInput::Motion { button, dx, dy, at } => {
                self.dispatch_motion(session, button, dx, dy, at);
            }
            CapturedInput::Scroll {
                increments,
                resolution,
            } => self.dispatch_wheel(session, plan, increments, resolution),
            CapturedInput::HeldWheel {
                button,
                delta,
                per_notch,
            } => self.dispatch_held_wheel(session, plan, button, delta, per_notch),
            CapturedInput::MainWheel { delta, per_notch } => self.outputs.post_main_wheel_scroll(
                session,
                main_wheel_scroll(
                    delta,
                    per_notch,
                    plan.invert_wheel,
                    openlogi_inject::natural_scrolling(),
                ),
                plan.momentum.resolve(),
            ),
            CapturedInput::Interrupted => self.cancel_session(session),
            CapturedInput::HostModeEntered => self.outputs.actions.host_mode_entered(key),
            CapturedInput::ButtonDiverted(_) => {
                unreachable!("the session's forwarder records diverted buttons instead")
            }
        }
    }

    /// For a firmware-reported tap with no hold, such as the thumb-wheel touch
    /// sensor.
    fn dispatch_button_pulse(
        &self,
        session: &HidppSessionId,
        plan: &DispatchPlan,
        button: ButtonId,
    ) {
        let key = session.device_key();
        let binding = plan.bindings.get(&button);
        if let Some(binding) = binding {
            debug!(%key, ?button, action = %binding.click_action().label(), "HID++ button pulse → binding");
        } else {
            debug!(%key, ?button, "HID++ button pulse with no binding — ignored");
        }
        self.outputs.actions.dispatch_hidpp_button_pulse(
            session,
            button,
            binding,
            plan.pointer.as_ref().map(|pointer| pointer.press(button)),
        );
    }

    /// The press learns of the movement first, so its click is suppressed even
    /// when the scroll cannot be posted.
    fn dispatch_held_wheel(
        &mut self,
        session: &HidppSessionId,
        plan: &DispatchPlan,
        button: ButtonId,
        delta: i16,
        per_notch: NonZeroU8,
    ) {
        let key = session.device_key();
        let Some(press) = self.held.token(session, button) else {
            debug!(%key, %button, delta, "held wheel from a canceled button lifecycle — ignored");
            return;
        };
        if !self.outputs.actions.try_hold_used_while_pressed(press) {
            debug!(%key, %button, delta, "held wheel after the press ended — ignored");
            return;
        }
        let Some(Binding::WheelHold(binding)) = plan.bindings.get(&button) else {
            debug!(%key, %button, "held wheel without a wheel-hold binding — ignored");
            return;
        };
        match binding.wheel() {
            HeldWheel::HorizontalScroll => self.outputs.post_scroll(
                session,
                held_wheel_scroll(delta, per_notch, plan.invert_wheel),
            ),
        }
    }

    /// Raw-XY motion under a held source, whose report arrived `at`. A
    /// drag-hold press gathers travel until it is a drag, then gives up its
    /// click and plays its trackpad gesture, following every further report
    /// while the runtime still holds the press. Motion under any other press
    /// belongs to swipe recognition and is ignored here.
    fn dispatch_motion(
        &mut self,
        session: &HidppSessionId,
        button: ButtonId,
        dx: i16,
        dy: i16,
        at: Instant,
    ) {
        let key = session.device_key();
        let actions = &self.outputs.actions;
        let outcome = self.held.motion(
            (session, button),
            (f64::from(dx), f64::from(dy), at),
            self.outputs.drags.as_ref(),
            |press| actions.press_is_current(press),
            |press| actions.try_hold_used_while_pressed(press),
        );
        match outcome {
            Motion::Started(kind) => debug!(%key, %button, ?kind, "drag hold → trackpad gesture"),
            Motion::Stale => debug!(%key, %button, "drag from an ended press — canceled"),
            Motion::Ignored | Motion::Gathering | Motion::Moved => {}
        }
    }

    fn dispatch_wheel(
        &mut self,
        session: &HidppSessionId,
        plan: &DispatchPlan,
        increments: i16,
        resolution: WheelResolution,
    ) {
        let Some(rotation) = WheelRotation::from_increments(increments) else {
            return;
        };
        // The thumb wheel sits beside Back/Forward, and the thumb holding one
        // brushes it: during a drag hold its rotation would scroll sideways in
        // the middle of the swipe.
        if self.held.drag_held(session) {
            debug!(
                key = %session.device_key(),
                "thumb wheel during a drag hold — ignored"
            );
            return;
        }
        let key = session.device_key();
        let button = rotation.button();
        let configuration = WheelConfiguration::for_plan(plan);
        let action = configuration.action(rotation);
        let wheels = self.wheels.for_session(session);
        match wheels.advance(
            rotation,
            action,
            ScrollScale::new(resolution, configuration.sensitivity),
            Instant::now(),
        ) {
            WheelOutput::Idle => {}
            WheelOutput::Scroll(delta) => {
                debug!(%key, ?button, action = %action.label(), ?delta, "thumb wheel → scroll");
                self.outputs.post_scroll(session, delta);
            }
            WheelOutput::FireAction(repeats) => {
                debug!(%key, ?button, action = %action.label(), repeats, "thumb wheel → action");
                for _ in 0..repeats {
                    self.outputs.actions.dispatch_pointer_action(
                        action,
                        Some(key),
                        plan.pointer.as_ref().map(|pointer| pointer.press(button)),
                    );
                }
            }
        }
    }
}

/// Away from the user scrolls left and toward the user right, matching the
/// thumb wheel's default bindings, flipped when the device's wheel scrolls
/// inverted (Logi Options+ flips it for natural scrolling the same way).
fn held_wheel_scroll(delta: i16, per_notch: NonZeroU8, inverted: bool) -> ScrollDelta {
    let notches = f64::from(delta) / f64::from(per_notch.get());
    let rightward = if inverted { notches } else { -notches };
    ScrollDelta::wheel_ticks(rightward, 0.0)
}

/// `delta` counts units away from the user, which scroll up as the wheel does
/// natively. It is reversed for the device's inversion, which the wheel's
/// native invert bit no longer applies while diverted, and for the OS's natural
/// scrolling, which macOS applies to the wheel's own events but not to
/// synthesised ones; both on cancel out.
fn main_wheel_scroll(
    delta: i16,
    per_notch: NonZeroU8,
    inverted: bool,
    natural: bool,
) -> ScrollDelta {
    let notches = f64::from(delta) / f64::from(per_notch.get());
    let upward = if inverted == natural {
        notches
    } else {
        -notches
    };
    ScrollDelta::wheel_ticks(0.0, upward)
}

/// The layer stays on until all of a session's held buttons are released.
#[derive(Default)]
struct HeldShift(HashMap<HidppSessionId, HashSet<ButtonId>>);

impl HeldShift {
    fn press(&mut self, session: &HidppSessionId, button: ButtonId) {
        self.0.entry(session.clone()).or_default().insert(button);
    }

    fn release(&mut self, session: &HidppSessionId, button: ButtonId) -> bool {
        self.0
            .get_mut(session)
            .is_some_and(|held| held.remove(&button))
    }

    fn active(&self, session: &HidppSessionId) -> bool {
        self.0.get(session).is_some_and(|held| !held.is_empty())
    }

    /// Drops held shift buttons that are no longer bound to G-Shift in `plan`.
    /// Returns whether the session's active shift state changed.
    fn retain_gshift(&mut self, session: &HidppSessionId, plan: &DispatchPlan) -> bool {
        let was_active = self.active(session);
        if let Some(held) = self.0.get_mut(session) {
            held.retain(|button| plan.bindings.get(button).is_some_and(Binding::is_gshift));
            if held.is_empty() {
                self.0.remove(session);
            }
        }
        was_active != self.active(session)
    }
}

fn dispatch_buttons(plan: &DispatchPlan) -> impl Iterator<Item = ButtonId> + '_ {
    plan.bindings
        .keys()
        .chain(plan.gesture_bindings.keys())
        .chain(plan.side_gesture_bindings.keys())
        .chain(plan.shift_bindings.keys())
        .copied()
}

fn normal_dispatch_changed(previous: &DispatchPlan, next: &DispatchPlan, button: ButtonId) -> bool {
    let previous_gesture = previous
        .gesture_bindings
        .get(&button)
        .or_else(|| previous.side_gesture_bindings.get(&button));
    let next_gesture = next
        .gesture_bindings
        .get(&button)
        .or_else(|| next.side_gesture_bindings.get(&button));
    if previous_gesture != next_gesture {
        return true;
    }
    // A gesture source resolves solely from its gesture map; unrelated button
    // or wheel changes do not affect its hold.
    if previous_gesture.is_some() {
        return false;
    }
    let previous_binding = previous.bindings.get(&button);
    let next_binding = next.bindings.get(&button);
    if previous_binding != next_binding {
        return true;
    }
    previous_binding.is_some_and(Binding::is_wheel_hold)
        && previous.invert_wheel != next.invert_wheel
}

fn shifted_dispatch_changed(
    previous: &DispatchPlan,
    next: &DispatchPlan,
    button: ButtonId,
    shift_before: bool,
    shift_after: bool,
) -> bool {
    let previous_gesture = previous
        .gesture_bindings
        .get(&button)
        .or_else(|| previous.side_gesture_bindings.get(&button));
    if previous_gesture.is_some() {
        return false;
    }
    let Some(previous_shifted) = previous.shift_bindings.get(&button) else {
        return false;
    };
    let next_gesture = next
        .gesture_bindings
        .get(&button)
        .or_else(|| next.side_gesture_bindings.get(&button));
    if next_gesture.is_some() {
        return true;
    }
    let next_binding = if shift_before && !shift_after {
        next.bindings.get(&button)
    } else {
        next.shift_bindings.get(&button)
    };
    if Some(previous_shifted) != next_binding {
        return true;
    }
    previous_shifted.is_wheel_hold() && previous.invert_wheel != next.invert_wheel
}

fn shift_binding(plan: &DispatchPlan, button: ButtonId, shifted: bool) -> Option<&Binding> {
    shifted.then(|| plan.shift_bindings.get(&button)).flatten()
}

#[cfg(test)]
fn press_binding(plan: &DispatchPlan, button: ButtonId, shifted: bool) -> Option<&Binding> {
    shift_binding(plan, button, shifted).or_else(|| plan.bindings.get(&button))
}

#[cfg(test)]
mod tests;
