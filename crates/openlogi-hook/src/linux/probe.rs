//! The session decides which backend sees the cursor.

use std::sync::Arc;

use tracing::debug;

use super::foreground::{SessionKind, detect_session_kind};
use crate::PointerProbe;

mod x11;

pub(crate) fn connect(_wake: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn PointerProbe>> {
    if detect_session_kind() == SessionKind::Wayland {
        // Not X11 either: XWayland reports the cursor only over X11 windows, and
        // `WarpPointer` there does not move the compositor's cursor.
        debug!("Flow pointer probe is unavailable on a Wayland session");
        return None;
    }
    Some(Box::new(x11::Probe::connect()?))
}
