//! Cross-platform local-socket transport for the agent ↔ GUI tarpc IPC.
//!
//! `interprocess` exposes one API over a Unix-domain socket on Unix and a named
//! pipe on Windows, so the agent (server) and GUI (client) share a single code
//! path. The agent [`bind`]s a listener; the GUI [`connect`]s a stream; each
//! connection is wrapped in a tarpc `serde_transport` `Transport` with the same
//! length-delimited + bincode framing on both ends (see [`wrap`]).
//!
//! This replaces the previous Unix-domain-socket-only `tarpc::serde_transport::unix`
//! path, which did not compile on Windows.

use std::io;

use interprocess::local_socket::ListenerOptions;
use interprocess::local_socket::tokio::Listener;
#[cfg(unix)]
use interprocess::local_socket::tokio::Stream;
#[cfg(unix)]
use interprocess::local_socket::tokio::prelude::*;
use serde::{Serialize, de::DeserializeOwned};
use tarpc::serde_transport::Transport;
use tarpc::tokio_serde::formats::Bincode;

#[cfg(windows)]
mod windows;
#[cfg(windows)]
const WINDOWS_PIPE_NAME: &str = "openlogi-agent.sock";

/// Resolve the IPC endpoint name.
///
/// On Unix this is the filesystem Unix-domain socket at
/// [`agent_socket_path`](openlogi_core::paths::agent_socket_path). Production
/// builds keep `~/.config/openlogi/agent.sock`; local macOS `-dev` bundles use
/// the sibling `openlogi-dev` profile so development agents cannot occupy the
/// installed app's endpoint. On Windows it is a named pipe in the OS namespace
/// (`\\.\pipe\openlogi-agent.sock`).
///
/// # Errors
///
/// Fails if the home directory can't be resolved (Unix) or the platform rejects
/// the name.
pub fn endpoint_name() -> io::Result<interprocess::local_socket::Name<'static>> {
    #[cfg(unix)]
    {
        use interprocess::local_socket::{GenericFilePath, ToFsName};
        openlogi_core::paths::agent_socket_path()
            .map_err(|e| io::Error::other(e.to_string()))?
            .to_fs_name::<GenericFilePath>()
    }
    #[cfg(windows)]
    {
        use interprocess::local_socket::{GenericNamespaced, ToNsName};
        // Keep the endpoint name stable for clients of earlier versions.
        WINDOWS_PIPE_NAME.to_ns_name::<GenericNamespaced>()
    }
}

/// Bind the agent's IPC listener.
///
/// `try_overwrite(true)` unlinks a stale Unix-domain socket left by a *non-clean*
/// exit (SIGKILL / panic=abort / power loss, where the listener's `Drop` never
/// ran) before binding — otherwise `bind` fails with `AddrInUse` on the leftover
/// file, since the OS does not remove a socket inode on process death, and the
/// agent's IPC would stay dead across every relaunch. `main` holds the
/// single-instance lock, so no *live* agent owns the socket. No-op for Windows
/// named pipes (no filesystem entry to reclaim).
///
/// # Errors
///
/// Fails if the endpoint name can't be resolved, the socket directory can't be
/// created (Unix), or the listener can't be created.
pub fn bind() -> io::Result<Listener> {
    // On Unix the socket is a filesystem path; ensure its directory exists.
    #[cfg(unix)]
    if let Some(parent) = openlogi_core::paths::agent_socket_path()
        .map_err(|e| io::Error::other(e.to_string()))?
        .parent()
    {
        std::fs::create_dir_all(parent)?;
    }
    let options = ListenerOptions::new()
        .name(endpoint_name()?)
        .try_overwrite(true);
    #[cfg(windows)]
    let options = windows::listener_security(options)?;
    options.create_tokio()
}

/// Connect a client stream to the agent's IPC endpoint.
///
/// # Errors
///
/// Fails if the endpoint name can't be resolved or the agent isn't listening.
#[cfg(unix)]
pub async fn connect() -> io::Result<Stream> {
    Stream::connect(endpoint_name()?).await
}

/// Connect to the Windows agent with identification-only impersonation rights.
///
/// # Errors
///
/// Fails if the named pipe is unavailable or access is denied.
#[cfg(windows)]
pub async fn connect() -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
    windows::connect(&format!(r"\\.\pipe\{WINDOWS_PIPE_NAME}")).await
}

/// Wrap a connected local socket or named pipe in a tarpc transport with the
/// length-delimited + bincode framing both sides expect. The `Item`/`SinkItem`
/// types are inferred by the caller (`BaseChannel` on the server, `*Client::new`
/// on the client).
#[must_use]
pub fn wrap<S, Item, SinkItem>(stream: S) -> Transport<S, Item, SinkItem, Bincode<Item, SinkItem>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite,
    Item: DeserializeOwned,
    SinkItem: Serialize,
{
    Transport::from((stream, Bincode::default()))
}
