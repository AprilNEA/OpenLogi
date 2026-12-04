//! Off-tap pointer-window discovery with a coalescing publication.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::{
    thread::{self, Thread},
    time::{Duration, Instant},
};

#[cfg(target_os = "windows")]
use openlogi_core::app::ForegroundApp;
#[cfg(target_os = "windows")]
use openlogi_core::brand;
use openlogi_core::config::MouseProfileTarget;
#[cfg(any(not(target_os = "windows"), test))]
use openlogi_hook::CursorPosition;
use openlogi_hook::{PointerContext, PointerTarget};
use tokio::sync::watch;
use tracing::warn;

/// How often the watcher samples the cursor position off Windows.
const SAMPLE_INTERVAL: Duration = Duration::from_millis(50);

/// The fastest re-query cadence on Windows while mouse input keeps arriving.
#[cfg(target_os = "windows")]
const MOTION_INTERVAL: Duration = SAMPLE_INTERVAL;

/// The longest a focused watcher waits to notice its receivers closed. On
/// Windows this also bounds resting-pointer rechecks: a window opening or
/// closing under it need not report mouse input or move focus.
const IDLE_RECHECK: Duration = Duration::from_secs(1);

/// Longest a still cursor goes without a window lookup. A window can open,
/// close, or come to the front under a cursor that never moves, and no cursor
/// sample shows that; this bounds how long the published context can lag it.
/// Dispatch re-reads the target at every press, so a lagging context skips a
/// pointer-selected press rather than sending it to the wrong window.
#[cfg(any(not(target_os = "windows"), test))]
const STILL_CURSOR_REFRESH: Duration = Duration::from_millis(500);

#[cfg(target_os = "linux")]
#[cfg(test)]
const SESSION_OPEN_BACKOFF_INITIAL: Duration = Duration::from_millis(1);

#[cfg(target_os = "linux")]
#[cfg(not(test))]
const SESSION_OPEN_BACKOFF_INITIAL: Duration = Duration::from_millis(500);

#[cfg(target_os = "linux")]
const SESSION_OPEN_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Whether mouse profiles follow the pointer. While they follow focus the
/// orchestrator ignores every pointer context, so the watcher parks instead.
static FOLLOWING: AtomicBool = AtomicBool::new(true);

/// The watcher thread, unparked when [`FOLLOWING`] turns back on.
static WATCHER: Mutex<Option<Thread>> = Mutex::new(None);

/// Decides which cursor samples pay for a window lookup.
///
/// A sample is a cheap position read; a lookup is the window-server and
/// application-metadata round trip behind [`openlogi_hook::pointer_context`].
/// Only a moved cursor, an unreadable one, or a still one whose last lookup is
/// [`STILL_CURSOR_REFRESH`] old needs a lookup, so an idle pointer costs one
/// position read per sample instead of a lookup.
#[cfg(any(not(target_os = "windows"), test))]
#[derive(Debug, Default)]
struct LookupSchedule {
    /// The cursor and time of the last admitted lookup.
    last: Option<(CursorPosition, Instant)>,
}

#[cfg(any(not(target_os = "windows"), test))]
impl LookupSchedule {
    /// Whether the sample `cursor`, taken at `now`, needs a lookup. An admitted
    /// sample becomes the reference later samples are compared against.
    fn admit(&mut self, cursor: Option<CursorPosition>, now: Instant) -> bool {
        let Some(cursor) = cursor else {
            // Without a position there is no evidence the pointer stayed put.
            self.last = None;
            return true;
        };
        let due = self.last.is_none_or(|(previous, at)| {
            previous != cursor || now.saturating_duration_since(at) >= STILL_CURSOR_REFRESH
        });
        if due {
            self.last = Some((cursor, now));
        }
        due
    }
}

#[cfg(not(target_os = "windows"))]
trait PointerPollBackend {
    fn cursor_position(&mut self) -> Option<CursorPosition>;
    fn pointer_context(&mut self) -> PointerContext;
    #[cfg(target_os = "linux")]
    fn session_alive(&self) -> bool;
}

#[cfg(target_os = "linux")]
trait X11SharedSession {
    fn cursor_position(&mut self) -> Option<CursorPosition>;
    fn pointer_context(&mut self) -> PointerContext;
    fn session_alive(&self) -> bool;
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "xvfb and regression tests read the idle budget")
    )]
    fn budget(&self) -> openlogi_hook::PointerPollBudget;
}

