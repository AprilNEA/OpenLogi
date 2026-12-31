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
//!
//! The same evidence says where each device was last known to be, its [`Place`].
//! A device keeps it while it sleeps, also when the inventory no longer lists
//! it, as with a Bluetooth device that disconnected.

use std::collections::HashMap;
use std::sync::Arc;

use openlogi_core::config::{FlowConfig, FlowDevice, FlowPeerName};
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::generated as proto;
use openlogi_flow::identity::same_device;
use openlogi_flow::sas::PublicKey;
use tokio::time::Instant;

use super::{Holder, InventoryDevice, LocalDevices};
use crate::flow::handoff::LATE_ARRIVAL;

/// The computer a device was last known to be on, connected or not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// This host, or a peer sent it here and it has yet to arrive.
    Here,
    /// The peer.
    Peer(PublicKey),
}

/// What a device's [`Place`] is known from.
#[derive(Clone, Copy, Debug)]
enum Sighting {
    /// The device connected here, or a peer said that it has it.
    Seen(Place),
    /// A peer asked to send the device here. It counts as here until `until`.
    /// One that did not arrive by then is taken to be where it was.
    Coming {
        from: PublicKey,
        transfer_id: u64,
        until: Instant,
    },
}

impl Sighting {
    fn place(self, now: Instant) -> Place {
        match self {
            Self::Seen(place) => place,
            Self::Coming { until, .. } if now < until => Place::Here,
            Self::Coming { from, .. } => Place::Peer(from),
        }
    }
}

/// The configured devices and who holds them, owned by the Flow actor.
pub(crate) struct Presence {
    config: Arc<FlowConfig>,
    devices: LocalDevices,
    /// The latest `PeerState` on each peer's current connection.
    reports: HashMap<PublicKey, proto::PeerState>,
    /// The last sighting of every device that was seen somewhere.
    sightings: HashMap<PhysicalDeviceKey, Sighting>,
}

impl Presence {
    /// Start from the inventory alone; no peer has reported yet.
    pub(crate) fn new(config: Arc<FlowConfig>, inventory: &[InventoryDevice]) -> Self {
        let mut presence = Self {
            devices: LocalDevices::join(&config, inventory),
            config,
            reports: HashMap::new(),
            sightings: HashMap::new(),
        };
        presence.note_connected();
        presence
    }

    /// The configured devices, with who holds them applied.
    pub(crate) const fn devices(&self) -> &LocalDevices {
        &self.devices
    }

    /// Where the device was last known to be. `None` when nobody saw it yet.
    pub(crate) fn place(&self, key: &PhysicalDeviceKey, now: Instant) -> Option<Place> {
        self.sightings.get(key).map(|sighting| sighting.place(now))
    }

    /// The devices last known to be here that can be sent to `peer`.
    pub(crate) fn resting_here(
        &self,
        peer: &FlowPeerName,
        now: Instant,
    ) -> impl Iterator<Item = &PhysicalDeviceKey> {
        self.config
            .devices()
            .iter()
            .filter(|device| device.peer_slot(peer.as_str()).is_some())
            .map(FlowDevice::key)
            .filter(move |key| self.place(key, now) == Some(Place::Here))
    }

    /// Note the devices that connected here. One that a peer let go of does not
    /// count: it can as well be asleep there while the inventory is late.
    fn note_connected(&mut self) {
        for device in self.devices.iter().filter(|device| device.is_reported()) {
            self.sightings
                .insert(device.key().clone(), Sighting::Seen(Place::Here));
        }
    }

    /// Note the devices a peer named.
    fn note(&mut self, named: &[proto::DeviceIdentity], sighting: Sighting) {
        for key in named
            .iter()
            .filter_map(|identity| self.devices.key_of(identity))
        {
            self.sightings.insert(key.clone(), sighting);
        }
    }

    /// Whether `peer` asked to send the device here and it did not arrive yet.
    fn is_coming_from(&self, peer: PublicKey, identity: &proto::DeviceIdentity) -> bool {
        self.devices
            .key_of(identity)
            .and_then(|key| self.sightings.get(key))
            .is_some_and(
                |sighting| matches!(sighting, Sighting::Coming { from, .. } if *from == peer),
            )
    }

    /// Use `config` from the next inventory on. What is known about a device
    /// stays, unless the device is not part of Flow any more: its next move
    /// would go unseen.
    pub(crate) fn set_config(&mut self, config: Arc<FlowConfig>) {
        self.sightings
            .retain(|key, _| config.devices().iter().any(|device| device.key() == key));
        self.config = config;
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
        self.note_connected();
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
        self.note_connected();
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
            let started = || last.is_some_and(|last| !lists(&last.held, &device.identity));
            match (device.holder, lists(&state.held, &device.identity)) {
                (Holder::Peer { key, .. }, true) if key == peer => confirmed(peer),
                (_, true) if started() => confirmed(peer),
                (holder, false) if holder == confirmed(peer) => Holder::LetGo,
                (holder, _) => holder,
            }
        });
        if let Some(last) = last {
            // A state can be older than the request that sends the device here.
            let mut started = state.held.clone();
            started.retain(|identity| {
                !lists(&last.held, identity) && !self.is_coming_from(peer, identity)
            });
            self.note(&started, Sighting::Seen(Place::Peer(peer)));
        }
        self.reports.insert(peer, state);
        changed
    }

    /// Record that `peer` holds `held`, from a request or a result it sent.
    /// Returns whether a device left.
    pub(crate) fn peer_holds(&mut self, peer: PublicKey, held: &[proto::DeviceIdentity]) -> bool {
        self.note(held, Sighting::Seen(Place::Peer(peer)));
        let last = self.reports.get(&peer);
        self.devices.assign_holders(|device| {
            if lists(held, &device.identity) {
                Holder::Peer {
                    key: peer,
                    confirmed: last.is_some_and(|last| lists(&last.held, &device.identity)),
                }
            } else {
                device.holder
            }
        })
    }

    /// Record that `peer` holds the devices of `request`, accepted at `now`, and
    /// is about to send them here. Returns whether a device left.
    pub(crate) fn peer_sends(
        &mut self,
        peer: PublicKey,
        request: &proto::HandoffRequest,
        now: Instant,
    ) -> bool {
        let changed = self.peer_holds(peer, &request.devices);
        let coming = Sighting::Coming {
            from: peer,
            transfer_id: request.transfer_id,
            until: now + LATE_ARRIVAL,
        };
        self.note(&request.devices, coming);
        changed
    }

    /// `peer` took a request back before it switched a device: they are still
    /// there.
    pub(crate) fn peer_keeps(&mut self, peer: PublicKey, cancelled: u64) {
        for sighting in self.sightings.values_mut() {
            if let Sighting::Coming {
                from, transfer_id, ..
            } = *sighting
                && from == peer
                && transfer_id == cancelled
            {
                *sighting = Sighting::Seen(Place::Peer(peer));
            }
        }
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

fn lists(held: &[proto::DeviceIdentity], device: &proto::DeviceIdentity) -> bool {
    held.iter()
        .any(|identity| same_device(identity, device).unwrap_or(false))
}

#[cfg(test)]
mod tests;
