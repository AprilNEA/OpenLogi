//! Serialized G600 onboard-DPI reads and writes.
//!
//! The G600 stores a profile report in onboard flash after accepting it, and
//! any request that reaches it in the meantime corrupts the stored profile.
//! The driver waits that out inside one profile write, a failed one that may
//! still have landed included, but only one caller at a time can rely on
//! that: every G600 operation on a route therefore holds that route's lock
//! for its whole driver call.
//!
//! Each operation runs as its own task, so a client that stops waiting (its
//! deadline passed, its connection dropped) cancels nothing: the task keeps
//! the lock until the driver call, commit wait included, has finished.
//!
//! The process outliving those tasks is the agent's job: before it exits or
//! replaces itself it closes [`G600Operations`], which refuses new
//! operations and waits for the started ones, so its successor, or a
//! diagnostic that takes over the mouse, never lands inside a commit wait.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use openlogi_core::hid::g600::{DpiSettings, DpiStage, DpiState, OnboardProfile, StageAfterStore};
use openlogi_hid::{DeviceRoute, WriteError};
use tracing::warn;

use super::HardwareContext;

type G600Lock = Arc<tokio::sync::Mutex<()>>;

/// Whether G600 operations may start, and the ones that have.
///
/// Every operation holds a read guard of `started` for its whole task and
/// starts only while `open` is set, so [`Self::close`] takes the write guard
/// once no operation is running and none can start.
#[derive(Clone, Debug)]
pub(super) struct G600Operations {
    open: Arc<AtomicBool>,
    started: Arc<tokio::sync::RwLock<()>>,
}

impl Default for G600Operations {
    fn default() -> Self {
        Self {
            open: Arc::new(AtomicBool::new(true)),
            started: Arc::default(),
        }
    }
}

impl G600Operations {
    /// Refuse new operations and wait for every started one, a profile
    /// write's commit wait included.
    pub(super) async fn close(&self) {
        self.open.store(false, Ordering::SeqCst);
        let _drained = self.started.write().await;
    }

    /// Accept operations again: the agent stays after all.
    pub(super) fn reopen(&self) {
        self.open.store(true, Ordering::SeqCst);
    }
}

/// One lock per G600 route, shared by every operation on it.
static G600_LOCKS: LazyLock<Mutex<HashMap<String, G600Lock>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub(super) async fn read_dpi(
    hardware: &HardwareContext,
    route: &DeviceRoute,
) -> Result<DpiState, WriteError> {
    serialized(hardware, route, |hardware, route| async move {
        openlogi_hid::write::read_g600_dpi(hardware.backend(), &route)
            .await
            .map_err(|error| logged(&route, "read", error))
    })
    .await
}

pub(super) async fn set_profile_dpi(
    hardware: &HardwareContext,
    route: &DeviceRoute,
    profile: OnboardProfile,
    settings: DpiSettings,
    after: StageAfterStore,
) -> Result<(), WriteError> {
    serialized(hardware, route, move |hardware, route| async move {
        openlogi_hid::write::set_g600_profile_dpi(
            hardware.backend(),
            &route,
            profile,
            settings,
            after,
        )
        .await
        .map_err(|error| logged(&route, "profile write", error))
    })
    .await
}

pub(super) async fn set_active_stage(
    hardware: &HardwareContext,
    route: &DeviceRoute,
    stage: DpiStage,
) -> Result<(), WriteError> {
    serialized(hardware, route, move |hardware, route| async move {
        openlogi_hid::write::set_g600_active_stage(hardware.backend(), &route, stage)
            .await
            .map_err(|error| logged(&route, "stage selection", error))
    })
    .await
}

/// Run `operation` on its own task under `route`'s G600 lock, once the
/// host lets device I/O through, unless the agent has closed G600
/// operations.
async fn serialized<T, F, Fut>(
    hardware: &HardwareContext,
    route: &DeviceRoute,
    operation: F,
) -> Result<T, WriteError>
where
    T: Send + 'static,
    F: FnOnce(HardwareContext, DeviceRoute) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T, WriteError>> + Send,
{
    if !hardware.device_io().allows_io() {
        return Err(WriteError::DeviceNotFound);
    }
    let operations = hardware.g600_operations();
    let lock = g600_lock(route);
    let hardware = hardware.clone();
    let route = route.clone();
    let task = tokio::spawn(async move {
        // Checked under the guard, so `close` waits for every operation
        // that saw it open.
        let _started = operations.started.read_owned().await;
        if !operations.open.load(Ordering::SeqCst) {
            return Err(WriteError::DeviceNotFound);
        }
        let _guard = lock.lock().await;
        // A close that came while this waited for the route refuses it too,
        // so the agent does not send it on its way out.
        if !operations.open.load(Ordering::SeqCst) || !hardware.device_io().allows_io() {
            return Err(WriteError::DeviceNotFound);
        }
        operation(hardware, route).await
    });
    match task.await {
        Ok(result) => result,
        Err(error) if error.is_panic() => std::panic::resume_unwind(error.into_panic()),
        Err(error) => Err(WriteError::Hid(format!("G600 operation stopped: {error}"))),
    }
}

/// Log `error` with the causes the IPC form drops, and convert it.
fn logged<E>(route: &DeviceRoute, operation: &str, error: E) -> WriteError
where
    E: std::fmt::Debug + Into<WriteError>,
{
    warn!(%route, operation, ?error, "G600 operation failed");
    error.into()
}

fn g600_lock(route: &DeviceRoute) -> G600Lock {
    let key = route.to_string();
    G600_LOCKS
        .lock()
        .unwrap_or_else(|poisoned| {
            warn!(route = %key, "G600 lock registry poisoned — recovering it");
            PoisonError::into_inner(poisoned)
        })
        .entry(key)
        .or_default()
        .clone()
}

#[cfg(test)]
mod tests;
