//! What the agent's fast mic-mute watcher learns about a standalone headset,
//! independent of the slow inventory reconciliation that owns every other
//! [`StandaloneDevice`] field.
//!
//! [`crate::watchers::mic_mute`] is the only reader of a headset's switch
//! position; the inventory pass never reads it. The orchestrator owns the
//! published `mic_mute_status`: [`Orchestrator::headset_mic_mute_event`] sets
//! it from a reading, and [`Orchestrator::carry_mic_mute_status`] carries it
//! into each new snapshot. A reading only republishes the already-cached
//! snapshot, never rebuilding `AgentDevice`s or firing any of
//! `refresh_inventory_inner`'s other side effects, because the field holds no
//! sway over bindings or volatile-settings reapply.
//!
//! Each watched headset carries the number of its current connection, which
//! [`HeadsetWatch`] advances whenever a snapshot sees the headset come
//! online or go offline, and publishes with the headset. The watcher stamps every event with the number it
//! was started under, so an event queued across a reconnect is dropped
//! rather than taken as the new connection's state.

use std::collections::HashMap;
use std::sync::Arc;

use openlogi_core::device::StandaloneDevice;
use openlogi_hid::DeviceRoute;
use tokio::sync::watch;
use tracing::debug;

use super::{InventoryState, Orchestrator, publish_arc_if_changed};
use crate::watchers::mic_mute::{MicMuteEvent, MicMuteReport, WatchedHeadset};

/// The headsets the mic-mute watcher follows, and the number of each one's
/// current connection that it stamps them with.
///
/// A headset keeps its number while consecutive snapshots agree on whether
/// it is online, and gets a fresh one when they do not, or when it first
/// appears. A headset absent from a snapshot is forgotten, so one that
/// returns is numbered afresh too.
#[derive(Debug)]
pub(super) struct HeadsetWatch {
    numbers: HashMap<DeviceRoute, u64>,
    next: u64,
    publication: watch::Sender<Arc<Vec<WatchedHeadset>>>,
}

impl HeadsetWatch {
    /// Publish to `publication`, numbering nothing yet.
    pub(super) fn new(publication: watch::Sender<Arc<Vec<WatchedHeadset>>>) -> Self {
        Self {
            numbers: HashMap::new(),
            next: 0,
            publication,
        }
    }

    /// Hand the watcher `headsets`, unless it already has exactly these.
    pub(super) fn publish(&self, headsets: Vec<WatchedHeadset>) {
        publish_arc_if_changed(&self.publication, headsets);
    }

    /// Number the headsets of `next`, the snapshot replacing `previous`.
    fn track(&mut self, previous: &[StandaloneDevice], next: &[StandaloneDevice]) {
        let mut numbers = HashMap::new();
        for device in next.iter().filter(|device| watches_mic_mute(device)) {
            let route = device.route();
            let unchanged = previous
                .iter()
                .find(|known| known.route() == route)
                .is_some_and(|known| known.online == device.online);
            let number = match self.numbers.get(&route) {
                Some(&number) if unchanged => number,
                _ => {
                    let number = self.next;
                    self.next = self.next.wrapping_add(1);
                    number
                }
            };
            numbers.insert(route, number);
        }
        self.numbers = numbers;
    }

    /// The current connection number of the headset at `route`.
    fn current(&self, route: &DeviceRoute) -> Option<u64> {
        self.numbers.get(route).copied()
    }
}

/// Whether the watcher follows `device`'s mic-mute switch: its driver reads
/// it, whether or not the headset is online.
fn watches_mic_mute(device: &StandaloneDevice) -> bool {
    device
        .headset_capabilities
        .is_some_and(|caps| caps.mic_mute_status)
}

impl Orchestrator {
    /// The headsets to poll for mic-mute switch position: those whose
    /// driver reads it, offline ones included. The dongle stays enumerated
    /// while its headset sleeps, so a poll that answers again is the first
    /// sign the headset is back — see [`Self::headset_mic_mute_read`].
    pub(super) fn watched_headsets(&self) -> Vec<WatchedHeadset> {
        self.standalone()
            .into_iter()
            .filter(watches_mic_mute)
            .filter_map(|device| {
                let route = device.route();
                let connection = self.headset_watch.current(&route)?;
                Some(WatchedHeadset { route, connection })
            })
            .collect()
    }

