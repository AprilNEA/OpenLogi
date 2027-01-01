//! Handoff transaction state, owned by the Flow runtime actor.
//!
//! Nothing here performs I/O or reads the clock. The actor passes the current
//! [`Instant`] in, sends what these types decide, and drives the timers they
//! report, so every deadline rule is testable without a network or HID.
//!
//! Receiver rules:
//! - The arrival window starts when the receiver decides to accept. That is
//!   no later than the moment the sender sees the accept, so the receiver
//!   never watches for less time than the sender assumes.
//! - Losing the connection, or failing to send the accept, does not drop the
//!   transfer. The accept may still have reached the sender, so the transfer
//!   runs to its deadline.
//! - A cancel disarms the transfer only while no device has arrived. After an
//!   arrival the moved devices are usable here, so the transfer completes and
//!   reports what arrived.
//! - The cursor is placed when the first pointing device arrives, not when
//!   the whole transfer completes.
//! - A device can take longer than the window. The result goes out when the
//!   window closes, so neither computer waits, and the ledger watches for the
//!   late devices until [`LATE_ARRIVAL`]: a late pointing device still places
//!   the cursor.
//! - Once no pointing device is on its way, a crossing that starts here closes
//!   the transfer instead of waiting for its other devices.
//!
//! Sender rules:
//! - Every switch write must start before [`SwitchSchedule::may_write`] turns
//!   false: half the receiver's window after the request was sent, so the
//!   device lands while the receiver still watches. The receiver's window may
//!   open as soon as the request arrives, however long its accept takes.
//! - Once any write was attempted the sender must not cancel. The device may
//!   already be on its way, and the receiver reports the outcome.
use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU64;
use std::time::Duration;

use openlogi_core::config::FlowEdge;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use tokio::time::Instant;

use super::devices::{LocalDevices, names_pointing_device};
use super::edge::{EdgeCrossing, EntrySpot};

pub(crate) const ARM_TIMEOUT: Duration = Duration::from_secs(3);
/// Arrivals took 2 to 6 s on Linux and up to 9 s on macOS (#2358, #2546). Much
/// later, the cursor would jump under a user who moved on.
pub(crate) const LATE_ARRIVAL: Duration = Duration::from_secs(15);
pub(crate) const MAX_ARM_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const NETWORK_SLACK: Duration = Duration::from_secs(2);
/// What a wait leaves of the write window for each device that is not written
/// yet, so that one slow write does not cost the next device its turn.
const WRITE_SHARE: Duration = Duration::from_millis(250);
/// Finished incoming transfers are remembered for retransmissions.
const COMPLETED_LIMIT: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct TransferId(NonZeroU64);

impl TransferId {
    pub(crate) const fn new(raw: u64) -> Option<Self> {
        match NonZeroU64::new(raw) {
            Some(id) => Some(Self(id)),
            None => None,
        }
    }

    pub(crate) const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Debug, Default)]
pub(crate) struct IncomingLedger {
    watched: Watched,
    completed: HashMap<(PublicKey, TransferId), CompletedIncoming>,
    completion_order: VecDeque<(PublicKey, TransferId)>,
}

#[derive(Debug, Default)]
enum Watched {
    #[default]
    Nothing,
    Armed(PendingIncoming),
    /// The result was sent. The devices that missed the window can still arrive.
    Late(PendingIncoming),
}

#[derive(Debug)]
struct PendingIncoming {
    peer: PublicKey,
    transfer_id: TransferId,
    entry: EntrySpot,
    devices: Vec<PendingDevice>,
    accepted_at: Instant,
    deadline: Instant,
    entry_placed: bool,
}

#[derive(Debug)]
struct PendingDevice {
    key: PhysicalDeviceKey,
    identity: proto::DeviceIdentity,
    arrived: Option<(Duration, u64)>,
}

