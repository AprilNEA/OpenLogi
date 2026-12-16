use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hidpp::channel::HidppChannel;
use hidpp::feature::CreatableFeature;
use hidpp::feature::device_information::DeviceInformationFeature;
use hidpp::feature::root::RootFeature;
use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus};

use super::events::{EventFeatureIndices, EventSubscriptionHandle};
use super::features::{
    BatteryProbe, BatteryRead, KnownTable, ProbedFeatures, ProbedProtocol, Refresh, Refreshed,
    TABLE_REWALK_INTERVAL, probe_features, read_battery, refresh_features,
};
use crate::backend::NodeId;
use crate::channel::route::DeviceRoute;
use crate::host_lock::ReceiverRegisterPhase;

/// How long a device's probe is reused before a fresh read.
/// The expensive part of a probe (the `enumerate_features` feature-table walk)
/// reads *immutable* data — model, capabilities, marketing type — so it never
/// needs re-reading for a known device. A due refresh pings the device, the
/// liveness check (#1979), then compares the table's head and the unit
/// ([`KnownTable`]); only a moved head, another unit, or a walk older than
/// [`TABLE_REWALK_INTERVAL`], walks the table again, the self-healing pass for
/// a firmware update reshuffling it.
/// The volatile battery does NOT ride this window: cache hits re-read it every
/// reconciliation through the memoized feature index (see [`read_battery`]).
/// Elapsed time rather than scan count preserves cache freshness now that
/// event-driven scans are intentionally irregular.
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// How long a due refresh may re-read a known device after the device answered
/// its ping (see [`refresh_features`]): the comparison of its table head and
/// unit with the cached walk, and the walk itself when they differ, together.
///
/// Cutting the re-read short costs only a deferred self-heal, because the cache
/// already holds the data. The budget must end inside the direct probe's own
/// budget, with room for the ping before it and the battery and lock-key reads
/// after it. A probe cut off by the direct budget counts as a failure, and two
/// failures retire the channel. A receiver slot cut off here gets the same
/// cached data as one cut off by its own slot budget.
pub(super) const REFRESH_WALK_BUDGET: Duration = Duration::from_secs(8);

/// Stable identity used to memoize a device's probe across `enumerate` ticks.
/// Keyed on the device's *own* identity (never its slot) so a re-paired or
/// moved device can't inherit another device's cached probe.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum CacheKey {
    /// Bolt: the unit id from the pairing register (cheap, read every tick).
    Bolt { unit_id: [u8; 4] },
    /// Unifying: keyed on the full receiver serial number + pairing slot.
    /// Using the complete serial (not just a prefix) avoids collisions between
    /// two receivers whose serials share a common prefix (e.g. "DA2699E1" and
    /// "DA2604F2" share "DA2").
    UnifyingSlot { receiver_uid: String, slot: u8 },
    /// Direct (Bluetooth/USB): the OS-assigned HID node id (macOS registry-entry
    /// id, Linux dev path, Windows interface path). Unique *per node*, so two
    /// units of the same model never collide, and stable while connected so the
    /// cache still hits across ticks.
    Direct(NodeId),
}

/// Enumeration ticks a device may be missing before its cache entry is evicted.
/// A small grace rides out a transient receiver timeout without dropping the
/// device's memoized data.
pub(super) const CACHE_MISS_GRACE: u8 = 3;

/// The physical unit behind a direct device, as its `0x0003` DeviceInformation
/// reports it: what ties a device back to the walk it made on a node it has
/// since left.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct UnitIdentity {
    unit_id: [u8; 4],
    model_ids: [u16; 3],
}

impl UnitIdentity {
    /// `None` for an all-zero unit id, which tells no two units apart.
    pub(super) fn new(unit_id: [u8; 4], model_ids: [u16; 3]) -> Option<Self> {
        (unit_id != [0; 4]).then_some(Self { unit_id, model_ids })
    }

    /// The identity a completed walk read, if it read a usable one.
    pub(super) fn of(probe: &ProbedFeatures) -> Option<Self> {
        let info = probe.model_info.as_ref()?;
        Self::new(info.unit_id, info.model_ids)
    }

