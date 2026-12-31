//! Platforms without a clipboard backend yet: macOS, Linux, and the rest.
//! Flow does not advertise clipboard sync from them, so peers never send them
//! text and they never offer any.

use crate::{ClipboardError, ClipboardText};

pub(crate) const AVAILABLE: bool = false;

pub(crate) fn read_text(_max_bytes: usize) -> Result<ClipboardText, ClipboardError> {
    Err(ClipboardError::Unsupported)
}

pub(crate) const fn change_count() -> u32 {
    0
}

pub(crate) fn replace_text(
    _text: &str,
    _unchanged_since: u32,
    _still_wanted: &dyn Fn() -> bool,
) -> Result<Option<u32>, ClipboardError> {
    Err(ClipboardError::Unsupported)
}
