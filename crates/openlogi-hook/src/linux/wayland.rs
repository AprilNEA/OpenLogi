//! Reads and waits on a Wayland connection, for the frontmost listener and Flow's
//! pointer probe. Each owns a connection on a thread of its own and must give up,
//! not hang, when the compositor stops answering.

use std::io::ErrorKind;
use std::os::fd::AsRawFd as _;
use std::time::Instant;

use wayland_client::backend::{ReadEventsGuard, WaylandError};
use wayland_client::protocol::wl_callback::WlCallback;
use wayland_client::{Connection, Dispatch, EventQueue};

use super::{PollResult, poll_source_or_stop};

/// Whether `fd` can be read before `deadline`. A closed one can: the read then
/// reports why.
pub(super) fn poll_fd(fd: libc::c_int, deadline: Instant) -> bool {
    matches!(
        poll_source_or_stop(fd, None, Some(deadline)),
        PollResult::SourceReady | PollResult::SourceClosed
    )
}

/// Takes in what the compositor has sent, without waiting for more. The backend
/// answers `WouldBlock` when that held no event for this client, as when the
/// compositor only confirms that objects were destroyed, so it is no error.
pub(super) fn read_events(guard: ReadEventsGuard) -> Result<(), WaylandError> {
    match guard.read() {
        Err(WaylandError::Io(error)) if error.kind() == ErrorKind::WouldBlock => Ok(()),
        read => read.map(drop),
    }
}

/// Wait until the compositor has handled everything sent so far. `replied` reads
/// what the callback's `Dispatch` sets in `state`, which the caller clears first.
/// `false` when `deadline` passes or the connection fails.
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
        if Instant::now() >= deadline {
            return false;
        }
        // `None` means that events are buffered already, to dispatch first.
        if let Some(guard) = queue.prepare_read() {
            let fd = guard.connection_fd().as_raw_fd();
            if !poll_fd(fd, deadline) || read_events(guard).is_err() {
                return false;
            }
        }
    }
}
