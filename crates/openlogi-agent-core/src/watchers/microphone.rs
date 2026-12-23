//! USB microphone watcher.
//!
//! Re-reads every recognized microphone and its controls on a short period. A
//! level can change without OpenLogi — the mute button on a Yeti, the system's
//! sound settings, another app — and the audio stack offers no notification
//! this agent could rely on for all of them, so the poll is the authority.
//! [`Microphones`] publishes each read, in its order with the writes.

use std::time::Duration;

use tokio::sync::oneshot;
use tracing::{debug, warn};

use crate::microphones::Microphones;

/// How often the microphones are re-read.
pub const PERIOD: Duration = Duration::from_secs(1);

/// A running watcher, which stops when this is dropped.
#[must_use = "the watcher stops when this is dropped"]
pub struct MicrophoneWatcher {
    _running: oneshot::Sender<()>,
}

/// Start the watcher. It reads `microphones` at once and then every `period`.
/// Without an audio backend it reads nothing.
pub fn spawn(microphones: Microphones, period: Duration) -> MicrophoneWatcher {
    let (running, stopped) = oneshot::channel();
    let watcher = MicrophoneWatcher { _running: running };
    if !openlogi_audio::BACKEND_AVAILABLE {
        return watcher;
    }
    let spawned = openlogi_core::worker::spawn("openlogi-microphone-watcher", move |runtime| {
        runtime.block_on(async {
            tokio::select! {
                _ = stopped => debug!("microphone watcher dropped — exiting"),
                never = watch(&microphones, period) => never,
            }
        });
    });
    if let Err(error) = spawned {
        warn!(%error, "could not spawn microphone watcher");
    }
    watcher
}

/// Refresh `microphones` now and then every `period`. A run of failures is logged
/// once.
async fn watch(microphones: &Microphones, period: Duration) -> ! {
    let mut failing = false;
    loop {
        let read = microphones.refresh().await;
        if let Err(error) = read
            && !failing
        {
            warn!(%error, "microphone read failed — keeping the last reading");
        }
        failing = read.is_err();
        tokio::time::sleep(period).await;
    }
}