    /// The unit the device at `slot` reports through `0x0003`, or `None`
    /// when it does not answer, has no DeviceInformation, or reports an
    /// all-zero unit id.
    ///
    /// Two requests, with no protocol ping first: the root lookup answers
    /// only from a live HID++ 2.0 device.
    pub(super) async fn read(channel: &Arc<HidppChannel>, slot: u8) -> Option<Self> {
        let root = RootFeature::new(Arc::clone(channel), slot, 0);
        let entry = root
            .get_feature(DeviceInformationFeature::ID)
            .await
            .ok()??;
        let feature = DeviceInformationFeature::new(Arc::clone(channel), slot, entry.index);
        let info = feature.get_device_info().await.ok()?;
        Self::new(info.unit_id, info.model_id)
    }
}

/// How many departed direct devices keep their walk for a reconnect.
const DEPARTED_CAPACITY: usize = 16;

/// The completed walks of direct devices whose OS node has gone, by unit.
///
/// A Bluetooth device that powers off and back on returns on a new node — a
/// new macOS registry entry, a new hidraw path — so the
/// [`CacheKey::Direct`] entry it left can never hit again, and is evicted once
/// the node stays missing. Without this, every power-on walked the whole
/// feature table again, one request per feature and per control, before the
/// device could be published and its volatile settings (wheel inversion, DPI,
/// SmartShift) re-applied. Kept here, the walk is served after the
/// two-request identity read that proves the unit.
#[derive(Default)]
pub(super) struct DepartedUnits {
    entries: Vec<(UnitIdentity, Cached)>,
}

impl DepartedUnits {
    /// Keep an evicted direct device's walk, replacing the unit's older one;
    /// at capacity the least recently probed unit makes room.
    pub(super) fn keep(&mut self, cached: Cached) {
        let Some(identity) = UnitIdentity::of(&cached.probe) else {
            return;
        };
        self.entries.retain(|(known, _)| *known != identity);
        if self.entries.len() >= DEPARTED_CAPACITY
            && let Some(oldest) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, (_, entry))| entry.probed_at)
                .map(|(at, _)| at)
        {
            self.entries.swap_remove(oldest);
        }
        self.entries.push((identity, cached));
    }

    fn get(&self, identity: UnitIdentity) -> Option<&Cached> {
        self.entries
            .iter()
            .find_map(|(known, entry)| (*known == identity).then_some(entry))
    }

    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// The direct-device walks a node that is new to the cache could be the
/// return of: entries still aging out under the node they were read on, and
/// [`DepartedUnits`] past that.
#[derive(Clone, Copy)]
pub(super) struct DirectWalks<'a> {
    pub(super) cache: &'a HashMap<CacheKey, Cached>,
    pub(super) departed: &'a DepartedUnits,
}

impl<'a> DirectWalks<'a> {
    /// Whether any walk could match, so a node with nothing to match skips
    /// the identity read.
    pub(super) fn any(self) -> bool {
        !self.departed.is_empty() || self.direct_units().next().is_some()
    }

    /// The most recent walk of `identity`.
    pub(super) fn of_unit(self, identity: UnitIdentity) -> Option<&'a Cached> {
        self.direct_units()
            .filter(|(unit, _)| *unit == identity)
            .map(|(_, entry)| entry)
            .max_by_key(|entry| entry.probed_at)
            .or_else(|| self.departed.get(identity))
    }

    /// The cached direct-device walks that read a usable unit identity.
    fn direct_units(self) -> impl Iterator<Item = (UnitIdentity, &'a Cached)> {
        self.cache
            .iter()
            .filter(|(key, _)| matches!(key, CacheKey::Direct(_)))
            .filter_map(|(_, entry)| Some((UnitIdentity::of(&entry.probe)?, entry)))
    }
}

/// A memoized probe result plus the instant it was taken.
#[derive(Clone)]
pub(super) struct Cached {
    pub(super) probe: ProbedFeatures,
    /// Which battery feature this device exposes and its runtime index, captured
    /// by the full probe. Lets cache hits re-read the volatile battery in one
    /// round-trip — no `Device::new` ping, no table walk. `None` when the device
    /// exposes no battery source [`BatteryProbe`] knows.
    pub(super) battery: Option<BatteryProbe>,
    /// Event-capable feature indexes found by the same immutable table walk.
    pub(super) events: EventFeatureIndices,
    /// When the device last answered for this entry: a walk, or a refresh
    /// whose table head matched. [`REFRESH_INTERVAL`] runs from here.
    pub(super) probed_at: Instant,
    /// When the table behind this entry was last walked, for
    /// [`TABLE_REWALK_INTERVAL`].
    pub(super) walked_at: Instant,
}

