//! Agent-side Flow: deciding when the cursor leaves this computer through a
//! display edge configured for a peer, and handing the devices over.
//!
//! The hook supplies cursor positions and the platform supplies display
//! bounds; the decisions here are Flow policy, so they live beside the rest of
//! the agent's orchestration rather than in the OS capture crate.
//! [`FlowController`] is the agent's entry point.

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

async fn within<T>(
    limit: std::time::Duration,
    call: impl Future<Output = Result<T, openlogi_flow::transport::TransportError>>,
) -> Result<T, openlogi_flow::transport::TransportError> {
    tokio::time::timeout(limit, call)
        .await
        .unwrap_or(Err(openlogi_flow::transport::TransportError::StreamTimeout))
}
