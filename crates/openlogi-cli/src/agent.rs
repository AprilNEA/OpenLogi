//! The running agent as the CLI sees it.
//!
//! Two decisions every subcommand that talks to the agent must make the same
//! way: what kind of client the CLI is — one a dormant agent serves without
//! arming its input stack — and how long any one call may take once
//! connected. The handshake's own timeout is `openlogi_ipc::client`'s.
//!
//! A subcommand that must not run beside the agent has one decision of its
//! own: how to keep the agent away ([`exclude`]).

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use openlogi_core::single_instance::{self, InstanceGuard, Role};
use openlogi_ipc::client::{self, ConnectError};
use openlogi_ipc::{AgentClient, AgentSnapshot, ClientKind};
use std::io;
use tarpc::client::RpcError;
use tarpc::context;

/// How long the agent may take to answer one call once connected: an agent
/// mid-enumeration, or reading a setting off a device, answers slower than the
/// handshake, but not by more than this.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Why a call produced no answer. The caller words it: a snapshot says which
/// of the two happened, a fixture read reports both as one refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallFailure {
    /// No answer within [`CALL_TIMEOUT`].
    TimedOut,
    /// The connection dropped before the answer arrived.
    Disconnected,
}

/// Make one call to the agent, bounded by [`CALL_TIMEOUT`]. Every RPC the CLI
/// issues goes through here, so none of them can wait on a wedged agent
/// forever and none of them picks a budget of its own.
pub(crate) async fn call<T>(
    request: impl Future<Output = Result<T, RpcError>>,
) -> Result<T, CallFailure> {
    match tokio::time::timeout(CALL_TIMEOUT, request).await {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(_)) => Err(CallFailure::Disconnected),
        Err(_) => Err(CallFailure::TimedOut),
    }
}

/// Connect as the CLI. A dormant agent (launch-at-login off, started at login)
/// serves the query without arming its whole input stack.
pub(crate) async fn connect() -> Result<AgentClient, ConnectError> {
    client::connect_as(ClientKind::Cli).await
}

/// Keep the agent off the devices while the guard lives, or refuse because one
/// is running. For a subcommand whose direct HID++ writes the agent would undo
/// or fight over.
///
/// The agent takes this lock before any HID I/O, so holding it to the end
/// keeps one from starting meanwhile; the endpoint check catches an agent that
/// is already up. Only an absent endpoint counts as no agent: one that fails
/// for any other reason may still have a holder behind it.
pub(crate) async fn exclude() -> Result<InstanceGuard> {
    let guard = single_instance::acquire(Role::Agent).context(
        "could not take the agent's instance lock; quit the OpenLogi agent, then run this again",
    )?;
    match client::probe_version().await {
        Err(ConnectError::Endpoint(error)) if endpoint_is_unreachable(&error) => Ok(guard),
        Ok(_) | Err(_) => bail!(
            "the OpenLogi agent is running or its endpoint did not answer; quit it, then run this again"
        ),
    }
}

/// The agent's device picture, or why it did not arrive.
pub(crate) async fn snapshot(client: &AgentClient) -> Result<AgentSnapshot> {
    call(client.snapshot(context::current()))
        .await
        .map_err(|failure| match failure {
            CallFailure::TimedOut => {
                anyhow!("the running Agent timed out while providing its device snapshot")
            }
            CallFailure::Disconnected => {
                anyhow!("the running Agent disconnected while providing its device snapshot")
            }
        })
}

fn endpoint_is_unreachable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_definitively_unreachable_agent_endpoints_permit_capture() {
        assert!(endpoint_is_unreachable(&io::Error::from(
            io::ErrorKind::NotFound
        )));
        assert!(endpoint_is_unreachable(&io::Error::from(
            io::ErrorKind::ConnectionRefused
        )));
        assert!(!endpoint_is_unreachable(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
        assert!(!endpoint_is_unreachable(&io::Error::other(
            "endpoint resolution failed"
        )));
    }
}