impl Cached {
    /// What a due refresh may compare in place of a walk, or `None` when the
    /// walk has no head or is due its [`TABLE_REWALK_INTERVAL`].
    ///
    /// The unit is part of it: a key that is not the unit's own — a receiver
    /// slot re-paired with a mouse of the same model, a reused hidraw path —
    /// can lead to another unit with the same table, whose serial and unit id
    /// a matching head alone would leave on the old one's entry.
    pub(super) fn known_table(&self, now: Instant) -> Option<KnownTable> {
        let head = self
            .probe
            .table_head
            .filter(|_| now.saturating_duration_since(self.walked_at) <= TABLE_REWALK_INTERVAL)?;
        Some(KnownTable {
            head,
            unit: UnitIdentity::of(&self.probe),
        })
    }
}

/// Carry the last-known percentage through a charge for battery sources that
/// cannot gauge charge under load, so the reading stays trackable.
///
/// - The legacy `0x1000` feature (MX2S-era mice) reports `discharge_level = 0`
///   while charging, which reads as no percentage and an unknown level. Only
///   that charging reading is held. The last-known percentage carries through
///   it, or the last-known level of a device without mileage, whose readings
///   carry no percentage. A genuine 0% while discharging is untouched, and so
///   is a level that a device without mileage reports while charging.
/// - The voltage sources `0x1001` and `0x1F20` report millivolt, and the
///   charge current lifts that reading: a G733 at an estimated 65% on battery
///   reads 96% seconds after being plugged in. Every charging reading is held.
///   Charge complete (`Full`) reads live again.
///
/// A *frozen* pre-charge value, not a live charging %, because none of these
/// sources exposes one. Cold edge: a device first seen while already charging
/// has no prior. `0x1000` and a voltage source then both report no percentage
/// and an unknown level, the "charging, no reading" state, until the first
/// discharge read.
fn hold_percentage_while_charging(
    fresh: BatteryInfo,
    prev: Option<&BatteryInfo>,
    probe: BatteryProbe,
) -> BatteryInfo {
    let charging = matches!(
        fresh.status,
        BatteryStatus::Charging | BatteryStatus::ChargingSlow
    );
    if !charging {
        return fresh;
    }
    let held = |p: &BatteryInfo| BatteryInfo {
        percentage: p.percentage,
        level: p.level,
        status: fresh.status,
    };
    match (probe, prev) {
        (BatteryProbe::Legacy { .. }, Some(p))
            if fresh.percentage.is_none()
                && fresh.level == BatteryLevel::Unknown
                && legacy_reading_to_hold(p) =>
        {
            held(p)
        }
        (BatteryProbe::Voltage(_) | BatteryProbe::Adc(_), Some(p)) => held(p),
        (BatteryProbe::Voltage(_) | BatteryProbe::Adc(_), None) => BatteryInfo {
            percentage: None,
            level: BatteryLevel::Unknown,
            status: fresh.status,
        },
        // A `0x1004` device that legitimately reports 0% while charging must
        // surface that, not a stale prior reading.
        _ => fresh,
    }
}

/// Whether a prior `0x1000` reading is worth carrying through a charge: a
/// non-zero percentage, or the level of a device without mileage.
fn legacy_reading_to_hold(battery: &BatteryInfo) -> bool {
    match battery.percentage {
        Some(percentage) => percentage > 0,
        None => battery.level != BatteryLevel::Unknown,
    }
}

/// A failed battery read cannot overturn a previously confirmed link state.
async fn refresh_battery(
    channel: &Arc<HidppChannel>,
    index: u8,
    probe: BatteryProbe,
    registers: Option<&ReceiverRegisterPhase>,
    previous: Option<&ProbedFeatures>,
) -> (Option<BatteryInfo>, bool) {
    match read_battery(channel, index, probe, registers).await {
        BatteryRead::Reading(battery) => (
            Some(hold_percentage_while_charging(
                battery,
                previous.and_then(|known| known.battery.as_ref()),
                probe,
            )),
            false,
        ),
        BatteryRead::Unlinked => (None, true),
        BatteryRead::Unavailable => previous.map_or((None, false), |known| {
            (known.battery.clone(), known.unlinked)
        }),
    }
}

