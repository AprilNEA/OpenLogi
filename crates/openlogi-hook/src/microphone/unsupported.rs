//! The platforms that cannot tell which application records.

use crate::PointerTarget;

pub(super) fn recording_applications() -> Option<Vec<String>> {
    None
}

pub(super) fn foreground_window_of(_executable: &str) -> Option<PointerTarget> {
    None
}

pub(super) fn focus_window(_window: PointerTarget) -> bool {
    false
}

pub(super) fn top_window_of(_executable: &str) -> Option<PointerTarget> {
    None
}
