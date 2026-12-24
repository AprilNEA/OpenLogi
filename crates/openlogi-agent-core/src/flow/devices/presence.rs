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
//! That ends when the peer's `PeerState` does not list the device, when
//! another peer holds it, or when the inventory here sees it connect. The
//! latest evidence to reach this host wins; no clocks are compared between
//! computers. The first `PeerState` of a connection says nothing about when
//! the peer got its devices, so it ends a hold but starts none.

use std::collections::HashMap;
use std::sync::Arc;

use openlogi_core::config::FlowConfig;
use openlogi_flow::generated as proto;
use openlogi_flow::identity::same_device;
use openlogi_flow::sas::PublicKey;

use super::{Holder, InventoryDevice, LocalDevice, LocalDevices};

/// The configured devices and who holds them, owned by the Flow actor.
pub(crate) struct Presence {
    config: Arc<FlowConfig>,
    devices: LocalDevices,
    /// The latest `PeerState` of each connected peer.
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

    /// Take a peer's `PeerState`. A state older than the last one is ignored:
    /// each travels on its own stream, so two can arrive out of order.
    /// Returns whether a device came here or left.
    pub(crate) fn peer_reported(&mut self, peer: PublicKey, state: proto::PeerState) -> bool {
        let last = self.reports.get(&peer);
        if last.is_some_and(|last| state.revision <= last.revision) {
            return false;
        }
        let changed = self.devices.assign_holders(|device| {
            if lists(&state.held, device) {
                let started = last.is_some_and(|last| !lists(&last.held, device));
                if started {
                    Holder::Peer(peer)
                } else {
                    device.holder
                }
            } else if device.holder == Holder::Peer(peer) {
                Holder::LetGo
            } else {
                device.holder
            }
        });
        self.reports.insert(peer, state);
        changed
    }

    /// Record that `peer` holds `held`, from a request or a result it sent.
    /// Returns whether a device left.
    pub(crate) fn peer_holds(&mut self, peer: PublicKey, held: &[proto::DeviceIdentity]) -> bool {
        self.devices.assign_holders(|device| {
            if lists(held, device) {
                Holder::Peer(peer)
            } else {
                device.holder
            }
        })
    }

    /// Forget the state of a peer whose link is lost, so its next one counts
    /// as the first of a connection. What the peer held stays: a lost link
    /// does not move a device.
    pub(crate) fn peer_lost(&mut self, peer: PublicKey) {
        self.reports.remove(&peer);
    }
}

fn lists(held: &[proto::DeviceIdentity], device: &LocalDevice) -> bool {
    held.iter()
        .any(|identity| same_device(identity, &device.identity).unwrap_or(false))
}

#[cfg(test)]
mod tests;