/// What a probed device contributes to the cache this tick. The key lets stale
/// entries be evicted; `Fresh` (a full probe) and `Update` (a cache hit whose
/// volatile battery was re-read) also carry the value to insert. `Unkeyed` is a
/// device we can't (or won't) cache — an all-zero unit id, or a rejected
/// non-peripheral — so its key is neither inserted nor kept alive.
pub(super) enum CacheOutcome {
    Fresh(CacheKey, Cached),
    Update(CacheKey, Cached),
    /// A direct device came back on a new node with the walk it made on the
    /// node it left (see [`DirectWalks`]), stored under the new node's key.
    /// It reached the host again, so its device-RAM settings must be
    /// re-applied even if no snapshot ever showed it offline.
    Returned {
        key: CacheKey,
        cached: Cached,
        route: DeviceRoute,
    },
    Seen(CacheKey),
    Unkeyed,
}

impl CacheOutcome {
    /// The entry this outcome keeps alive, if it has one.
    pub(super) fn key(&self) -> Option<&CacheKey> {
        match self {
            Self::Fresh(key, _)
            | Self::Update(key, _)
            | Self::Returned { key, .. }
            | Self::Seen(key) => Some(key),
            Self::Unkeyed => None,
        }
    }
}

/// `Seen` when the device has a stable key, else `Unkeyed`.
pub(super) fn seen(id: Option<CacheKey>) -> CacheOutcome {
    id.map_or(CacheOutcome::Unkeyed, CacheOutcome::Seen)
}

/// The device a probe addresses, and the register access its caller holds.
#[derive(Clone, Copy)]
pub(super) struct ProbeTarget<'a> {
    /// A receiver slot, or `0xff` for a direct device.
    pub(super) index: u8,
    /// The receiver's register phase, when the caller holds it for the whole
    /// probe. A HID++ 1.0 device's registers are read only under it, because
    /// their replies carry no software id. Only the Unifying slot walk holds
    /// it that long.
    pub(super) registers: Option<&'a ReceiverRegisterPhase>,
}

/// Whether `cached` is stale enough that the device should be re-probed.
pub(super) fn is_stale(cached: &Cached, now: Instant) -> bool {
    super::probe_cache_is_stale(cached.probed_at, now)
}

/// Decide a device's probe: reuse a fresh cache, or (online + miss/stale)
/// re-probe — but keep the last-known immutable data if the re-probe fails
/// rather than overwriting it with an empty default. An unprobed offline device
/// with no cache yields a default probe. Returns the probe plus its cache
/// contribution (only a *successful* probe is cached).
///
/// A stale entry's re-probe is a [`refresh_features`]. If the device answers
/// its ping, the last-known data is a live answer even when the re-read does
/// not finish. Only a device that does not answer the ping gets a stand-in
/// marked [`Refresh::Failed`].
///
/// Also keeps the device's lock-key state for the on-screen indicator: an
/// online device has it read once per connection, after its feature indexes
/// are registered; an offline one has it forgotten (see
/// [`EventSubscriptionHandle::sync_lock_keys`]).
pub(super) async fn probe_or_reuse(
    channel: &Arc<HidppChannel>,
    target: ProbeTarget<'_>,
    id: Option<CacheKey>,
    cached: Option<&Cached>,
    online: bool,
    now: Instant,
    subscriptions: Option<&EventSubscriptionHandle>,
) -> (ProbedFeatures, CacheOutcome) {
    let probed =
        probe_or_reuse_registered(channel, target, id, cached, online, now, subscriptions).await;
    if let Some(subscriptions) = subscriptions {
        subscriptions
            .sync_lock_keys(channel, target.index, online)
            .await;
    }
    probed
}

