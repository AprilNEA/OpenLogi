//! A clipboard for tests.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, mpsc};
use std::time::Duration;

use openlogi_clipboard::{ClipboardError, ClipboardFiles, ClipboardText};
use tempfile::TempDir;
use tokio::sync::oneshot;

use super::{Clipboard, ClipboardSync};

/// An in-memory clipboard. A first read advances the counter to exercise
/// conservative handling of changes that need not be a user copy.
pub(in crate::flow::runtime) struct FakeClipboard {
    state: Mutex<State>,
    pause: Mutex<Option<Pause>>,
    /// Where its sync puts files from peers.
    received: TempDir,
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

#[derive(Clone, PartialEq)]
enum Content {
    Text(ClipboardText),
    Files(Vec<PathBuf>),
}

struct State {
    content: Content,
    rendered: bool,
    changes: u32,
    writes: usize,
    busy: bool,
    broken: bool,
    refusals: usize,
}

impl State {
    fn render(&mut self) {
        if !self.rendered {
            self.rendered = true;
            self.changes += 1;
        }
    }
}

impl FakeClipboard {
    pub(in crate::flow::runtime) fn holding(content: ClipboardText) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(State {
                content: Content::Text(content),
                rendered: false,
                changes: 1,
                writes: 0,
                busy: false,
                broken: false,
                refusals: 0,
            }),
            pause: Mutex::default(),
            received: TempDir::new().unwrap(),
        })
    }

    pub(in crate::flow::runtime) fn sync(self: &Arc<Self>) -> ClipboardSync {
        ClipboardSync::new(Arc::clone(self) as _, self.received())
    }

    pub(super) fn received(&self) -> &Path {
        self.received.path()
    }

    pub(in crate::flow::runtime) fn holding_text(text: &str) -> Arc<Self> {
        Self::holding(ClipboardText::Text(text.to_owned()))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    pub(in crate::flow::runtime) fn copy(&self, content: ClipboardText) {
        self.set(Content::Text(content));
    }

    pub(in crate::flow::runtime) fn copy_files(&self, paths: &[PathBuf]) {
        self.set(Content::Files(paths.to_vec()));
    }

    fn set(&self, content: Content) {
        let mut state = self.state();
        state.content = content;
        state.rendered = false;
        state.changes += 1;
    }

    pub(in crate::flow::runtime) fn writes(&self) -> usize {
        self.state().writes
    }

    pub(in crate::flow::runtime) async fn wait_for(&self, text: &str) {
        let expected = Content::Text(ClipboardText::Text(text.to_owned()));
        self.wait_until(|state| state.content == expected).await;
    }

    /// Until it holds files that came after `writes` replacements.
    pub(in crate::flow::runtime) async fn wait_for_files(&self, writes: usize) -> Vec<PathBuf> {
        self.wait_until(|state| state.writes > writes).await;
        match &self.state().content {
            Content::Files(paths) => paths.clone(),
            Content::Text(text) => panic!("expected files, got {text:?}"),
        }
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

    /// Replacements fail for good.
    pub(super) fn break_writes(&self) {
        self.state().broken = true;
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

impl FakeClipboard {
    fn replace(
        &self,
        content: Content,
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
        if state.broken {
            state.refusals += 1;
            return Err(ClipboardError::Os {
                operation: "write",
                source: io::Error::other("broken"),
            });
        }
        if state.changes != unchanged_since {
            return Ok(None);
        }
        state.render();
        if state.content != content {
            if !still_wanted() {
                return Ok(None);
            }
            state.content = content;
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
}

impl Clipboard for FakeClipboard {
    fn read_text(&self, max_bytes: usize) -> Result<ClipboardText, ClipboardError> {
        let mut state = self.state();
        state.render();
        Ok(match &state.content {
            Content::Text(ClipboardText::Text(text)) if text.len() > max_bytes => {
                ClipboardText::TooLarge
            }
            Content::Text(text) => text.clone(),
            Content::Files(_) => ClipboardText::Absent,
        })
    }

    /// Finding out that there are none renders nothing.
    fn read_files(&self) -> Result<ClipboardFiles, ClipboardError> {
        let mut state = self.state();
        let Content::Files(paths) = &state.content else {
            return Ok(ClipboardFiles::Absent);
        };
        let paths = paths.clone();
        state.render();
        Ok(ClipboardFiles::Files(paths))
    }

    fn replace_text(
        &self,
        text: &str,
        unchanged_since: u32,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<Option<u32>, ClipboardError> {
        let content = Content::Text(ClipboardText::Text(text.to_owned()));
        self.replace(content, unchanged_since, still_wanted)
    }

    fn replace_files(
        &self,
        paths: &[PathBuf],
        unchanged_since: u32,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<Option<u32>, ClipboardError> {
        self.replace(
            Content::Files(paths.to_vec()),
            unchanged_since,
            still_wanted,
        )
    }

    fn change_count(&self) -> u32 {
        self.state().changes
    }
}
