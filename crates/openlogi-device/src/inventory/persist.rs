//! The immutable probe cache's persistable form, and the port that keeps it.
//!
//! A device's expensive probe result (model info, capabilities, feature
//! indexes) is immutable, so it only ever needs to be read once per device —
//! but the in-memory cache dies with the process, forcing every agent restart
//! to re-interview every device. Persisting the cache means a device that was
//! fully probed once keeps its identity across restarts, even on transports
//! where a fresh walk is slow or failing (see `BOLT_SLOT_PROBE_TIMEOUT`).
//!
//! Only Bolt identities are persisted, because only they are keyed on the
//! device's *own* identity (the pairing-register unit id), which no re-pairing
//! can silently reassign. A `CacheKey::UnifyingSlot` is `receiver + slot`: a
//! different device paired into that slot while the agent is down would
//! inherit the previous occupant's probe on warm start. A `CacheKey::Direct`
//! is an OS-runtime node id with no cross-boot stability. Loaded entries
//! restart the elapsed refresh window, and their first due refresh repeats
//! the walk; until (and unless) that walk succeeds, the persisted data serves
//! exactly like an in-memory cache hit.
//!
//! *Where* a snapshot is kept is the host's business, not this module's: the
//! enumerator writes through a [`ProbeCacheStore`]; `openlogi-hid` supplies
//! the file-backed one every native build uses.

use std::collections::HashMap;

use openlogi_core::device::UnitId;

use std::time::Instant;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::cache::{CacheKey, Cached};
use super::events::EventFeatureIndices;
use super::features::{BatteryProbe, BatteryRead, ProbedFeatures};

/// Bumped when the persisted shape changes; a mismatched snapshot is discarded
/// (the cache is a warm-start optimization, not data anyone must keep). The
/// note below covers the current version only; git history has the earlier ones.
///
/// v22 gives HID++ 1.0 the capabilities measured from a G700's registers, with
/// the `Capabilities::flash_bindings` flag (its onboard-profile bindings).
const SCHEMA_VERSION: u32 = 22;

impl ProbeCacheError {
    /// Report why a store could not keep a snapshot.
    #[must_use]
    pub fn new(reason: impl std::fmt::Display) -> Self {
        Self(reason.to_string())
    }
}

/// A probe-cache store could not keep a snapshot.
///
/// Carries only a message: nothing branches on why a best-effort write failed,
/// and the reasons differ per store (a filesystem error, a browser storage
/// quota).
#[derive(Debug, Error)]
#[error("{0}")]
pub struct ProbeCacheError(String);

/// Where an [`Enumerator`](super::Enumerator)'s probe cache lives between runs.
///
/// The enumerator knows what is worth keeping and when it changed, and nothing
/// about where it goes.
pub trait ProbeCacheStore: Send + Sync {
    /// The last snapshot saved here, or an empty one.
    ///
    /// Never fails: an absent, torn or foreign-schema store is a cold start,
    /// which the enumerator handles by re-probing — not an error worth
    /// propagating into device discovery.
    fn load(&self) -> ProbeCacheSnapshot;

    /// Persist `snapshot`.
    ///
    /// An `Err` is logged by the caller and the snapshot retried on the next
    /// pass, so a store may fail freely.
    fn save(&self, snapshot: &ProbeCacheSnapshot) -> Result<(), ProbeCacheError>;
}

/// The persistable subset of the probe cache, in the shape a store keeps.
#[derive(Serialize, Deserialize)]
pub struct ProbeCacheSnapshot {
    version: u32,
    entries: Vec<PersistedEntry>,
}

