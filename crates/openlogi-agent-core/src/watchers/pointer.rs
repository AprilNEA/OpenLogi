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

#[cfg(target_os = "linux")]
fn run_pointer_watcher(tx: &watch::Sender<PointerContext>) {
    let Some(session) = openlogi_hook::pointer_poll_session() else {
        warn!("could not open X11 pointer poll session — pointer context remains unidentified");
        return;
    };
    let mut schedule = LookupSchedule::default();
    while !tx.is_closed() {
        let now = Instant::now();
        let cursor = session.cursor_position();
        if schedule.admit(cursor, now) {
            let current = session.pointer_context().unwrap_or(PointerContext {
                app: None,
                target: PointerTarget::Unavailable,
            });
            publish_if_changed(tx, current);
        }
        thread::sleep(SAMPLE_INTERVAL);
    }
}

#[cfg(not(target_os = "linux"))]
fn run_pointer_watcher(tx: &watch::Sender<PointerContext>) {
    let mut schedule = LookupSchedule::default();
    while !tx.is_closed() {
        if schedule.admit(openlogi_hook::cursor_position(), Instant::now()) {
            let current = openlogi_hook::pointer_context();
            publish_if_changed(tx, current);
        }
        thread::sleep(SAMPLE_INTERVAL);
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
    use std::time::{Duration, Instant};

    use openlogi_hook::CursorPosition;

    use super::{LookupSchedule, STILL_CURSOR_REFRESH};

    const HERE: CursorPosition = CursorPosition { x: 10.0, y: 20.0 };
    const THERE: CursorPosition = CursorPosition { x: 11.0, y: 20.0 };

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

    #[test]
    fn idle_desktop_lookup_budget() {
        let start = Instant::now();
        let mut schedule = LookupSchedule::default();
        let mut query_calls = 0_u32;
        let mut lookup_calls = 0_u32;
        for step in 0_u32..10 {
            let now = start + Duration::from_millis(u64::from(step) * 50);
            query_calls += 1;
            if schedule.admit(Some(HERE), now) {
                lookup_calls += 1;
            }
        }
        assert_eq!(query_calls, 10);
        assert_eq!(lookup_calls, 1);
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
