//! Blocking, read-only pointer-window queries, independent of foreground caches,
//! plus the cross-platform activity latch that lets a pointer-context watcher
//! sleep between native pointer or foreground-window changes.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::{self, Thread};
use std::time::Duration;

use crate::ForegroundApp;

#[cfg(target_os = "linux")]
use crate::linux::pointer as platform;
#[cfg(target_os = "macos")]
use crate::macos::pointer as platform;
#[cfg(target_os = "windows")]
use crate::windows::pointer as platform;

/// The native hook and watcher share one latch. Tests use their own so a
/// parallel hook shutting down cannot inject activity into a wait assertion.
struct Activity {
    pending: AtomicBool,
    waiter: Mutex<Option<Thread>>,
    tracked: AtomicBool,
}

static ACTIVITY: Activity = Activity::new();

thread_local! {
    /// Whether this thread already owns the waiter slot, so a steady-state wait
    /// never takes the lock the hook callback tries.
    static REGISTERED_WAITER: Cell<bool> = const { Cell::new(false) };
}

/// Record that the window under the pointer may have changed and wake the
/// waiter. Runs on native input callbacks, so it never allocates or blocks:
/// once the latch is set, each further event costs one relaxed load, and only
/// the first event after a wait touches the waiter slot (with `try_lock`).
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn note_activity() {
    ACTIVITY.note();
}

impl Activity {
    const fn new() -> Self {
        Self {
            pending: AtomicBool::new(false),
            waiter: Mutex::new(None),
            tracked: AtomicBool::new(false),
        }
    }

    fn register(&self) {
        *self.waiter.lock().unwrap_or_else(PoisonError::into_inner) = Some(thread::current());
    }

    fn wait(&self, timeout: Duration) -> bool {
        if self.pending.swap(false, Ordering::AcqRel) {
            return true;
        }
        thread::park_timeout(timeout);
        self.pending.swap(false, Ordering::AcqRel)
    }

    #[cfg(any(target_os = "macos", target_os = "windows", test))]
    fn note(&self) {
        if self.pending.load(Ordering::Relaxed) || self.pending.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Ok(waiter) = self.waiter.try_lock()
            && let Some(thread) = waiter.as_ref()
        {
            thread.unpark();
        }
    }
}

/// Marks system-wide mouse input as reaching [`note_activity`] for as long as
/// the installed input hook that holds it lives.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
pub(crate) struct MotionTracking(&'static Activity);

#[cfg(any(target_os = "macos", target_os = "windows", test))]
impl MotionTracking {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    pub(crate) fn start() -> Self {
        Self::on(&ACTIVITY)
    }

    fn on(activity: &'static Activity) -> Self {
        activity.tracked.store(true, Ordering::Release);
        Self(activity)
    }
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
impl Drop for MotionTracking {
    fn drop(&mut self) {
        self.0.tracked.store(false, Ordering::Release);
        // Resume fallback polling even if the pointer is stationary.
        self.0.note();
    }
}

/// Native window identity under the pointer, or an explicit non-window outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PointerTarget {
    /// A window identified by both its owner and native window-server handle.
    Window {
        /// Native process identifier.
        process_id: i32,
        /// CGWindowID, HWND, or X11 client-window XID. Not durable across restarts.
        window_id: u64,
    },
    /// Positively identified desktop background or desktop icons.
    Desktop,
    /// A query failed, or the pointer is over an unidentifiable surface.
    Unavailable,
    /// This session cannot expose native pointer-window identity (e.g. Wayland).
    Unsupported,
}

/// Application identity and native window captured by one pointer lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PointerContext {
    /// Uses exactly the same profile ID namespace as the foreground app lookup.
    /// Absent for desktop, unsupported sessions, and unavailable lookups.
    pub app: Option<ForegroundApp>,
    /// Native target. Missing application metadata never becomes `Desktop`.
    pub target: PointerTarget,
}

impl PointerContext {
    #[cfg(target_os = "macos")]
    /// Read the context and, only for a positively hit but unclassifiable
    /// surface, a cheap visibility check for that exact window. Run both
    /// off the input tap. A positive check cannot replace a real hit test.
    #[must_use]
    pub fn watch_sample() -> (Self, Option<impl Fn() -> bool>) {
        let Some((context, id)) = platform::sample() else {
            return (
                Self {
                    app: None,
                    target: PointerTarget::Unavailable,
                },
                None,
            );
        };
        let visible = (context.target == PointerTarget::Unavailable)
            .then_some(move || platform::still_on_screen(id));
        (context, visible)
    }

