use std::{
    collections::{HashMap, HashSet},
    future::Future,
    sync::Arc,
    time::{Duration, Instant},
};

use futures_lite::{Stream, StreamExt as _};
use hidpp::{
    channel::HidppChannel,
    protocol::DeviceIndex,
    receiver::{self, Receiver},
};
use openlogi_core::device::DeviceInventory;
use tokio::time::timeout;
use tracing::warn;

use super::events::EventSubscriptionHandle;
use crate::backend::NodeInfo;
use crate::channel::route::is_receiver_pid;
use crate::host_lock::{self, ReceiverRegisterPhase};
use openlogi_device_registry::g700::{G700Link, g700_link};

use super::cache::{CacheKey, CacheOutcome, Cached};

mod bolt;
mod direct;
mod unifying;

#[cfg(test)]
pub(super) use bolt::assemble_bolt_probe;
use bolt::probe_bolt_receiver;
#[cfg(test)]
pub(super) use direct::preferred_direct_codename;
use direct::probe_direct;
use unifying::probe_unifying_receiver;
#[cfg(test)]
pub(super) use unifying::{
    assemble_unifying_device, parse_codename, probe_unifying_slot, retry_arrival_trigger,
    unifying_probe_budget,
};

/// How long a device-arrival stream may stay quiet before the receiver is taken
/// to have finished reporting. MX Master 4 (and other devices that may be
/// asleep) need a generous window to wake and respond to the arrival ping; we
/// err on the side of waiting.
const ARRIVAL_DRAIN_TIMEOUT: Duration = Duration::from_millis(1500);

/// Catches a trailing duplicate or status-update frame from the same trigger
/// burst without waiting out the full [`ARRIVAL_DRAIN_TIMEOUT`].
const ARRIVAL_COMPLETE_SETTLE: Duration = Duration::from_millis(50);

pub(super) fn arrival_wait(
    seen_distinct_slots: usize,
    expected_pairings: u8,
    idle_timeout: Duration,
) -> Duration {
    if seen_distinct_slots >= usize::from(expected_pairings) {
        idle_timeout.min(ARRIVAL_COMPLETE_SETTLE)
    } else {
        idle_timeout
    }
}

async fn collect_arrivals<Kind>(
    events: &mut (impl Stream<Item = receiver::Event<Kind>> + Unpin),
    pairing_count: u8,
    idle_timeout: Duration,
) -> Vec<receiver::DeviceConnection<Kind>> {
    let mut out = Vec::new();
    let mut seen_slots = HashSet::with_capacity(usize::from(pairing_count));
    loop {
        let wait = arrival_wait(seen_slots.len(), pairing_count, idle_timeout);
        match timeout(wait, events.next()).await {
            Ok(Some(receiver::Event::DeviceConnection(connection))) => {
                seen_slots.insert(connection.index);
                out.push(connection);
            }
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return out,
        }
    }
}

/// A Unifying receiver can transiently stall the first arrival-trigger write
/// while its previous scan settles. Retry once inside the same probe instead
/// of making the inventory ledger treat that single write as a dead channel.
const UNIFYING_TRIGGER_RETRY_DELAY: Duration = Duration::from_millis(300);

/// One device-arrival trigger addresses the receiver itself and should ACK
/// immediately. Keep each attempt well inside the enclosing receiver probe
/// budget so a slow write still retains its liveness-aware probe verdict.
const UNIFYING_TRIGGER_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(750);

/// Receiver register operations are normally answered in a few milliseconds.
/// Keep a stalled liveness/notification request from consuming the enclosing
/// receiver probe budget, so a responsive channel can still report an
/// `AliveButIncomplete` arrival replay instead of becoming an ordinary probe
/// timeout.
const RECEIVER_OPERATION_TIMEOUT: Duration = Duration::from_millis(750);

/// A receiver UID is cache metadata rather than a liveness gate. Give it a
/// shorter window so a delayed serial-number read cannot crowd out the arrival
/// replay and feature-walk budgets.
const RECEIVER_UID_TIMEOUT: Duration = Duration::from_millis(500);

/// Iterated to surface paired-but-offline devices that won't fire arrival
/// events.
const MAX_BOLT_SLOTS: u8 = openlogi_device_registry::receiver::BOLT_PAIRING_SLOTS;

