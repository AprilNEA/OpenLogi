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
    /// The devices that crossed and show where the user went: the pointing
    /// devices, or all of them when none is.
    sent: Vec<PhysicalDeviceKey>,
    /// The first of `sent` that arrived at the peer.
    leader: Option<PhysicalDeviceKey>,
    arrive_by: Instant,
    followers: Vec<Follower>,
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
            sent: sent
                .iter()
                // A claimed device can be at the peer already, which says
                // nothing about this crossing.
                .filter(|device| !device.claimed && (pointing(device) || !any_pointing))
                .map(|device| device.key.clone())
                .collect(),
            leader: None,
            arrive_by: now + LEAD_ARRIVAL,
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

    /// The entry point of the crossing.
    pub(crate) const fn entry(&self) -> &proto::EntryPoint {
        &self.entry
    }

    /// Take in where the devices are now. Returns whether one can still follow.
    pub(crate) fn observe(&mut self, presence: &Presence, now: Instant) -> bool {
        let there = |key: &PhysicalDeviceKey| presence.place(key) == Some(Place::Peer(self.peer));
        if self.leader.is_none() {
            self.leader = self.sent.iter().find(|key| there(key)).cloned();
        }
        let leads = self.leader.as_ref().map_or(now < self.arrive_by, there);
        self.followers.retain_mut(|follower| {
            let listed = presence
                .devices()
                .iter()
                .find(|device| *device.key() == follower.key);
            if !listed.is_some_and(LocalDevice::is_here) {
                follower.tried = false;
            }
            presence.place(&follower.key) == Some(Place::Here)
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
        if self.leader.is_none() {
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
