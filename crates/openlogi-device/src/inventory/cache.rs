use std::sync::Arc;
use std::time::{Duration, Instant};

use hidpp::channel::HidppChannel;
use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus};

use super::events::{EventFeatureIndices, EventSubscriptionHandle};
use super::features::{
    BatteryProbe, BatteryRead, Link, ProbedFeatures, ProbedProtocol, Refreshed, probe_features,
    read_battery, refresh_features,
};
use crate::backend::NodeId;
use crate::host_lock::ReceiverRegisterPhase;

/// How long a device's probe is reused before the device is asked again.
///
/// A due refresh pings the device, which is what shows that its channel still
/// delivers replies. The refresh repeats the feature-table walk only when
/// [`REWALK_INTERVAL`] has also passed.
/// The volatile battery does NOT ride this window: cache hits re-read it every
/// reconciliation through the memoized feature index (see [`read_battery`]).
/// It counts elapsed time rather than scans, because event-driven scans are
/// intentionally irregular.
pub(super) const REFRESH_INTERVAL: Duration = Duration::from_secs(30);

/// How long a device's feature-table walk is reused before a due refresh
/// repeats it.
///
/// The walk (`enumerate_features`) reads *immutable* data: model,
/// capabilities, marketing type. A known device needs it re-read only as a
/// self-healing pass, for example after a firmware update reshuffles the
/// feature table. The walk costs one request per feature and per
/// reprogrammable control, about 60 for an MX keyboard, and each request
/// wakes the radio of an idle wireless device. Repeating it on every due
/// refresh shortened a keyboard's charge from weeks to days (#2611).
pub(super) const REWALK_INTERVAL: Duration = Duration::from_hours(1);

/// How long a due refresh may re-read a known device after the device answered
/// its ping (see [`refresh_features`]).
///
/// Cutting the re-read short costs only a deferred self-heal, because the cache
/// already holds the data. The budget must end inside the direct probe's own
/// budget, with room for the ping before it and the battery and lock-key reads
/// after it. A probe cut off by the direct budget counts as a failure, and two
/// failures retire the channel. A receiver slot cut off here gets the same
/// cached data as one cut off by its own slot budget.
pub(super) const REFRESH_WALK_BUDGET: Duration = Duration::from_secs(8);

/// Keyed on the device's *own* identity (never its slot) so a re-paired or
/// moved device can't inherit another device's cached probe.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum CacheKey {
    /// From the pairing register (cheap, read every tick).
    Bolt { unit_id: [u8; 4] },
    /// Using the complete receiver serial (not just a prefix) avoids collisions
    /// between two receivers whose serials share a common prefix (e.g.
    /// "DA2699E1" and "DA2604F2" share "DA2").
    UnifyingSlot { receiver_uid: String, slot: u8 },
    /// The OS-assigned HID node id (macOS registry-entry id, Linux dev path,
    /// Windows interface path) is unique *per node*, so two units of the same
    /// model never collide, and stable while connected so the cache still hits
    /// across ticks.
    Direct(NodeId),
}

/// In enumeration ticks. A small grace rides out a transient receiver timeout
/// without dropping the device's memoized data.
pub(super) const CACHE_MISS_GRACE: u8 = 3;

#[derive(Clone)]
pub(super) struct Cached {
    pub(super) probe: ProbedFeatures,
    /// Lets cache hits re-read the volatile battery in one round-trip — no
    /// `Device::new` ping, no table walk. `None` when the device exposes no
    /// battery source [`BatteryProbe`] knows.
    pub(super) battery: Option<BatteryProbe>,
    pub(super) events: EventFeatureIndices,
    /// When the device last answered a probe or a due refresh's ping.
    pub(super) probed_at: Instant,
    /// When the feature-table walk was made, while it is trusted to describe
    /// the device the key names now. `None` makes the next due refresh repeat
    /// it:
    /// - the entry was restored from disk, so its walk is as old as the file;
    /// - the walk lost an identity or marketing read, so what the cache filled
    ///   in for it is unverified;
    /// - the key is a Unifying slot, which another device can be paired into;
    /// - the key is a direct node whose channel was opened after the walk,
    ///   possibly to another device that took over the node id.
    pub(super) walked_at: Option<Instant>,
}