impl PendingIncoming {
    fn observe(
        &mut self,
        devices: &LocalDevices,
        now: Instant,
        state_revision: u64,
    ) -> Option<EntrySpot> {
        let mut entry = None;
        for expected in &mut self.devices {
            if expected.arrived.is_some() {
                continue;
            }
            let Some(arrived) = devices
                .iter()
                .find(|device| device.key() == &expected.key && device.is_here())
            else {
                continue;
            };
            expected.arrived = Some((
                now.saturating_duration_since(self.accepted_at),
                state_revision,
            ));
            // The kind of a device armed before the inventory listed it is
            // known only now.
            if arrived.is_pointing() && !self.entry_placed {
                self.entry_placed = true;
                entry = Some(self.entry);
            }
        }
        entry
    }

    fn given_up_at(&self) -> Instant {
        self.accepted_at + LATE_ARRIVAL
    }

    fn all_arrived(&self) -> bool {
        self.devices.iter().all(|device| device.arrived.is_some())
    }

    fn any_arrived(&self) -> bool {
        self.devices.iter().any(|device| device.arrived.is_some())
    }

    fn outcome_so_far(&self) -> proto::HandoffOutcome {
        if self.any_arrived() {
            proto::HandoffOutcome::Partial
        } else {
            proto::HandoffOutcome::Timeout
        }
    }
}

#[derive(Clone, Debug)]
struct CompletedIncoming {
    accept: proto::HandoffAccept,
    result: proto::HandoffResult,
}

