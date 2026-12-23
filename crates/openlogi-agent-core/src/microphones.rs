//! The agent's one way to the USB microphones the host's audio stack drives.
//!
//! The IPC server writes controls and the microphone watcher polls them. Both
//! go through [`Microphones`], one at a time and in the order they were asked,
//! and each publishes what it read before the next begins. So the last write
//! asked for is the last one a microphone gets, and the snapshot never goes
//! back to an older reading.
//!
//! The audio stack can hang, and a call into it cannot be interrupted. So
//! each caller waits a bounded time, while the call keeps its thread and its
//! turn until it ends. The calls after it then fail in time too, instead of
//! overtaking it, and work again when it ends.

use std::sync::Arc;
use std::thread;
use std::time::Duration;

use openlogi_core::microphone::{Microphone, MicrophoneChange, MicrophoneError};
use tokio::sync::{Mutex, oneshot};
use tokio::time::timeout;
use tracing::{info, warn};

use crate::observable::ObservableState;

/// How long a caller waits for the calls before its own.
const TURN_WAIT: Duration = Duration::from_secs(4);

/// How long a caller waits for its own call.
const CALL_BUDGET: Duration = Duration::from_secs(4);

/// The longest a caller of [`Microphones`] waits for its answer.
pub const LONGEST_ANSWER: Duration = TURN_WAIT.saturating_add(CALL_BUDGET);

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
    /// [`openlogi_audio::apply`]), or [`MicrophoneError::NotAnswering`] after
    /// at most [`LONGEST_ANSWER`]. A change that never got its turn is then
    /// dropped. One that did can still reach the microphone.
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
        let turn = timeout(TURN_WAIT, Arc::clone(&self.turn).lock_owned())
            .await
            .map_err(|_| MicrophoneError::NotAnswering)?;
        let backend = Arc::clone(&self.backend);
        let observable = Arc::clone(&self.observable);
        let (answer, answered) = oneshot::channel();
        // The call runs on when the caller stops waiting, so its thread owns
        // the turn. The runtime waits for its own blocking threads when it
        // shuts down, so a call that hangs must not be on one of them.
        let spawned = thread::Builder::new()
            .name("openlogi-microphone-call".into())
            .spawn(move || {
                let _turn = turn;
                let result = call(&*backend);
                // Nobody waits any more, and what a late call read can be out
                // of date. The next poll reads it again.
                if answer.is_closed() {
                    info!("a microphone call ended after its caller stopped waiting");
                    return;
                }
                if let Ok(read) = &result {
                    publish(&observable, read);
                }
                let _ = answer.send(result);
            });
        if let Err(error) = spawned {
            warn!(%error, "could not start a microphone call");
            return Err(MicrophoneError::Rejected(-1));
        }
        match timeout(CALL_BUDGET, answered).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => {
                warn!("a microphone call panicked");
                Err(MicrophoneError::Rejected(-1))
            }
            Err(_) => {
                warn!("the audio system does not answer — microphones wait until it does");
                Err(MicrophoneError::NotAnswering)
            }
        }
    }
}

#[cfg(test)]
mod tests;
