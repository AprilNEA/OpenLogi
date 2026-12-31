//! Crossing detection for Flow: it turns a sustained or fast approach to an
//! exposed display edge into a single crossing event. It performs no input I/O.
//! The edges and the cursor come from [`openlogi_hook::PointerProbe`], in the
//! coordinate space described there.

mod detector;

pub use detector::{
    ArmedSides, EdgeCrossing, EdgeDetector, EdgeDetectorParams, InvalidEdgeDetectorParams, Velocity,
};
