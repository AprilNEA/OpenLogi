//! The activity latch that lets a pointer-context watcher sleep between
//! changes: native input callbacks note activity, one watcher thread waits.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::{self, Thread};
use std::time::Duration;

use crate::PointerContext;

/// Set by the native input callbacks when the window under the pointer may
/// have changed; cleared by [`PointerContext::wait_for_activity`].
static ACTIVITY: AtomicBool = AtomicBool::new(false);

/// The thread parked in [`PointerContext::wait_for_activity`].
static WAITER: Mutex<Option<Thread>> = Mutex::new(None);

/// Whether a running input hook (`WH_MOUSE_LL`, the macOS HID tap) reports
/// mouse input to [`note_activity`].
static MOTION_TRACKED: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Whether this thread already owns [`WAITER`], so a steady-state wait
    /// never takes the lock the hook callback tries.
    static REGISTERED_WAITER: Cell<bool> = const { Cell::new(false) };
}

/// Record that the window under the pointer may have changed and wake the
/// waiter. Runs on native input callbacks, so it never allocates or blocks:
/// once the latch is set, each further event costs one relaxed load, and only
/// the first event after a wait touches the waiter slot (with `try_lock`).
pub(crate) fn note_activity() {
    if ACTIVITY.load(Ordering::Relaxed) || ACTIVITY.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Ok(waiter) = WAITER.try_lock()
        && let Some(thread) = waiter.as_ref()
    {
        thread.unpark();
    }
}

/// Marks mouse input as reaching [`note_activity`] for as long as the
/// installed input hook that holds it lives.
pub(crate) struct MotionTracking(());

impl MotionTracking {
    pub(crate) fn start() -> Self {
        MOTION_TRACKED.store(true, Ordering::Relaxed);
        Self(())
    }
}

impl Drop for MotionTracking {
    fn drop(&mut self) {
        MOTION_TRACKED.store(false, Ordering::Relaxed);
    }
}

impl PointerContext {
    /// **Windows and macOS only.** Park the calling thread until the window under the
    /// pointer may have changed — the input hook saw the pointer move or a
    /// button change, or the foreground window changed — or until `timeout`
    /// elapses. Returns whether activity ended the wait; activity since the
    /// previous wait returns at once.
    ///
    /// An external [`Thread::unpark`] (for example, a profile-mode change) or
    /// a spurious wake also ends the wait, returning false without activity.
    /// The caller can then recheck its lifecycle and configuration.
    ///
    /// Lets a [`pointer_context`](crate::pointer_context) watcher sleep while
    /// the pointer rests instead of polling. The input hook runs before the OS
    /// applies the input, so a query right after a wake can still see the
    /// previous window; re-check once shortly after activity stops. Mouse input
    /// is seen only while a [`Hook`](crate::Hook) runs
    /// ([`Self::motion_is_tracked`]). Meant for one waiting thread: a second
    /// waiter takes the wake-ups over and leaves the first to its timeout.
    pub fn wait_for_activity(timeout: Duration) -> bool {
        REGISTERED_WAITER.with(|registered| {
            if !registered.replace(true) {
                *WAITER.lock().unwrap_or_else(PoisonError::into_inner) = Some(thread::current());
            }
        });
        if ACTIVITY.swap(false, Ordering::AcqRel) {
            return true;
        }
        thread::park_timeout(timeout);
        ACTIVITY.swap(false, Ordering::AcqRel)
    }

    /// **Windows and macOS only.** Whether mouse input currently reaches
    /// [`Self::wait_for_activity`]: true while a [`Hook`](crate::Hook) runs.
    /// Without one only foreground changes wake a waiter, so a watcher has to
    /// poll instead.
    #[must_use]
    pub fn motion_is_tracked() -> bool {
        MOTION_TRACKED.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    /// One test owns the process-global latch, so no parallel test consumes
    /// its activity. A parallel test's live hook can only add activity, which
    /// no assertion here mistakes for a missing wake.
    #[test]
    fn activity_wakes_the_waiter_and_is_consumed_once() {
        note_activity();
        assert!(
            PointerContext::wait_for_activity(Duration::from_secs(5)),
            "activity before the wait returns at once"
        );
        assert!(
            !ACTIVITY.load(Ordering::Acquire),
            "the wait consumed the activity it returned for"
        );

        let notifier = thread::spawn(|| {
            thread::sleep(Duration::from_millis(50));
            note_activity();
        });
        let started = Instant::now();
        assert!(PointerContext::wait_for_activity(Duration::from_secs(10)));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the notifier unparked the waiter instead of the timeout ending it"
        );
        notifier.join().unwrap();

        // A profile resume uses the same unpark token as a wake while the
        // worker is already parked, without setting the native-activity latch.
        thread::current().unpark();
        let started = Instant::now();
        assert!(
            !PointerContext::wait_for_activity(Duration::from_secs(1)),
            "a profile resume does not manufacture native input"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "an external unpark must return control instead of waiting for the deadline"
        );
    }
}
