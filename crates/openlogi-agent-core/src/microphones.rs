//! The agent's one way to the USB microphones the host's audio stack drives.
//!
//! The IPC server writes controls and the microphone watcher polls them. Both
//! go through [`Microphones`], one at a time and in the order they were asked,
//! and each publishes what it read before the next begins. So the last write
//! asked for is the last one a microphone gets, and the snapshot never goes
//! back to an older reading.

use std::sync::Arc;

use openlogi_core::microphone::{Microphone, MicrophoneChange, MicrophoneError};
use tokio::sync::Mutex;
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
    /// Held from before the audio stack is asked until its answer is
    /// published. It is granted in the order it was asked for.
    turn: Arc<Mutex<()>>,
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
            turn: Arc::default(),
        }
    }

    /// Apply `change` to the microphone `id` names, publish what it read
    /// back, and return it. The first poll of the future takes its place
    /// among the other calls.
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
        self.ask(
            move |backend| backend.apply(&id, change),
            |observable, microphone| observable.set_microphone(microphone.clone()),
        )
        .await
    }

    /// Read every microphone and publish the list. The first poll of the
    /// future takes its place among the other calls.
    ///
    /// # Errors
    ///
    /// Why the audio stack could not list the microphones. The last list then
    /// stays published: one refused query is not a microphone unplugged.
    pub(crate) async fn refresh(&self) -> Result<(), MicrophoneError> {
        self.ask(
            |backend| backend.microphones(),
            |observable, microphones| observable.set_microphones(microphones.clone()),
        )
        .await
        .map(drop)
    }

    /// Make one `call` on the audio stack when its turn comes, `publish` its
    /// answer, and return it.
    async fn ask<T: Send + 'static>(
        &self,
        call: impl FnOnce(&dyn MicrophoneBackend) -> Result<T, MicrophoneError> + Send + 'static,
        publish: impl FnOnce(&ObservableState, &T) + Send + 'static,
    ) -> Result<T, MicrophoneError> {
        let turn = Arc::clone(&self.turn).lock_owned().await;
        let backend = Arc::clone(&self.backend);
        let observable = Arc::clone(&self.observable);
        // The call runs on when the caller stops waiting, so the blocking
        // task owns the turn.
        tokio::task::spawn_blocking(move || {
            let _turn = turn;
            let answer = call(&*backend)?;
            publish(&observable, &answer);
            Ok(answer)
        })
        .await
        .unwrap_or_else(|error| {
            warn!(%error, "microphone call failed");
            Err(MicrophoneError::Rejected(-1))
        })
    }
}

#[cfg(test)]
mod tests;
