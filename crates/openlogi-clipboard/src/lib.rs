//! Plain text and copied files on the operating system clipboard, for Flow's
//! clipboard sync.
//!
//! | Platform | Implementation |
//! |----------|----------------|
//! | Windows  | `CF_UNICODETEXT` and `CF_HDROP` via `OpenClipboard` / `GetClipboardData` / `SetClipboardData` |
//! | macOS, Linux, others | none yet: [`available`] is `false` and every call fails with [`ClipboardError::Unsupported`] |
//!
//! Calls block — Windows retries briefly while another program holds the
//! clipboard open — so async callers run them on a blocking thread. Nothing
//! here logs, and no `Debug` output or error carries clipboard contents or file
//! names.

use std::fmt;
use std::path::PathBuf;

#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "windows")]
use windows as platform;

#[cfg(not(target_os = "windows"))]
mod unsupported;
#[cfg(not(target_os = "windows"))]
use unsupported as platform;

/// What the clipboard holds as plain text.
#[derive(Clone, PartialEq, Eq)]
pub enum ClipboardText {
    /// No text: the clipboard is empty, holds empty text, or holds other
    /// formats only.
    Absent,
    /// The text, within the byte limit the caller passed.
    Text(String),
    /// Text that must stay on this machine: the program that placed it asked
    /// clipboard tools not to keep it or pass it on, as password managers do.
    /// It was not copied out.
    Private,
    /// Text longer than the byte limit the caller passed; it was not copied
    /// out.
    TooLarge,
}

impl fmt::Debug for ClipboardText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => formatter.write_str("Absent"),
            Self::Text(text) => formatter
                .debug_struct("Text")
                .field("bytes", &text.len())
                .finish_non_exhaustive(),
            Self::Private => formatter.write_str("Private"),
            Self::TooLarge => formatter.write_str("TooLarge"),
        }
    }
}

/// The files and folders the clipboard holds.
#[derive(Clone, PartialEq, Eq)]
pub enum ClipboardFiles {
    /// None: the clipboard is empty or holds other formats only.
    Absent,
    /// Where they are on this machine, in the order they were copied.
    Files(Vec<PathBuf>),
    /// Files that must stay on this machine, as [`ClipboardText::Private`].
    Private,
}

impl fmt::Debug for ClipboardFiles {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Absent => formatter.write_str("Absent"),
            Self::Files(paths) => formatter
                .debug_struct("Files")
                .field("count", &paths.len())
                .finish_non_exhaustive(),
            Self::Private => formatter.write_str("Private"),
        }
    }
}

/// Why the clipboard could not be read or written.
#[derive(Debug, thiserror::Error)]
pub enum ClipboardError {
    /// This platform has no clipboard backend.
    #[error("clipboard access is not supported on this platform")]
    Unsupported,
    /// Another program kept the clipboard open through every retry.
    #[error("the clipboard is held open by another program")]
    Busy,
    /// The operating system refused a clipboard operation.
    #[error("clipboard {operation} failed: {source}")]
    Os {
        /// The step that failed, e.g. `"write"`.
        operation: &'static str,
        /// The OS error reported for it.
        #[source]
        source: std::io::Error,
    },
}

/// Whether this platform has a clipboard backend.
#[must_use]
pub const fn available() -> bool {
    platform::AVAILABLE
}

/// Reads the clipboard's plain text, copying it out only when it is at most
/// `max_bytes` long in UTF-8.
pub fn read_text(max_bytes: usize) -> Result<ClipboardText, ClipboardError> {
    platform::read_text(max_bytes)
}

/// Reads which files and folders were copied. They can be gone by now.
pub fn read_files() -> Result<ClipboardFiles, ClipboardError> {
    platform::read_files()
}

/// A number that differs whenever the clipboard's contents changed in between.
/// Does not block.
///
/// An advance need not be a user copy: Windows also synthesizes clipboard
/// formats. The counter alone cannot identify the cause of an advance.
#[must_use]
pub fn change_count() -> u32 {
    platform::change_count()
}

/// Puts `text` on the clipboard in place of its contents, unless they changed
/// since [`change_count`] answered `unchanged_since`. No other program can copy
/// anything between that check and the replacement. Contents that are this text
/// already stay, with the formats they have.
///
/// Comparing the contents can take as long as their program needs to render
/// them. `still_wanted` is asked after that, right before the replacement.
///
/// Returns the change count sampled while the clipboard is still held open,
/// or `None` when the contents had changed or `text` was no longer wanted.
/// Windows may advance the count again when the clipboard closes. Do not adopt
/// a later count as part of this replacement: another program can copy then.
pub fn replace_text(
    text: &str,
    unchanged_since: u32,
    still_wanted: &dyn Fn() -> bool,
) -> Result<Option<u32>, ClipboardError> {
    platform::replace_text(text, unchanged_since, still_wanted)
}

/// [`replace_text`] for files and folders, given by their absolute paths. The
/// clipboard holds only the paths, so what they name must stay there for as long
/// as it can be pasted.
pub fn replace_files(
    paths: &[PathBuf],
    unchanged_since: u32,
    still_wanted: &dyn Fn() -> bool,
) -> Result<Option<u32>, ClipboardError> {
    platform::replace_files(paths, unchanged_since, still_wanted)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_carries_the_contents() {
        let printed = format!("{:?}", ClipboardText::Text("hunter2".to_owned()));
        assert!(!printed.contains("hunter2"));
        assert!(printed.contains("bytes: 7"));
        let printed = format!("{:?}", ClipboardFiles::Files(vec!["hunter2".into()]));
        assert!(!printed.contains("hunter2"));
        assert!(printed.contains("count: 1"));
    }
}