    /// Park the calling thread until the window under the pointer may have
    /// changed — the input hook saw the pointer move or a button change, or the
    /// foreground window changed — or until `timeout` elapses. Returns whether
    /// activity ended the wait; activity since the previous wait returns at
    /// once.
    ///
    /// An external [`Thread::unpark`] (for example, a profile-mode change) or
    /// a spurious wake also ends the wait, returning false without activity.
    /// The caller can then recheck its lifecycle and configuration.
    ///
    /// Lets a [`pointer_context`] watcher sleep while the pointer rests instead
    /// of polling. The input hook runs before the OS applies the input, so a
    /// query right after a wake can still see the previous window; re-check
    /// once shortly after activity stops. Mouse input is seen only while a
    /// system-wide [`Hook`](crate::Hook) runs ([`Self::motion_is_tracked`]).
    /// Meant for one waiting thread: a second waiter takes the wake-ups over
    /// and leaves the first to its timeout.
    pub fn wait_for_activity(timeout: Duration) -> bool {
        REGISTERED_WAITER.with(|registered| {
            if !registered.replace(true) {
                ACTIVITY.register();
            }
        });
        ACTIVITY.wait(timeout)
    }

    /// Whether system-wide mouse input currently reaches
    /// [`Self::wait_for_activity`]: true while a macOS `CGEventTap` or Windows
    /// `WH_MOUSE_LL` [`Hook`](crate::Hook) runs. Without one, a watcher falls
    /// back to polling.
    #[must_use]
    pub fn motion_is_tracked() -> bool {
        ACTIVITY.tracked.load(Ordering::Acquire)
    }
}

/// Query the window currently under the pointer, without activating anything.
///
/// Blocking window-server / accessibility I/O: call only on a background worker,
/// never an input hook or event-tap callback. This does not update foreground
/// caches (including the foreground Safari PID). On macOS the lookup runs on the
/// main queue, so the process must be running its AppKit loop; otherwise every
/// call returns [`PointerTarget::Unavailable`] after a short timeout.
#[must_use]
pub fn pointer_context() -> PointerContext {
    if !pointer_context_supported() {
        return PointerContext {
            app: None,
            target: PointerTarget::Unsupported,
        };
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    if let Some(context) = platform::pointer_context() {
        return context;
    }
    PointerContext {
        app: None,
        target: PointerTarget::Unavailable,
    }
}

/// Whether this session has a pointer-window backend; does not probe permissions
/// or connect to the window server. Unsupported Wayland never falls back to X11.
#[must_use]
pub fn pointer_context_supported() -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    return platform::pointer_context_supported();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    false
}

/// Verify that this exact window, not merely another window of its application,
/// is focused now. Returns false on any lookup failure or non-window target.
///
/// Like [`pointer_context`], this may block and must never run in an input hook.
/// It only observes focus and never changes it.
#[must_use]
pub fn pointer_target_is_focused(target: PointerTarget) -> bool {
    if !matches!(target, PointerTarget::Window { .. }) || !pointer_context_supported() {
        return false;
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    return platform::pointer_target_is_focused(target);
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    false
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn activity_wakes_the_waiter_and_is_consumed_once() {
        static LOCAL: Activity = Activity::new();
        LOCAL.note();
        LOCAL.register();
        assert!(
            LOCAL.wait(Duration::from_secs(5)),
            "activity before the wait returns at once"
        );
        assert!(
            !LOCAL.pending.load(Ordering::Acquire),
            "the wait consumed the activity it returned for"
        );

        let notifier = thread::spawn(|| {
            thread::sleep(Duration::from_millis(50));
            LOCAL.note();
        });
        let started = Instant::now();
        assert!(LOCAL.wait(Duration::from_secs(10)));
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
            !LOCAL.wait(Duration::from_secs(1)),
            "a profile resume does not manufacture native input"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "an external unpark must return control instead of waiting for the deadline"
        );

        assert!(!LOCAL.tracked.load(Ordering::Acquire));
        {
            let _tracking = MotionTracking::on(&LOCAL);
            assert!(LOCAL.tracked.load(Ordering::Acquire));
        }
        assert!(!LOCAL.tracked.load(Ordering::Acquire));
        assert!(LOCAL.wait(Duration::ZERO));
    }
}
