//! The hook supplies cursor positions and the platform supplies display
//! bounds; the decisions here are Flow policy, so they live beside the rest of
//! the agent's orchestration rather than in the OS capture crate.

mod controller;
mod devices;
pub mod edge;
mod follow_up;
mod handoff;
mod identity;
mod pairing;
mod pointer;
mod runtime;
#[cfg(test)]
mod test_support;

pub use controller::{FlowController, FlowInput};
pub(crate) use devices::InventoryDevice;
pub use pairing::{FlowPairing, PairedPeer, SavePeerError, save_peer};