#[cfg(target_os = "linux")]
struct HookSessionBackend<S>(S);

#[cfg(target_os = "linux")]
impl<S: X11SharedSession> PointerPollBackend for HookSessionBackend<S> {
    fn cursor_position(&mut self) -> Option<CursorPosition> {
        self.0.cursor_position()
    }

    fn pointer_context(&mut self) -> PointerContext {
        self.0.pointer_context()
    }

    fn session_alive(&self) -> bool {
        self.0.session_alive()
    }
}

#[cfg(target_os = "linux")]
impl X11SharedSession for openlogi_hook::PointerPollSession {
    fn cursor_position(&mut self) -> Option<CursorPosition> {
        openlogi_hook::PointerPollSession::cursor_position(self)
    }

    fn pointer_context(&mut self) -> PointerContext {
        openlogi_hook::PointerPollSession::pointer_context(self).unwrap_or(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        })
    }

    fn session_alive(&self) -> bool {
        openlogi_hook::PointerPollSession::session_alive(self)
    }

    fn budget(&self) -> openlogi_hook::PointerPollBudget {
        openlogi_hook::PointerPollSession::budget(self)
    }
}

#[cfg(target_os = "linux")]
impl<S: X11SharedSession> HookSessionBackend<S> {
    #[cfg(test)]
    fn session_budget(&self) -> openlogi_hook::PointerPollBudget {
        self.0.budget()
    }
}

#[cfg(all(not(target_os = "linux"), not(target_os = "windows")))]
struct EphemeralBackend;

#[cfg(all(not(target_os = "linux"), not(target_os = "windows")))]
impl PointerPollBackend for EphemeralBackend {
    fn cursor_position(&mut self) -> Option<CursorPosition> {
        openlogi_hook::cursor_position()
    }

    fn pointer_context(&mut self) -> PointerContext {
        openlogi_hook::pointer_context()
    }
}

#[cfg(not(target_os = "windows"))]
fn poll_tick(
    schedule: &mut LookupSchedule,
    backend: &mut dyn PointerPollBackend,
    tx: &watch::Sender<PointerContext>,
    now: Instant,
) {
    let cursor = backend.cursor_position();
    if schedule.admit(cursor, now) {
        let current = backend.pointer_context();
        publish_if_changed(tx, current);
    }
}

/// Returns `false` when the receiver closed; `true` when the session broke and
/// the caller should open a new one.
#[cfg(target_os = "linux")]
fn run_poll_loop(
    tx: &watch::Sender<PointerContext>,
    backend: &mut dyn PointerPollBackend,
    following: &AtomicBool,
) -> bool {
    let mut schedule = LookupSchedule::default();
    loop {
        if tx.is_closed() {
            return false;
        }
        if !backend.session_alive() {
            return true;
        }
        if !following.load(Ordering::Acquire) {
            thread::park_timeout(IDLE_RECHECK);
            continue;
        }
        poll_tick(&mut schedule, backend, tx, Instant::now());
        thread::sleep(SAMPLE_INTERVAL);
    }
}

#[cfg(target_os = "linux")]
fn await_pointer_session(
    tx: &watch::Sender<PointerContext>,
    open_session: &mut impl FnMut() -> Option<Box<dyn PointerPollBackend>>,
) -> Option<Box<dyn PointerPollBackend>> {
    let mut open_backoff = SESSION_OPEN_BACKOFF_INITIAL;
    loop {
        if tx.is_closed() {
            return None;
        }
        if let Some(backend) = open_session() {
            return Some(backend);
        }
        warn!("could not open X11 pointer poll session — retrying");
        thread::sleep(open_backoff);
        open_backoff = open_backoff.saturating_mul(2).min(SESSION_OPEN_BACKOFF_MAX);
    }
}

#[cfg(target_os = "linux")]
fn run_linux_pointer_watcher(
    tx: &watch::Sender<PointerContext>,
    following: &AtomicBool,
    mut open_session: impl FnMut() -> Option<Box<dyn PointerPollBackend>>,
) {
    while !tx.is_closed() {
        if !following.load(Ordering::Acquire) {
            thread::park_timeout(IDLE_RECHECK);
            continue;
        }
        let Some(mut backend) = await_pointer_session(tx, &mut open_session) else {
            return;
        };
        if !run_poll_loop(tx, backend.as_mut(), following) {
            return;
        }
        warn!("X11 pointer poll session lost — reopening");
    }
}

