//! Display bounds and cursor positions share one global desktop coordinate
//! space in which the displays tile without overlap: points on macOS,
//! root-window pixels on X11, and the virtual-screen coordinates that Win32
//! reports to the agent on Windows. Per-monitor DIP scaling does not apply
//! here, because displays with different scale factors would overlap in it.

mod detector;
mod geometry;

pub use detector::{
    ArmedSides, EdgeCrossing, EdgeDetector, EdgeDetectorParams, InvalidEdgeDetectorParams, Velocity,
};
pub use geometry::{DisplayRect, EdgeSegment, ExposedEdges};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopPoint {
    /// Increases rightward.
    pub x: f64,
    /// Increases downward.
    pub y: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeSide {
    Left,
    Right,
    Top,
    Bottom,
}

impl EdgeSide {
    pub(super) const ALL: [Self; 4] = [Self::Left, Self::Right, Self::Top, Self::Bottom];

    pub(super) const fn index(self) -> usize {
        match self {
            Self::Left => 0,
            Self::Right => 1,
            Self::Top => 2,
            Self::Bottom => 3,
        }
    }
}
