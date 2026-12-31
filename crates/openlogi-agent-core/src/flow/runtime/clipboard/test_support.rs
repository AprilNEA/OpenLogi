//! A clipboard for tests.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use openlogi_clipboard::{ClipboardError, ClipboardText};

use super::Clipboard;

/// An in-memory clipboard. Like a program that renders on demand, each copy
/// counts as another change when it is first read.
pub(in crate::flow::runtime) struct FakeClipboard(Mutex<State>);

struct State {
    content: ClipboardText,
    rendered: bool,
    changes: u32,
    writes: usize,
}

impl FakeClipboard {
    pub(in crate::flow::runtime) fn holding(content: ClipboardText) -> Arc<Self> {
        Arc::new(Self(Mutex::new(State {
            content,
            rendered: false,
            changes: 1,
            writes: 0,
        })))
    }

    pub(in crate::flow::runtime) fn holding_text(text: &str) -> Arc<Self> {
        Self::holding(ClipboardText::Text(text.to_owned()))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// The user copies `content`.
    pub(in crate::flow::runtime) fn copy(&self, content: ClipboardText) {
        let mut state = self.state();
        state.content = content;
        state.rendered = false;
        state.changes += 1;
    }

    fn content(&self) -> ClipboardText {
        self.state().content.clone()
    }

    /// How often Flow replaced its contents.
    pub(in crate::flow::runtime) fn writes(&self) -> usize {
        self.state().writes
    }

    /// Wait until it holds `text`.
    pub(in crate::flow::runtime) async fn wait_for(&self, text: &str) {
        let expected = ClipboardText::Text(text.to_owned());
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.content() != expected {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the text arrives in time");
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
    ) -> Result<Option<u32>, ClipboardError> {
        let mut state = self.state();
        if state.changes != unchanged_since {
            return Ok(None);
        }
        if !state.rendered {
            state.rendered = true;
            state.changes += 1;
        }
        let text = ClipboardText::Text(text.to_owned());
        if state.content != text {
            state.content = text;
            state.changes += 1;
            state.writes += 1;
        }
        Ok(Some(state.changes))
    }

    fn change_count(&self) -> u32 {
        self.state().changes
    }
}
