//! Pointer and display-geometry queries for Flow's pointer thread.
//!
//! [`PointerProbe`] reads the cursor, the held modifier keys and the display
//! bounds, and moves the cursor. All of them share the platform's native
//! desktop coordinate space, in which the displays tile without overlap:
//! global display points on macOS, root-window pixels on X11, and the
//! virtual-screen coordinates that Win32 reports to this process on Windows.
//!
//! On Windows this space differs from [`CursorPosition`](crate::CursorPosition),
//! which divides by each monitor's DPI scale to match GPUI. Two displays with
//! different scale factors can overlap after that division, so edge geometry
//! cannot use it.
//!
//! A Wayland session has no cursor position to read: a client sees the pointer
//! only over surfaces it owns. There the probe keeps a strip on
//! every armed display edge ([`PointerProbe::set_armed_edges`]), reports the
//! cursor while it is on one of them and nothing elsewhere, and tells when the
//! cursor leaves them ([`PointerProbe::take_departure`]).

use thiserror::Error;

use crate::KeyModifiers;

#[cfg(target_os = "linux")]
use crate::linux::probe as platform;
#[cfg(target_os = "macos")]
use crate::macos::probe as platform;
#[cfg(target_os = "windows")]
use crate::windows::probe as platform;

/// A point in the native desktop coordinate space (see the module docs).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopPoint {
    /// Horizontal coordinate, increasing rightward.
    pub x: f64,
    /// Vertical coordinate, increasing downward.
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

impl DisplayBounds {
    /// Whether `point` lies on this display. The left and top edges are
    /// inside; the right and bottom edges belong to the next display.
    #[must_use]
    pub fn contains(&self, point: DesktopPoint) -> bool {
        point.x >= self.x
            && point.x < self.x + self.width
            && point.y >= self.y
            && point.y < self.y + self.height
    }
}

/// A side of a display in the native desktop coordinate space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeSide {
    /// The minimum-x side.
    Left,
    /// The maximum-x side.
    Right,
    /// The minimum-y side.
    Top,
    /// The maximum-y side.
    Bottom,
}

/// The stretch of a display side that leads off this computer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ExposedEdge {
    /// Side this edge belongs to.
    pub side: EdgeSide,
    /// Fixed coordinate: x for left and right, y for top and bottom.
    pub coordinate: f64,
    /// Inclusive lower coordinate along the edge.
    pub start: f64,
    /// Exclusive upper coordinate along the edge.
    pub end: f64,
}

/// The cursor position and the held modifier keys, read together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerState {
    /// Where the cursor is.
    pub position: DesktopPoint,
    /// Which modifier keys are held.
    pub modifiers: KeyModifiers,
}

/// Why [`PointerProbe::warp`] did not move the cursor.
#[derive(Debug, Error)]
pub enum WarpError {
    /// No display contains the target, so the window system would clamp the
    /// cursor somewhere else.
    #[error("no display contains the warp target")]
    OutsideDisplays,
    /// The window system rejected the request.
    #[error("the window system rejected the cursor warp")]
    Rejected(#[source] std::io::Error),
    /// The session has no way to move the cursor at all. On Wayland only the
    /// compositor places the pointer.
    #[error("this session cannot move the cursor")]
    Immovable,
}

/// Blocking pointer and display queries, owned by one thread.
///
/// A call can wait for a window-server round trip. Call it from a dedicated
/// thread, never from a [`Hook`](crate::Hook) callback or an async task.
pub struct PointerProbe {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    inner: platform::Probe,
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    never: std::convert::Infallible,
}

impl PointerProbe {
    /// Open the probe for the current desktop session.
    ///
    /// `None` when this session cannot report the cursor: a Wayland compositor
    /// without the protocols the edge surfaces need, an X11 session whose
    /// display is unreachable, or a platform without a backend.
    #[must_use]
    pub fn connect() -> Option<Self> {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            platform::Probe::connect().map(|inner| Self { inner })
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            None
        }
    }

    /// Read the cursor position and the held modifiers. `None` when the window
    /// system does not answer, and on Wayland whenever the cursor is on no
    /// armed edge.
    pub fn state(&mut self) -> Option<PointerState> {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            self.inner.state()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            match self.never {}
        }
    }

    /// Read the bounds of every active display. Empty when the window system
    /// does not answer.
    pub fn displays(&mut self) -> Vec<DisplayBounds> {
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            self.inner.displays()
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            match self.never {}
        }
    }

    /// Keep the cursor observable on these exposed display edges.
    ///
    /// Sessions that read the cursor wherever it is ignore this. A Wayland
    /// probe sees the cursor only over the strips it keeps on each
    /// edge, so an edge left out here is invisible to it.
    pub fn set_armed_edges(&mut self, edges: &[ExposedEdge]) {
        #[cfg(target_os = "linux")]
        self.inner.set_armed_edges(edges);
        #[cfg(not(target_os = "linux"))]
        let _ = edges;
    }

    /// Take the notice that the cursor left every armed edge since the last
    /// call. Always `false` where the cursor is read wherever it is.
    pub fn take_departure(&mut self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.inner.take_departure()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Whether [`Self::state`] reports the held modifier keys. A Wayland
    /// probe cannot read them.
    #[must_use]
    pub fn reads_modifiers(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.inner.reads_modifiers()
        }
        #[cfg(not(target_os = "linux"))]
        {
            true
        }
    }

    /// Move the cursor to `to`, which must lie on an active display.
    ///
    /// # Errors
    ///
    /// [`WarpError::OutsideDisplays`] when no active display contains `to`,
    /// [`WarpError::Rejected`] when the window system refuses the move, and
    /// [`WarpError::Immovable`] where the session cannot move the cursor.
    pub fn warp(&mut self, to: DesktopPoint) -> Result<(), WarpError> {
        if !self.displays().iter().any(|display| display.contains(to)) {
            return Err(WarpError::OutsideDisplays);
        }
        #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
        {
            self.inner.warp(to)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            match self.never {}
        }
    }
}

#[cfg(test)]
mod tests;
