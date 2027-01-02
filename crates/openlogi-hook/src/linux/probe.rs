//! The session decides which backend sees the cursor.

use std::sync::Arc;

use super::foreground::{SessionKind, detect_session_kind};
use crate::PointerProbe;

mod wayland;
mod x11;

pub(crate) fn connect(wake: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn PointerProbe>> {
    if detect_session_kind() == SessionKind::Wayland {
        // Not X11: XWayland reports the cursor only over X11 windows, and
        // `WarpPointer` there does not move the compositor's cursor.
        return Some(Box::new(wayland::Probe::connect(wake)?));
    }
    Some(Box::new(x11::Probe::connect()?))
}
