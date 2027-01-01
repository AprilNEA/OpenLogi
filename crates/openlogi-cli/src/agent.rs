//! Two decisions every subcommand that talks to the agent must make the same
//! way: what kind of client the CLI is — one a dormant agent serves without
//! arming its input stack — and how long any one call may take once connected.

use std::future::Future;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use openlogi_core::single_instance::{self, InstanceGuard, Role};
use openlogi_ipc::client::{self, ConnectError};
use openlogi_ipc::{AgentClient, AgentSnapshot, ClientKind};
use tarpc::client::RpcError;
use tarpc::context;

/// An agent mid-enumeration, or reading a setting off a device, answers slower
/// than the handshake, but not by more than this.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// The caller words it: a snapshot says which of the two happened, a fixture
/// read reports both as one refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallFailure {
    TimedOut,
    Disconnected,
}

/// Every RPC the CLI issues goes through here, so none of them can wait on a
/// wedged agent forever and none of them picks a budget of its own.
pub(crate) async fn call<T>(
    request: impl Future<Output = Result<T, RpcError>>,
) -> Result<T, CallFailure> {
    match tokio::time::timeout(CALL_TIMEOUT, request).await {
        Ok(Ok(answer)) => Ok(answer),
        Ok(Err(_)) => Err(CallFailure::Disconnected),
        Err(_) => Err(CallFailure::TimedOut),
    }
}

/// A dormant agent (launch-at-login off, started at login) serves the query
/// without arming its whole input stack.
pub(crate) async fn connect() -> Result<AgentClient, ConnectError> {
    client::connect_as(ClientKind::Cli).await
}

/// For a subcommand whose direct HID++ writes the agent would undo or fight
/// over.
///
/// The agent takes this lock before any HID I/O, so holding it to the end
/// keeps one from starting meanwhile; the endpoint check catches an agent that
/// is already up.
pub(crate) async fn exclude() -> Result<InstanceGuard> {
    let guard = single_instance::acquire(Role::Agent).context(
        "could not take the agent's instance lock; quit the OpenLogi agent, then run this again",
    )?;
    if !matches!(connect().await, Err(ConnectError::Endpoint(_))) {
        bail!("the OpenLogi agent is running; quit it, then run this again");
    }
    Ok(guard)
}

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
