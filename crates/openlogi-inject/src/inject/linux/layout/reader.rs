//! Bounds how long a chord waits for the session's keyboard layout.
//!
//! The display server and the session bus answer within milliseconds, but a
//! stalled one does not, and the caller is the worker that also handles button
//! releases. So a thread of its own asks them, and keeps the last answer for the
//! chords that cannot wait for the next one.

use std::collections::HashMap;
use std::io;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use super::{LayoutKey, LayoutLookup, LayoutUnknown, TimedOut};

/// The key for every character a chord can name. Empty in a session without a
/// keymap; a character the layouts lack is missing.
pub(super) type KeyTable = HashMap<char, LayoutKey>;

pub(super) struct LayoutReader {
    /// Each request is the channel to report its end on.
    requests: SyncSender<SyncSender<()>>,
    latest: Arc<Mutex<Option<KeyTable>>>,
    patience: Duration,
}

impl LayoutReader {
    /// `patience` is how long a chord waits for `read`.
    pub(super) fn spawn(
        patience: Duration,
        read: impl Fn() -> Result<KeyTable, TimedOut> + Send + 'static,
    ) -> io::Result<Self> {
        // One waiting request at most: during a stall, further chords take the
        // last answer at once.
        let (requests, pending) = sync_channel::<SyncSender<()>>(1);
        let latest = Arc::new(Mutex::new(None));
        let answer = Arc::clone(&latest);
        std::thread::Builder::new()
            .name("openlogi-layout".into())
            .spawn(move || {
                for done in pending {
                    if let Ok(table) = read() {
                        *answer.lock().unwrap_or_else(PoisonError::into_inner) = Some(table);
                    }
                    // A caller that gave up waiting has dropped its end.
                    let _ = done.try_send(());
                }
            })?;
        Ok(Self {
            requests,
            latest,
            patience,
        })
    }
}

impl LayoutLookup for LayoutReader {
    fn layout_key(&self, ch: char) -> Result<Option<LayoutKey>, LayoutUnknown> {
        let (done, finished) = sync_channel(1);
        let in_time =
            self.requests.try_send(done).is_ok() && finished.recv_timeout(self.patience).is_ok();
        if !in_time {
            tracing::warn!("the desktop did not report its keyboard layout in time");
        }
        self.latest
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|table| table.get(&ch).cloned())
            .ok_or(LayoutUnknown)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    use evdev::KeyCode;

    use super::{KeyTable, LayoutKey, LayoutLookup, LayoutReader, LayoutUnknown, TimedOut};

    /// Longer than any scheduling delay, for an answer that does come.
    const PATIENT: Duration = Duration::from_secs(30);

    fn key(code: KeyCode) -> LayoutKey {
        LayoutKey {
            code,
            modifiers: Vec::new(),
        }
    }

    /// A desktop that answers with what the test sends, and stalls until then.
    fn desktop(patience: Duration) -> (Sender<Result<KeyTable, TimedOut>>, LayoutReader) {
        let (answers, answered): (_, Receiver<Result<KeyTable, TimedOut>>) = channel();
        let read = move || answered.recv().unwrap_or(Err(TimedOut));
        let reader = LayoutReader::spawn(patience, read).expect("the thread must start");
        (answers, reader)
    }

    fn typing_z(code: KeyCode) -> KeyTable {
        KeyTable::from([('z', key(code))])
    }

    #[test]
    fn a_stalled_desktop_leaves_an_unread_layout_unknown() {
        let (_stalled, reader) = desktop(Duration::from_millis(1));
        for _ in 0..5 {
            assert_eq!(reader.layout_key('z'), Err(LayoutUnknown));
        }
    }

    /// Guessing US positions here would turn Undo into Ctrl+W on AZERTY (#2524).
    #[test]
    fn a_stalled_desktop_keeps_the_layout_it_reported_last() {
        let (answers, mut reader) = desktop(PATIENT);
        answers
            .send(Ok(typing_z(KeyCode::KEY_W)))
            .expect("reader alive");
        assert_eq!(reader.layout_key('z'), Ok(Some(key(KeyCode::KEY_W))));
        assert_eq!(
            reader.layout_key_after(Err(TimedOut), &answers),
            Ok(Some(key(KeyCode::KEY_W)))
        );

        reader.patience = Duration::from_millis(1);
        for _ in 0..5 {
            assert_eq!(reader.layout_key('z'), Ok(Some(key(KeyCode::KEY_W))));
        }
    }

    #[test]
    fn a_desktop_that_answers_again_is_heard() {
        let (answers, reader) = desktop(PATIENT);
        assert_eq!(
            reader.layout_key_after(Err(TimedOut), &answers),
            Err(LayoutUnknown)
        );
        for code in [KeyCode::KEY_Y, KeyCode::KEY_W] {
            assert_eq!(
                reader.layout_key_after(Ok(typing_z(code)), &answers),
                Ok(Some(key(code)))
            );
        }
    }

    /// Without a desktop there is no layout to respect.
    #[test]
    fn a_session_without_a_keymap_is_not_unknown() {
        let (answers, reader) = desktop(PATIENT);
        assert_eq!(
            reader.layout_key_after(Ok(KeyTable::new()), &answers),
            Ok(None)
        );
    }

    impl LayoutReader {
        fn layout_key_after(
            &self,
            answer: Result<KeyTable, TimedOut>,
            answers: &Sender<Result<KeyTable, TimedOut>>,
        ) -> Result<Option<LayoutKey>, LayoutUnknown> {
            answers.send(answer).expect("the reader must be alive");
            self.layout_key('z')
        }
    }
}
