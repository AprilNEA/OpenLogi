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
//!   not asked again and again. A device that a transfer did not get to was not
//!   tried.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use openlogi_core::config::FlowPeerName;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use tokio::time::Instant;

use super::devices::{
    LocalDevice, LocalDevices, OutgoingDevice, Place, Presence, names_pointing_device,
};
use super::handoff::LATE_ARRIVAL;

/// Preparing and requesting the transfer comes before the peer starts to count
/// [`LATE_ARRIVAL`].
const LEAD_ARRIVAL: Duration = LATE_ARRIVAL.saturating_add(Duration::from_secs(5));

#[derive(Debug)]
pub(crate) struct FollowUp {
    peer: PublicKey,
    entry: proto::EntryPoint,
    lead: Lead,
    followers: Vec<Follower>,
    /// Goes with the plan; see [`Self::validity`].
    valid: Arc<AtomicBool>,
}

/// The device that shows where the user went.
#[derive(Debug)]
enum Lead {
    Awaited {
        sent: Vec<PhysicalDeviceKey>,
        deadline: Instant,
    },
    Arrived(PhysicalDeviceKey),
}

#[derive(Debug)]
pub(crate) struct Validity(Weak<AtomicBool>);

impl Validity {
    pub(crate) fn stands(&self) -> bool {
        self.0
            .upgrade()
            .is_some_and(|active| active.load(Ordering::Acquire))
    }
}

#[derive(Debug)]
struct Follower {
    key: PhysicalDeviceKey,
    attempt: Attempt,
}

#[derive(Debug, PartialEq, Eq)]
enum Attempt {
    Ready,
    Pending,
    Tried,
}

#[derive(Clone, Copy)]
pub(crate) enum AttemptOutcome {
    Finished,
    Withdrawn,
}

impl FollowUp {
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
            valid: Arc::new(AtomicBool::new(true)),
            followers: resting
                .map(|key| Follower {
                    key: key.clone(),
                    attempt: Attempt::Ready,
                })
                .collect(),
        }
    }

    /// If only the keyboard arrives, it must return to the mouse. The incoming
    /// mouse pauses this reverse plan until its arrival or arrival deadline.
    pub(crate) fn receiving(
        peer: PublicKey,
        request: &proto::HandoffRequest,
        devices: &LocalDevices,
    ) -> Option<Self> {
        let leader = request
            .devices
            .iter()
            .find(|id| names_pointing_device(id))?;
        Some(Self {
            peer,
            entry: request.entry.as_option()?.clone(),
            lead: Lead::Arrived(devices.key_of(leader)?.clone()),
            followers: Vec::new(),
            valid: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(crate) const fn peer(&self) -> PublicKey {
        self.peer
    }

    /// Dropping the plan withdraws the validity.
    pub(crate) fn validity(&self) -> Validity {
        Validity(Arc::downgrade(&self.valid))
    }

    pub(crate) const fn entry(&self) -> &proto::EntryPoint {
        &self.entry
    }

    /// A keyboard already on its way here can miss a crossing started here.
    pub(crate) fn include<'a>(&mut self, resting: impl Iterator<Item = &'a PhysicalDeviceKey>) {
        for key in resting {
            if !self.followers.iter().any(|follower| follower.key == *key) {
                self.followers.push(Follower {
                    key: key.clone(),
                    attempt: Attempt::Ready,
                });
            }
        }
    }

    /// Returns whether the crossing can still have followers, including ones
    /// whose request has not arrived yet.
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
            Lead::Arrived(leader) => {
                there(leader) || presence.place(leader, now) == Some(Place::Coming(self.peer))
            }
        };
        let active = matches!(&self.lead, Lead::Arrived(leader) if there(leader)
            && !presence.devices().iter().any(|device| device.key() == leader && device.is_here()));
        self.valid.store(active, Ordering::Release);
        self.followers.retain_mut(|follower| {
            let listed = presence
                .devices()
                .iter()
                .find(|device| *device.key() == follower.key);
            if !listed.is_some_and(LocalDevice::is_here) {
                follower.attempt = Attempt::Ready;
            }
            matches!(
                presence.place(&follower.key, now),
                Some(Place::Here | Place::Coming(_))
            ) && !listed.is_some_and(LocalDevice::is_pointing)
        });
        leads
    }

    /// A withdrawn transfer wrote nothing. Only its pending devices regain
    /// their attempt, not devices that already failed on this connection.
    pub(crate) fn sent(&mut self, outcome: AttemptOutcome) {
        for follower in &mut self.followers {
            if follower.attempt == Attempt::Pending {
                follower.attempt = match outcome {
                    AttemptOutcome::Withdrawn => Attempt::Ready,
                    AttemptOutcome::Finished => Attempt::Tried,
                };
            }
        }
    }

    /// `device` never had its turn in a transfer that moved others, so it is due
    /// again. Each such transfer moves at least one device, so this ends.
    pub(crate) fn missed(&mut self, device: &PhysicalDeviceKey) {
        self.followers.retain(|follower| follower.key != *device);
        self.followers.push(Follower {
            key: device.clone(),
            attempt: Attempt::Ready,
        });
    }

    pub(crate) fn take_due(
        &mut self,
        presence: &Presence,
        name: &FlowPeerName,
    ) -> Vec<OutgoingDevice> {
        if !self.valid.load(Ordering::Acquire) || !matches!(self.lead, Lead::Arrived(_)) {
            return Vec::new();
        }
        let mut due = presence.devices().outgoing(name);
        due.retain(|device| {
            let untried = self
                .followers
                .iter_mut()
                .find(|follower| follower.key == device.key && follower.attempt == Attempt::Ready);
            match untried {
                Some(follower) if !device.claimed => {
                    follower.attempt = Attempt::Pending;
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
