//! The listen-only tap that observes ordinary cursor motion.
//!
//! macOS holds every event a filtering tap subscribes to until the tap's owner
//! answers, so subscribing the hook's filtering tap to `MouseMoved` makes the
//! cursor wait on this process being scheduled. Nothing ever suppresses that
//! motion, so it is observed here instead: a listen-only tap receives a copy
//! while the original goes straight on to the desktop.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use core_foundation::runloop::{CFRunLoop, CFRunLoopSource, kCFRunLoopCommonModes};
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType, CallbackResult,
};
use foreign_types_shared::ForeignType as _;
use tracing::{error, warn};

use super::tap_is_enabled;
use super::translate::{pointer_travel, refresh_attribution};
use super::watchdog::{CallbackActivity, WatchdogSignals};
use crate::{EventDisposition, HookEvent, MouseEvent};

/// Which tap receives cursor motion made with no button held.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UnheldMotion {
    /// A [`MotionTap`] observes it, so the filtering tap must not subscribe.
    Observed,
    /// No listen-only tap could be installed, so the filtering tap carries it.
    Filtered,
}

impl UnheldMotion {
    pub(super) fn given(motion_tap: Option<&MotionTap>) -> Self {
        if motion_tap.is_some() {
            Self::Observed
        } else {
            Self::Filtered
        }
    }
}

/// When the filtering tap last saw a button go down, on the events' own clock.
///
/// The two taps have separate queues, so a copy of motion made before a press
/// can be delivered after it. A gesture hold must not count that travel as part
/// of its swipe, or a click made while the mouse moves turns into a swipe.
#[derive(Debug, Default)]
pub(super) struct LastPress(AtomicU64);

impl LastPress {
    pub(super) fn note(&self, etype: CGEventType, event: &CGEvent) {
        if matches!(
            etype,
            CGEventType::LeftMouseDown | CGEventType::RightMouseDown | CGEventType::OtherMouseDown
        ) {
            self.0.store(timestamp(event), Ordering::Relaxed);
        }
    }

    fn precedes(&self, motion: &CGEvent) -> bool {
        timestamp(motion) > self.0.load(Ordering::Relaxed)
    }
}

#[expect(
    unsafe_code,
    reason = "views a core-graphics event through the binding that has its timestamp"
)]
fn timestamp(event: &CGEvent) -> u64 {
    let event = event.as_ptr().cast::<objc2_core_graphics::CGEvent>();
    // SAFETY: both types are the opaque `CGEventRef`, and the borrowed event
    // stays alive for the whole call.
    objc2_core_graphics::CGEvent::timestamp(Some(unsafe { &*event }))
}

/// The live listen-only tap. Owned by the hook's run-loop thread, like the
/// filtering tap, so both share that thread's device attribution.
pub(super) struct MotionTap {
    tap: CGEventTap<'static>,
    source: CFRunLoopSource,
    run_loop: CFRunLoop,
}

impl MotionTap {
    /// Install the tap on the current thread's run loop. `None` when macOS
    /// refuses it, for example without the Input Monitoring grant that
    /// listen-only taps are judged by.
    pub(super) fn install(
        cb: Arc<dyn Fn(HookEvent) -> EventDisposition + Send + Sync>,
        signals: Arc<WatchdogSignals>,
        activity: Arc<CallbackActivity>,
        last_press: Arc<LastPress>,
    ) -> Option<Self> {
        let Ok(tap) = CGEventTap::new(
            CGEventTapLocation::HID,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::ListenOnly,
            vec![CGEventType::MouseMoved],
            move |_proxy: CGEventTapProxy, etype: CGEventType, event: &CGEvent| {
                // A disable notice for this tap is not a capture interruption:
                // the button edges a hold depends on go through the filtering
                // tap. `keep_enabled` recovers this one.
                if matches!(etype, CGEventType::MouseMoved) {
                    crate::pointer::note_activity();
                    // Watched like the filtering tap's callback: it runs on the
                    // same thread, so getting stuck here would wedge that tap.
                    activity.enter(signals.now_millis());
                    observe_motion(cb.as_ref(), &last_press, event);
                    activity.exit();
                }
                CallbackResult::Keep
            },
        ) else {
            warn!(
                "could not install the listen-only motion tap — cursor motion \
                 goes through the filtering tap"
            );
            return None;
        };
        let Ok(source) = tap.mach_port().create_runloop_source(0) else {
            warn!(
                "could not service the listen-only motion tap — cursor motion \
                 goes through the filtering tap"
            );
            return None;
        };
        let run_loop = CFRunLoop::get_current();
        // SAFETY: framework-provided static CFStringRef, 'static.
        run_loop.add_source(&source, unsafe { kCFRunLoopCommonModes });
        tap.enable();
        Some(Self {
            tap,
            source,
            run_loop,
        })
    }