    /// Number the watched headsets of `next`, the snapshot about to replace
    /// the current one. Runs before `next` is published, so the watcher is
    /// handed the new numbers with it.
    pub(super) fn track_headset_connections(&mut self, next: &[StandaloneDevice]) {
        let previous = match &self.inventory {
            InventoryState::Ready { standalone, .. } => standalone.as_slice(),
            InventoryState::Pending | InventoryState::Unavailable => &[],
        };
        self.headset_watch.track(previous, next);
    }

    /// Apply what the mic-mute watcher reported about one headset.
    ///
    /// An event stamped with an earlier connection than the headset's current
    /// one is dropped: it describes a connection that has since ended. A
    /// reading lands as `headset_mic_mute_read` describes. A
    /// connection change the headset announced may be an off-and-on too
    /// quick for any inventory pass to see offline, which would skip the
    /// reconnect reapply of its volatile settings (its EQ curve), so it forces
    /// that reapply on a rescan requested now. The announcement does not say
    /// which device reconnected in a form the reapply can target, so — as
    /// for a HID++ device's own reconnect broadcast — every online device
    /// re-applies; the writes are idempotent.
    pub fn headset_mic_mute_event(&mut self, event: MicMuteEvent) {
        let MicMuteEvent { headset, report } = event;
        if self.headset_watch.current(&headset.route) != Some(headset.connection) {
            debug!(route = %headset.route, connection = headset.connection, "mic-mute event from an earlier connection dropped");
            return;
        }
        match report {
            MicMuteReport::Read { muted } => self.headset_mic_mute_read(&headset.route, muted),
            MicMuteReport::ConnectionChanged => {
                self.reapply_reconnected_on_next_refresh();
                self.shared.request_headset_rescan();
            }
        }
    }

    /// `next` with each headset's last mic-mute reading carried over from
    /// the snapshot it replaces.
    ///
    /// A reconcile classifies every standalone device from scratch, so its
    /// entries arrive with no reading; without this the switch would read
    /// absent until the watcher's next poll, on every reconcile. A headset
    /// that is offline in either snapshot carries nothing: a reading taken
    /// before it slept is not its position now, and the watcher reads it
    /// again once it is back.
    pub(super) fn carry_mic_mute_status(&self, next: &[StandaloneDevice]) -> Vec<StandaloneDevice> {
        let previous = match &self.inventory {
            InventoryState::Ready { standalone, .. } => standalone.as_slice(),
            InventoryState::Pending | InventoryState::Unavailable => &[],
        };
        next.iter()
            .cloned()
            .map(|mut device| {
                let route = device.route();
                device.mic_mute_status = previous
                    .iter()
                    .find(|known| known.online && known.route() == route)
                    .and_then(|known| known.mic_mute_status)
                    .filter(|_| device.online);
                device
            })
            .collect()
    }

    /// Record what the fast mic-mute watcher read for the headset at
    /// `route`. A route no longer in the current snapshot — the headset left
    /// between the poll starting and finishing — is silently dropped; the
    /// slow reconcile pass is authoritative for the device set either way.
    ///
    /// A headset the snapshot marks offline keeps no reading: the answer may
    /// be from a poll that started before it slept. It may also be the
    /// headset back from sleep, which only a reconcile can confirm, so one
    /// is requested now instead of at the next recovery scan.
    pub(super) fn headset_mic_mute_read(&mut self, route: &DeviceRoute, muted: bool) {
        let InventoryState::Ready { standalone, .. } = &mut self.inventory else {
            return;
        };
        let Some(device) = standalone
            .iter_mut()
            .find(|device| device.route() == *route)
        else {
            return;
        };
        if !device.online {
            self.shared.request_headset_rescan();
            return;
        }
        device.mic_mute_status = Some(muted);
        self.publish_inventory();
    }
}