/// [`probe_or_reuse`] without the lock-key state.
async fn probe_or_reuse_registered(
    channel: &Arc<HidppChannel>,
    target: ProbeTarget<'_>,
    id: Option<CacheKey>,
    cached: Option<&Cached>,
    online: bool,
    now: Instant,
    subscriptions: Option<&EventSubscriptionHandle>,
) -> (ProbedFeatures, CacheOutcome) {
    let ProbeTarget { index, registers } = target;
    if let (Some(cached), Some(subscriptions)) = (cached, subscriptions) {
        subscriptions.register_device(index, cached.events);
    }
    if online && cached.is_none_or(|c| is_stale(c, now)) {
        let probed = match cached {
            None => probe_features(channel, index, subscriptions, registers).await,
            // The ping tells a re-read that did not finish apart from a
            // device that does not answer (#2107). Neither early return
            // re-reads the battery: the link just failed to carry the ping
            // or the walk.
            Some(c) => match refresh_features(
                channel,
                index,
                subscriptions,
                registers,
                REFRESH_WALK_BUDGET,
                c.known_table(now),
            )
            .await
            {
                Refreshed::Answered(Some(probed)) => probed,
                Refreshed::Answered(None) => return (c.probe.clone(), seen(id)),
                Refreshed::Unchanged => {
                    let mut entry = c.clone();
                    entry.probed_at = now;
                    return reuse(channel, index, registers, entry, id).await;
                }
                Refreshed::Unreachable => return (unreachable_stand_in(c), seen(id)),
            },
        };
        let (mut fresh, battery, events) = probed;
        if let Some(probe) = battery {
            (fresh.battery, fresh.unlinked) = refresh_battery(
                channel,
                index,
                probe,
                registers,
                cached.map(|known| &known.probe),
            )
            .await;
        }
        // Only a completed probe is worth caching.
        if fresh.completed() {
            if let Some(c) = cached {
                backfill_identity(&mut fresh, &c.probe);
            }
            // A first-sight probe whose identity reads failed is served but not
            // memoized: caching it would pin a wrong (all-zero unit or
            // serial-less) config key for `REFRESH_INTERVAL` (#482). The next
            // reconciliation re-probes instead.
            if fresh.identity_incomplete && cached.is_none() {
                return (fresh, seen(id));
            }
            // Same reasoning for a capability read that failed part-way: the
            // walk understates the device, and memoizing that hides a panel in
            // the GUI for `REFRESH_INTERVAL`. A previous complete walk
            // outranks this partial one, so defer to it and re-probe next
            // reconciliation.
            if fresh.capabilities_incomplete() {
                if let Some(c) = cached {
                    keep_known_capabilities(&mut fresh, &c.probe);
                }
                return (fresh, seen(id));
            }
            return match id {
                Some(key) => {
                    let value = Cached {
                        probe: fresh.clone(),
                        battery,
                        events,
                        probed_at: now,
                        walked_at: now,
                    };
                    (fresh, CacheOutcome::Fresh(key, value))
                }
                None => (fresh, CacheOutcome::Unkeyed),
            };
        }
        // Re-probe failed: don't cache the failure. Fall back to the last-known
        // data so a transient glitch doesn't drop the device or its battery.
        // A known device reaches this point only after it answered its ping,
        // so the last-known data still answers for it now.
        return match cached {
            Some(c) => (c.probe.clone(), seen(id)),
            None => (fresh, seen(id)),
        };
    }
    match cached {
        Some(c) => {
            // Cache hit: the immutable data is reused as-is, but the battery is
            // volatile (#153) — re-read just it through the memoized feature
            // index and fold the reading back into the cache. A failed read
            // (asleep, mid-host-switch) keeps the last-known value; an
            // unlinked answer clears it.
            if online && c.battery.is_some() && id.is_some() {
                return reuse(channel, index, registers, c.clone(), id).await;
            }
            (c.probe.clone(), seen(id))
        }
        None => (ProbedFeatures::default(), seen(id)),
    }
}

/// Serve `entry`, a cached walk that still answers for the device, with its
/// volatile battery re-read, and store it back under `id`.
async fn reuse(
    channel: &Arc<HidppChannel>,
    index: u8,
    registers: Option<&ReceiverRegisterPhase>,
    mut entry: Cached,
    id: Option<CacheKey>,
) -> (ProbedFeatures, CacheOutcome) {
    if let Some(probe) = entry.battery {
        let known = entry.probe.clone();
        (entry.probe.battery, entry.probe.unlinked) =
            refresh_battery(channel, index, probe, registers, Some(&known)).await;
    }
    let probe = entry.probe.clone();
    match id {
        Some(key) => (probe, CacheOutcome::Update(key, entry)),
        None => (probe, CacheOutcome::Unkeyed),
    }
}

/// The last-known data standing in for a known device that did not answer its
/// refresh ping. It is marked so that no caller reads it as a live answer,
/// which would report an unreachable device healthy.
fn unreachable_stand_in(cached: &Cached) -> ProbedFeatures {
    let mut last_known = cached.probe.clone();
    last_known.refresh = Refresh::Failed;
    last_known
}

