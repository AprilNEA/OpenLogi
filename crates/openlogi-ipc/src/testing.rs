//! A scripted agent over a tarpc channel instead of the socket: the client end
//! plugs straight into an [`AgentClient`], so the connect policy, the
//! generation ledger, and a client's own loop can be exercised with no
//! process, no socket file, and no hardware.

use std::future::Future;
use std::pin::{Pin, pin};

use futures_lite::StreamExt as _;
use tarpc::ServerError;
use tarpc::context::Context;
use tarpc::server::{BaseChannel, Channel as _};

use crate::{AgentClient, AgentRequest, AgentResponse};

/// Empty, ready agent state for scripted client tests.
#[must_use]
pub fn snapshot() -> crate::AgentSnapshot {
    crate::AgentSnapshot {
        status: crate::AgentStatus {
            accessibility_granted: false,
            hook_installed: false,
            launch_at_login: false,
            inventory: crate::InventoryHealth::Ready,
            protocol_version: crate::PROTOCOL_VERSION,
            agent_version: "test-agent".into(),
            input_monitoring_granted: true,
            hid_open_failures: false,
            secure_input: crate::SecureInput::Off,
            virtual_keyboard: crate::VirtualKeyboardStatus::Unsupported,
        },
        inventory: Vec::new(),
        standalone: Vec::new(),
        camera_active: false,
        pairing: None,
        foreground: crate::ForegroundApps::default(),
        lights: Vec::new(),
        flow: crate::FlowStatus::default(),
        config_revision: openlogi_core::config::ConfigRevision::default(),
        microphones: Vec::new(),
    }
}

/// Boxed so a scripted handler can branch freely — and hold a request open
/// forever, as a quiet agent holds `observe`.
pub type Answer = Pin<Box<dyn Future<Output = Result<AgentResponse, ServerError>> + Send>>;

/// Requests are served concurrently, so a handler that never answers does not
/// block the next request. The server task runs on the tokio runtime the
/// calling test already has.
pub fn in_memory_agent<H>(
    handle: H,
    until: impl Future<Output = ()> + Send + 'static,
) -> AgentClient
where
    H: Fn(AgentRequest) -> Answer + Clone + Send + Sync + 'static,
{
    let (client_transport, server_transport) = tarpc::transport::channel::unbounded();
    let serve = tarpc::server::serve(move |_: Context, request: AgentRequest| handle(request));
    tokio::spawn(async move {
        let mut responses = pin!(BaseChannel::with_defaults(server_transport).execute(serve));
        let mut until = pin!(until);
        loop {
            tokio::select! {
                () = &mut until => break,
                next = responses.next() => match next {
                    Some(response) => {
                        tokio::spawn(response);
                    }
                    None => break,
                },
            }
        }
    });
    AgentClient::new(tarpc::client::Config::default(), client_transport).spawn()
}
