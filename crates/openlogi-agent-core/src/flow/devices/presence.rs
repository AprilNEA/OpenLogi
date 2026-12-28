//! Which computer holds each Flow device.
//!
//! The inventory notices late that a device left, and can miss it. Alone it
//! lets this host offer a device that is gone and refuse one that is on its
//! way. [`Presence`] therefore joins it with what the peers say. A peer holds
//! a device once
//!
//! - its `PeerState` starts to list the device,
//! - its `HandoffRequest` names the device, which the peer read over HID++ to
//!   prepare the switch, or
//! - its `HandoffResult` says that the device arrived there.
//!
//! That ends when the peer's `PeerState` stops listing the device, when
//! another peer holds it, or this host confirms that it reconnected.
//!
//! States, requests and results travel on separate streams, so they can arrive
//! in another order than they were sent, and no clocks are compared between
//! computers. A state without the device therefore ends a hold only after the
//! peer listed the device, or on a later connection. The first state of a
//! connection does not say when the peer got its devices, so it starts none.

use std::collections::HashMap;
use std::sync::Arc;

use openlogi_core::config::FlowConfig;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::generated as proto;
use openlogi_flow::identity::same_device;
use openlogi_flow::sas::PublicKey;

use super::{Holder, InventoryDevice, LocalDevice, LocalDevices};

/// The configured devices and who holds them, owned by the Flow actor.
pub(crate) struct Presence {
    config: Arc<FlowConfig>,
    devices: LocalDevices,
    /// The latest `PeerState` on each peer's current connection.
    reports: HashMap<PublicKey, proto::PeerState>,
}

impl Presence {
    /// Start from the inventory alone; no peer has reported yet.
    pub(crate) fn new(config: Arc<FlowConfig>, inventory: &[InventoryDevice]) -> Self {
        Self {
            devices: LocalDevices::join(&config, inventory),
            config,
            reports: HashMap::new(),
        }
    }

    /// The configured devices, with who holds them applied.
    pub(crate) const fn devices(&self) -> &LocalDevices {
        &self.devices
    }

    /// Take a new inventory. A device that connects here is held here,
    /// whatever a peer said before.
    pub(crate) fn inventory_changed(&mut self, inventory: &[InventoryDevice]) {
        let joined = LocalDevices::join(&self.config, inventory);
        let before = std::mem::replace(&mut self.devices, joined);
        self.devices.assign_holders(|device| {
            match before.iter().find(|other| other.key() == device.key()) {
                Some(previous) if previous.online || !device.online => previous.holder,
                _ => Holder::Unclaimed,
            }
        });
    }

    /// A verified radio link is fresh evidence even when the inventory stayed
    /// online throughout the handoff. Publish the local hold to peers.
    pub(crate) fn local_arrived(&mut self, key: &PhysicalDeviceKey) {
        if let Some(device) = self
            .devices
            .listed
            .iter_mut()
            .find(|device| device.key() == key)
        {
            device.online = true;
            device.holder = Holder::Unclaimed;
        }
    }

    /// Take a peer's `PeerState`. A state older than the last one is ignored:
    /// each travels on its own stream, so two can arrive out of order.
    /// Returns whether a device came here or left.
    pub(crate) fn peer_reported(&mut self, peer: PublicKey, state: proto::PeerState) -> bool {
        let last = self.reports.get(&peer);
        if last.is_some_and(|last| state.revision <= last.revision) {
            return false;
        }
        let changed = self.devices.assign_holders(|device| {
            let started = || last.is_some_and(|last| !lists(&last.held, device));
            match (device.holder, lists(&state.held, device)) {
                (Holder::Peer { key, .. }, true) if key == peer => confirmed(peer),
                (_, true) if started() => confirmed(peer),
                (holder, false) if holder == confirmed(peer) => Holder::LetGo,
                (holder, _) => holder,
            }
        });
        self.reports.insert(peer, state);
        changed
    }

    /// Record that `peer` holds `held`, from a request or a result it sent.
    /// Returns whether a device left.
    pub(crate) fn peer_holds(&mut self, peer: PublicKey, held: &[proto::DeviceIdentity]) -> bool {
        let last = self.reports.get(&peer);
        self.devices.assign_holders(|device| {
            if lists(held, device) {
                Holder::Peer {
                    key: peer,
                    confirmed: last.is_some_and(|last| lists(&last.held, device)),
                }
            } else {
                device.holder
            }
        })
    }

    /// A new connection with `peer` starts, after a lost link or in place of
    /// another connection. The next state counts as its first. What the peer
    /// held stays, because a connection moves no device, but every state from
    /// now on is newer than the hold.
    pub(crate) fn connection_started(&mut self, peer: PublicKey) {
        self.reports.remove(&peer);
        self.devices.assign_holders(|device| match device.holder {
            Holder::Peer { key, .. } if key == peer => confirmed(peer),
            holder => holder,
        });
    }
}

/// A hold that a state without the device ends.
const fn confirmed(key: PublicKey) -> Holder {
    Holder::Peer {
        key,
        confirmed: true,
    }
}

fn lists(held: &[proto::DeviceIdentity], device: &LocalDevice) -> bool {
    held.iter()
        .any(|identity| same_device(identity, &device.identity).unwrap_or(false))
}

#[cfg(test)]
mod tests;
