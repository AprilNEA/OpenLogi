//! Synthetic magnification on macOS: the joined pinch gesture the wheel and the
//! one-shot zoom actions both drive.

use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use core_graphics::event::{CGEvent, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use objc2::rc::autoreleasepool;
use openlogi_core::binding::ZoomDirection;

use crate::inject::{ZOOM_IDLE, ZOOM_PER_NOTCH, ZoomSource};

use super::tag_synthetic;

// Undocumented gesture fields. There is no public API for synthesising a
// magnify gesture; these are the field numbers Mac Mouse Fix records from
// Calftrail's touch-synthesis reverse engineering.
const GESTURE_EVENT_TYPE: u32 = 55;
const GESTURE_HID_TYPE: u32 = 110;
const GESTURE_MAGNIFICATION: u32 = 113;
const GESTURE_PHASE: u32 = 132;
const NSEVENT_TYPE_GESTURE: i64 = 29;
const IOHID_EVENT_TYPE_ZOOM: i64 = 8;
// IOHIDEventPhaseBits, the same values `SmoothScrollPhase` already encodes.
const GESTURE_PHASE_BEGAN: i64 = 1;
const GESTURE_PHASE_CHANGED: i64 = 2;
const GESTURE_PHASE_ENDED: i64 = 4;

static ZOOM_GESTURE: LazyLock<Mutex<ZoomGesture>> =
    LazyLock::new(|| Mutex::new(ZoomGesture::default()));

/// Zoom one notch from a button rather than the wheel.
///
/// A button press is a gesture of its own, so it borrows the same session with
/// one tick's worth under its own source name: it must not spend progress the
/// wheel made, nor leave any behind for the wheel to trip over.
pub(super) fn dispatch_zoom(direction: ZoomDirection) {
    let magnification = match direction {
        ZoomDirection::In => ZOOM_PER_NOTCH,
        ZoomDirection::Out => -ZOOM_PER_NOTCH,
    };
    post_zoom(magnification, ZoomSource::Button);
}

/// Post one zoom step as part of a continuous magnification (pinch) gesture.
///
/// ⌘+scroll is the Windows/Linux zoom convention and macOS does not share it:
/// AppKit and WebKit zoom on the trackpad's magnify gesture, so a browser
/// treats a ⌘-flagged wheel tick as plain scrolling. Canvas apps that read
/// `wheel` in their own code are the exception, which is why ⌘+scroll looks
/// like it works until it is tried on an ordinary page.
///
/// Steps are joined into one gesture rather than each being its own
/// begin/change/end. A browser's page zoom ignores a gesture that opens and
/// closes within a single step, and a wheel has no "fingers lifted" signal, so
/// the gesture is closed by [`ZOOM_IDLE`] of silence instead — see
/// [`ZoomGesture`].
///
/// The magnify event has no public constructor. These field numbers are the
/// ones Mac Mouse Fix documents from Calftrail's touch-synthesis work, and are
/// the only way to reach the gesture path other apps already listen on —
/// consistent with how this module's siblings reach Mission Control and Spaces
/// through private SPIs rather than synthesised chords.
pub(in crate::inject) fn post_zoom(magnification: f64, _source: ZoomSource<'_>) {
    // macOS needs no per-source accumulator: magnification is sent as a real
    // value inside a gesture session and the window server merges concurrent
    // sessions itself, so there is no fraction to strand between sources.
    let Ok(mut gesture) = ZOOM_GESTURE.lock() else {
        tracing::warn!("macOS zoom gesture mutex poisoned");
        return;
    };
    let step = gesture.step(Instant::now());
    if step == Step::Opened {
        post_magnification(0.0, GESTURE_PHASE_BEGAN);
    }
    post_magnification(magnification, GESTURE_PHASE_CHANGED);
    if step == Step::Opened {
        std::thread::spawn(close_when_idle);
    }
}

/// The synthetic pinch, sans I/O: its methods are the only writers, and the
/// callers post the events and run the watchdog thread they ask for.
///
/// An open gesture always has exactly one watchdog: [`Step::Opened`] is the
/// only request to start one, and only that watchdog's [`Idle::Ended`] closes
/// the gesture.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum ZoomGesture {
    #[default]
    Closed,
    /// Open since a step at `last_step`, with its watchdog waiting.
    Open { last_step: Instant },
}

/// What a step did to the gesture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The gesture was closed: post the begin phase and start the watchdog.
    Opened,
    /// The gesture was already open and its watchdog is already waiting.
    Continued,
}

/// What the watchdog found when it looked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Idle {
    /// Quiet for [`ZOOM_IDLE`]: the gesture is now closed, post the end phase.
    Ended,
    /// A step arrived inside the window: look again later.
    Waiting,
    /// Nothing was open, so there is nothing to end.
    AlreadyClosed,
}

impl ZoomGesture {
    /// One step at `now`, opening the gesture if it is not already open.
    fn step(&mut self, now: Instant) -> Step {
        let step = match self {
            Self::Closed => Step::Opened,
            Self::Open { .. } => Step::Continued,
        };
        *self = Self::Open { last_step: now };
        step
    }

