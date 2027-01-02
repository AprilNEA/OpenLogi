//! Holding the pointer still while a gesture button is held.
//!
//! Dropping a held mouse's motion at the tap is not enough. macOS moves the
//! pointer it draws before the tap sees the event, so only the position it
//! reports stays behind.
//!
//! What holds the drawn pointer is the pause macOS takes after a warp: for the
//! local events suppression interval, a quarter of a second by default, the
//! mouse does not move the pointer, while its motion still reaches the tap. So
//! each held motion warps the pointer to where the hold found it, which moves
//! nothing and renews the pause. Mac Mouse Fix holds its pointer the same way.
//!
//! A pause can end early: a Space change cancels it, and a hand at rest
//! outlasts it. The next motion then moves the pointer before the tap sees it,
//! and that motion's own warp puts it back, within the frame as a rule.
//!
//! The warps are made here in the tap callback, though it should never wait.
//! Queued to another thread they land late just when they matter: during a
//! Space change the window server takes a frame to answer, and every motion
//! that arrives meanwhile moves the pointer further. A warp takes about a
//! tenth of a millisecond, and that one frame at worst.
//!
//! Nothing is latched. A pause that is not renewed runs out by itself, so a
//! stalled or dead agent cannot leave the pointer stuck. Nor can a lost
//! release: macOS reports motion as a drag while a button is down, so a plain
//! move the hook drops means it is holding for a release that never came, and
//! it is told the capture was interrupted.

use std::cell::Cell;

use core_graphics::event::{CGEvent, CGEventType};
use objc2_core_foundation::{CFRetained, CGPoint};
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGWarpMouseCursorPosition};

use crate::{CursorPosition, EventDisposition, HookBackend, HookEvent, MouseEvent};

/// How long macOS ignores the mouse after each warp of a hold, in seconds. Its
/// own default, set all the same in case this process has changed it.
const PAUSE: f64 = 0.25;

/// A pointer being held.
#[derive(Clone, Copy)]
struct Held {
    /// Where it stays.
    at: CGPoint,
    /// The interval to put back when the hold ends.
    usual_pause: f64,
}

thread_local! {
    /// Tap thread: the hold in progress, if any.
    static HELD: Cell<Option<Held>> = const { Cell::new(None) };
}

/// What an event means to a held pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EventKind {
    /// Motion with a button down.
    Drag,
    /// Motion with every button up.
    Move,
    /// A button or a wheel.
    Pointing,
    /// A key, or a tap notice.
    Other,
}

impl EventKind {
    pub(super) fn of(etype: CGEventType, event: &HookEvent) -> Self {
        match event {
            HookEvent::Mouse(MouseEvent::Moved { .. }) => {
                if matches!(etype, CGEventType::MouseMoved) {
                    Self::Move
                } else {
                    Self::Drag
                }
            }
            HookEvent::Mouse(MouseEvent::Button { .. } | MouseEvent::Scroll { .. }) => {
                Self::Pointing
            }
            HookEvent::Mouse(MouseEvent::CaptureInterrupted) | HookEvent::Key(_) => Self::Other,
        }
    }
}

/// What to do after an event was dropped or passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Nothing,
    /// The hook held the pointer through this motion.
    Hold,
    /// The hold is over: the mouse moves the pointer again.
    Release,
    /// As [`Step::Release`], and the hook is holding for a release that never
    /// came.
    Lost,
}

fn step(holding: bool, kind: EventKind, dropped: bool) -> Step {
    match kind {
        EventKind::Drag if dropped => Step::Hold,
        // macOS says every button is up.
        EventKind::Move if dropped => Step::Lost,
        // The held button's own release is dropped, and still ends the hold.
        // So does anything else the pointer is told: a hold ended early starts
        // again with the next held motion.
        EventKind::Drag | EventKind::Move | EventKind::Pointing if holding => Step::Release,
        _ => Step::Nothing,
    }
}