/// For battery sources that cannot gauge charge under load, so the reading
/// stays trackable.
///
/// - The legacy `0x1000` feature (MX2S-era mice) reports `discharge_level = 0`
///   while charging, which reads as no percentage and an unknown level. Only
///   that charging reading is held. The readings of a device without mileage
///   carry no percentage, so its last-known level is held instead.
/// - The voltage sources `0x1001` and `0x1F20` report millivolt, and the
///   charge current lifts that reading: a G733 at an estimated 65% on battery
///   reads 96% seconds after being plugged in. Every charging reading is held.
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
) -> Link {
    match read_battery(channel, index, probe, registers).await {
        BatteryRead::Reading(battery) => Link::Linked {
            battery: Some(hold_percentage_while_charging(
                battery,
                previous.and_then(ProbedFeatures::battery),
                probe,
            )),
        },
        BatteryRead::Unlinked => Link::Unlinked,
        BatteryRead::Unavailable => {
            previous.map_or(Link::Linked { battery: None }, |known| known.link().clone())
        }
    }
}

/// The key lets stale entries be evicted. `Fresh` is a full probe, `Update` a
/// cache hit whose volatile battery was re-read. `Unkeyed` is a device we can't
/// (or won't) cache — an all-zero unit id, or a rejected non-peripheral — so its
/// key is neither inserted nor kept alive.
pub(super) enum CacheOutcome {
    Fresh(CacheKey, Cached),
    Update(CacheKey, Cached),
    Seen(CacheKey),
    Unkeyed,
}

impl CacheOutcome {
    pub(super) fn key(&self) -> Option<&CacheKey> {
        match self {
            Self::Fresh(key, _) | Self::Update(key, _) | Self::Seen(key) => Some(key),
            Self::Unkeyed => None,
        }
    }
}

pub(super) fn seen(id: Option<CacheKey>) -> CacheOutcome {
    id.map_or(CacheOutcome::Unkeyed, CacheOutcome::Seen)
}

#[derive(Clone, Copy)]
pub(super) struct ProbeTarget<'a> {
    /// A receiver slot, or `0xff` for a direct device.
    pub(super) index: u8,
    /// `Some` when the caller holds the phase for the whole probe. A HID++ 1.0
    /// device's registers are read only under it, because their replies carry
    /// no software id. Only the Unifying slot walk holds it that long.
    pub(super) registers: Option<&'a ReceiverRegisterPhase>,
}

pub(super) fn is_stale(cached: &Cached, now: Instant) -> bool {
    super::probe_cache_is_stale(cached.probed_at, now)
}

pub(super) fn walk_is_due(cached: &Cached, now: Instant) -> bool {
    cached
        .walked_at
        .is_none_or(|walked_at| now.saturating_duration_since(walked_at) > REWALK_INTERVAL)
}

