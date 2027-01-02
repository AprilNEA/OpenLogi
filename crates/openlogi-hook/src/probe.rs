//! All queries share the platform's native desktop coordinate space, in which
//! the displays tile without overlap: global display points on macOS,
//! root-window pixels on X11, and the virtual-screen coordinates that Win32
//! reports to this process on Windows.
//!
//! On Windows this space differs from [`CursorPosition`](crate::CursorPosition),
//! which divides by each monitor's DPI scale to match GPUI. Two displays with
//! different scale factors can overlap after that division, so edge geometry
//! cannot use it.

use std::cfg_select;
use std::sync::Arc;

use openlogi_core::config::FlowEdge;
use thiserror::Error;

use crate::{EdgeSegment, KeyModifiers};

#[cfg(target_os = "linux")]
use crate::linux::probe as platform;
#[cfg(target_os = "macos")]
use crate::macos::probe as platform;
#[cfg(target_os = "windows")]
use crate::windows::probe as platform;

/// The modifier keys held right now. Only macOS reads them; elsewhere this
/// reports none held.
#[must_use]
pub fn held_modifiers() -> KeyModifiers {
    cfg_select! {
        target_os = "macos" => { platform::held_modifiers() }
        _ => { KeyModifiers::default() }
    }
}

/// A point in the native desktop coordinate space (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopPoint {
    /// Horizontal coordinate, increasing rightward.
    pub x: f64,
    /// Increasing downward.
    pub y: f64,
}

/// One display's bounds in the native desktop coordinate space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayBounds {
    /// Left edge.
    pub x: f64,
    /// Top edge.
    pub y: f64,
    /// Width, extending rightward from `x`.
    pub width: f64,
    /// Height, extending downward from `y`.
    pub height: f64,
}

/// The cursor position and the held modifier keys, read together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerState {
    /// Where the cursor is.
    pub position: DesktopPoint,
    /// `None` in a session that does not let this process read the keyboard.
    pub modifiers: Option<KeyModifiers>,
}

/// What a session can tell about the cursor. Wayland gives no client the cursor
/// position, so a compositor may show the cursor only on the armed edges, or
/// tell only that it left through one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sighting {
    /// Where the cursor is.
    At(PointerState),
    /// The cursor is somewhere off the armed edges.
    OffEdges,
    /// The window system decided that the cursor left through an armed edge.
    /// Each crossing is told once.
    Crossed {
        /// The side it left through.
        side: FlowEdge,
        /// Where it was then.
        state: PointerState,
    },
}

/// Why [`PointerProbe::warp`] did not move the cursor.
#[derive(Debug, Error)]
pub enum WarpError {
    /// No client can move the cursor in this session.
    #[error("this session does not let a program move the cursor")]
    Unsupported,
    /// The window system rejected the request.
    #[error("the window system rejected the cursor warp")]
    Rejected(#[source] std::io::Error),
}

/// How one desktop session sees the cursor reach a display edge, and moves it.
///
/// A call can wait for a window-server round trip. Call it from a dedicated
/// thread, never from a [`Hook`](crate::Hook) callback or an async task.
pub trait PointerProbe {
    /// Empty while the session shows neither its displays nor the cursor, as
    /// when the window system does not answer or the screen is locked.
    fn displays(&mut self) -> Vec<DisplayBounds>;

    /// The edges to watch from now on, instead of the ones given before. They
    /// come from the displays last read, and are given again when those change.
    /// A session that sees the cursor everywhere has no use for them.
    fn arm(&mut self, _edges: &[EdgeSegment]) {}

    /// `None` when the session cannot tell anything about the cursor now.
    fn observe(&mut self) -> Option<Sighting>;

    /// `to` must lie on one of the displays last read. Elsewhere the window
    /// system decides where the cursor ends up.
    ///
    /// # Errors
    ///
    /// [`WarpError::Unsupported`] when this session never moves the cursor, and
    /// [`WarpError::Rejected`] when the window system refuses the move.
    fn warp(&mut self, to: DesktopPoint) -> Result<(), WarpError>;
}

/// Open this session's probe. It calls `wake`, from any thread, when there is
/// something new to observe that no mouse motion announces, or more than the one
/// sighting it just gave.
///
/// `None` when this session cannot see the cursor reach an edge: a Wayland
/// session, an X11 session whose display is unreachable, or a platform without a
/// backend.
#[must_use]
pub fn connect_pointer_probe(wake: Arc<dyn Fn() + Send + Sync>) -> Option<Box<dyn PointerProbe>> {
    cfg_select! {
        target_os = "linux" => { platform::connect(wake) }
        any(target_os = "macos", target_os = "windows") => {
            drop(wake);
            Some(Box::new(platform::Probe))
        }
        _ => {
            drop(wake);
            None
        }
    }
}
