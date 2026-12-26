//! Deadline-bound calls on a Wayland connection, shared by the frontmost and
//! Flow probes. Both talk to the compositor from a thread of their own, and
//! must give up rather than hang when it stops answering.
//!
//! Everything here waits with `poll(2)` through the `libc` crate (already a
//! Linux dependency), accounts for the remaining time from an `Instant` and
//! retries on `EINTR`.

use std::os::unix::io::AsRawFd;
use std::time::Instant;

use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::{Connection, Dispatch, EventQueue};

/// Milliseconds left until `deadline`, clamped to a `poll(2)` timeout. Zero
/// once the deadline has passed.
fn millis_until(deadline: Instant) -> i32 {
    i32::try_from(
        deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(i32::MAX as u128),
    )
    .unwrap_or(i32::MAX)
}

/// Calls `poll(2)` on `fd` (waiting for `POLLIN | POLLERR`) with a deadline.
/// Retries on `EINTR` with the remaining time. Returns `true` if the fd became
/// readable, `false` on timeout or error.
pub(super) fn poll_fd(fd: libc::c_int, deadline: Instant) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN | libc::POLLERR,
        revents: 0,
    };
    loop {
        let timeout_ms = millis_until(deadline);
        if timeout_ms == 0 {
            return false;
        }
        // SAFETY: `pfd` is a live, correctly aligned single `pollfd` we own for
        // the whole call and the length argument matches that one element;
        // `poll` only writes `revents` back into it.
        let r = unsafe { libc::poll(&raw mut pfd, 1, timeout_ms) };
        if r > 0 {
            return true;
        }
        if r == 0 {
            return false;
        }
        // r < 0 — check errno
        // SAFETY: `__errno_location` always returns a valid, aligned pointer to
        // this thread's own errno slot, live for the thread's lifetime, and it
        // is read here on the same thread that made the failing `poll` call.
        let e = unsafe { *libc::__errno_location() };
        if e != libc::EINTR {
            return false;
        }
        // EINTR: retry with remaining deadline
    }
}

/// Sends `wl_display.sync` and spins `flush → poll → read → dispatch_pending`
/// until `replied` holds for the dispatch state or `deadline` is reached. The
/// caller clears whatever `replied` reads first. Returns `true` once the
/// compositor answered, `false` on timeout or connection error.
pub(super) fn roundtrip<D>(
    conn: &Connection,
    queue: &mut EventQueue<D>,
    state: &mut D,
    deadline: Instant,
    replied: impl Fn(&D) -> bool,
) -> bool
where
    D: Dispatch<WlCallback, ()> + 'static,
{
    conn.display().sync(&queue.handle(), ());

    loop {
        if queue.flush().is_err() || queue.dispatch_pending(state).is_err() {
            return false;
        }
        if replied(state) {
            return true;
        }
        if millis_until(deadline) == 0 {
            return false;
        }

        if let Some(guard) = queue.prepare_read() {
            let fd = guard.connection_fd().as_raw_fd();
            if !poll_fd(fd, deadline) || guard.read().is_err() {
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::millis_until;

    #[test]
    fn millis_until_elapsed_deadline_is_zero() {
        // `deadline` is captured before the call; by the time `millis_until`
        // reads `Instant::now()` the deadline is at or before now, so
        // `saturating_duration_since` returns `Duration::ZERO` → 0 ms.
        let deadline = Instant::now();
        assert_eq!(millis_until(deadline), 0);
    }

    #[test]
    fn millis_until_future_deadline_is_positive() {
        let future = Instant::now() + Duration::from_secs(10);
        let ms = millis_until(future);
        assert!(ms > 0 && ms <= 10_000);
    }
}
