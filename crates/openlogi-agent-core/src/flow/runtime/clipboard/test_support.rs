//! A clipboard for tests.

use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use openlogi_clipboard::{ClipboardError, ClipboardText};
use tokio::sync::oneshot;

use super::Clipboard;

/// An in-memory clipboard. A first read advances the counter to exercise
/// conservative handling of changes that need not be a user copy.
pub(in crate::flow::runtime) struct FakeClipboard {
    state: Mutex<State>,
    pause: Mutex<Option<Pause>>,
}

struct Pause {
    at: PauseAt,
    reached: oneshot::Sender<()>,
    resume: mpsc::Receiver<()>,
}

enum PauseAt {
    BeforeReplacement,
    AfterReplacement,
}

struct State {
    content: ClipboardText,
    rendered: bool,
    changes: u32,
    writes: usize,
    busy: bool,
    refusals: usize,
}

impl FakeClipboard {
    pub(in crate::flow::runtime) fn holding(content: ClipboardText) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                content,
                rendered: false,
                changes: 1,
                writes: 0,
                busy: false,
                refusals: 0,
            }),
            pause: Mutex::default(),
        })
    }

    pub(in crate::flow::runtime) fn holding_text(text: &str) -> Arc<Self> {
        Self::holding(ClipboardText::Text(text.to_owned()))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub(in crate::flow::runtime) fn copy(&self, content: ClipboardText) {
        let mut state = self.state();
        state.content = content;
        state.rendered = false;
        state.changes += 1;
    }

    pub(in crate::flow::runtime) fn writes(&self) -> usize {
        self.state().writes
    }

    pub(in crate::flow::runtime) async fn wait_for(&self, text: &str) {
        let expected = ClipboardText::Text(text.to_owned());
        self.wait_until(|state| state.content == expected).await;
    }

    /// Until what was copied last is read, also just to compare it.
    pub(in crate::flow::runtime) async fn wait_for_read(&self) {
        self.wait_until(|state| state.rendered).await;
    }

    async fn wait_until(&self, done: impl Fn(&State) -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !done(&self.state()) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the clipboard is used in time");
    }

    /// While `busy`, another program holds it open and replacements fail.
    pub(super) fn set_busy(&self, busy: bool) {
        self.state().busy = busy;
    }

    pub(super) async fn wait_for_refusal(&self) {
        self.wait_until(|state| state.refusals > 0).await;
    }

    /// The next replacement waits, as for a program that is slow to render what
    /// it compares with. Returns when it got there, and what lets it go on.
    pub(super) fn pause_replacement(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        self.pause_at(PauseAt::BeforeReplacement)
    }

    /// Pauses after releasing the clipboard, before returning its write receipt.
    pub(super) fn pause_after_replacement(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        self.pause_at(PauseAt::AfterReplacement)
    }

    fn pause_at(&self, at: PauseAt) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (reached, wait) = oneshot::channel();
        let (go_on, resume) = mpsc::channel();
        *self.pause.lock().unwrap() = Some(Pause {
            at,
            reached,
            resume,
        });
        (wait, go_on)
    }
}

impl Clipboard for FakeClipboard {
    fn read_text(&self, max_bytes: usize) -> Result<ClipboardText, ClipboardError> {
        let mut state = self.state();
        if !state.rendered {
            state.rendered = true;
            state.changes += 1;
        }
        Ok(match &state.content {
            ClipboardText::Text(text) if text.len() > max_bytes => ClipboardText::TooLarge,
            content => content.clone(),
        })
    }

    fn replace_text(
        &self,
        text: &str,
        unchanged_since: u32,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<Option<u32>, ClipboardError> {
        let pause = self.pause.lock().unwrap().take();
        let pause = match pause {
            Some(Pause {
                at: PauseAt::BeforeReplacement,
                reached,
                resume,
            }) => {
                reached.send(()).unwrap();
                resume.recv().unwrap();
                None
            }
            pause => pause,
        };
        let mut state = self.state();
        if state.busy {
            state.refusals += 1;
            return Err(ClipboardError::Busy);
        }
        if state.changes != unchanged_since {
            return Ok(None);
        }
        if !state.rendered {
            state.rendered = true;
            state.changes += 1;
        }
        let text = ClipboardText::Text(text.to_owned());
        if state.content != text {
            if !still_wanted() {
                return Ok(None);
            }
            state.content = text;
            state.changes += 1;
            state.writes += 1;
        }
        let after = state.changes;
        drop(state);
        if let Some(Pause {
            reached, resume, ..
        }) = pause
        {
            reached.send(()).unwrap();
            resume.recv().unwrap();
        }
        Ok(Some(after))
    }

    fn change_count(&self) -> u32 {
        self.state().changes
    }
}
