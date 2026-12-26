//! Off-tap pointer-window discovery with a coalescing publication.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::thread::{self, Thread};
use std::time::Duration;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use std::time::Instant;

#[cfg(any(target_os = "windows", target_os = "macos"))]
use openlogi_core::app::ForegroundApp;
#[cfg(any(target_os = "windows", target_os = "macos"))]
use openlogi_core::brand;
use openlogi_core::config::MouseProfileTarget;
use openlogi_hook::{PointerContext, PointerTarget};
use tokio::sync::watch;
use tracing::warn;

/// The fastest re-query cadence: every poll on Linux, and the cap on macOS
/// and Windows while mouse input keeps arriving.
const MOTION_INTERVAL: Duration = Duration::from_millis(50);

/// The longest a focused watcher waits to notice its receivers closed. On
/// macOS and Windows this also bounds resting-pointer rechecks: a window
/// opening or closing under it need not report mouse input or move focus.
const IDLE_RECHECK: Duration = Duration::from_secs(1);

/// Whether mouse profiles follow the pointer. While they follow focus the
/// orchestrator ignores every pointer context, so the watcher parks instead.
static FOLLOWING: AtomicBool = AtomicBool::new(true);

/// A ring can open or close via HID++ without an event reaching the tap.
#[cfg(target_os = "macos")]
static RING_CHANGED: AtomicBool = AtomicBool::new(false);

/// The worker to wake on profile or ring changes.
static WATCHER: Mutex<Option<Thread>> = Mutex::new(None);

/// Observe the window or desktop under the pointer. Only context transitions
/// are published; pointer motion within one window does not rebuild mappings.
/// Native queries never run on the input callback, and a slow consumer retains
/// only the latest snapshot rather than an unbounded history of hover changes.
///
/// On macOS and Windows the worker sleeps until the system-wide input hook
/// reports mouse input or the foreground window changes, re-checking a resting
/// pointer once a second and a surface that can vanish unannounced as often as
/// it used to poll; on Linux (where evdev grabs only Logitech mice) it polls
/// over a persistent X11 connection. It parks entirely while
/// [`set_profile_target`] says mouse profiles follow focus.
#[must_use]
pub fn spawn() -> watch::Receiver<PointerContext> {
    let supported = openlogi_hook::pointer_context_supported();
    let (tx, rx) = watch::channel(PointerContext {
        app: None,
        target: if supported {
            PointerTarget::Unavailable
        } else {
            PointerTarget::Unsupported
        },
    });
    if !supported {
        return rx;
    }
    let spawned = thread::Builder::new()
        .name("openlogi-pointer-context".into())
        .spawn(move || run(&tx, &FOLLOWING));
    if let Err(error) = spawned {
        warn!(%error, "could not start pointer context watcher — pointer context remains unidentified");
    }
    rx
}

/// Follow `mouse_profile_target`: with [`MouseProfileTarget::Focused`] the
/// watcher stops querying, and switching back to
/// [`MouseProfileTarget::Pointer`] resumes it with an immediate query. The
/// orchestrator calls this when it is built and on every config reload; until
/// then, the watcher follows the pointer.
pub fn set_profile_target(target: MouseProfileTarget) {
    let following = target == MouseProfileTarget::Pointer;
    // Only a resume has a parked watcher to wake.
    if FOLLOWING.swap(following, Ordering::AcqRel) == following || !following {
        return;
    }
    wake_watcher();
}

/// The overlay can be on a non-normal window layer, which the native lookup
/// deliberately reports as unavailable. Refresh across its presentation change.
#[cfg(target_os = "macos")]
pub(crate) fn ring_changed() {
    RING_CHANGED.store(true, Ordering::Release);
    wake_watcher();
}

fn wake_watcher() {
    if let Some(watcher) = WATCHER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
    {
        watcher.unpark();
    }
}

