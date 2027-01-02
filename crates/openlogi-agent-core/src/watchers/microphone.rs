//! USB microphone watcher.
//!
//! Re-reads every recognized microphone and its controls on a short period. A
//! level can change without OpenLogi — the mute button on a Yeti, the system's
//! sound settings, another app — and the audio stack offers no notification
//! this agent could rely on for all of them, so the poll is the authority.
//! [`Microphones`] publishes each read, in its order with the writes.

use std::time::Duration;

use openlogi_core::microphone::MicrophoneError;
use tokio::sync::oneshot;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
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
                never = watch(period, || microphones.refresh()) => never,
            }
        });
    });
    if let Err(error) = spawned {
        warn!(%error, "could not spawn microphone watcher");
    }
    watcher
}

/// Read immediately at startup and then every `period`. Log each run of failures once.
async fn watch(
    period: Duration,
    mut refresh: impl AsyncFnMut() -> Result<(), MicrophoneError>,
) -> ! {
    // Anchor the schedule before the startup read. A stalled backend needs
    // one fresh reading when it returns, not a burst of missed polls.
    let mut ticks = interval_at(Instant::now() + period, period);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut failing = false;
    loop {
        let read = refresh().await;
        if let Err(error) = read
            && !failing
        {
            warn!(%error, "microphone read failed — keeping the last reading");
        }
        failing = read.is_err();
        ticks.tick().await;
    }
}

#[cfg(test)]
mod tests {
    use tokio::time::{advance, timeout};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn slow_reads_do_not_shift_the_polling_schedule() {
        let start = Instant::now();
        let mut reads = Vec::new();

        let watcher = watch(PERIOD, async || {
            reads.push(start.elapsed());
            advance(PERIOD / 2).await;
            Ok(())
        });
        timeout(PERIOD * 2 + PERIOD / 4, watcher)
            .await
            .expect_err("the watcher must stay active until dropped");

        assert_eq!(reads, [Duration::ZERO, PERIOD, PERIOD * 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_read_skips_missed_ticks_instead_of_polling_in_a_burst() {
        let start = Instant::now();
        let mut reads = Vec::new();
        let stall = PERIOD * 2 + PERIOD / 2;

        let watcher = watch(PERIOD, async || {
            reads.push(start.elapsed());
            if reads.len() == 1 {
                advance(stall).await;
            }
            Ok(())
        });
        timeout(PERIOD * 3 + PERIOD / 4, watcher)
            .await
            .expect_err("the watcher must stay active until dropped");

        assert_eq!(reads, [Duration::ZERO, stall, PERIOD * 3]);
    }
}
