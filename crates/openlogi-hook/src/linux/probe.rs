//! Flow's pointer and display queries on Linux, by session kind.
//!
//! An X11 session reads the cursor wherever it is ([`x11`]). A Wayland session
//! has no such thing, so there the probe keeps a strip on every
//! armed display edge and sees the cursor only while it is on one
//! ([`wayland`]). A Wayland compositor that offers no layer shell or
//! xdg-output gets no probe.

mod wayland;
mod x11;

use super::foreground::{SessionKind, detect_session_kind};
use crate::{DesktopPoint, DisplayBounds, ExposedEdge, PointerState, WarpError};

/// The Linux probe for the current session, owned by the probe thread.
pub(crate) enum Probe {
    X11(Box<x11::Probe>),
    Wayland(Box<wayland::Probe>),
}

impl Probe {
    /// Open the probe for the current session. `None` on a Wayland compositor
    /// that cannot host the edge surfaces.
    #[must_use]
    pub(crate) fn connect() -> Option<Self> {
        match detect_session_kind() {
            SessionKind::Wayland => {
                wayland::Probe::connect().map(|probe| Self::Wayland(Box::new(probe)))
            }
            SessionKind::X11 | SessionKind::Unknown => {
                x11::Probe::connect().map(|probe| Self::X11(Box::new(probe)))
            }
        }
    }

    pub(crate) fn state(&mut self) -> Option<PointerState> {
        match self {
            Self::X11(probe) => probe.state(),
            Self::Wayland(probe) => probe.state(),
        }
    }

    pub(crate) fn displays(&mut self) -> Vec<DisplayBounds> {
        match self {
            Self::X11(probe) => probe.displays(),
            Self::Wayland(probe) => probe.displays(),
        }
    }

    /// Keep a sensor on each of these edges. X11 reads the cursor wherever it
    /// is and has no use for them.
    pub(crate) fn set_armed_edges(&mut self, edges: &[ExposedEdge]) {
        if let Self::Wayland(probe) = self {
            probe.set_armed_edges(edges);
        }
    }

    /// Take the notice that the cursor left every armed edge since the last
    /// call. X11, which reads the cursor wherever it is, never has one.
    pub(crate) fn take_departure(&mut self) -> bool {
        match self {
            Self::X11(_) => false,
            Self::Wayland(probe) => probe.take_departure(),
        }
    }

    /// Whether [`Self::state`] reports the held modifier keys. A Wayland
    /// client hears of the keyboard only over a surface that takes focus,
    /// which the sensors never do.
    pub(crate) fn reads_modifiers(&self) -> bool {
        match self {
            Self::X11(_) => true,
            Self::Wayland(_) => false,
        }
    }

    pub(crate) fn warp(&mut self, to: DesktopPoint) -> Result<(), WarpError> {
        match self {
            Self::X11(probe) => probe.warp(to),
            Self::Wayland(probe) => probe.warp(to),
        }
    }
}
