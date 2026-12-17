//! What the agent's fast mic-mute watcher learns about a standalone headset,
//! independent of the slow inventory reconciliation that owns every other
//! [`StandaloneDevice`] field.
//!
//! [`crate::watchers::mic_mute`] is the only reader of a headset's switch
//! position; the inventory pass never reads it. The orchestrator owns the
//! published `mic_mute_status`: [`Orchestrator::headset_mic_mute_read`] sets
//! it from a poll, and [`Orchestrator::carry_mic_mute_status`] carries it
//! into each new snapshot. A poll only republishes the already-cached
//! snapshot, never rebuilding `AgentDevice`s or firing any of
//! `refresh_inventory_inner`'s other side effects, because the field holds no
//! sway over bindings or volatile-settings reapply.

use openlogi_core::device::StandaloneDevice;
use openlogi_hid::DeviceRoute;

use super::{InventoryState, Orchestrator};
use crate::watchers::mic_mute::WatchedHeadset;

impl Orchestrator {
    /// The headsets to poll for mic-mute switch position: those whose
    /// driver reads it, offline ones included. The dongle stays enumerated
    /// while its headset sleeps, so a poll that answers again is the first
    /// sign the headset is back — see [`Self::headset_mic_mute_read`].
    pub(super) fn watched_headsets(&self) -> Vec<WatchedHeadset> {
        self.standalone()
            .into_iter()
            .filter(|device| {
                device
                    .headset_capabilities
                    .is_some_and(|caps| caps.mic_mute_status)
            })
            .map(|device| WatchedHeadset {
                route: device.route(),
            })
            .collect()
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
    pub fn headset_mic_mute_read(&mut self, route: &DeviceRoute, muted: bool) {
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
