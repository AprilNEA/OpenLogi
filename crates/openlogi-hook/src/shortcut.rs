//! Passive native keyboard capture for a custom shortcut. Only the completed
//! chord leaves this thread. Dropping the request retires its recording.

use openlogi_core::binding::{KeyCombo, shortcut_recording::RecordingError};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "windows", test))]
mod windows;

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