fn run(tx: &watch::Sender<PointerContext>, following: &AtomicBool) {
    // Registered under the lock `set_profile_target` takes before unparking,
    // so a resume that lands first is still seen by the check below.
    *WATCHER.lock().unwrap_or_else(PoisonError::into_inner) = Some(thread::current());
    #[cfg(target_os = "windows")]
    let mut idle_wait = IDLE_RECHECK;
    #[cfg(target_os = "macos")]
    let mut state = PointerWatchState::Idle;
    while !tx.is_closed() {
        if !following.load(Ordering::Acquire) {
            // Receiver closure does not unpark this thread. Bound the wait so
            // shutdown is still observed without querying in focused mode.
            thread::park_timeout(IDLE_RECHECK);
            continue;
        }
        #[cfg(target_os = "macos")]
        let (current, visible) = PointerContext::watch_sample();
        #[cfg(not(target_os = "macos"))]
        let current = openlogi_hook::pointer_context();
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        let surface = Surface::of(&current);
        let changed = tx.send_if_modified(|previous| {
            if *previous == current {
                return false;
            }
            *previous = current;
            true
        });
        #[cfg(target_os = "macos")]
        {
            let ring_changed = RING_CHANGED.swap(false, Ordering::AcqRel);
            state = state.advance(
                surface,
                visible,
                ring_changed,
                changed,
                &LiveClock(Instant::now()),
            );
        }
        #[cfg(not(target_os = "macos"))]
        let _ = changed;
        #[cfg(target_os = "windows")]
        {
            idle_wait = wait_for_activity(idle_wait, surface, PointerContext::wait_for_activity);
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        thread::sleep(MOTION_INTERVAL);
    }
}

/// What a query found under the pointer, as far as how soon to look again goes.
#[cfg(any(target_os = "windows", target_os = "macos"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Surface {
    /// A window that stays put until mouse input or a focus change says
    /// otherwise.
    Settled,
    /// Something that can vanish with neither: the Actions Ring's window,
    /// which a HID++ press or its own timeout closes, or a surface no lookup
    /// could identify.
    Fleeting,
    /// No cursor to read: another desktop has the input. Nothing under the
    /// pointer changes until the user is back.
    #[cfg(target_os = "windows")]
    Away,
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
impl Surface {
    fn of(context: &PointerContext) -> Self {
        if context.target == PointerTarget::Unavailable {
            #[cfg(target_os = "windows")]
            if !PointerContext::cursor_is_readable() {
                return Self::Away;
            }
            Self::Fleeting
        } else if context.app.as_ref().is_some_and(is_overlay) {
            Self::Fleeting
        } else {
            Self::Settled
        }
    }
}

/// Whether `app` is the Actions Ring helper. Its ring window takes clicks, so
/// the pointer over it resolves to that process rather than to
/// [`PointerTarget::Unavailable`].
#[cfg(target_os = "windows")]
fn is_overlay(app: &ForegroundApp) -> bool {
    app.display_name
        .eq_ignore_ascii_case(brand::Helper::Overlay.executable())
}

/// Whether `app` is the Actions Ring helper bundle (production or dev).
#[cfg(target_os = "macos")]
fn is_overlay(app: &ForegroundApp) -> bool {
    let overlay_id = brand::Helper::Overlay.bundle_id();
    app.id.eq_ignore_ascii_case(overlay_id)
        || app.id.eq_ignore_ascii_case(&brand::dev_id(overlay_id))
}

/// After a query that found `surface`, park until mouse input, a foreground
/// change, or `idle_wait`, then hold re-queries at least [`MOTION_INTERVAL`]
/// apart. Returns how long the next wait may idle.
#[cfg(target_os = "windows")]
fn wait_for_activity(
    idle_wait: Duration,
    surface: Surface,
    wait: impl FnOnce(Duration) -> bool,
) -> Duration {
    let started = Instant::now();
    let timeout = match surface {
        // The user comes back with mouse input; the recheck bounds a return
        // made with the keyboard alone.
        #[cfg(target_os = "windows")]
        Surface::Away => IDLE_RECHECK,
        // Poll as before while the surface can vanish unannounced, or while no
        // hook reports mouse input at all.
        Surface::Fleeting => MOTION_INTERVAL,
        Surface::Settled if !PointerContext::motion_is_tracked() => MOTION_INTERVAL,
        Surface::Settled => idle_wait,
    };
    let woke = wait(timeout);
    if let Some(rest) = MOTION_INTERVAL.checked_sub(started.elapsed()) {
        thread::sleep(rest);
    }
    // The hook reports input before the OS applies it, so the query a burst's
    // last event triggers can still see the old window: look once more after
    // activity stops.
    if woke { MOTION_INTERVAL } else { IDLE_RECHECK }
}

/// Keep hit testing across asynchronous presentation and dismissal.
#[cfg(target_os = "macos")]
const SETTLE_CHECKS: u8 = 5;

#[cfg(target_os = "macos")]
enum PointerWatchState<P> {
    Settling(u8),
    WatchingWindow(P),
    RecentInput,
    Retry,
    Idle,
}

#[cfg(target_os = "macos")]
trait WatchClock {
    fn tracked(&self) -> bool;
    fn wait(&self, timeout: Duration) -> bool;
    fn elapsed(&self) -> Duration;
    fn sleep(&self, duration: Duration);
}

#[cfg(target_os = "macos")]
struct LiveClock(Instant);

#[cfg(target_os = "macos")]
impl WatchClock for LiveClock {
    fn tracked(&self) -> bool {
        PointerContext::motion_is_tracked()
    }

    fn wait(&self, timeout: Duration) -> bool {
        PointerContext::wait_for_activity(timeout)
    }

    fn elapsed(&self) -> Duration {
        self.0.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        thread::sleep(duration);
    }
}

#[cfg(target_os = "macos")]
impl<P: Fn() -> bool> PointerWatchState<P> {
    /// Select one wait for this hit and retain only its continuation. Input
    /// arrives before the OS applies it, so always follow it with a fast retry.
    fn advance(
        self,
        surface: Surface,
        probe: Option<P>,
        ring_changed: bool,
        changed: bool,
        clock: &impl WatchClock,
    ) -> Self {
        let has_probe = probe.is_some();
        let phase = match self {
            _ if ring_changed || (changed && has_probe) => Self::Settling(SETTLE_CHECKS - 1),
            Self::Settling(left) if left > 0 => Self::Settling(left - 1),
            Self::RecentInput => Self::Retry,
            _ => match probe {
                Some(check) => Self::WatchingWindow(check),
                None if surface == Surface::Fleeting => Self::Retry,
                None => Self::Idle,
            },
        };
        let woke = match &phase {
            Self::WatchingWindow(check) if clock.tracked() => wait_for_dismissal(clock, check),
            Self::Idle if clock.tracked() => clock.wait(IDLE_RECHECK),
            _ => clock.wait(MOTION_INTERVAL),
        };
        if let Some(rest) = MOTION_INTERVAL.checked_sub(clock.elapsed()) {
            clock.sleep(rest);
        }
        match phase {
            _ if woke && has_probe => Self::Settling(SETTLE_CHECKS),
            Self::Settling(left) if left > 0 => phase,
            _ if woke => Self::RecentInput,
            _ => phase,
        }
    }
}

/// Between full hits probe only for dismissal. A silent move, occlusion or
/// ID reuse still gets a full query by the deadline. An early unpark also exits.
#[cfg(target_os = "macos")]
fn wait_for_dismissal(clock: &impl WatchClock, visible: impl Fn() -> bool) -> bool {
    loop {
        let before = clock.elapsed();
        let remaining = IDLE_RECHECK.saturating_sub(before);
        if remaining <= MOTION_INTERVAL {
            return clock.wait(remaining);
        }
        if clock.wait(MOTION_INTERVAL) {
            return true;
        }
        let now = clock.elapsed();
        if now >= IDLE_RECHECK || now.saturating_sub(before) < MOTION_INTERVAL || !visible() {
            return false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "macos")]
    #[derive(Default)]
    struct FakeClock {
        ticks: std::cell::Cell<u32>,
        input: Option<u32>,
        early: bool,
    }

    #[cfg(target_os = "macos")]
    impl WatchClock for FakeClock {
        fn tracked(&self) -> bool {
            true
        }

        fn wait(&self, timeout: Duration) -> bool {
            assert_eq!(timeout, MOTION_INTERVAL);
            if !self.early {
                self.ticks.set(self.ticks.get() + 1);
            }
            Some(self.ticks.get()) == self.input
        }

        fn elapsed(&self) -> Duration {
            MOTION_INTERVAL * self.ticks.get()
        }

        fn sleep(&self, duration: Duration) {
            assert_eq!(duration, Duration::ZERO);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn only_a_confirmed_surface_can_settle_after_a_ring_change() {
        use PointerWatchState as State;
        let mut state = State::Idle;
        let probe = || true;
        for tick in 0..SETTLE_CHECKS {
            state = state.advance(
                Surface::Fleeting,
                Some(probe),
                tick == 0,
                false,
                &FakeClock::default(),
            );
            assert!(matches!(state, State::Settling(_)));
        }
        state = state.advance(
            Surface::Fleeting,
            Some(probe),
            false,
            false,
            &FakeClock::default(),
        );
        assert!(matches!(state, State::WatchingWindow(_)));
        state = state.advance(Surface::Fleeting, None, false, false, &FakeClock::default());
        assert!(matches!(state, State::Retry));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn dismissal_and_input_interrupt_the_idle_wait() {
        for (disappears, input, expected) in [(2, None, 2), (0, Some(3), 3), (0, None, 20)] {
            let clock = FakeClock {
                input,
                ..FakeClock::default()
            };
            let woke = wait_for_dismissal(&clock, || clock.ticks.get() != disappears);
            assert_eq!(woke, input.is_some());
            assert_eq!(clock.ticks.get(), expected);
        }
        let early = FakeClock {
            early: true,
            ..FakeClock::default()
        };
        assert!(!wait_for_dismissal(&early, || panic!("unnecessary probe")));
    }

    #[test]
    fn focused_watcher_exits_after_the_last_receiver_drops() {
        let (tx, rx) = watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let worker = thread::spawn(move || {
            // Keep this worker's mode independent of orchestrator tests that
            // publish configuration changes through the process-global mode.
            run(&tx, &AtomicBool::new(false));
            done_tx.send(()).unwrap();
        });
        assert_eq!(
            done_rx.recv_timeout(Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout),
            "the focused worker stays alive while a receiver owns its output"
        );
        drop(rx);
        let stopped = done_rx.recv_timeout(Duration::from_secs(2));
        // Release even the broken worker before reporting the regression.
        worker.thread().unpark();
        worker.join().unwrap();
        stopped.expect("a focused worker must notice that its last receiver closed");
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn the_ring_window_counts_as_the_overlay_helper() {
        let app = |path: &str, stem: &str| ForegroundApp {
            id: path.to_owned(),
            display_name: stem.to_owned(),
        };
        assert!(is_overlay(&app(
            r"c:\users\me\appdata\local\programs\openlogi\openlogi-overlay.exe",
            "openlogi-overlay",
        )));
        assert!(!is_overlay(&app(
            r"c:\users\me\appdata\local\programs\openlogi\openlogi.exe",
            "OpenLogi",
        )));
    }
}
