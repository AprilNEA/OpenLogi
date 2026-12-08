//! Passive native keyboard capture for a custom shortcut. Only the completed
//! chord leaves this thread. Dropping the request retires its recording.

use openlogi_core::binding::{KeyCombo, shortcut_recording::RecordingError};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "windows", test))]
mod windows;

#[cfg(any(target_os = "macos", target_os = "windows", test))]
const POLL_MS: u32 = 40;

/// Called after the listener is installed. An idle keyboard and an empty input
/// queue establish the boundary between an earlier gesture and a new recording.
#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn fresh_recording<T: Default>(
    active: impl Fn() -> bool,
    keys_down: impl Fn() -> bool,
    mut discard_pending: impl FnMut(u32) -> Result<bool, RecordingError>,
) -> Result<T, RecordingError> {
    while active() {
        let busy = keys_down();
        let pending = discard_pending(if busy { POLL_MS } else { 0 })?;
        if !busy && !pending && !keys_down() {
            return Ok(T::default());
        }
    }
    Err(RecordingError::Cancelled)
}

/// Record one chord on the calling worker thread. The owner keeps `active`
/// true only for the lifetime of this particular request.
///
/// # Errors
/// Returns the validation or listener failure, including cancellation.
pub fn record(active: impl Fn() -> bool) -> Result<KeyCombo, RecordingError> {
    std::cfg_select! {
        target_os = "macos" => macos::record(active),
        target_os = "windows" => windows::record(active),
        _ => { let _ = active; Err(RecordingError::Unavailable) }
    }
}