/// Follow up on `event`, which the hook `cb` has just `dropped` or let through.
pub(super) fn after_dispatch(
    kind: EventKind,
    dropped: bool,
    event: &CGEvent,
    cb: &dyn Fn(HookEvent) -> EventDisposition,
) {
    match step(HELD.get().is_some(), kind, dropped) {
        Step::Nothing => {}
        Step::Hold => hold(event),
        Step::Release => release(),
        Step::Lost => {
            release();
            // The hook's own remedy for a release that went missing. This move
            // stays dropped, and the next one goes through.
            let _ = cb(HookEvent::Mouse(MouseEvent::CaptureInterrupted));
        }
    }
}

/// Keep the pointer where the hold found it, through the motion in `event`.
fn hold(event: &CGEvent) {
    let Some(held) = HELD.get().or_else(begin) else {
        return;
    };
    HELD.set(Some(held));
    let Held { at, .. } = held;
    // The pointer as this motion left it. A paused one has not moved.
    let now = event.location();
    if (now.x - at.x).abs() >= 1.0 || (now.y - at.y).abs() >= 1.0 {
        // macOS can ignore a warp to where it reports the pointer already is,
        // so step aside first. One of the two is never against a screen edge.
        warp(at.x + 1.0, at.y);
        warp(at.x - 1.0, at.y);
    }
    warp(at.x, at.y);
}

/// Start a hold where the pointer is reported, which is where it was before
/// the first held motion.
fn begin() -> Option<Held> {
    let CursorPosition::Logical { x, y } = <super::Backend as HookBackend>::cursor_position()?
    else {
        return None;
    };
    let source = session_source()?;
    let usual_pause = CGEventSource::local_events_suppression_interval(Some(&source));
    CGEventSource::set_local_events_suppression_interval(Some(&source), PAUSE);
    Some(Held {
        at: CGPoint::new(x, y),
        usual_pause,
    })
}

/// End the hold, if there is one, and let the mouse move the pointer again at
/// once. Also for a tap that stops mid-hold.
///
/// A pause lasts as long as the interval said when its warp was made, so one
/// more warp at zero ends it without the wait.
pub(super) fn release() {
    let Some(held) = HELD.take() else {
        return;
    };
    let Some(source) = session_source() else {
        return;
    };
    CGEventSource::set_local_events_suppression_interval(Some(&source), 0.0);
    warp(held.at.x, held.at.y);
    CGEventSource::set_local_events_suppression_interval(Some(&source), held.usual_pause);
}

/// The event source whose suppression interval warps go by.
fn session_source() -> Option<CFRetained<CGEventSource>> {
    CGEventSource::new(CGEventSourceStateID::CombinedSessionState)
}

fn warp(x: f64, y: f64) {
    // Best effort: a refused warp costs a moving pointer, never a stuck one.
    let _ = CGWarpMouseCursorPosition(CGPoint::new(x, y));
}

#[cfg(test)]
mod tests {
    use super::{EventKind, Step, step};

    #[test]
    fn a_dropped_drag_holds_and_the_next_pointing_event_releases() {
        assert_eq!(step(false, EventKind::Drag, true), Step::Hold);
        assert_eq!(step(true, EventKind::Drag, true), Step::Hold);

        // The held button's own release is dropped, and still ends the hold.
        for dropped in [true, false] {
            assert_eq!(step(true, EventKind::Pointing, dropped), Step::Release);
        }
        for motion in [EventKind::Drag, EventKind::Move] {
            assert_eq!(step(true, motion, false), Step::Release);
        }
    }

    #[test]
    fn a_dropped_move_with_every_button_up_is_a_lost_release() {
        for holding in [true, false] {
            assert_eq!(step(holding, EventKind::Move, true), Step::Lost);
        }
    }

    #[test]
    fn a_pointer_nobody_holds_is_left_alone() {
        for motion in [EventKind::Drag, EventKind::Move] {
            assert_eq!(step(false, motion, false), Step::Nothing);
        }
        for dropped in [true, false] {
            assert_eq!(step(false, EventKind::Pointing, dropped), Step::Nothing);
        }
    }

    #[test]
    fn keys_do_not_end_a_hold() {
        for dropped in [true, false] {
            assert_eq!(step(true, EventKind::Other, dropped), Step::Nothing);
        }
    }
}