/// For direct devices; receivers run under [`RECEIVER_PROBE_TIMEOUT`]. Each
/// `hidpp` request has its own timeout, but a probe makes dozens of them, so
/// without this a single unresponsive (e.g. asleep) device could hold up the
/// whole enumeration and every later event or recovery reconciliation.
///
/// A timed-out node is skipped and re-probed by the bounded two-second repair
/// deadline, and the first probe usually wakes the device so the retry succeeds
/// fast.
///
/// Sized for the Bluetooth-direct feature walk, the long pole: a ~35-entry
/// table over a link that drops individual reports, which `hidpp::device`
/// re-asks for per entry. At 6 s one lost report consumed the whole budget and
/// the walk was abandoned mid-table, surfacing as a mouse that never appeared.
///
/// A due refresh of a known device bounds its re-read by
/// [`REFRESH_WALK_BUDGET`](super::cache::REFRESH_WALK_BUDGET) instead, so that
/// a device which answered its ping does not use up this budget (#2107).
const PROBE_TIMEOUT: Duration = Duration::from_secs(25);

// A refresh is a ping, its bounded re-read, a battery read, and, once per
// connection on a keyboard, a lock-key read. Each read outside the walk is one
// request.
const _: () = assert!(
    super::cache::REFRESH_WALK_BUDGET.as_millis()
        + 3 * hidpp::channel::SEND_RESPONSE_TIMEOUT.as_millis()
        < PROBE_TIMEOUT.as_millis(),
    "a refresh must end inside the direct probe budget"
);

/// The 25 s [`PROBE_TIMEOUT`] is sized for Bluetooth-direct feature walks that
/// receivers never perform. Keeping the receiver budget tighter matters
/// because a full-budget timeout is also the detection path for a channel
/// whose input-report delivery died (observed on macOS with concurrent opens
/// of the same node: requests keep being written and answered, but the
/// replies are delivered only to the other open handle). Until the channel is
/// replaced every write on it stalls — DPI, SmartShift, ring haptics — so
/// this budget bounds that outage.
///
/// It must still fit a receiver probe's real worst case, which is NOT the
/// millisecond register reads but a paired device's full HID++ 2.0 feature
/// walk: 1.5 s arrival drain + the sequential pairing-register pass + one
/// slot's [`BOLT_SLOT_PROBE_TIMEOUT`] (10 s), as slots are probed concurrently.
/// 6 s proved too tight — a legitimate deep walk tripped the dead-delivery
/// eviction, the surfaced-empty inventory tore down capture plans, and a pinned
/// stale channel Arc then deadlocked recovery (dead buttons until restart).
/// 13 s clears the honest worst case — and only that: the wait for the
/// receiver's register phase, up to [`host_lock::RECEIVER_REGISTER_TIMEOUT`] on
/// its own, is taken before this budget starts (see [`ProbeTimeouts`]), or the
/// two together would trip it on a working receiver.
const RECEIVER_PROBE_TIMEOUT: Duration = Duration::from_secs(13);

/// Unifying wireless round-trips are slower than Bolt BTLE: some devices (e.g.
/// K540) take ~3 s for the version ping to return. Running multiple slow slots
/// concurrently can still consume the full [`RECEIVER_PROBE_TIMEOUT`] and get
/// cancelled mid-walk — the probe returns nothing rather than partial features.
/// A per-slot cap ensures each slot's feature walk is bounded independently of
/// how many other slots are being probed at the same time.  A timed-out slot
/// still surfaces in the inventory (kind + wpid from the arrival event) — it
/// just lacks capabilities / battery until the next reconciliation.
///
/// That next reconciliation only helps if the walk can finish at all. A
/// cut-off first sight caches nothing, so every retry re-runs the same walk
/// under the same budget. A K470 on a C534 Nano receiver (20 features, 4
/// reprogrammable controls, a 20 ms radio poll) sends ~35 sequential requests
/// at ~100 ms each: the previous 3.5 s cap cut it off on most passes, and the
/// keyboard stayed an unnamed device without a battery for the whole session
/// (#2444). 6 s leaves headroom for that walk. The walk runs under the
/// receiver's register phase, so a healthy phase with this walk must still end
/// inside [`host_lock::RECEIVER_REGISTER_TIMEOUT`] (asserted below).
pub(super) const UNIFYING_SLOT_PROBE_TIMEOUT: Duration = Duration::from_secs(6);

// A healthy Unifying probe holds the register phase through up to two arrival
// drains (the second when the receiver's wireless notifications start off) and
// then the slot walk. Its register replies take milliseconds. That phase must
// end before another process waiting for it gives up, and inside the
// receiver's own probe budget.
const _: () = {
    let healthy_phase =
        2 * ARRIVAL_DRAIN_TIMEOUT.as_millis() + UNIFYING_SLOT_PROBE_TIMEOUT.as_millis();
    assert!(
        healthy_phase < host_lock::RECEIVER_REGISTER_TIMEOUT.as_millis(),
        "a healthy Unifying register phase must end inside a waiter's budget"
    );
    assert!(
        healthy_phase < RECEIVER_PROBE_TIMEOUT.as_millis(),
        "a healthy Unifying register phase must end inside the receiver probe budget"
    );
};