#[derive(Debug, PartialEq)]
pub(crate) enum ArmDecision {
    Armed(proto::HandoffAccept),
    /// A retransmission of the armed transfer; its window is the time left.
    Duplicate(proto::HandoffAccept),
    /// A retransmission of a finished transfer. The accept carries a zero window,
    /// so a sender that only now sees it issues no write.
    Replay {
        accept: proto::HandoffAccept,
        result: proto::HandoffResult,
    },
    Rejected(proto::HandoffReject),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompletedTransfer {
    pub(crate) peer: PublicKey,
    pub(crate) result: proto::HandoffResult,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Observation {
    pub(crate) entry: Option<EntrySpot>,
    pub(crate) completed: Option<CompletedTransfer>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CancelOutcome {
    Disarmed,
    Ignored,
    Unknown,
}

impl IncomingLedger {
    pub(crate) fn arm(
        &mut self,
        peer: PublicKey,
        request: &proto::HandoffRequest,
        devices: &LocalDevices,
        enabled: bool,
        now: Instant,
    ) -> ArmDecision {
        let rejected = |reason, detail: &str| {
            ArmDecision::Rejected(reject(request.transfer_id, reason, detail))
        };
        if !enabled {
            return rejected(proto::HandoffRejectReason::Disabled, "Flow is disabled");
        }
        let Some((entry, transfer_id)) = request
            .entry
            .as_option()
            .and_then(|entry| EntrySpot::try_from(entry).ok())
            .zip(TransferId::new(request.transfer_id))
            .filter(|_| !request.devices.is_empty())
        else {
            return rejected(
                proto::HandoffRejectReason::NotReady,
                "invalid handoff request",
            );
        };

        if let Some(done) = self.completed.get(&(peer, transfer_id)) {
            return ArmDecision::Replay {
                accept: done.accept.clone(),
                result: done.result.clone(),
            };
        }
        if let Watched::Armed(pending) = &self.watched {
            if pending.peer == peer && pending.transfer_id == transfer_id {
                let left = pending.deadline.saturating_duration_since(now);
                return ArmDecision::Duplicate(accept(transfer_id, left));
            }
            return rejected(
                proto::HandoffRejectReason::AlreadyPending,
                "another transfer is already armed",
            );
        }

        let mut matched: Vec<PendingDevice> = Vec::with_capacity(request.devices.len());
        for requested in &request.devices {
            // A device this inventory lists online is no reason to refuse: the
            // sender read it over HID++ to prepare the switch, so the listing
            // here is out of date.
            let (key, identity) = if let Some(local) = devices.find(requested) {
                (local.key(), local.identity())
            } else if let Some(key) = devices.find_unlisted(requested) {
                (key, requested)
            } else {
                return rejected(
                    proto::HandoffRejectReason::UnknownDevice,
                    "a requested device is not configured here",
                );
            };
            if matched.iter().any(|device| device.key == *key) {
                return rejected(
                    proto::HandoffRejectReason::UnknownDevice,
                    "the request names one device twice",
                );
            }
            matched.push(PendingDevice {
                key: key.clone(),
                identity: identity.clone(),
                arrived: None,
            });
        }

        self.watched = Watched::Armed(PendingIncoming {
            peer,
            transfer_id,
            entry,
            devices: matched,
            accepted_at: now,
            deadline: now + ARM_TIMEOUT,
            entry_placed: false,
        });
        ArmDecision::Armed(accept(transfer_id, ARM_TIMEOUT))
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        match &self.watched {
            Watched::Nothing => None,
            Watched::Armed(transfer) | Watched::Late(transfer) => Some(transfer.deadline),
        }
    }

    pub(crate) fn awaits_pointer(&self) -> bool {
        let Watched::Armed(pending) = &self.watched else {
            return false;
        };
        !pending.entry_placed
            && pending
                .devices
                .iter()
                .any(|device| names_pointing_device(&device.identity))
    }

    /// A device counts only until it is given up, also when [`Self::expire`] was
    /// not called in time.
    pub(crate) fn observe(
        &mut self,
        devices: &LocalDevices,
        now: Instant,
        state_revision: u64,
    ) -> Observation {
        let transfer = match &mut self.watched {
            Watched::Armed(transfer) | Watched::Late(transfer) if now < transfer.given_up_at() => {
                transfer
            }
            _ => return Observation::default(),
        };
        let entry = transfer.observe(devices, now, state_revision);
        if !transfer.all_arrived() {
            return Observation {
                entry,
                completed: None,
            };
        }
        let completed = match std::mem::take(&mut self.watched) {
            Watched::Armed(done) => Some(self.record(&done, proto::HandoffOutcome::Arrived)),
            Watched::Nothing | Watched::Late(_) => None,
        };
        Observation { entry, completed }
    }

    pub(crate) fn expire(&mut self, now: Instant) -> Option<CompletedTransfer> {
        if self.deadline().is_none_or(|deadline| now < deadline) {
            return None;
        }
        let Watched::Armed(mut transfer) = std::mem::take(&mut self.watched) else {
            return None;
        };
        let done = self.record(&transfer, transfer.outcome_so_far());
        transfer.deadline = transfer.given_up_at();
        self.watched = Watched::Late(transfer);
        Some(done)
    }

    /// The cursor leaves, so a late device no longer places it.
    pub(crate) fn leave(&mut self) -> Option<CompletedTransfer> {
        let Watched::Armed(transfer) = std::mem::take(&mut self.watched) else {
            return None;
        };
        Some(self.record(&transfer, transfer.outcome_so_far()))
    }

    pub(crate) fn cancel(&mut self, peer: PublicKey, transfer_id: u64) -> CancelOutcome {
        let Some(transfer_id) = TransferId::new(transfer_id) else {
            return CancelOutcome::Unknown;
        };
        if let Watched::Armed(transfer) = &self.watched
            && transfer.peer == peer
            && transfer.transfer_id == transfer_id
        {
            if transfer.any_arrived() {
                return CancelOutcome::Ignored;
            }
            if let Watched::Armed(transfer) = std::mem::take(&mut self.watched) {
                self.record(&transfer, proto::HandoffOutcome::Cancelled);
            }
            return CancelOutcome::Disarmed;
        }
        // Notifications and requests use different streams. Remember even a
        // cancel whose request has not arrived, without replacing a result.
        if !self.completed.contains_key(&(peer, transfer_id)) {
            self.remember(
                peer,
                transfer_id,
                proto::HandoffResult {
                    transfer_id: transfer_id.get(),
                    outcome: proto::HandoffOutcome::Cancelled.into(),
                    ..Default::default()
                },
            );
        }
        CancelOutcome::Unknown
    }

    fn record(
        &mut self,
        pending: &PendingIncoming,
        outcome: proto::HandoffOutcome,
    ) -> CompletedTransfer {
        let result = proto::HandoffResult {
            transfer_id: pending.transfer_id.get(),
            outcome: outcome.into(),
            arrivals: pending
                .devices
                .iter()
                .map(|device| {
                    let mut arrival = proto::DeviceArrival {
                        arrived: device.arrived.is_some(),
                        elapsed_ms: device.arrived.map_or(0, |(after, _)| millis(after)),
                        state_revision: device.arrived.map(|(_, revision)| revision),
                        ..Default::default()
                    };
                    *arrival.device.get_or_insert_default() = device.identity.clone();
                    arrival
                })
                .collect(),
            ..Default::default()
        };
        self.remember(pending.peer, pending.transfer_id, result)
    }

    fn remember(
        &mut self,
        peer: PublicKey,
        transfer_id: TransferId,
        result: proto::HandoffResult,
    ) -> CompletedTransfer {
        let key = (peer, transfer_id);
        self.completed.insert(
            key,
            CompletedIncoming {
                accept: accept(transfer_id, Duration::ZERO),
                result: result.clone(),
            },
        );
        self.completion_order.push_back(key);
        if self.completion_order.len() > COMPLETED_LIMIT
            && let Some(oldest) = self.completion_order.pop_front()
        {
            self.completed.remove(&oldest);
        }
        CompletedTransfer { peer, result }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SwitchSchedule {
    write_deadline: Instant,
    give_up: Instant,
}

impl SwitchSchedule {
    /// The peer opened its window somewhere between the two instants. Writes
    /// count from the earliest, so a slow accept shortens the write window
    /// instead of moving it past the peer's; giving up counts from the
    /// latest.
    pub(crate) fn new(
        requested_at: Instant,
        accepted_at: Instant,
        accept: &proto::HandoffAccept,
    ) -> Self {
        let window = Duration::from_millis(u64::from(accept.arm_timeout_ms)).min(MAX_ARM_TIMEOUT);
        Self {
            write_deadline: requested_at + window / 2,
            give_up: accepted_at + window + NETWORK_SLACK,
        }
    }

    pub(crate) fn may_write(&self, now: Instant) -> bool {
        now < self.write_deadline
    }

    /// How long a device may wait for the user before its write, when `unwritten`
    /// devices are left with it.
    pub(crate) fn wait_until(&self, unwritten: usize) -> Instant {
        let shares = u32::try_from(unwritten).unwrap_or(u32::MAX);
        self.write_deadline - WRITE_SHARE.saturating_mul(shares)
    }

    pub(crate) const fn give_up(&self) -> Instant {
        self.give_up
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SwitchOutcome {
    NotWritten,
    Written,
    /// A device that switches hosts may leave before it acknowledges, so the write
    /// may still have taken effect.
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AfterSwitch {
    Cancel(proto::HandoffCancelReason),
    AwaitResult,
}

pub(crate) fn after_switch(
    outcomes: &[SwitchOutcome],
    unwritten: proto::HandoffCancelReason,
) -> AfterSwitch {
    if outcomes
        .iter()
        .any(|outcome| *outcome != SwitchOutcome::NotWritten)
    {
        AfterSwitch::AwaitResult
    } else {
        AfterSwitch::Cancel(unwritten)
    }
}

/// The receiver is entered through the side opposite the one the cursor left
/// by.
pub(crate) fn entry_point(crossing: &EdgeCrossing) -> proto::EntryPoint {
    let side = match crossing.side {
        FlowEdge::Left => proto::Side::Right,
        FlowEdge::Right => proto::Side::Left,
        FlowEdge::Top => proto::Side::Bottom,
        FlowEdge::Bottom => proto::Side::Top,
    };
    let mut entry = proto::EntryPoint {
        side: side.into(),
        t: crossing.t,
        ..Default::default()
    };
    let velocity = entry.velocity.get_or_insert_default();
    velocity.x = crossing.velocity.x;
    velocity.y = crossing.velocity.y;
    entry
}

fn accept(transfer_id: TransferId, window: Duration) -> proto::HandoffAccept {
    proto::HandoffAccept {
        transfer_id: transfer_id.get(),
        arm_timeout_ms: millis(window),
        ..Default::default()
    }
}

fn reject(
    transfer_id: u64,
    reason: proto::HandoffRejectReason,
    detail: &str,
) -> proto::HandoffReject {
    proto::HandoffReject {
        transfer_id,
        reason: reason.into(),
        detail: detail.to_owned(),
        ..Default::default()
    }
}

fn millis(duration: Duration) -> u32 {
    u32::try_from(duration.as_millis()).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests;
