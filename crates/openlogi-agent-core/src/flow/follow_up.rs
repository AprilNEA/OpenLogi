//! Sending on the devices that missed a crossing.
//!
//! A keyboard that sleeps while the mouse crosses cannot be switched, and it
//! wakes on the computer it was on. [`FollowUp`] remembers such devices after a
//! crossing and says when to send them: once a device that crossed arrived at
//! the peer, and for as long as that one stays there.
//!
//! - Only a device last known to be here, or on its way here, follows. The user
//!   can bring one from another computer with its Easy-Switch key, and wants it
//!   here then.
//! - A pointing device does not follow. It can cross the edge by itself, and
//!   its arrival would move the cursor of a user who is at the peer already.
//! - Each device is tried once per connection, so one that cannot switch is
//!   not asked again and again.

use std::sync::{Arc, Weak};
use std::time::Duration;

use openlogi_core::config::FlowPeerName;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use tokio::time::Instant;

use super::devices::{LocalDevice, OutgoingDevice, Place, Presence, names_pointing_device};
use super::handoff::LATE_ARRIVAL;

/// How long after a crossing its devices have to arrive for the others to
/// follow. Preparing and requesting the transfer comes before the peer starts
/// to count [`LATE_ARRIVAL`].
const LEAD_ARRIVAL: Duration = LATE_ARRIVAL.saturating_add(Duration::from_secs(5));

/// The devices to send after the crossing they missed.
#[derive(Debug)]
pub(crate) struct FollowUp {
    peer: PublicKey,
    entry: proto::EntryPoint,
    lead: Lead,
    followers: Vec<Follower>,
    /// Goes with the plan; see [`Self::validity`].
    valid: Arc<()>,
}

/// The device that shows where the user went.
#[derive(Debug)]
enum Lead {
    /// None of the devices that crossed arrived yet: the pointing devices, or
    /// all of them when none is.
    Awaited {
        sent: Vec<PhysicalDeviceKey>,
        deadline: Instant,
    },
    /// The first of them that arrived at the peer.
    Arrived(PhysicalDeviceKey),
}

/// Whether the plan that a transfer belongs to still stands.
#[derive(Debug)]
pub(crate) struct Validity(Weak<()>);

impl Validity {
    /// Whether the devices should still follow.
    pub(crate) fn stands(&self) -> bool {
        self.0.strong_count() > 0
    }
}

#[derive(Debug)]
struct Follower {
    key: PhysicalDeviceKey,
    /// Whether it was sent since it last connected here.
    tried: bool,
}

impl FollowUp {
    /// Start after a crossing toward `peer` that sends `sent`. `resting` are
    /// the devices last known to be here that can be sent there.
    pub(crate) fn new<'a>(
        peer: PublicKey,
        entry: proto::EntryPoint,
        sent: &[OutgoingDevice],
        resting: impl Iterator<Item = &'a PhysicalDeviceKey>,
        now: Instant,
    ) -> Self {
        let pointing = |device: &&OutgoingDevice| names_pointing_device(&device.identity);
        let any_pointing = sent.iter().any(|device| pointing(&device));
        Self {
            peer,
            entry,
            lead: Lead::Awaited {
                sent: sent
                    .iter()
                    // A claimed device can be at the peer already, which says
                    // nothing about this crossing.
                    .filter(|device| !device.claimed && (pointing(device) || !any_pointing))
                    .map(|device| device.key.clone())
                    .collect(),
                deadline: now + LEAD_ARRIVAL,
            },
            valid: Arc::default(),
            followers: resting
                .map(|key| Follower {
                    key: key.clone(),
                    tried: false,
                })
                .collect(),
        }
    }

    /// The computer the devices follow to.
    pub(crate) const fn peer(&self) -> PublicKey {
        self.peer
    }

    /// Tells a transfer that sends devices for this plan whether it still
    /// should. Dropping the plan withdraws it.
    pub(crate) fn validity(&self) -> Validity {
        Validity(Arc::downgrade(&self.valid))
    }

    /// The entry point of the crossing.
    pub(crate) const fn entry(&self) -> &proto::EntryPoint {
        &self.entry
    }

    /// Take in where the devices are now. Returns whether one can still follow.
    pub(crate) fn observe(&mut self, presence: &Presence, now: Instant) -> bool {
        let there =
            |key: &PhysicalDeviceKey| presence.place(key, now) == Some(Place::Peer(self.peer));
        if let Lead::Awaited { sent, deadline } = &self.lead
            && now < *deadline
            && let Some(first) = sent.iter().find(|key| there(key))
        {
            self.lead = Lead::Arrived(first.clone());
        }
        let leads = match &self.lead {
            Lead::Awaited { deadline, .. } => now < *deadline,
            Lead::Arrived(leader) => there(leader),
        };
        self.followers.retain_mut(|follower| {
            let listed = presence
                .devices()
                .iter()
                .find(|device| *device.key() == follower.key);
            if !listed.is_some_and(LocalDevice::is_here) {
                follower.tried = false;
            }
            presence.place(&follower.key, now) == Some(Place::Here)
                && !listed.is_some_and(LocalDevice::is_pointing)
        });
        leads && !self.followers.is_empty()
    }

    /// The devices to send to the peer `name` now. Each counts as tried.
    pub(crate) fn take_due(
        &mut self,
        presence: &Presence,
        name: &FlowPeerName,
    ) -> Vec<OutgoingDevice> {
        let Lead::Arrived(leader) = &self.lead else {
            return Vec::new();
        };
        // The peer no longer lists the leader but the inventory here does. It
        // is asleep there, or it came back unseen and must not be left alone.
        if presence
            .devices()
            .iter()
            .any(|device| device.key() == leader && device.is_here())
        {
            return Vec::new();
        }
        let mut due = presence.devices().outgoing(name);
        due.retain(|device| {
            let untried = self
                .followers
                .iter_mut()
                .find(|follower| follower.key == device.key && !follower.tried);
            match untried {
                Some(follower) if !device.claimed => {
                    follower.tried = true;
                    true
                }
                _ => false,
            }
        });
        due
    }
}

#[cfg(test)]
mod tests;
