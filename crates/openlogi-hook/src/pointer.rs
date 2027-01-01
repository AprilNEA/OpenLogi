use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::thread::{self, Thread};
use std::time::{Duration, Instant};

use crate::ForegroundApp;

#[cfg(target_os = "linux")]
use crate::linux::pointer as platform;
#[cfg(target_os = "macos")]
use crate::macos::pointer as platform;
#[cfg(target_os = "windows")]
use crate::windows::pointer as platform;

/// Tests use their own latch so a parallel hook shutting down cannot inject
/// activity into a wait assertion.
struct Activity {
    pending: AtomicBool,
    waiter: Mutex<Option<Thread>>,
    tracked: AtomicBool,
}

static ACTIVITY: Activity = Activity::new();

/// When the hook last saw mouse input, for [`last_mouse_input`].
static LAST_INPUT: LastInput = LastInput::new();

/// The origin [`LastInput`] counts from, so an [`Instant`] fits an atomic.
static CLOCK_START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// The newest input time, in milliseconds after [`CLOCK_START`] plus one. Zero
/// means that no input was seen.
struct LastInput(AtomicU64);

impl LastInput {
    const fn new() -> Self {
        Self(AtomicU64::new(0))
    }

    #[cfg(any(target_os = "macos", target_os = "windows", test))]
    fn note(&self, at: Instant) {
        let elapsed = at.saturating_duration_since(*CLOCK_START).as_millis();
        let stamp = u64::try_from(elapsed).unwrap_or(u64::MAX - 1) + 1;
        self.0.store(stamp, Ordering::Relaxed);
    }

    fn get(&self) -> Option<Instant> {
        let stamp = self.0.load(Ordering::Relaxed);
        Some(*CLOCK_START + Duration::from_millis(stamp.checked_sub(1)?))
    }
}

/// When the system-wide input hook last saw a pointer move, click, drag or
/// scroll from any device, to the millisecond.
///
/// `None` when it has seen none: before the first input, while no hook was ever
/// installed, and always on Linux, where the hook sees only the mice it grabs.
#[must_use]
pub fn last_mouse_input() -> Option<Instant> {
    LAST_INPUT.get()
}

thread_local! {
    /// Lets a steady-state wait skip the lock the hook callback tries.
    static REGISTERED_WAITER: Cell<bool> = const { Cell::new(false) };
}

/// Mouse input that may have changed the window under the pointer.
///
/// Runs on native input callbacks, so it never allocates or blocks: once the
/// latch is set, each further event costs a clock read, one relaxed store and one
/// relaxed load, and only the first event after a wait touches the waiter slot
/// (with `try_lock`).
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn note_activity() {
    note_input(&LAST_INPUT, &ACTIVITY, Instant::now());
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn note_input(last: &LastInput, activity: &Activity, at: Instant) {
    last.note(at);
    activity.note();
}

/// Mouse input that cannot have changed the window under the pointer.
#[cfg(target_os = "windows")]
pub(crate) fn note_wheel() {
    LAST_INPUT.note(Instant::now());
}

/// The foreground window changed, which the keyboard can do too, so this is no
/// mouse input.
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(crate) fn note_foreground_change() {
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

/// The installed input hook holds this for as long as it lives.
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
        process_id: openlogi_core::app::ProcessId,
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
    /// Missing application metadata never becomes `Desktop`.
    pub target: PointerTarget,
}

impl PointerContext {
    #[cfg(target_os = "macos")]
    /// The second value is a cheap visibility check for that exact window, returned
    /// only for a positively hit but unclassifiable surface. Run both off the input
    /// tap. A positive check cannot replace a real hit test.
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

    /// Lets a [`pointer_context`] watcher sleep while the pointer rests instead of
    /// polling. Returns whether activity ended the wait; activity since the
    /// previous wait returns at once.
    ///
    /// An external [`Thread::unpark`] (for example, a profile-mode change) or a
    /// spurious wake also ends the wait, returning false without activity. The
    /// caller can then recheck its lifecycle and configuration.
    ///
    /// The input hook runs before the OS applies the input, so a query right after
    /// a wake can still see the previous window; re-check once shortly after
    /// activity stops. Mouse input is seen only while a system-wide
    /// [`Hook`](crate::Hook) runs ([`Self::motion_is_tracked`]). Meant for one
    /// waiting thread: a second waiter takes the wake-ups over and leaves the first
    /// to its timeout.
    pub fn wait_for_activity(timeout: Duration) -> bool {
        REGISTERED_WAITER.with(|registered| {
            if !registered.replace(true) {
                ACTIVITY.register();
            }
        });
        ACTIVITY.wait(timeout)
    }

    /// True while a macOS `CGEventTap` or Windows `WH_MOUSE_LL`
    /// [`Hook`](crate::Hook) runs. Without one, a watcher falls back to polling.
    #[must_use]
    pub fn motion_is_tracked() -> bool {
        ACTIVITY.tracked.load(Ordering::Acquire)
    }
}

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

/// Does not probe permissions or connect to the window server. Unsupported
/// Wayland never falls back to X11.
#[must_use]
pub fn pointer_context_supported() -> bool {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    return platform::pointer_context_supported();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    false
}

/// Checks this exact window, not merely another window of its application.
/// Returns false on any lookup failure.
///
/// Like [`pointer_context`], this may block and must never run in an input
/// hook. It only observes focus and never changes it.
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
    use super::*;

    #[test]
    fn the_last_input_is_unknown_until_noted_and_then_the_newest() {
        let last = LastInput::new();
        assert_eq!(last.get(), None);

        let first = *CLOCK_START;
        last.note(first);
        assert_eq!(last.get(), Some(first), "input at the origin still counts");

        let second = first + Duration::from_millis(1_500);
        last.note(second);
        assert_eq!(last.get(), Some(second));
    }

    #[test]
    fn only_mouse_input_moves_the_input_time() {
        static LOCAL: Activity = Activity::new();
        let last = LastInput::new();

        LOCAL.note();
        assert!(LOCAL.wait(Duration::ZERO), "a foreground change wakes");
        assert_eq!(last.get(), None, "but it is no mouse input");

        let at = *CLOCK_START + Duration::from_millis(5);
        note_input(&last, &LOCAL, at);
        assert!(LOCAL.wait(Duration::ZERO));
        assert_eq!(last.get(), Some(at));
    }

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
