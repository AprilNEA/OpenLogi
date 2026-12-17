//! Follow a standalone headset's physical mic-mute switch between the
//! agent's slow inventory reconciliation passes.
//!
//! The switch's position is meant to read as "right now" (see the Audio
//! panel's copy), and a full HID++ and raw-HID reconcile runs every ~30s at
//! best, so this manager follows just that one raw-HID register directly, for
//! exactly the routes the orchestrator currently knows have the capability.
//! The headset announces every press of its mute button, so a watch hears it
//! at once; the register is still re-read on a short interval, because a
//! notification sent while the watch is closed or reopening is lost, and the
//! read is what notices a headset waking. It is the switch's only reader: the
//! reconcile pass never reads it, and the orchestrator carries this watcher's
//! last reading across the snapshots a reconcile publishes.

use std::sync::Arc;
use std::time::Duration;

use openlogi_core::hid::WriteError;
use openlogi_hid::DeviceRoute;
use openlogi_hid::write::{MicMuteSignal, MicMuteWatch};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tracing::debug;

use super::shutdown::{ManagerCompletion, WatcherHandle};
use crate::hardware::HardwareContext;

/// A standalone headset the agent follows for its mic-mute switch position,
/// on one connection of it.
///
/// A new connection number is a different headset to follow: the watcher
/// stops the old one's task and starts afresh, and every event carries the
/// number its task was started under.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedHeadset {
    pub route: DeviceRoute,
    /// The orchestrator's number for the headset's current connection.
    pub connection: u64,
}

/// The headsets to follow, as the orchestrator publishes them.
pub type WatchedHeadsets = watch::Receiver<Arc<Vec<WatchedHeadset>>>;

/// How often a watched headset's mic-mute switch is re-read.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// What a followed headset reported, stamped with the headset it was
/// followed as.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MicMuteEvent {
    pub headset: WatchedHeadset,
    pub report: MicMuteReport,
}

/// One thing a followed headset reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicMuteReport {
    /// The switch reads `muted`: from a read, or a press the watch heard.
    Read { muted: bool },
    /// The headset announced it connected to or disconnected from its
    /// dongle. Its volatile settings may have reset unseen by any inventory
    /// pass, if it came back before one ran.
    ConnectionChanged,
}

/// Spawn the mic-mute watcher manager.
#[must_use]
pub fn spawn(
    hardware: HardwareContext,
    headsets: &WatchedHeadsets,
    events: mpsc::UnboundedSender<MicMuteEvent>,
) -> WatcherHandle {
    let headsets = headsets.clone();
    WatcherHandle::spawn("openlogi-mic-mute-watcher", move |shutdown| {
        manage(hardware, headsets, events, shutdown)
    })
}

async fn manage(
    hardware: HardwareContext,
    mut headsets: WatchedHeadsets,
    events: mpsc::UnboundedSender<MicMuteEvent>,
    mut shutdown: oneshot::Receiver<()>,
) -> ManagerCompletion {
    let mut tasks = Vec::new();
    loop {
        let wanted = Arc::clone(&headsets.borrow_and_update());
        sync(&hardware, &wanted, &events, &mut tasks);
        tokio::select! {
            _ = &mut shutdown => break,
            changed = headsets.changed() => {
                if changed.is_err() {
                    // The orchestrator is gone; nothing new will be wanted.
                    sync(&hardware, &[], &events, &mut tasks);
                    let _ = (&mut shutdown).await;
                    break;
                }
            }
        }
    }
    sync(&hardware, &[], &events, &mut tasks);
    ManagerCompletion::Graceful
}

/// Stop the tasks of headsets no longer wanted and start one for each new one.
fn sync(
    hardware: &HardwareContext,
    wanted: &[WatchedHeadset],
    events: &mpsc::UnboundedSender<MicMuteEvent>,
    tasks: &mut Vec<(WatchedHeadset, JoinHandle<()>)>,
) {
    tasks.retain(|(headset, task)| {
        let keep = wanted.contains(headset);
        if !keep {
            task.abort();
        }
        keep
    });
    for headset in wanted {
        if tasks.iter().any(|(watched, _)| watched == headset) {
            continue;
        }
        let task = tokio::spawn(follow_headset(
            hardware.clone(),
            headset.clone(),
            events.clone(),
        ));
        tasks.push((headset.clone(), task));
    }
}

/// Follow one headset's mic-mute switch until it is no longer wanted (the
/// task is aborted from outside).
///
/// Every [`POLL_INTERVAL`] the switch is read: through opening a watch when
/// none is open, and as a plain read beside an open one. Between reads the
/// watch reports each press as it happens. A headset that connects or
/// disconnects spends the watch, is reported, and is read again at once.
///
/// A failed read is not reported: it leaves the last known value in place
/// rather than flickering it absent on one transient miss. A headset that
/// stays unreachable is still caught — just on the slower reconcile pass,
/// which owns offline detection. An offline headset is read too: its first
/// answer is how the orchestrator learns it woke.
async fn follow_headset(
    hardware: HardwareContext,
    headset: WatchedHeadset,
    events: mpsc::UnboundedSender<MicMuteEvent>,
) {
    let route = &headset.route;
    let send = |report| {
        events
            .send(MicMuteEvent {
                headset: headset.clone(),
                report,
            })
            .is_ok()
    };
    let mut reads = tokio::time::interval(POLL_INTERVAL);
    reads.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut watch: Option<MicMuteWatch> = None;
    loop {
        let reading = tokio::select! {
            _ = reads.tick() => match &watch {
                Some(_) => hardware.read_centurion_mic_mute_status(route).await,
                None => hardware.watch_centurion_mic_mute(route).await.map(|opened| {
                    let muted = opened.muted();
                    watch = Some(opened);
                    muted
                }),
            },
            signal = next_signal(watch.as_mut()) => match signal {
                Ok(MicMuteSignal::Switched { muted }) => Ok(muted),
                Ok(MicMuteSignal::ConnectionChanged) => {
                    watch = None;
                    reads.reset_immediately();
                    if !send(MicMuteReport::ConnectionChanged) {
                        return;
                    }
                    continue;
                }
                Err(error) => {
                    debug!(%route, %error, "the mic-mute watch failed — reopening it on the next read");
                    watch = None;
                    continue;
                }
            },
        };
        match reading {
            Ok(muted) => {
                if !send(MicMuteReport::Read { muted }) {
                    return;
                }
            }
            Err(error) => {
                debug!(
                    %route,
                    %error,
                    "mic-mute read failed — keeping the last known reading"
                );
            }
        }
    }
}

/// The next signal of `watch`, or never when no watch is open.
async fn next_signal(watch: Option<&mut MicMuteWatch>) -> Result<MicMuteSignal, WriteError> {
    match watch {
        Some(watch) => watch.next().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