#[derive(Serialize, Deserialize)]
struct PersistedEntry {
    key: PersistedKey,
    probe: ProbedFeatures,
    battery: Option<BatteryProbe>,
    events: EventFeatureIndices,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
enum PersistedKey {
    Bolt { unit_id: UnitId },
}

fn persistable(key: &CacheKey) -> Option<PersistedKey> {
    match key {
        CacheKey::Bolt { unit_id } => Some(PersistedKey::Bolt { unit_id: *unit_id }),
        CacheKey::UnifyingSlot { .. } | CacheKey::Direct(_) => None,
    }
}

/// Gates `cache_dirty` so churn on never-persisted keys (e.g. a direct-only
/// system's full refresh) doesn't rewrite an unchanged snapshot every pass.
pub(super) fn is_persistable(key: &CacheKey) -> bool {
    persistable(key).is_some()
}

fn runtime_key(key: PersistedKey) -> CacheKey {
    match key {
        PersistedKey::Bolt { unit_id } => CacheKey::Bolt { unit_id },
    }
}

impl ProbeCacheSnapshot {
    /// A snapshot carrying nothing: a cold start for the enumerator.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            version: SCHEMA_VERSION,
            entries: Vec::new(),
        }
    }

    /// Whether this snapshot carries nothing — a store may skip writing one.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn of(cache: &HashMap<CacheKey, Cached>) -> Self {
        let entries = cache
            .iter()
            .filter_map(|(key, cached)| {
                persistable(key).map(|key| {
                    // The battery *reading* is volatile and re-read live on
                    // every cache hit — persisting it would resurrect a stale
                    // value after a restart. The battery *feature index*
                    // (`PersistedEntry::battery`) is immutable and kept.
                    let mut probe = cached.probe.clone();
                    probe.battery = BatteryRead::Unavailable;
                    PersistedEntry {
                        key,
                        probe,
                        battery: cached.battery,
                        events: cached.events,
                    }
                })
            })
            .collect();
        Self {
            version: SCHEMA_VERSION,
            entries,
        }
    }

    /// A snapshot written by another schema version yields nothing: the shape
    /// it describes is not the one this build reads, and re-probing is always
    /// correct.
    pub(super) fn into_entries(self) -> HashMap<CacheKey, Cached> {
        if self.version != SCHEMA_VERSION {
            tracing::debug!(
                version = self.version,
                "probe cache from another schema — starting cold"
            );
            return HashMap::new();
        }
        self.entries
            .into_iter()
            .map(|entry| {
                (
                    runtime_key(entry.key),
                    Cached {
                        probe: entry.probe,
                        battery: entry.battery,
                        events: entry.events,
                        // Restart the refresh clock: the entry serves
                        // immediately as a cache hit. Its walk predates this
                        // process, so the first due refresh repeats it.
                        probed_at: Instant::now(),
                        walked_at: None,
                    },
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::Instant;

    use openlogi_core::device::{
        BatteryInfo, BatteryLevel, BatteryStatus, DeviceModelInfo, DeviceTransports,
    };

    use super::super::cache::{CacheKey, Cached};
    use super::super::events::EventFeatureIndices;
    use super::super::features::{BatteryProbe, BatteryRead, ProbedFeatures};
    use super::{ProbeCacheSnapshot, SCHEMA_VERSION};
    use crate::{DeviceIndex, FeatureIndex};

    #[test]
    fn a_snapshot_keeps_bolt_identity_and_drops_the_volatile_reading() {
        let model = DeviceModelInfo {
            entity_count: 1,
            serial_number: Some("TESTSERIAL01".into()),
            unit_id: [0xaa, 0xbb, 0xcc, 0xdd].into(),
            transports: DeviceTransports::default(),
            model_ids: [0xb042, 0, 0],
            extended_model_id: 0,
        };
        let events = EventFeatureIndices {
            wireless_status: Some(FeatureIndex::new(7)),
            unified_battery: Some(FeatureIndex::new(9)),
            battery_status: Some(FeatureIndex::new(12)),
            battery_voltage: Some(FeatureIndex::new(13)),
            adc_measurement: Some(FeatureIndex::new(11)),
            fn_inversion: None,
            fn_inversion_multi_host: None,
            extended_dpi: None,
            multi_platform: Some(FeatureIndex::new(14)),
            disable_keys: Some(FeatureIndex::new(18)),
            extended_report_rate: Some(FeatureIndex::new(15)),
            backlight: Some(FeatureIndex::new(16)),
            lock_key_state: Some(FeatureIndex::new(17)),
            hires_wheel: Some(FeatureIndex::new(19)),
        };
        let mut cache = HashMap::new();
        cache.insert(
            CacheKey::Bolt {
                unit_id: [0xaa, 0xbb, 0xcc, 0xdd].into(),
            },
            Cached {
                probe: ProbedFeatures {
                    model_info: Some(model.clone()),
                    battery: BatteryRead::Reading(BatteryInfo {
                        percentage: Some(55),
                        level: BatteryLevel::Good,
                        status: BatteryStatus::Discharging,
                    }),
                    ..Default::default()
                },
                battery: Some(BatteryProbe::Unified {
                    index: FeatureIndex::new(9),
                    state_of_charge: true,
                }),
                events,
                probed_at: Instant::now(),
                walked_at: Some(Instant::now()),
            },
        );
        cache.insert(
            CacheKey::UnifyingSlot {
                receiver_uid: "DA2699E1".into(),
                slot: DeviceIndex::new(2),
            },
            Cached {
                probe: ProbedFeatures::default(),
                battery: None,
                events: EventFeatureIndices::default(),
                probed_at: Instant::now(),
                walked_at: Some(Instant::now()),
            },
        );

        let snapshot = ProbeCacheSnapshot::of(&cache);
        let restored_after = Instant::now();
        let restored = snapshot.into_entries();

        let bolt = restored
            .get(&CacheKey::Bolt {
                unit_id: [0xaa, 0xbb, 0xcc, 0xdd].into(),
            })
            .expect("a Bolt entry survives");
        assert_eq!(bolt.probe.model_info.as_ref(), Some(&model));
        assert_eq!(
            bolt.battery,
            Some(BatteryProbe::Unified {
                index: FeatureIndex::new(9),
                state_of_charge: true,
            }),
            "the battery *feature index* is immutable and kept"
        );
        assert_eq!(
            bolt.events, events,
            "event feature indexes are immutable and kept"
        );
        assert_eq!(
            bolt.probe.battery,
            BatteryRead::Unavailable,
            "the battery *reading* is volatile — restoring it would resurrect a stale value"
        );
        assert!(
            bolt.probed_at >= restored_after && bolt.walked_at.is_none(),
            "a restored entry restarts the refresh clock, and its first refresh repeats the walk"
        );
        assert!(
            !restored.contains_key(&CacheKey::UnifyingSlot {
                receiver_uid: "DA2699E1".into(),
                slot: DeviceIndex::new(2),
            }),
            "unifying entries are slot-keyed, so a re-pair while the agent is \
             down could hand them to a different device — never persisted"
        );
    }

    #[test]
    fn legacy_battery_cache_shape_still_reads_and_writes() {
        for battery in [
            serde_json::Value::Null,
            serde_json::json!({
                "percentage": 37,
                "level": "good",
                "status": "discharging",
            }),
        ] {
            let legacy = serde_json::json!({
                "version": SCHEMA_VERSION,
                "entries": [{
                    "key": {"Bolt": {"unit_id": [17, 34, 51, 68]}},
                    "probe": {
                        "battery": battery,
                        "model_info": null,
                        "kind": null,
                        "marketing_name": null,
                        "protocol": "Unanswered",
                        "identity_incomplete": false,
                    },
                    "battery": {"Unified": {"index": 9, "state_of_charge": true}},
                    "events": {
                        "wireless_status": 7,
                        "unified_battery": 9,
                        "battery_status": 12,
                        "battery_voltage": 13,
                        "adc_measurement": 11,
                        "fn_inversion": null,
                        "fn_inversion_multi_host": null,
                        "extended_dpi": null,
                        "multi_platform": 14,
                        "disable_keys": 18,
                        "extended_report_rate": 15,
                        "backlight": 16,
                        "lock_key_state": 17,
                        "hires_wheel": 19
                    },
                }],
            });
            let snapshot: ProbeCacheSnapshot = serde_json::from_value(legacy.clone()).unwrap();
            let encoded = serde_json::to_value(&snapshot).unwrap();
            assert_eq!(encoded["version"], SCHEMA_VERSION);
            assert_eq!(
                encoded["entries"][0]["probe"],
                legacy["entries"][0]["probe"]
            );
            for field in ["battery", "events"] {
                assert_eq!(encoded["entries"][0][field], legacy["entries"][0][field]);
            }
            let restored = snapshot.into_entries();
            assert_eq!(restored.len(), 1);
            let persisted = ProbeCacheSnapshot::of(&restored);
            let encoded = serde_json::to_value(persisted).unwrap();
            assert!(encoded["entries"][0]["probe"]["battery"].is_null());
        }
    }

    #[test]
    fn a_foreign_schema_yields_a_cold_start() {
        let mut snapshot = ProbeCacheSnapshot::of(&HashMap::new());
        snapshot.version = SCHEMA_VERSION + 1;

        assert!(snapshot.into_entries().is_empty());
    }

    /// One schema step over the release before: a snapshot it wrote, which
    /// lacks the HID++ 1.0 capabilities, starts cold.
    #[test]
    fn the_g700_capabilities_are_one_schema_step() {
        assert_eq!(SCHEMA_VERSION, 22);
        let mut snapshot = ProbeCacheSnapshot::of(&HashMap::new());
        snapshot.version = SCHEMA_VERSION - 1;

        assert!(snapshot.into_entries().is_empty());
    }
}