/// Observe the window or desktop under the pointer. Only context transitions
/// are published; pointer motion within one window does not rebuild mappings.
/// Native queries never run on the input callback, and a slow consumer retains
/// only the latest snapshot rather than an unbounded history of hover changes.
///
/// On Windows the worker sleeps until the input hook reports mouse input or the
/// foreground window changes, re-checking a resting pointer once a second and
/// a surface that can vanish unannounced as often as it used to poll;
/// elsewhere it samples the cursor and skips full window lookups while the
/// pointer stays still. It parks entirely while [`set_profile_target`] says
/// mouse profiles follow focus.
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
    {
        let mut idle_wait = IDLE_RECHECK;
        while !tx.is_closed() {
            if !following.load(Ordering::Acquire) {
                thread::park_timeout(IDLE_RECHECK);
                continue;
            }
            let current = openlogi_hook::pointer_context();
            let surface = Surface::of(&current);
            publish_if_changed(tx, current);
            idle_wait = wait_for_activity(idle_wait, surface);
        }
    }

    #[cfg(target_os = "linux")]
    run_linux_pointer_watcher(tx, following, || {
        openlogi_hook::pointer_poll_session()
            .map(|session| Box::new(HookSessionBackend(session)) as Box<dyn PointerPollBackend>)
    });

    #[cfg(all(not(target_os = "linux"), not(target_os = "windows")))]
    {
        let mut backend = EphemeralBackend;
        let mut schedule = LookupSchedule::default();
        while !tx.is_closed() {
            if !following.load(Ordering::Acquire) {
                thread::park_timeout(IDLE_RECHECK);
                continue;
            }
            poll_tick(&mut schedule, &mut backend, tx, Instant::now());
            thread::sleep(SAMPLE_INTERVAL);
        }
    }
}

fn publish_if_changed(tx: &watch::Sender<PointerContext>, current: PointerContext) {
    tx.send_if_modified(|previous| {
        if *previous == current {
            return false;
        }
        *previous = current;
        true
    });
}

/// Windows: what a query found under the pointer, as far as how soon to look
/// again goes.
#[cfg(target_os = "windows")]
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
    Away,
}