    /// The watchdog's look at `now`: closes the gesture once its last step is
    /// [`ZOOM_IDLE`] old.
    fn idle_check(&mut self, now: Instant) -> Idle {
        match *self {
            Self::Closed => Idle::AlreadyClosed,
            Self::Open { last_step } if now.saturating_duration_since(last_step) >= ZOOM_IDLE => {
                *self = Self::Closed;
                Idle::Ended
            }
            Self::Open { .. } => Idle::Waiting,
        }
    }
}

/// Close the open gesture once the wheel has been quiet for [`ZOOM_IDLE`].
///
/// One thread serves the whole gesture: it re-checks the deadline rather than
/// being rescheduled per step, so a fast spin does not spawn a thread per
/// increment.
fn close_when_idle() {
    loop {
        std::thread::sleep(ZOOM_IDLE);
        let Ok(mut gesture) = ZOOM_GESTURE.lock() else {
            tracing::warn!("macOS zoom gesture mutex poisoned in watchdog");
            return;
        };
        match gesture.idle_check(Instant::now()) {
            Idle::Ended => {
                post_magnification(0.0, GESTURE_PHASE_ENDED);
                return;
            }
            Idle::Waiting => {}
            Idle::AlreadyClosed => return,
        }
    }
}

/// One magnification event at `phase`, carrying `magnification` as a fraction
/// of the current zoom (the trackpad's own unit).
fn post_magnification(magnification: f64, phase: i64) {
    let Ok(src) = CGEventSource::new(CGEventSourceStateID::HIDSystemState) else {
        tracing::warn!("CGEventSource::new failed for magnification");
        return;
    };
    let Ok(ev) = CGEvent::new(src) else {
        tracing::warn!("CGEvent::new failed for magnification");
        return;
    };
    ev.set_integer_value_field(GESTURE_EVENT_TYPE, NSEVENT_TYPE_GESTURE);
    ev.set_integer_value_field(GESTURE_HID_TYPE, IOHID_EVENT_TYPE_ZOOM);
    ev.set_integer_value_field(GESTURE_PHASE, phase);
    ev.set_double_value_field(GESTURE_MAGNIFICATION, magnification);
    tag_synthetic(&ev);
    // Posting autoreleases event data, and the threads that zoom have no run
    // loop to drain it (#2893).
    autoreleasepool(|_| ev.post(CGEventTapLocation::HID));
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::{Idle, Step, ZoomGesture};
    use crate::inject::ZOOM_IDLE;

    const TICK: Duration = Duration::from_millis(1);

    /// Only the step that opens the gesture asks for a watchdog; a second
    /// `Opened` while one is waiting would start a second thread.
    #[test]
    fn only_the_opening_step_asks_for_a_watchdog() {
        let start = Instant::now();
        let mut gesture = ZoomGesture::default();

        assert_eq!(gesture.step(start), Step::Opened);
        assert_eq!(gesture.step(start + TICK), Step::Continued);
        assert_eq!(gesture.step(start + ZOOM_IDLE * 3), Step::Continued);
    }

    #[test]
    fn the_watchdog_ends_the_gesture_only_after_the_idle_window() {
        let start = Instant::now();
        let stepped = start + TICK;
        let mut gesture = ZoomGesture::default();
        gesture.step(stepped);

        // One tick short of the window, then exactly on it.
        assert_eq!(gesture.idle_check(start + ZOOM_IDLE), Idle::Waiting);
        assert_eq!(gesture, ZoomGesture::Open { last_step: stepped });
        assert_eq!(gesture.idle_check(stepped + ZOOM_IDLE), Idle::Ended);
        assert_eq!(gesture, ZoomGesture::Closed);
    }

    #[test]
    fn a_step_inside_the_window_restarts_it() {
        let start = Instant::now();
        let later = start + TICK;
        let mut gesture = ZoomGesture::default();
        gesture.step(start);
        gesture.step(later);

        assert_eq!(gesture.idle_check(start + ZOOM_IDLE), Idle::Waiting);
        assert_eq!(gesture.idle_check(later + ZOOM_IDLE), Idle::Ended);
    }

    /// Ending is not repeatable: a closed gesture posts no second end phase.
    #[test]
    fn a_closed_gesture_has_nothing_to_end() {
        let start = Instant::now();
        let mut gesture = ZoomGesture::default();
        assert_eq!(gesture.idle_check(start), Idle::AlreadyClosed);

        gesture.step(start);
        assert_eq!(gesture.idle_check(start + ZOOM_IDLE), Idle::Ended);
        assert_eq!(
            gesture.idle_check(start + ZOOM_IDLE * 2),
            Idle::AlreadyClosed
        );
        assert_eq!(gesture, ZoomGesture::Closed);
    }

    #[test]
    fn a_step_after_the_end_opens_a_new_gesture() {
        let start = Instant::now();
        let mut gesture = ZoomGesture::default();
        gesture.step(start);
        gesture.idle_check(start + ZOOM_IDLE);

        assert_eq!(gesture.step(start + ZOOM_IDLE * 2), Step::Opened);
    }
}