/// Carry a previous *complete* capability walk forward over one that a lost
/// reply cut short.
///
/// A partial walk understates the device — a control-table read that failed
/// half way reads exactly like "this device has no haptic panel" — and the GUI
/// gates its panels on capabilities, so publishing the shrunken set makes a
/// feature vanish. A probe whose capability reads all succeeded is returned
/// untouched, including one that legitimately lost a capability.
pub(super) fn keep_known_capabilities(fresh: &mut ProbedFeatures, cached: &ProbedFeatures) {
    if let (
        ProbedProtocol::Hidpp20 {
            capabilities,
            incomplete: true,
        },
        ProbedProtocol::Hidpp20 {
            capabilities: known,
            ..
        },
    ) = (&mut fresh.protocol, cached.protocol)
    {
        *capabilities = known;
    }
}

/// Carry immutable identity data the fresh probe failed to read forward from
/// the cached probe, so a transient `DeviceInformation` failure can't flip the
/// device's config key (#482). A probe whose identity reads all succeeded is
/// returned untouched.
pub(super) fn backfill_identity(fresh: &mut ProbedFeatures, cached: &ProbedFeatures) {
    if fresh.kind.is_none() {
        fresh.kind = cached.kind;
    }
    if fresh.marketing_name.is_none() {
        fresh.marketing_name.clone_from(&cached.marketing_name);
    }
    if !fresh.identity_incomplete {
        return;
    }
    match (fresh.model_info.as_mut(), cached.model_info.as_ref()) {
        (None, Some(previous)) => {
            fresh.model_info = Some(previous.clone());
            fresh.identity_incomplete = false;
        }
        (Some(now), Some(previous))
            if now.serial_number.is_none() && previous.serial_number.is_some() =>
        {
            now.serial_number.clone_from(&previous.serial_number);
            fresh.identity_incomplete = false;
        }
        _ => {}
    }
}

