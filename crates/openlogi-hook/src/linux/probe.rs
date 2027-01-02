//! The session decides which backend sees the cursor.

use std::sync::Arc;

use tracing::debug;

use super::foreground::{SessionKind, detect_session_kind};
use crate::PointerProbe;

mod gnome;
mod x11;

pub(crate) fn connect(_wake: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn PointerProbe>> {
    if detect_session_kind() == SessionKind::Wayland {
        // Not X11 either: XWayland reports the cursor only over X11 windows, and
        // `WarpPointer` there does not move the compositor's cursor.
        if may_be_gnome() {
            return Some(Box::new(gnome::Probe::default()));
        }
        debug!("Flow has no pointer probe for this Wayland desktop");
        return None;
    }
    Some(Box::new(x11::Probe::connect()?))
}

/// An agent that a service manager started may not know its desktop. The GNOME
/// probe shows no display until the Shell extension answers, so trying it does no
/// harm elsewhere.
fn may_be_gnome() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").map_or(true, |desktops| {
        desktops.is_empty()
            || desktops
                .split(':')
                .any(|desktop| desktop.eq_ignore_ascii_case("GNOME"))
    })
}
