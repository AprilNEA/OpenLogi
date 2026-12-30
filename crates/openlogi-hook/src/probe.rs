//! All queries share the platform's native desktop coordinate space, in which
//! the displays tile without overlap: global display points on macOS,
//! root-window pixels on X11, and the virtual-screen coordinates that Win32
//! reports to this process on Windows.
//!
//! On Windows this space differs from [`CursorPosition`](crate::CursorPosition),
//! which divides by each monitor's DPI scale to match GPUI. Two displays with
//! different scale factors can overlap after that division, so edge geometry
//! cannot use it.

use thiserror::Error;

use crate::KeyModifiers;

#[cfg(target_os = "linux")]
use crate::linux::probe as platform;
#[cfg(target_os = "macos")]
use crate::macos::probe as platform;
#[cfg(target_os = "windows")]
use crate::windows::probe as platform;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopPoint {
    pub x: f64,
    /// Increasing downward.
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DisplayBounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl DisplayBounds {
    /// The left and top edges are inside; the right and bottom edges belong to the
    /// next display.
    #[must_use]
    pub fn contains(&self, point: DesktopPoint) -> bool {
        point.x >= self.x
            && point.x < self.x + self.width
            && point.y >= self.y
            && point.y < self.y + self.height
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerState {
    pub position: DesktopPoint,
    pub modifiers: KeyModifiers,
}

#[derive(Debug, Error)]
pub enum WarpError {
    /// No display contains the target, so the window system would clamp the
    /// cursor somewhere else.
    #[error("no display contains the warp target")]
    OutsideDisplays,
    #[error("the window system rejected the cursor warp")]
    Rejected(#[source] std::io::Error),
}

/// A call can wait for a window-server round trip. Call it from a dedicated
/// thread, never from a [`Hook`](crate::Hook) callback or an async task.
pub struct PointerProbe {
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    inner: platform::Probe,
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    never: std::convert::Infallible,
}

impl PointerProbe {
    /// `None` when this session cannot report or move the cursor: a native
    /// Wayland session, an X11 session whose display is unreachable, or a
    /// platform without a backend.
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

    /// `None` when the window system does not answer.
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

    /// Empty when the window system does not answer.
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

    /// # Errors
    ///
    /// [`WarpError::OutsideDisplays`] when no active display contains `to`, and
    /// [`WarpError::Rejected`] when the window system refuses the move.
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
