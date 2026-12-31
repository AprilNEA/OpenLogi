use std::ops::Deref;

use core_graphics::event::{
    CGEvent, CGEventFlags, CGEventTapLocation, CGEventType, CGMouseButton, EventField,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use core_graphics::geometry::CGPoint;

use super::super::{KeyPhase, SYNTHETIC_EVENT_USER_DATA};

/// An input event of OpenLogi's own, always tagged as such.
///
/// The tag lets OpenLogi's own event tap recognise and skip its own injections
/// instead of treating them as fresh input (e.g. re-translating a synthesized
/// button 4/5 into a Back/Forward press, misreading a remapped click as a new
/// gesture hold, or firing a remapped key's binding from a shortcut that
/// presses it).
pub(super) struct SyntheticEvent(CGEvent);

impl SyntheticEvent {
    pub(super) fn key(vk: u16, flags: CGEventFlags, phase: KeyPhase) -> Option<Self> {
        let event = Self::build("key", |source| {
            CGEvent::new_keyboard_event(source, vk, phase == KeyPhase::Down)
        })?;
        event.set_flags(flags);
        Some(event)
    }

    pub(super) fn tap(vk: u16, flags: CGEventFlags) -> Option<[Self; 2]> {
        Self::pair([KeyPhase::Down, KeyPhase::Up].map(|phase| Self::key(vk, flags, phase)))
    }

    /// Both edges share one point: a release elsewhere can cancel the click.
    /// `number` counts from 0: 3 = back / "button 4", 4 = forward / "button 5".
    pub(super) fn click(edges: [CGEventType; 2], number: i64) -> Option<[Self; 2]> {
        // A fresh event reports the current pointer location; mouse events
        // need an explicit position or they land at (0, 0).
        let location = Self::build("pointer", CGEvent::new)?.location();
        Self::pair(edges.map(|edge| Self::mouse(edge, number, location)))
    }

    /// Both edges or neither, so no press goes out without its release.
    fn pair([down, up]: [Option<Self>; 2]) -> Option<[Self; 2]> {
        Some([down?, up?])
    }

    fn mouse(edge: CGEventType, number: i64, location: CGPoint) -> Option<Self> {
        let event = Self::build("mouse", |source| {
            CGEvent::new_mouse_event(source, edge, location, CGMouseButton::Center)
        })?;
        // `CGMouseButton` only names Left/Right/Center.
        event.set_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER, number);
        Some(event)
    }

    /// `unit` is a [`ScrollEventUnit`](core_graphics::event::ScrollEventUnit).
    pub(super) fn scroll(unit: u32, vertical: i32, horizontal: i32) -> Option<Self> {
        Self::build("scroll", |source| {
            CGEvent::new_scroll_event(source, unit, 2, vertical, horizontal, 0)
        })
    }

    fn build(
        kind: &'static str,
        create: impl FnOnce(CGEventSource) -> Result<CGEvent, ()>,
    ) -> Option<Self> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState);
        let Ok(event) = source.and_then(create) else {
            tracing::warn!(kind, "Core Graphics could not create the event");
            return None;
        };
        event.set_integer_value_field(
            EventField::EVENT_SOURCE_USER_DATA,
            SYNTHETIC_EVENT_USER_DATA,
        );
        Some(Self(event))
    }

    pub(super) fn post(&self) {
        self.post_at(CGEventTapLocation::HID);
    }

    /// Past every HID tap, so OpenLogi's own never sees the event.
    pub(super) fn post_to_session(&self) {
        self.post_at(CGEventTapLocation::Session);
    }

    /// `CGEventPost` autoreleases a copy of the event's data on every call.
    /// The worker threads that post have no run loop to drain it, so without
    /// a pool here every posted event would stay allocated until its thread
    /// ends (#2893).
    #[cfg(not(test))]
    fn post_at(&self, location: CGEventTapLocation) {
        objc2::rc::autoreleasepool(|_| self.0.post(location));
    }

    /// Recorded, so routing tests can tell `CGEvent`s from virtual-HID output
    /// apart and no test types into the host.
    #[cfg(test)]
    fn post_at(&self, _location: CGEventTapLocation) {
        posted::record(self, None);
    }

    /// To one process alone: WindowServer then keeps the event's flags out of
    /// the modifier state it reports. Drained as [`Self::post_at`] is.
    #[cfg(not(test))]
    pub(super) fn post_to_app(&self, pid: i32) {
        objc2::rc::autoreleasepool(|_| self.0.post_to_pid(pid));
    }

    #[cfg(test)]
    pub(super) fn post_to_app(&self, pid: i32) {
        posted::record(self, Some(pid));
    }
}

impl Deref for SyntheticEvent {
    type Target = CGEvent;

    fn deref(&self) -> &CGEvent {
        &self.0
    }
}

#[cfg(test)]
pub(super) mod posted {
    use std::cell::RefCell;

    use super::CGEvent;

    std::thread_local! {
        static POSTED: RefCell<Vec<(CGEvent, Option<i32>)>> = const { RefCell::new(Vec::new()) };
    }

    pub(in super::super) fn clear() {
        POSTED.with_borrow_mut(Vec::clear);
    }

    pub(in super::super) fn take() -> Vec<CGEvent> {
        take_with_pids()
            .into_iter()
            .map(|(event, _)| event)
            .collect()
    }

    /// Each event with the process it went to alone, or `None` for a tap
    /// location.
    pub(in super::super) fn take_with_pids() -> Vec<(CGEvent, Option<i32>)> {
        POSTED.take()
    }

    pub(super) fn record(event: &CGEvent, pid: Option<i32>) {
        POSTED.with_borrow_mut(|events| events.push((event.clone(), pid)));
    }
}

#[cfg(test)]
mod tests {
    use super::{CGEventFlags, CGEventType, KeyPhase, SyntheticEvent};

    /// Core Graphics makes no mouse event of a key's type, which stands in for
    /// a release it cannot create.
    #[test]
    fn a_click_without_its_release_is_no_click() {
        use CGEventType::{KeyDown, LeftMouseDown, LeftMouseUp};
        assert!(SyntheticEvent::click([LeftMouseDown, LeftMouseUp], 0).is_some());
        assert!(SyntheticEvent::click([LeftMouseDown, KeyDown], 0).is_none());
    }

    /// No input makes Core Graphics refuse a key event, so the missing release
    /// of a tap is given here.
    #[test]
    fn a_tap_without_its_release_is_no_tap() {
        let edge = |phase| SyntheticEvent::key(0x14, CGEventFlags::empty(), phase);
        assert!(SyntheticEvent::pair([edge(KeyPhase::Down), edge(KeyPhase::Up)]).is_some());
        assert!(SyntheticEvent::pair([edge(KeyPhase::Down), None]).is_none());
        assert!(SyntheticEvent::pair([None, edge(KeyPhase::Up)]).is_none());
    }
}
