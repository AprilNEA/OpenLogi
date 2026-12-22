//! USB microphone watcher.
//!
//! Re-reads every recognized microphone and its controls on a short period. A
//! level can change without OpenLogi — the mute button on a Yeti, the system's
//! sound settings, another app — and the audio stack offers no notification
//! this agent could rely on for all of them, so the poll is the authority.
//! [`Microphones`] publishes each read, in its order with the writes.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use tracing::{debug, warn};

use crate::microphones::Microphones;

/// How often the microphones are re-read.
pub const PERIOD: Duration = Duration::from_secs(1);

/// A running watcher, which stops when this is dropped.
#[must_use = "the watcher stops when this is dropped"]
pub struct MicrophoneWatcher {
    _running: mpsc::Sender<()>,
}

/// Start the watcher. It reads `microphones` at once and then every `period`.
/// Without an audio backend it reads nothing.
pub fn spawn(microphones: Microphones, period: Duration) -> MicrophoneWatcher {
    let (running, stopped) = mpsc::channel();
    let watcher = MicrophoneWatcher { _running: running };
    if !openlogi_audio::BACKEND_AVAILABLE {
        return watcher;
    }
    let spawned = thread::Builder::new()
        .name("openlogi-microphone-watcher".into())
        .spawn(move || {
            let mut failing = false;
            loop {
                let read = microphones.refresh();
                if let Err(error) = read
                    && !failing
                {
                    warn!(%error, "microphone read failed — keeping the last reading");
                }
                failing = read.is_err();
                if stopped.recv_timeout(period) == Err(mpsc::RecvTimeoutError::Disconnected) {
                    debug!("microphone watcher dropped — exiting");
                    return;
                }
            }
        });
    if let Err(error) = spawned {
        warn!(%error, "could not spawn microphone watcher");
    }
    watcher
}
