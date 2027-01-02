//! Crossing detection for Flow: it turns a sustained or fast approach to an
//! exposed display edge into a single crossing event. It performs no input I/O.
//! The edges and the cursor come from [`openlogi_hook::PointerProbe`], in the
//! coordinate space described there.

mod detector;

use openlogi_core::config::FlowEdge;
use openlogi_flow::generated as proto;

pub use detector::{ArmedSides, EdgeCrossing, EdgeDetector, EdgeDetectorParams, Velocity};

/// A wire entry point validated before entering the handoff ledger.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct EntrySpot {
    side: FlowEdge,
    fraction: f64,
}

impl EntrySpot {
    pub(crate) const fn side(self) -> FlowEdge {
        self.side
    }

    pub(crate) const fn fraction(self) -> f64 {
        self.fraction
    }
}

impl TryFrom<&proto::EntryPoint> for EntrySpot {
    type Error = ();

    fn try_from(entry: &proto::EntryPoint) -> Result<Self, Self::Error> {
        let side = match entry.side.as_known() {
            Some(proto::Side::Left) => FlowEdge::Left,
            Some(proto::Side::Right) => FlowEdge::Right,
            Some(proto::Side::Top) => FlowEdge::Top,
            Some(proto::Side::Bottom) => FlowEdge::Bottom,
            _ => return Err(()),
        };
        if !entry.t.is_finite() || !(0.0..=1.0).contains(&entry.t) {
            return Err(());
        }
        Ok(Self {
            side,
            fraction: entry.t,
        })
    }
}