#[cfg(target_os = "windows")]
impl Surface {
    fn of(context: &PointerContext) -> Self {
        if context.target == PointerTarget::Unavailable {
            if PointerContext::cursor_is_readable() {
                Self::Fleeting
            } else {
                Self::Away
            }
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

/// Windows: after a query that found `surface`, park until mouse input, a
/// foreground change, or `idle_wait`, then hold re-queries at least
/// [`MOTION_INTERVAL`] apart. Returns how long the next wait may idle.
#[cfg(target_os = "windows")]
fn wait_for_activity(idle_wait: Duration, surface: Surface) -> Duration {
    let started = Instant::now();
    let timeout = match surface {
        // The user comes back with mouse input; the recheck bounds a return
        // made with the keyboard alone.
        Surface::Away => IDLE_RECHECK,
        // Poll as before while the surface can vanish unannounced, or while no
        // hook reports mouse input at all.
        Surface::Fleeting => MOTION_INTERVAL,
        Surface::Settled if !PointerContext::motion_is_tracked() => MOTION_INTERVAL,
        Surface::Settled => idle_wait,
    };
    let woke = PointerContext::wait_for_activity(timeout);
    if let Some(rest) = MOTION_INTERVAL.checked_sub(started.elapsed()) {
        thread::sleep(rest);
    }
    // The hook reports input before Windows applies it, so the query a burst's
    // last event triggers can still see the old window: look once more after
    // activity stops.
    if woke { MOTION_INTERVAL } else { IDLE_RECHECK }
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "linux")]
    use std::{
        cell::Cell,
        rc::Rc,
        sync::atomic::{AtomicUsize, Ordering},
    };
    use std::{
        sync::atomic::AtomicBool,
        thread,
        time::{Duration, Instant},
    };

    use tokio::sync::watch;

    use openlogi_hook::CursorPosition;

    #[cfg(target_os = "linux")]
    use super::{
        HookSessionBackend, PointerPollBackend, X11SharedSession, await_pointer_session, poll_tick,
        run_linux_pointer_watcher, run_poll_loop,
    };
    use super::{LookupSchedule, PointerContext, PointerTarget, STILL_CURSOR_REFRESH, run};
    #[cfg(target_os = "linux")]
    use openlogi_hook::{IsolatedX11Display, PointerPollBudget, PointerPollBudgetCells};

    const HERE: CursorPosition = CursorPosition { x: 10.0, y: 20.0 };
    const THERE: CursorPosition = CursorPosition { x: 11.0, y: 20.0 };

    #[cfg(target_os = "linux")]
    const DESKTOP: PointerContext = PointerContext {
        app: None,
        target: PointerTarget::Desktop,
    };

    #[cfg(target_os = "linux")]
    #[derive(Debug)]
    struct TestSharedSession {
        budget: Rc<PointerPollBudgetCells>,
        position: CursorPosition,
        alive: Cell<bool>,
        samples: Cell<u32>,
        samples_until_disconnect: Option<u32>,
        receiver_until: Option<(u32, watch::Receiver<PointerContext>)>,
        /// Models the pre-fix bug: reopening an X11 connection on every sample.
        reconnect_each_sample: bool,
    }

    #[cfg(target_os = "linux")]
    impl TestSharedSession {
        fn shared_connection() -> Self {
            Self::opened_into(Rc::new(PointerPollBudgetCells::default()))
        }

        fn opened_into(budget: Rc<PointerPollBudgetCells>) -> Self {
            budget.record_connection_open();
            Self {
                budget,
                position: HERE,
                alive: Cell::new(true),
                samples: Cell::new(0),
                samples_until_disconnect: None,
                receiver_until: None,
                reconnect_each_sample: false,
            }
        }

        fn dying_after(samples: u32) -> Self {
            let mut session = Self::shared_connection();
            session.samples_until_disconnect = Some(samples);
            session
        }
    }

    #[cfg(target_os = "linux")]
    impl X11SharedSession for TestSharedSession {
        fn cursor_position(&mut self) -> Option<CursorPosition> {
            if let Some(limit) = self.samples_until_disconnect {
                let next = self.samples.get().saturating_add(1);
                self.samples.set(next);
                if next > limit {
                    self.alive.set(false);
                    return None;
                }
            }
            if !self.alive.get() {
                return None;
            }
            self.budget.record_cursor_sample();
            if self.reconnect_each_sample {
                self.budget.record_connection_open();
            }
            let samples = self.budget.snapshot().cursor_samples;
            if self
                .receiver_until
                .as_ref()
                .is_some_and(|(limit, _)| samples >= *limit)
            {
                self.receiver_until = None;
            }
            Some(self.position)
        }

        fn pointer_context(&mut self) -> PointerContext {
            self.budget.record_context_lookup();
            DESKTOP
        }

        fn session_alive(&self) -> bool {
            self.alive.get()
        }

        fn budget(&self) -> PointerPollBudget {
            self.budget.snapshot()
        }
    }

    #[cfg(target_os = "linux")]
    struct LivePointerSessionBackend {
        session: openlogi_hook::PointerPollSession,
        budget: Rc<Cell<PointerPollBudget>>,
    }

    #[cfg(target_os = "linux")]
    impl LivePointerSessionBackend {
        fn open() -> Option<Self> {
            let session = openlogi_hook::pointer_poll_session()?;
            Some(Self {
                budget: Rc::new(Cell::new(session.budget())),
                session,
            })
        }

        fn snapshot_budget(&self) -> PointerPollBudget {
            self.budget.get()
        }
    }

    #[cfg(target_os = "linux")]
    impl PointerPollBackend for LivePointerSessionBackend {
        fn cursor_position(&mut self) -> Option<CursorPosition> {
            let position = self.session.cursor_position();
            self.budget.set(self.session.budget());
            position
        }

        fn pointer_context(&mut self) -> PointerContext {
            let context = self.session.pointer_context().unwrap_or(PointerContext {
                app: None,
                target: PointerTarget::Unavailable,
            });
            self.budget.set(self.session.budget());
            context
        }

        fn session_alive(&self) -> bool {
            self.session.session_alive()
        }
    }

    #[cfg(target_os = "linux")]
    fn xvfb_available() -> bool {
        std::process::Command::new("sh")
            .args(["-c", "command -v Xvfb"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    #[cfg(target_os = "linux")]
    fn assert_idle_desktop_budget(budget: PointerPollBudget, samples: u32) {
        assert_eq!(
            budget.connection_opens, 1,
            "idle desktop should reuse one X11 connection for sampling"
        );
        assert_eq!(budget.cursor_samples, samples);
        assert_eq!(budget.context_lookups, 1);
    }

    #[cfg(target_os = "linux")]
    fn run_idle_ticks(
        backend: &mut dyn PointerPollBackend,
        tx: &tokio::sync::watch::Sender<PointerContext>,
        ticks: u32,
    ) {
        let mut schedule = LookupSchedule::default();
        let start = Instant::now();
        for step in 0..ticks {
            poll_tick(
                &mut schedule,
                backend,
                tx,
                start + Duration::from_millis(u64::from(step) * 50),
            );
        }
    }

    #[test]
    fn first_sample_is_looked_up() {
        let mut schedule = LookupSchedule::default();
        assert!(schedule.admit(Some(HERE), Instant::now()));
    }

    #[test]
    fn still_cursor_skips_lookups_until_the_refresh_bound() {
        let start = Instant::now();
        let mut schedule = LookupSchedule::default();
        assert!(schedule.admit(Some(HERE), start));
        assert!(!schedule.admit(Some(HERE), start + Duration::from_millis(50)));
        assert!(!schedule.admit(
            Some(HERE),
            start + STILL_CURSOR_REFRESH.saturating_sub(Duration::from_millis(1))
        ));
        assert!(schedule.admit(Some(HERE), start + STILL_CURSOR_REFRESH));
        // The refresh restarts the bound from that lookup.
        assert!(!schedule.admit(
            Some(HERE),
            start + STILL_CURSOR_REFRESH + Duration::from_millis(50)
        ));
    }

    #[test]
    fn moved_cursor_is_looked_up_at_once() {
        let start = Instant::now();
        let mut schedule = LookupSchedule::default();
        assert!(schedule.admit(Some(HERE), start));
        assert!(schedule.admit(Some(THERE), start + Duration::from_millis(50)));
        assert!(!schedule.admit(Some(THERE), start + Duration::from_millis(100)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_desktop_lookup_budget() {
        // Fewer samples than STILL_CURSOR_REFRESH spans, so one lookup suffices.
        const SAMPLES: u32 = 4;
        let (tx, rx) = watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let budget = Rc::new(PointerPollBudgetCells::default());
        let mut receiver = Some(rx);
        run_linux_pointer_watcher(&tx, &AtomicBool::new(true), || {
            let mut session = TestSharedSession::opened_into(Rc::clone(&budget));
            session.receiver_until = receiver.take().map(|rx| (SAMPLES, rx));
            Some(Box::new(HookSessionBackend(session)) as Box<dyn PointerPollBackend>)
        });
        assert_idle_desktop_budget(budget.snapshot(), SAMPLES);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[should_panic = "idle desktop should reuse one X11 connection for sampling"]
    fn idle_desktop_per_sample_reconnect_fails_budget_proof() {
        const SAMPLES: u32 = 4;
        let budget = Rc::new(PointerPollBudgetCells::default());
        let (tx, rx) = watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let mut receiver = Some(rx);
        run_linux_pointer_watcher(&tx, &AtomicBool::new(true), || {
            let mut session = TestSharedSession::opened_into(Rc::clone(&budget));
            session.reconnect_each_sample = true;
            session.receiver_until = receiver.take().map(|rx| (SAMPLES, rx));
            Some(Box::new(HookSessionBackend(session)) as Box<dyn PointerPollBackend>)
        });
        assert_idle_desktop_budget(budget.snapshot(), SAMPLES);
    }

    #[cfg(target_os = "linux")]
    struct WatchedLiveSessionBackend {
        inner: LivePointerSessionBackend,
        budget: Rc<Cell<PointerPollBudget>>,
        receiver_until: Option<(u32, watch::Receiver<PointerContext>)>,
    }

    #[cfg(target_os = "linux")]
    impl PointerPollBackend for WatchedLiveSessionBackend {
        fn cursor_position(&mut self) -> Option<CursorPosition> {
            let position = self.inner.cursor_position();
            self.budget.set(self.inner.snapshot_budget());
            let samples = self.budget.get().cursor_samples;
            if self
                .receiver_until
                .as_ref()
                .is_some_and(|(limit, _)| samples >= *limit)
            {
                self.receiver_until = None;
            }
            position
        }

        fn pointer_context(&mut self) -> PointerContext {
            let context = self.inner.pointer_context();
            self.budget.set(self.inner.snapshot_budget());
            context
        }

        fn session_alive(&self) -> bool {
            self.inner.session_alive()
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_desktop_lookup_budget_production_session() {
        const SAMPLES: u32 = 4;
        if !xvfb_available() {
            return;
        }
        let _display = IsolatedX11Display::start();
        let (tx, rx) = watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let mut receiver = Some(rx);
        let budget = Rc::new(Cell::new(PointerPollBudget {
            connection_opens: 0,
            cursor_samples: 0,
            context_lookups: 0,
        }));
        run_linux_pointer_watcher(&tx, &AtomicBool::new(true), || {
            let inner = LivePointerSessionBackend::open()?;
            budget.set(inner.snapshot_budget());
            Some(Box::new(WatchedLiveSessionBackend {
                inner,
                budget: Rc::clone(&budget),
                receiver_until: receiver.take().map(|rx| (SAMPLES, rx)),
            }) as Box<dyn PointerPollBackend>)
        });
        assert_idle_desktop_budget(budget.get(), SAMPLES);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pointer_session_open_failure_recovers() {
        let (tx, rx) = tokio::sync::watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let attempts = AtomicUsize::new(0);
        let mut backend = await_pointer_session(&tx, &mut || {
            if attempts.fetch_add(1, Ordering::Relaxed) == 0 {
                None
            } else {
                Some(
                    Box::new(HookSessionBackend(TestSharedSession::shared_connection()))
                        as Box<dyn PointerPollBackend>,
                )
            }
        })
        .expect("watcher did not recover from open failure");
        assert_eq!(attempts.load(Ordering::Relaxed), 2);
        let mut schedule = LookupSchedule::default();
        poll_tick(&mut schedule, backend.as_mut(), &tx, Instant::now());
        assert_eq!(rx.borrow().target, PointerTarget::Desktop);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn pointer_session_disconnect_recovers() {
        let (tx, rx) = tokio::sync::watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let sessions = AtomicUsize::new(0);
        let following = AtomicBool::new(true);
        let mut backend = await_pointer_session(&tx, &mut || {
            let n = sessions.fetch_add(1, Ordering::Relaxed);
            Some(Box::new(HookSessionBackend(if n == 0 {
                TestSharedSession::dying_after(1)
            } else {
                TestSharedSession::shared_connection()
            })) as Box<dyn PointerPollBackend>)
        })
        .expect("first session opened");
        assert!(run_poll_loop(&tx, backend.as_mut(), &following));
        let mut backend = await_pointer_session(&tx, &mut || {
            sessions.fetch_add(1, Ordering::Relaxed);
            Some(
                Box::new(HookSessionBackend(TestSharedSession::shared_connection()))
                    as Box<dyn PointerPollBackend>,
            )
        })
        .expect("replacement session opened");
        assert_eq!(sessions.load(Ordering::Relaxed), 2);
        let mut schedule = LookupSchedule::default();
        poll_tick(&mut schedule, backend.as_mut(), &tx, Instant::now());
        assert_eq!(rx.borrow().target, PointerTarget::Desktop);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_desktop_lookup_budget_hooks_session() {
        if !xvfb_available() {
            return;
        }
        let _display = IsolatedX11Display::start();
        let Some(session) = openlogi_hook::pointer_poll_session() else {
            panic!("isolated X11 display should open a pointer poll session");
        };
        let (tx, _) = tokio::sync::watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let mut backend = HookSessionBackend(session);
        run_idle_ticks(&mut backend, &tx, 10);
        assert_idle_desktop_budget(backend.session_budget(), 10);
    }

    #[test]
    fn unreadable_cursor_is_always_looked_up() {
        let start = Instant::now();
        let mut schedule = LookupSchedule::default();
        assert!(schedule.admit(None, start));
        assert!(schedule.admit(None, start + Duration::from_millis(50)));
        // A position read again after a gap is a fresh reference, not a match.
        assert!(schedule.admit(Some(HERE), start + Duration::from_millis(100)));
        assert!(!schedule.admit(Some(HERE), start + Duration::from_millis(150)));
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
        use openlogi_core::app::ForegroundApp;

        let app = |path: &str, stem: &str| ForegroundApp {
            id: path.to_owned(),
            display_name: stem.to_owned(),
        };
        assert!(super::is_overlay(&app(
            r"c:\users\me\appdata\local\programs\openlogi\openlogi-overlay.exe",
            "openlogi-overlay",
        )));
        assert!(!super::is_overlay(&app(
            r"c:\users\me\appdata\local\programs\openlogi\openlogi.exe",
            "OpenLogi",
        )));
    }
}
