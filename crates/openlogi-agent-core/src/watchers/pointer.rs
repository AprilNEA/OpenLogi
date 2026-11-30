//! Off-tap pointer-window discovery with a coalescing publication.

use std::{
    thread,
    time::{Duration, Instant},
};

use openlogi_hook::{CursorPosition, PointerContext, PointerTarget};
use tokio::sync::watch;
use tracing::warn;

/// How often the watcher samples the cursor position.
const SAMPLE_INTERVAL: Duration = Duration::from_millis(50);

/// Longest a still cursor goes without a window lookup. A window can open,
/// close, or come to the front under a cursor that never moves, and no cursor
/// sample shows that; this bounds how long the published context can lag it.
/// Dispatch re-reads the target at every press, so a lagging context skips a
/// pointer-selected press rather than sending it to the wrong window.
const STILL_CURSOR_REFRESH: Duration = Duration::from_millis(500);

#[cfg(test)]
const SESSION_OPEN_BACKOFF_INITIAL: Duration = Duration::from_millis(1);

#[cfg(not(test))]
const SESSION_OPEN_BACKOFF_INITIAL: Duration = Duration::from_millis(500);

const SESSION_OPEN_BACKOFF_MAX: Duration = Duration::from_secs(30);

/// Decides which cursor samples pay for a window lookup.
///
/// A sample is a cheap position read; a lookup is the window-server and
/// application-metadata round trip behind [`openlogi_hook::pointer_context`].
/// Only a moved cursor, an unreadable one, or a still one whose last lookup is
/// [`STILL_CURSOR_REFRESH`] old needs a lookup, so an idle pointer costs one
/// position read per sample instead of a lookup.
#[derive(Debug, Default)]
struct LookupSchedule {
    /// The cursor and time of the last admitted lookup.
    last: Option<(CursorPosition, Instant)>,
}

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

trait PointerPollBackend {
    fn cursor_position(&mut self) -> Option<CursorPosition>;
    fn pointer_context(&mut self) -> PointerContext;
    fn opened_connection_for_cursor_sample(&mut self);
}

#[cfg(target_os = "linux")]
trait X11SharedSession {
    fn opened_connection_for_cursor_sample(&mut self);
    fn cursor_position(&mut self) -> Option<CursorPosition>;
    fn pointer_context(&mut self) -> PointerContext;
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

    fn opened_connection_for_cursor_sample(&mut self) {
        self.0.opened_connection_for_cursor_sample();
    }
}

#[cfg(target_os = "linux")]
impl X11SharedSession for openlogi_hook::PointerPollSession {
    fn opened_connection_for_cursor_sample(&mut self) {
        openlogi_hook::PointerPollSession::charge_cursor_sample_connection(self);
    }

    fn cursor_position(&mut self) -> Option<CursorPosition> {
        openlogi_hook::PointerPollSession::cursor_position(self)
    }

    fn pointer_context(&mut self) -> PointerContext {
        openlogi_hook::PointerPollSession::pointer_context(self).unwrap_or(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        })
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

#[cfg(not(target_os = "linux"))]
struct EphemeralBackend;

#[cfg(not(target_os = "linux"))]
impl PointerPollBackend for EphemeralBackend {
    fn cursor_position(&mut self) -> Option<CursorPosition> {
        openlogi_hook::cursor_position()
    }

    fn pointer_context(&mut self) -> PointerContext {
        openlogi_hook::pointer_context()
    }