#[cfg(test)]
mod hold_tests {
    use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus};

    use super::{BatteryProbe, hold_percentage_while_charging};

    fn battery(percentage: Option<u8>, status: BatteryStatus) -> BatteryInfo {
        BatteryInfo {
            percentage,
            level: BatteryLevel::Good,
            status,
        }
    }

    /// The "charging, no reading" shape a `0x1000` device reports while it
    /// charges with a discharge level of `0`.
    fn no_reading(status: BatteryStatus) -> BatteryInfo {
        BatteryInfo {
            percentage: None,
            level: BatteryLevel::Unknown,
            status,
        }
    }

    const UNIFIED: BatteryProbe = BatteryProbe::Unified {
        index: 0,
        state_of_charge: true,
    };

    #[test]
    fn charging_without_a_percentage_holds_last_known_percentage() {
        for mileage in [true, false] {
            let legacy = BatteryProbe::Legacy { index: 0, mileage };
            let held = hold_percentage_while_charging(
                no_reading(BatteryStatus::Charging),
                Some(&battery(Some(85), BatteryStatus::Discharging)),
                legacy,
            );
            assert_eq!(held.percentage, Some(85), "mileage {mileage}");
            assert_eq!(held.status, BatteryStatus::Charging, "mileage {mileage}");
        }
        let legacy = BatteryProbe::Legacy {
            index: 0,
            mileage: true,
        };

        let discharging = hold_percentage_while_charging(
            battery(Some(0), BatteryStatus::Discharging),
            Some(&battery(Some(85), BatteryStatus::Discharging)),
            legacy,
        );
        assert_eq!(discharging.percentage, Some(0));

        let live = hold_percentage_while_charging(
            battery(Some(40), BatteryStatus::Charging),
            Some(&battery(Some(85), BatteryStatus::Discharging)),
            legacy,
        );
        assert_eq!(live.percentage, Some(40));

        let cold =
            hold_percentage_while_charging(no_reading(BatteryStatus::Charging), None, legacy);
        assert_eq!(cold.percentage, None);
    }

    #[test]
    fn a_legacy_device_without_mileage_holds_its_last_level_while_charging() {
        let legacy = BatteryProbe::Legacy {
            index: 0,
            mileage: false,
        };
        let good = battery(None, BatteryStatus::Discharging);

        let held = hold_percentage_while_charging(
            no_reading(BatteryStatus::Charging),
            Some(&good),
            legacy,
        );
        assert_eq!(
            held,
            BatteryInfo {
                percentage: None,
                level: BatteryLevel::Good,
                status: BatteryStatus::Charging,
            }
        );

        // A level the device reports while charging is live, not replaced by
        // the last one.
        let fresh = BatteryInfo {
            percentage: None,
            level: BatteryLevel::Low,
            status: BatteryStatus::Charging,
        };
        let live = hold_percentage_while_charging(fresh.clone(), Some(&good), legacy);
        assert_eq!(live, fresh);

        // A prior reading without a level has nothing to hold.
        let cold = hold_percentage_while_charging(
            no_reading(BatteryStatus::Charging),
            Some(&no_reading(BatteryStatus::Charging)),
            legacy,
        );
        assert_eq!(cold, no_reading(BatteryStatus::Charging));
    }

    #[test]
    fn voltage_estimates_hold_the_last_reading_while_charging() {
        for probe in [BatteryProbe::Voltage(0), BatteryProbe::Adc(0)] {
            // G733: 3890 mV on battery estimates 65%; plugged in, the charge
            // current lifts the reading to 4134 mV, which would estimate 96%.
            let held = hold_percentage_while_charging(
                battery(Some(96), BatteryStatus::Charging),
                Some(&battery(Some(65), BatteryStatus::Discharging)),
                probe,
            );
            assert_eq!(held.percentage, Some(65), "{probe:?}");
            assert_eq!(held.status, BatteryStatus::Charging, "{probe:?}");

            // A held reading carries forward across charging polls.
            let still = hold_percentage_while_charging(
                battery(Some(97), BatteryStatus::ChargingSlow),
                Some(&held),
                probe,
            );
            assert_eq!(still.percentage, Some(65), "{probe:?}");
            assert_eq!(still.status, BatteryStatus::ChargingSlow, "{probe:?}");

            // Charge complete and unplugged read the voltage live again.
            let full = hold_percentage_while_charging(
                battery(Some(100), BatteryStatus::Full),
                Some(&still),
                probe,
            );
            assert_eq!(full.percentage, Some(100), "{probe:?}");
            let unplugged = hold_percentage_while_charging(
                battery(Some(66), BatteryStatus::Discharging),
                Some(&still),
                probe,
            );
            assert_eq!(unplugged.percentage, Some(66), "{probe:?}");
        }
    }

    #[test]
    fn voltage_estimate_charging_from_cold_start_has_no_reading() {
        for probe in [BatteryProbe::Voltage(0), BatteryProbe::Adc(0)] {
            let cold = hold_percentage_while_charging(
                battery(Some(96), BatteryStatus::Charging),
                None,
                probe,
            );
            assert_eq!(cold.percentage, None, "{probe:?}");
            assert_eq!(cold.level, BatteryLevel::Unknown, "{probe:?}");
            assert_eq!(cold.status, BatteryStatus::Charging, "{probe:?}");
        }
    }

    #[test]
    fn unified_charging_zero_is_not_held() {
        let live = hold_percentage_while_charging(
            battery(Some(0), BatteryStatus::Charging),
            Some(&battery(Some(85), BatteryStatus::Discharging)),
            UNIFIED,
        );
        assert_eq!(live.percentage, Some(0));
    }

    #[test]
    fn a_level_only_reading_passes_through_while_charging() {
        // `0x1004` without state of charge and the HID++ 1.0 `0x07` register
        // report a level and never a percentage, so there is none to hold.
        let level_only = BatteryProbe::Unified {
            index: 0,
            state_of_charge: false,
        };
        for probe in [level_only, BatteryProbe::StatusRegister] {
            let fresh = BatteryInfo {
                percentage: None,
                level: BatteryLevel::Low,
                status: BatteryStatus::Charging,
            };
            let live = hold_percentage_while_charging(
                fresh.clone(),
                Some(&battery(None, BatteryStatus::Discharging)),
                probe,
            );
            assert_eq!(live, fresh, "{probe:?}");
        }

        // A `0x07` charging report without a level stays unknown rather than
        // borrowing the last level.
        let no_level = BatteryInfo {
            percentage: None,
            level: BatteryLevel::Unknown,
            status: BatteryStatus::Charging,
        };
        let live = hold_percentage_while_charging(
            no_level.clone(),
            Some(&battery(None, BatteryStatus::Discharging)),
            BatteryProbe::StatusRegister,
        );
        assert_eq!(live, no_level);
    }
}