    /// Recover from the OS disabling the tap. Needs no re-arm budget: a
    /// listen-only tap cannot hold input back, however long it goes unserviced.
    pub(super) fn keep_enabled(&self) {
        if !tap_is_enabled(&self.tap) {
            self.tap.enable();
        }
    }
}

impl Drop for MotionTap {
    fn drop(&mut self) {
        // SAFETY: framework-provided static CFStringRef, 'static.
        self.run_loop
            .remove_source(&self.source, unsafe { kCFRunLoopCommonModes });
    }
}

/// Report that the cursor moved, and which device moved it.
///
/// Motion made before the last press is reported without its travel (see
/// [`LastPress`]). Travel made after it is kept: the hook suppresses a gesture
/// button's press, and nothing guarantees that macOS then reports the hold as
/// `*Dragged` rather than `MouseMoved`.
fn observe_motion(
    cb: &dyn Fn(HookEvent) -> EventDisposition,
    last_press: &LastPress,
    event: &CGEvent,
) {
    let result = catch_unwind(AssertUnwindSafe(|| {
        refresh_attribution(event);
        let (delta_x, delta_y) = if last_press.precedes(event) {
            pointer_travel(event)
        } else {
            (0, 0)
        };
        // Listen-only: there is no event left to suppress.
        let _ = cb(HookEvent::Mouse(MouseEvent::Moved { delta_x, delta_y }));
    }));
    if result.is_err() {
        error!("OS mouse-hook callback panicked on observed cursor motion");
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use core_graphics::event::{CGMouseButton, EventField};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;

    use super::*;

    fn mouse_event(etype: CGEventType, at: u64) -> CGEvent {
        let source = CGEventSource::new(CGEventSourceStateID::Private)
            .expect("CGEventSourceCreate must succeed");
        let event =
            CGEvent::new_mouse_event(source, etype, CGPoint::new(0.0, 0.0), CGMouseButton::Center)
                .expect("CGEventCreateMouseEvent must succeed");
        let typed = event.as_ptr().cast::<objc2_core_graphics::CGEvent>();
        // SAFETY: as in `timestamp`.
        #[expect(unsafe_code, reason = "sets the timestamp the test needs")]
        objc2_core_graphics::CGEvent::set_timestamp(Some(unsafe { &*typed }), at);
        event
    }

    fn motion(delta_x: i64, delta_y: i64, at: u64) -> CGEvent {
        let event = mouse_event(CGEventType::MouseMoved, at);
        event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, delta_x);
        event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, delta_y);
        event
    }

    fn observed_travel(last_press: &LastPress, event: &CGEvent) -> Option<(i32, i32)> {
        let seen = Cell::new(None);
        observe_motion(
            &|event| {
                if let HookEvent::Mouse(MouseEvent::Moved { delta_x, delta_y }) = event {
                    seen.set(Some((delta_x, delta_y)));
                }
                EventDisposition::PassThrough
            },
            last_press,
            event,
        );
        seen.get()
    }

    fn pressed_at(at: u64) -> LastPress {
        let last_press = LastPress::default();
        let etype = CGEventType::OtherMouseDown;
        last_press.note(etype, &mouse_event(etype, at));
        last_press
    }

    /// Late motion must not turn a click into a swipe, but it still says that
    /// the cursor moved.
    #[test]
    fn motion_from_before_a_press_is_reported_without_travel() {
        let last_press = pressed_at(1_000);
        for at in [999, 1_000] {
            assert_eq!(
                observed_travel(&last_press, &motion(400, -300, at)),
                Some((0, 0))
            );
        }
    }

    /// A suppressed gesture button may leave its hold's travel as `MouseMoved`.
    #[test]
    fn motion_from_after_a_press_keeps_its_travel() {
        assert_eq!(
            observed_travel(&pressed_at(1_000), &motion(400, -300, 1_001)),
            Some((400, -300))
        );
    }

    /// A release ends the hold; it must not hide motion made before it.
    #[test]
    fn a_release_does_not_count_as_a_press() {
        let last_press = pressed_at(1_000);
        let etype = CGEventType::OtherMouseUp;
        last_press.note(etype, &mouse_event(etype, 2_000));
        assert_eq!(
            observed_travel(&last_press, &motion(5, 6, 1_500)),
            Some((5, 6))
        );
    }

    /// An unwind out of the C callback would abort the agent.
    #[test]
    fn a_panicking_callback_does_not_unwind_into_core_graphics() {
        observe_motion(
            &|_| panic!("test callback panic"),
            &LastPress::default(),
            &motion(1, 1, 1),
        );
    }
}