    fn opened_connection_for_cursor_sample(&mut self) {}
}

fn poll_tick(
    schedule: &mut LookupSchedule,
    backend: &mut dyn PointerPollBackend,
    tx: &watch::Sender<PointerContext>,
    now: Instant,
) {
    backend.opened_connection_for_cursor_sample();
    let cursor = backend.cursor_position();
    if schedule.admit(cursor, now) {
        let current = backend.pointer_context();
        publish_if_changed(tx, current);
    }
}

fn run_poll_loop(
    tx: &watch::Sender<PointerContext>,
    backend: &mut dyn PointerPollBackend,
    keep_running: impl Fn() -> bool,
) {
    let mut schedule = LookupSchedule::default();
    while keep_running() {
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
    mut open_session: impl FnMut() -> Option<Box<dyn PointerPollBackend>>,
) {
    while !tx.is_closed() {
        let Some(mut backend) = await_pointer_session(tx, &mut open_session) else {
            return;
        };
        run_poll_loop(tx, backend.as_mut(), || !tx.is_closed());
    }
}

/// Observe the window or desktop under the pointer. Only context transitions
/// are published; pointer motion within one window does not rebuild mappings.
/// Native queries never run on the input callback, and a slow consumer retains
/// only the latest snapshot rather than an unbounded history of hover changes.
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
        .spawn(move || run_pointer_watcher(&tx));
    if let Err(error) = spawned {
        warn!(%error, "could not start pointer context watcher — pointer context remains unidentified");
    }
    rx
}

fn run_pointer_watcher(tx: &watch::Sender<PointerContext>) {
    #[cfg(target_os = "linux")]
    run_linux_pointer_watcher(tx, || {
        openlogi_hook::pointer_poll_session()
            .map(|session| Box::new(HookSessionBackend(session)) as Box<dyn PointerPollBackend>)
    });
    #[cfg(not(target_os = "linux"))]
    {
        let mut backend = EphemeralBackend;
        run_poll_loop(tx, &mut backend, || !tx.is_closed());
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

#[cfg(test)]
mod tests {
    use std::{
        sync::atomic::{AtomicUsize, Ordering},
        time::{Duration, Instant},
    };

    use openlogi_hook::CursorPosition;

    #[cfg(target_os = "linux")]
    use super::{HookSessionBackend, X11SharedSession, await_pointer_session};
    use super::{
        LookupSchedule, PointerContext, PointerPollBackend, PointerTarget, STILL_CURSOR_REFRESH,
        poll_tick,
    };
    #[cfg(target_os = "linux")]
    use openlogi_hook::PointerPollBudget;

    const HERE: CursorPosition = CursorPosition { x: 10.0, y: 20.0 };
    const THERE: CursorPosition = CursorPosition { x: 11.0, y: 20.0 };

    const DESKTOP: PointerContext = PointerContext {
        app: None,
        target: PointerTarget::Desktop,
    };

    #[cfg(target_os = "linux")]
    #[derive(Debug)]
    struct TestSharedSession {
        budget: PointerPollBudget,
        open_connection_per_cursor_sample: bool,
        position: CursorPosition,
    }

    #[cfg(target_os = "linux")]
    impl TestSharedSession {
        fn shared_connection() -> Self {
            Self {
                budget: PointerPollBudget {
                    connection_opens: 1,
                    cursor_samples: 0,
                    context_lookups: 0,
                },
                open_connection_per_cursor_sample: false,
                position: HERE,
            }
        }

        fn ephemeral_cursor_samples() -> Self {
            Self {
                budget: PointerPollBudget {
                    connection_opens: 0,
                    cursor_samples: 0,
                    context_lookups: 0,
                },
                open_connection_per_cursor_sample: true,
                position: HERE,
            }
        }
    }

    #[cfg(target_os = "linux")]
    impl X11SharedSession for TestSharedSession {
        fn opened_connection_for_cursor_sample(&mut self) {
            if self.open_connection_per_cursor_sample {
                self.budget.connection_opens = self.budget.connection_opens.saturating_add(1);
            }
        }

        fn cursor_position(&mut self) -> Option<CursorPosition> {
            self.budget.cursor_samples = self.budget.cursor_samples.saturating_add(1);
            Some(self.position)
        }

        fn pointer_context(&mut self) -> PointerContext {
            self.budget.context_lookups = self.budget.context_lookups.saturating_add(1);
            DESKTOP
        }

        fn budget(&self) -> PointerPollBudget {
            self.budget
        }
    }

    #[cfg(target_os = "linux")]
    fn assert_idle_desktop_budget(budget: PointerPollBudget) {
        assert_eq!(
            budget.connection_opens, 1,
            "idle desktop should reuse one X11 connection for sampling"
        );
        assert_eq!(budget.cursor_samples, 10);
        assert_eq!(budget.context_lookups, 1);
    }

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
        let (tx, _rx) = tokio::sync::watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let mut backend = HookSessionBackend(TestSharedSession::shared_connection());
        run_idle_ticks(&mut backend, &tx, 10);
        assert_idle_desktop_budget(backend.session_budget());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn idle_desktop_lookup_budget_rejects_ephemeral_cursor_connections() {
        let (tx, _rx) = tokio::sync::watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let mut backend = HookSessionBackend(TestSharedSession::ephemeral_cursor_samples());
        run_idle_ticks(&mut backend, &tx, 10);
        let budget = backend.session_budget();
        assert_ne!(
            budget.connection_opens, 1,
            "per-sample connections should violate the idle-desktop budget"
        );
        assert_eq!(budget.connection_opens, 10);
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
    #[ignore = "requires Xvfb; starts its own isolated X server, never uses DISPLAY"]
    fn idle_desktop_lookup_budget_hooks_session() {
        let Some(session) = openlogi_hook::pointer_poll_session() else {
            return;
        };
        let (tx, _) = tokio::sync::watch::channel(PointerContext {
            app: None,
            target: PointerTarget::Unavailable,
        });
        let mut backend = HookSessionBackend(session);
        run_idle_ticks(&mut backend, &tx, 10);
        assert_idle_desktop_budget(backend.session_budget());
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
}