/// With a fresh immutable probe, this path normally performs just one battery
/// read. Some Lightspeed devices occasionally omit that reply even though their
/// receiver has just emitted a live device-arrival event. Do not let that
/// optional refresh consume the full first-sight feature-walk budget or delay
/// publication of a known-online mouse on every reconciliation.
pub(super) const UNIFYING_CACHED_SLOT_PROBE_TIMEOUT: Duration = Duration::from_millis(750);

/// Bounds a single device that stops answering its feature-walk reads (seen on
/// a recent macOS IOHID stack with a new MX Master 4) so it falls back to its
/// cached / identity-only data instead of pinning its slot future forever
/// (#218). Slots walk *concurrently* (mirroring the Unifying path), so this
/// budget covers the slowest single slot rather than dividing
/// [`RECEIVER_PROBE_TIMEOUT`] across the slot count. A healthy walk is not
/// always fast either: a feature-rich device enumerates a large table one
/// round-trip per feature (the MX Master 4's 45 features take ~1–1.6 s over Bolt
/// even awake), and on high-latency USB paths (a Bolt receiver behind a KVM's
/// USB emulation) it takes several seconds — the previous 3 s cap starved every
/// slot there, so a newly paired device could never acquire model info at all.
/// 10 s is generous headroom for degraded-but-alive paths while still fitting
/// [`RECEIVER_PROBE_TIMEOUT`] after the 1.5 s arrival drain and Bolt's
/// sequential pairing-register pass.
const BOLT_SLOT_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Kept together so their composition — which waits sit inside which budget —
/// is one place to read, and one value for a test to shrink.
///
/// A receiver probe waits for the node's register phase for up to
/// `register_lock` *before* its `receiver` timeout starts, and under that budget
/// runs an `arrival_drain` and slot walks each bounded by their own slot probe
/// timeout. A direct device runs under `direct` alone.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProbeTimeouts {
    pub(crate) register_lock: Duration,
    pub(crate) receiver: Duration,
    pub(crate) direct: Duration,
    pub(crate) arrival_drain: Duration,
    pub(crate) bolt_slot_probe: Duration,
    pub(crate) unifying_slot_probe: Duration,
    pub(crate) unifying_cached_slot_probe: Duration,
}

impl ProbeTimeouts {
    pub(crate) const DEFAULT: Self = Self {
        register_lock: host_lock::RECEIVER_REGISTER_TIMEOUT,
        receiver: RECEIVER_PROBE_TIMEOUT,
        direct: PROBE_TIMEOUT,
        arrival_drain: ARRIVAL_DRAIN_TIMEOUT,
        bolt_slot_probe: BOLT_SLOT_PROBE_TIMEOUT,
        unifying_slot_probe: UNIFYING_SLOT_PROBE_TIMEOUT,
        unifying_cached_slot_probe: UNIFYING_CACHED_SLOT_PROBE_TIMEOUT,
    };
}

#[derive(Clone, Copy)]
pub(super) struct PassContext<'a> {
    pub(super) cache: &'a HashMap<CacheKey, Cached>,
    pub(super) now: Instant,
    pub(super) subscriptions: Option<&'a EventSubscriptionHandle>,
    pub(super) timeouts: &'a ProbeTimeouts,
}

impl PassContext<'_> {
    pub(super) fn settings_revision(&self, device_index: DeviceIndex) -> u64 {
        self.subscriptions.map_or(0, |subscriptions| {
            subscriptions.settings_revision(device_index)
        })
    }
}

/// Only an answered probe can publish an inventory. A partial receiver walk
/// must carry the slots the receiver did answer for.
pub(super) enum ProbeResult {
    /// The node could not be checked (budget timeout, an unanswered liveness
    /// register, a feature walk that never finished). A receiver that answered
    /// its pairing count is [`Self::Partial`] instead.
    Failed,
    /// The receiver answered a liveness register, but the only operation that
    /// can produce an authoritative device list failed. The ledger may replay
    /// its last-good snapshot briefly, but must eventually reopen the channel.
    AliveButIncomplete,
    /// The receiver answered its pairing-count register, but not every counted
    /// slot was readable. The walk is not authoritative, but the link is alive,
    /// which the ledger's channel-eviction backoff must see.
    Partial(DeviceInventory),
    /// Another OpenLogi process held the node's receiver register phase, so this
    /// probe skipped the node's I/O and has no evidence either way. A channel
    /// that was never asked cannot have failed, and must not be retired for it.
    Deferred,
    /// Every expected device was seen, or the node was rejected as a
    /// non-peripheral. The one-shot retry can stop early.
    Healthy(Option<DeviceInventory>),
    /// An authoritative Unifying arrival drain listed fewer slots than the
    /// pairing count. The one-shot retry waits for a second identical answer.
    Shortfall(DeviceInventory),
}