/// If a re-probe fails, the last-known immutable data is kept rather than
/// overwritten with an empty default.
///
/// A stale entry's re-probe is a [`refresh_features`]: a ping, followed by the
/// feature-table re-read only when [`walk_is_due`]. If the device answers its
/// ping, the last-known data is a live answer even when the re-read does not
/// finish. Only a device that does not answer the ping gets a stand-in marked
/// [`ProbeLink::StandIn`](super::features::ProbeLink::StandIn).
///
/// The lock-key state is synced after the probe, once the device's feature
/// indexes are registered.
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
    let due = online && cached.is_none_or(|c| is_stale(c, now));
    // A due refresh of a device whose walk is still trusted is the ping alone.
    // An answered ping falls through to the cache hit below, which stamps it.
    let pinged = match cached {
        Some(c) if due && !walk_is_due(c, now) => {
            match refresh_features(channel, index, subscriptions, registers, None).await {
                Refreshed::Answered(_) => true,
                refreshed => return (stand_in_for(c, &refreshed), seen(id)),
            }
        }
        _ => false,
    };
    if due && !pinged {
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
                Some(REFRESH_WALK_BUDGET),
            )
            .await
            {
                Refreshed::Answered(Some(probed)) => probed,
                refreshed => return (stand_in_for(c, &refreshed), seen(id)),
            },
        };
        let (mut fresh, battery, events) = probed;
        if let Some(probe) = battery {
            let link = refresh_battery(
                channel,
                index,
                probe,
                registers,
                cached.map(|known| &known.probe),
            )
            .await;
            fresh.settle_link(link);
        }
        if fresh.completed() {
            // Taken before the cache fills the gaps: what it fills them with
            // may be another device's.
            let lost_a_read = fresh.identity_incomplete || fresh.marketing_incomplete;
            if let Some(c) = cached {
                backfill_identity(&mut fresh, &c.probe);
            }
            // A first-sight probe whose identity reads were lost is served but not
            // memoized: caching it would pin a wrong (all-zero unit or
            // serial-less) config key for `REWALK_INTERVAL` (#482). The next
            // reconciliation re-probes instead.
            if fresh.identity_incomplete && cached.is_none() {
                return (fresh, seen(id));
            }
            // Same reasoning for a capability read that failed part-way: the
            // walk understates the device, and memoizing that hides a panel in
            // the GUI for `REWALK_INTERVAL`. A previous complete walk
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
                    let trusted = !lost_a_read && !matches!(key, CacheKey::UnifyingSlot { .. });
                    let value = Cached {
                        probe: fresh.clone(),
                        battery,
                        events,
                        probed_at: now,
                        walked_at: trusted.then_some(now),
                    };
                    (fresh, CacheOutcome::Fresh(key, value))
                }
                None => (fresh, CacheOutcome::Unkeyed),
            };
        }
        // Don't cache the failure: the last-known data keeps a transient glitch
        // from dropping the device or its battery. A known device reaches this
        // point only after it answered its ping, so the last-known data still
        // answers for it now.
        return match cached {
            Some(c) => (c.probe.clone(), seen(id)),
            None => (fresh, seen(id)),
        };
    }
    match cached {
        Some(c) => {
            // The battery is volatile (#153), unlike the rest of the entry. A
            // failed read (asleep, mid-host-switch) keeps the last-known value; an
            // unlinked answer clears it.
            let battery = c.battery.filter(|_| online);
            if let Some(key) = id.clone()
                && (pinged || battery.is_some())
            {
                let mut entry = c.clone();
                if pinged {
                    entry.probed_at = now;
                }
                if let Some(probe) = battery {
                    let link =
                        refresh_battery(channel, index, probe, registers, Some(&c.probe)).await;
                    entry.probe.settle_link(link);
                }
                return (entry.probe.clone(), CacheOutcome::Update(key, entry));
            }
            (c.probe.clone(), seen(id))
        }
        None => (ProbedFeatures::default(), seen(id)),
    }
}

/// What a known device keeps when a refresh ends without a new probe.
fn stand_in_for(cached: &Cached, refreshed: &Refreshed) -> ProbedFeatures {
    match refreshed {
        Refreshed::Answered(_) => cached.probe.clone(),
        Refreshed::Unreachable => unreachable_stand_in(cached),
        Refreshed::Unlinked => unlinked_stand_in(cached),
    }
}

/// Marked so that no caller reads it as a live answer, which would report an
/// unreachable device healthy.
fn unreachable_stand_in(cached: &Cached) -> ProbedFeatures {
    let mut last_known = cached.probe.clone();
    last_known.stand_in();
    last_known
}

/// The last-known data standing in for a known direct device whose dongle
/// answered its refresh ping as unreachable. The answer is live, so it is not
/// a stand-in; the device is unlinked and its battery unknown.
fn unlinked_stand_in(cached: &Cached) -> ProbedFeatures {
    let mut last_known = cached.probe.clone();
    last_known.mark_unlinked();
    last_known
}

/// A partial walk understates the device — a control-table read that failed
/// half way reads exactly like "this device has no haptic panel" — and the GUI
/// gates its panels on capabilities, so publishing the shrunken set makes a
/// feature vanish. A probe whose capability reads all succeeded is left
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

/// Keeps a transient `DeviceInformation` failure from flipping the device's
/// config key (#482).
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

            let still = hold_percentage_while_charging(
                battery(Some(97), BatteryStatus::ChargingSlow),
                Some(&held),
                probe,
            );
            assert_eq!(still.percentage, Some(65), "{probe:?}");
            assert_eq!(still.status, BatteryStatus::ChargingSlow, "{probe:?}");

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
