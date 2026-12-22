//! The agent's one way to the USB microphones the host's audio stack drives.
//!
//! The IPC server writes controls and the microphone watcher polls them. Both
//! go through [`Microphones`], which also publishes what they read.

use std::sync::Arc;

use openlogi_core::microphone::{Microphone, MicrophoneChange, MicrophoneError};
use tracing::warn;

use crate::observable::ObservableState;

/// What the host's audio stack does for microphones. Both calls block on the
/// audio server.
trait MicrophoneBackend: Send + Sync {
    /// Every recognized microphone connected now, with its controls read.
    fn microphones(&self) -> Result<Vec<Microphone>, MicrophoneError>;

    /// Apply `change` to the microphone `id` names, then read it back.
    fn apply(&self, id: &str, change: MicrophoneChange) -> Result<Microphone, MicrophoneError>;
}

/// The audio stack of the computer the agent runs on.
struct HostAudio;

impl MicrophoneBackend for HostAudio {
    fn microphones(&self) -> Result<Vec<Microphone>, MicrophoneError> {
        openlogi_audio::microphones()
    }

    fn apply(&self, id: &str, change: MicrophoneChange) -> Result<Microphone, MicrophoneError> {
        openlogi_audio::apply(id, change)
    }
}

/// Reads and writes the microphones and publishes the results. Clones share
/// one owner.
#[derive(Clone)]
pub struct Microphones {
    backend: Arc<dyn MicrophoneBackend>,
    observable: Arc<ObservableState>,
}

impl Microphones {
    /// The host's microphones, published through `observable`.
    pub(crate) fn new(observable: Arc<ObservableState>) -> Self {
        Self::over(Arc::new(HostAudio), observable)
    }

    fn over(backend: Arc<dyn MicrophoneBackend>, observable: Arc<ObservableState>) -> Self {
        Self {
            backend,
            observable,
        }
    }

    /// Apply `change` to the microphone `id` names, publish what it read
    /// back, and return it.
    ///
    /// # Errors
    ///
    /// Why the audio stack did not apply the change (see
    /// [`openlogi_audio::apply`]).
    pub async fn apply(
        &self,
        id: String,
        change: MicrophoneChange,
    ) -> Result<Microphone, MicrophoneError> {
        let backend = Arc::clone(&self.backend);
        let microphone = tokio::task::spawn_blocking(move || backend.apply(&id, change))
            .await
            .map_err(|error| {
                warn!(%error, "microphone write task failed");
                MicrophoneError::Rejected(-1)
            })??;
        self.observable.set_microphone(microphone.clone());
        Ok(microphone)
    }

    /// Read every microphone and publish the list. Blocks on the audio
    /// server.
    ///
    /// # Errors
    ///
    /// Why the audio stack could not list the microphones. The last list then
    /// stays published: one refused query is not a microphone unplugged.
    pub(crate) fn refresh(&self) -> Result<(), MicrophoneError> {
        self.observable.set_microphones(self.backend.microphones()?);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
