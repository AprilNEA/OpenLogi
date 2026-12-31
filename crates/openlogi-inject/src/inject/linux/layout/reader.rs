//! Bounds how long a chord waits for the session's keyboard layout.
//!
//! The display server and the session bus answer within milliseconds, but a
//! hung one never does, and the caller is the worker that also handles button
//! releases. So a thread of its own asks them.

use std::io;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::time::Duration;

use super::{LayoutKey, LayoutLookup};

const TIMEOUT: Duration = Duration::from_millis(250);

struct Request {
    ch: char,
    reply: SyncSender<Option<LayoutKey>>,
}

pub(super) struct LayoutReader {
    requests: SyncSender<Request>,
}

impl LayoutReader {
    pub(super) fn spawn(lookup: impl LayoutLookup + Send + 'static) -> io::Result<Self> {
        // One waiting request at most: while a lookup hangs, further chords do
        // without a layout at once.
        let (requests, pending) = sync_channel::<Request>(1);
        std::thread::Builder::new()
            .name("openlogi-layout".into())
            .spawn(move || {
                for Request { ch, reply } in pending {
                    // A caller that gave up waiting has dropped its end.
                    let _ = reply.try_send(lookup.layout_key(ch));
                }
            })?;
        Ok(Self { requests })
    }
}

impl LayoutLookup for LayoutReader {
    fn layout_key(&self, ch: char) -> Option<LayoutKey> {
        let (reply, answer) = sync_channel(1);
        let answer = self
            .requests
            .try_send(Request { ch, reply })
            .ok()
            .and_then(|()| answer.recv_timeout(TIMEOUT).ok());
        if answer.is_none() {
            tracing::warn!("the desktop did not report its keyboard layout in time");
        }
        answer.flatten()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, channel};
    use std::time::Instant;

    use evdev::KeyCode;

    use super::{LayoutKey, LayoutLookup, LayoutReader, TIMEOUT};

    /// Answers once the test lets it.
    struct Gated(Receiver<()>);

    impl LayoutLookup for Gated {
        fn layout_key(&self, _: char) -> Option<LayoutKey> {
            self.0.recv().ok().map(|()| LayoutKey {
                code: KeyCode::KEY_Y,
                modifiers: Vec::new(),
            })
        }
    }

    #[test]
    fn a_hung_desktop_does_not_hold_up_a_chord() {
        let (gate, gated) = channel();
        let reader = LayoutReader::spawn(Gated(gated)).expect("the thread must start");
        let start = Instant::now();
        // The first is being looked up, the second waits, the rest are refused.
        for _ in 0..20 {
            assert_eq!(reader.layout_key('z'), None);
        }
        assert!(start.elapsed() < TIMEOUT * 4, "{:?}", start.elapsed());

        // Both late answers have no taker; the next chord gets its own.
        for _ in 0..3 {
            gate.send(()).expect("the reader must be alive");
        }
        let deadline = Instant::now() + TIMEOUT * 8;
        while reader.layout_key('z').is_none() {
            assert!(Instant::now() < deadline, "the reader must recover");
            let _ = gate.send(());
        }
    }
}
