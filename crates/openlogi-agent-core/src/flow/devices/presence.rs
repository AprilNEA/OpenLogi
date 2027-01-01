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
//! computers. Requests and arrivals carry the peer's state revision at the
//! observation: a newer state without the device ends the hold, even if it
//! arrived first. Old peers omit that revision, so their hold ends only after
//! they listed the device, or on a later connection. The first state of a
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

use super::{Hold, Holder, InventoryDevice, LocalDevices};
use crate::flow::handoff::{LATE_ARRIVAL, TransferId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Place {
    /// Confirmed on this host.
    Here,
    /// A request is not proof that the device left its sender.
    Coming(PublicKey),
    Peer(PublicKey),
}

#[derive(Clone, Copy, Debug)]
enum Sighting {
    Seen(Place),
    /// Counts as here until `until`. A device that did not arrive by then is
    /// taken to be where it was.
    Coming {
        from: PublicKey,
        transfer_id: TransferId,
        until: Instant,
    },
}

impl Sighting {
    fn place(self, now: Instant) -> Place {
        match self {
            Self::Seen(place) => place,
            Self::Coming { from, until, .. } if now < until => Place::Coming(from),
            Self::Coming { from, .. } => Place::Peer(from),
        }
    }
}

pub(crate) struct Presence {
    config: Arc<FlowConfig>,
    devices: LocalDevices,
    /// The latest `PeerState` on each peer's current connection.
    reports: HashMap<PublicKey, proto::PeerState>,
    /// Requests and arrivals fence out earlier states, even after a device
    /// reconnects here and replaces its peer holder with local presence.
    evidence: HashMap<(PublicKey, PhysicalDeviceKey), u64>,
    sightings: HashMap<PhysicalDeviceKey, Sighting>,
}

impl Presence {
    pub(crate) fn new(config: Arc<FlowConfig>, inventory: &[InventoryDevice]) -> Self {
        let mut presence = Self {
            devices: LocalDevices::join(&config, inventory),
            config,
            reports: HashMap::new(),
            evidence: HashMap::new(),
            sightings: HashMap::new(),
        };
        presence.note_connected();
        presence
    }

    pub(crate) const fn devices(&self) -> &LocalDevices {
        &self.devices
    }

    /// `None` when nobody saw the device yet.
    pub(crate) fn place(&self, key: &PhysicalDeviceKey, now: Instant) -> Option<Place> {
        self.sightings.get(key).map(|sighting| sighting.place(now))
    }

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
            .filter(move |key| matches!(self.place(key, now), Some(Place::Here | Place::Coming(_))))
    }

    /// A device that a peer let go of does not count: it can as well be asleep
    /// there while the inventory is late.
    fn note_connected(&mut self) {
        for device in self.devices.iter().filter(|device| device.is_reported()) {
            self.sightings
                .insert(device.key().clone(), Sighting::Seen(Place::Here));
        }
    }

    fn note(&mut self, named: &[proto::DeviceIdentity], sighting: Sighting) {
        for key in named
            .iter()
            .filter_map(|identity| self.devices.key_of(identity))
        {
            self.sightings.insert(key.clone(), sighting);
        }
    }

    fn is_coming_from(&self, peer: PublicKey, identity: &proto::DeviceIdentity) -> bool {
        self.devices
            .key_of(identity)
            .and_then(|key| self.sightings.get(key))
            .is_some_and(
                |sighting| matches!(sighting, Sighting::Coming { from, .. } if *from == peer),
            )
    }

    /// Applies from the next inventory on. Forgets where a device was that is not
    /// part of Flow any more: its next move would go unseen.
    pub(crate) fn set_config(&mut self, config: Arc<FlowConfig>) {
        self.sightings
            .retain(|key, _| config.devices().iter().any(|device| device.key() == key));
        self.evidence
            .retain(|(_, key), _| self.sightings.contains_key(key));
        self.config = config;
    }

    /// A device that connects here is held here, whatever a peer said before.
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
    /// online throughout the handoff.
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

    /// A state older than the last one is ignored: each travels on its own stream,
    /// so two can arrive out of order.
    pub(crate) fn peer_reported(&mut self, peer: PublicKey, state: proto::PeerState) -> bool {
        let last = self.reports.get(&peer);
        if last.is_some_and(|last| state.revision <= last.revision)
            || self
                .evidence
                .iter()
                .any(|((source, _), revision)| *source == peer && state.revision <= *revision)
        {
            return false;
        }
        let changed = self.devices.assign_holders(|device| {
            let started = || last.is_some_and(|last| !lists(&last.held, &device.identity));
            match (device.holder, lists(&state.held, &device.identity)) {
                (Holder::Peer { key, since }, true) if key == peer => Holder::Peer {
                    key,
                    since: Hold::Revision(match since {
                        Hold::Revision(revision) => revision.max(state.revision),
                        _ => state.revision,
                    }),
                },
                (_, true) if started() => Holder::Peer {
                    key: peer,
                    since: Hold::Revision(state.revision),
                },
                (Holder::Peer { key, since }, false)
                    if key == peer && since.released_by(state.revision) =>
                {
                    Holder::LetGo
                }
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

    pub(crate) fn peer_holds(
        &mut self,
        peer: PublicKey,
        held: &[proto::DeviceIdentity],
        state_revision: Option<u64>,
    ) -> bool {
        self.claim(
            peer,
            held,
            state_revision,
            Sighting::Seen(Place::Peer(peer)),
        )
    }

    fn claim(
        &mut self,
        peer: PublicKey,
        held: &[proto::DeviceIdentity],
        state_revision: Option<u64>,
        sighting: Sighting,
    ) -> bool {
        let held: Vec<_> = held
            .iter()
            .filter(|identity| {
                let Some(key) = self.devices.key_of(identity) else {
                    return false;
                };
                if let Some(revision) = state_revision {
                    let latest = self.evidence.entry((peer, key.clone())).or_insert(revision);
                    if revision < *latest {
                        return false;
                    }
                    *latest = revision;
                }
                true
            })
            .cloned()
            .collect();
        self.note(&held, sighting);
        let last = self.reports.get(&peer);
        self.devices.assign_holders(|device| {
            if lists(&held, &device.identity) {
                let since = state_revision.map_or(Hold::Unconfirmed, Hold::Revision);
                let since = match last {
                    Some(last) if lists(&last.held, &device.identity) => {
                        Hold::Revision(state_revision.unwrap_or(0).max(last.revision))
                    }
                    Some(last) if since.released_by(last.revision) => return Holder::LetGo,
                    _ => since,
                };
                Holder::Peer { key: peer, since }
            } else {
                device.holder
            }
        })
    }

    pub(crate) fn peer_sends(
        &mut self,
        peer: PublicKey,
        request: &proto::HandoffRequest,
        now: Instant,
    ) -> bool {
        let Some(transfer_id) = TransferId::new(request.transfer_id) else {
            return false;
        };
        let coming = Sighting::Coming {
            from: peer,
            transfer_id,
            until: now + LATE_ARRIVAL,
        };
        self.claim(peer, &request.devices, request.state_revision, coming)
    }

    /// `peer` took a request back before it switched a device: they are still
    /// there.
    pub(crate) fn peer_keeps(&mut self, peer: PublicKey, cancelled: u64) {
        let Some(cancelled) = TransferId::new(cancelled) else {
            return;
        };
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

    /// The next state counts as the connection's first. What the peer held stays,
    /// because a connection moves no device, but every state from now on is newer
    /// than the hold.
    pub(crate) fn connection_started(&mut self, peer: PublicKey) {
        self.reports.remove(&peer);
        self.evidence.retain(|(source, _), _| *source != peer);
        self.devices.assign_holders(|device| match device.holder {
            Holder::Peer { key, .. } if key == peer => Holder::Peer {
                key,
                since: Hold::PreviousConnection,
            },
            holder => holder,
        });
    }
}

fn lists(held: &[proto::DeviceIdentity], device: &proto::DeviceIdentity) -> bool {
    held.iter()
        .any(|identity| same_device(identity, device).unwrap_or(false))
}

#[cfg(test)]
mod tests;
