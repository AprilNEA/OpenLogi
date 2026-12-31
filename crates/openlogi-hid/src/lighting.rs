//! Native ownership of complete lighting transactions, independent of the
//! requester runtime. Cancellation signals the worker; it never aborts I/O.

use std::future::Future;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio_util::sync::{CancellationToken, DropGuard};
use tracing::{debug, warn};

use crate::{DeviceRoute, HidppOperation, RouteLocks, WriteError};

const WAIT_TIMEOUT: Duration = Duration::from_secs(5);
static LIGHTING_LOCKS: RouteLocks = RouteLocks::new();

#[cfg(test)]
mod tests;

/// Owns its runtime and route lock until compensation finishes. Dropping this
/// handle requests cancellation, without blocking or destroying the worker.
#[must_use = "wait for lighting or explicitly detach it"]
pub struct LightingJob {
    cancel: DropGuard,
    result: oneshot::Receiver<Result<(), WriteError>>,
}

impl LightingJob {
    /// `operation` runs under the route's lighting lock; acquire receiver access
    /// and resolve the current publication inside it, not in the requester. The
    /// future must observe cancellation and drain native writes/rollback itself, as
    /// [`openlogi_device::write::LightingWrite::apply_on`] does.
    pub fn spawn<F, Fut>(route: &DeviceRoute, operation: F) -> Result<Self, WriteError>
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<(), WriteError>>,
    {
        let lock = LIGHTING_LOCKS.get(route);
        let cancellation = CancellationToken::new();
        let cancel = cancellation.clone().drop_guard();
        let (sender, result) = oneshot::channel();
        let route = route.clone();
        std::thread::Builder::new()
            .name("openlogi-rgb".into())
            .spawn(move || {
                let result = match openlogi_core::worker::runtime() {
                    Ok(runtime) => runtime.block_on(async {
                        let _guard = tokio::time::timeout(WAIT_TIMEOUT, lock.lock_owned())
                            .await
                            .map_err(|_| timed_out())?;
                        if cancellation.is_cancelled() {
                            return Err(timed_out());
                        }
                        // No timeout around this future: it owns native writes.
                        operation(cancellation).await
                    }),
                    Err(error) => Err(WriteError::RuntimeInit {
                        message: error.to_string(),
                    }),
                };
                match &result {
                    Ok(()) => debug!(%route, "lighting transaction completed"),
                    Err(WriteError::WriteSuperseded { .. }) => {
                        debug!(%route, "lighting transaction superseded by a newer one");
                    }
                    Err(error) => warn!(%route, ?error, "lighting transaction failed"),
                }
                // A cancelled/detached requester may have dropped its receiver.
                let _ = sender.send(result);
            })
            .map_err(|error| {
                WriteError::Hid(format!("could not start lighting worker: {error}"))
            })?;
        Ok(Self { cancel, result })
    }

    /// Wait up to five seconds. On elapse the worker is signalled but retains
    /// any in-flight native write and its recovery; a successor stays queued.
    /// For long-lived hosts such as the agent; standalone commands must use
    /// [`Self::finish`] so process exit cannot cut off recovery.
    pub async fn wait(mut self) -> Result<(), WriteError> {
        tokio::time::timeout(WAIT_TIMEOUT, &mut self.result)
            .await
            .map_err(|_| timed_out())?
            .map_err(|_| WriteError::AgentUnavailable)?
    }

    /// Wait through native write completion and cleanup before allowing a
    /// standalone command to exit. The transaction enforces its own deadline
    /// between writes, but a stuck native call cannot safely be cut short.
    pub async fn finish(mut self) -> Result<(), WriteError> {
        (&mut self.result)
            .await
            .map_err(|_| WriteError::AgentUnavailable)?
    }

    /// Continue in the background rather than cancelling when the requester
    /// returns.
    pub fn detach(self) {
        self.cancel.disarm();
    }
}

fn timed_out() -> WriteError {
    WriteError::RequestTimedOut {
        operation: HidppOperation::Lighting,
    }
}