impl ProbeResult {
    /// Only authoritative answers count as stability evidence.
    pub(super) fn is_healthy(&self) -> bool {
        matches!(self, Self::Healthy(_) | Self::Shortfall(_))
    }

    pub(super) fn is_deferred(&self) -> bool {
        matches!(self, Self::Deferred)
    }

    pub(super) fn is_complete(&self) -> bool {
        matches!(self, Self::Healthy(_))
    }

    pub(super) fn inventory(&self) -> Option<&DeviceInventory> {
        match self {
            Self::Healthy(inventory) => inventory.as_ref(),
            Self::Shortfall(inventory) | Self::Partial(inventory) => Some(inventory),
            Self::Failed | Self::AliveButIncomplete | Self::Deferred => None,
        }
    }
}

pub(super) struct NodeProbe {
    pub(super) result: ProbeResult,
    pub(super) outcomes: Vec<CacheOutcome>,
}

impl NodeProbe {
    pub(super) fn failed() -> Self {
        Self {
            result: ProbeResult::Failed,
            outcomes: Vec::new(),
        }
    }

    /// A Unifying receiver that answered `count_pairings` but rejected the
    /// synthetic arrival trigger remains usable for existing control capture.
    fn arrival_replay_failed() -> Self {
        Self {
            result: ProbeResult::AliveButIncomplete,
            outcomes: Vec::new(),
        }
    }

    pub(super) fn deferred() -> Self {
        Self {
            result: ProbeResult::Deferred,
            outcomes: Vec::new(),
        }
    }
}

/// The wait for a receiver's register phase is time spent not talking to the
/// receiver, so it must not count against the budget the receiver's real worst
/// case was sized for: taken together, a four-second wait plus a legitimate deep
/// slot walk would have tripped the budget, and a budget timeout is a *failure*
/// — two in a row retire the channel — not a deferral.
pub(super) async fn probe_one(
    info: NodeInfo,
    channel: Arc<HidppChannel>,
    pass: PassContext<'_>,
) -> NodeProbe {
    let receiver = is_receiver_pid(info.usb.product);
    let budget = if receiver {
        pass.timeouts.receiver
    } else {
        pass.timeouts.direct
    };
    match receiver::detect(Arc::clone(&channel)) {
        Some(Receiver::Bolt(bolt)) => {
            let Some(registers) = lock_receiver_registers(&info, pass.timeouts).await else {
                return NodeProbe::deferred();
            };
            within_budget(
                budget,
                receiver,
                probe_bolt_receiver(channel, info, bolt, registers, pass),
            )
            .await
        }
        Some(Receiver::Unifying(unifying)) => {
            let Some(registers) = lock_receiver_registers(&info, pass.timeouts).await else {
                return NodeProbe::deferred();
            };
            within_budget(
                budget,
                receiver,
                probe_unifying_receiver(channel, info, unifying, registers, pass),
            )
            .await
        }
        None | Some(_) => {
            // This might be a directly-paired device (Bluetooth-direct, USB-C
            // cable): HID++ at device-index 0xff addresses the device's own
            // features. A G700 on its cable is probed through its registers,
            // which carry no software id, so it takes the node's register
            // phase the way a receiver does.
            let registers = if g700_link(info.usb) == Some(G700Link::Cable) {
                let Some(registers) = lock_receiver_registers(&info, pass.timeouts).await else {
                    return NodeProbe::deferred();
                };
                Some(registers)
            } else {
                None
            };
            within_budget(
                budget,
                receiver,
                probe_direct(channel, &info, registers.as_ref(), pass),
            )
            .await
        }
    }
}

async fn lock_receiver_registers(
    info: &NodeInfo,
    timeouts: &ProbeTimeouts,
) -> Option<ReceiverRegisterPhase> {
    host_lock::lock_receiver_registers(&info.id, timeouts.register_lock).await
}

/// Burning the whole budget — an asleep direct device, or a channel whose
/// input-report delivery died (writes accepted, replies never seen) — is
/// "couldn't check", not "nothing there".
async fn within_budget(
    budget: Duration,
    receiver: bool,
    probe: impl Future<Output = NodeProbe>,
) -> NodeProbe {
    if let Ok(probe) = timeout(budget, probe).await {
        return probe;
    }
    warn!(
        ?budget,
        receiver, "device probe timed out — treating as a failed probe"
    );
    NodeProbe::failed()
}
