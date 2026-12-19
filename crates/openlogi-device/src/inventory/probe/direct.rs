//! Probing a directly attached device: Bluetooth-direct or wired, addressed at
//! its own index with no receiver in between, and told apart from a receiver's
//! secondary HID interface by what its feature table exposes.

use std::sync::Arc;

use hidpp::channel::HidppChannel;
use openlogi_core::device::{DeviceInventory, DeviceModelInfo, PairedDevice, ReceiverInfo};
use tokio::time::timeout;
use tracing::debug;

use super::{NodeProbe, PassContext, ProbeVerdict};
use crate::backend::NodeInfo;
use crate::channel::route::{DIRECT_DEVICE_INDEX, DeviceRoute};
use crate::inventory::cache::{
    CacheKey, CacheOutcome, Cached, ProbeTarget, UnitIdentity, probe_or_reuse, seen,
};
use crate::inventory::features::{KnownTable, Refresh};
use crate::inventory::mappings::{
    direct_identity_kind, normalize_serial_number, resolve_device_kind, unit_id_is_physical,
};

/// Prefer the device's own HID++ marketing name over the host HID collection
/// label. Windows Bluetooth frequently exposes only a generic `"Mouse"`, while
/// feature `0x0005` carries the real model name (for example MX Master 2S).
pub(in crate::inventory) fn preferred_direct_codename(
    marketing_name: Option<&str>,
    os_name: &str,
) -> String {
    marketing_name
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(os_name)
        .to_string()
}

/// A direct device (such as the K380) may lack a HID++ 0x0003 serial number,
/// leaving `model_info.serial_number` as `None` and yielding an ephemeral
/// unit id across reconnects. Backfill with the host transport's stable serial
/// (e.g. Bluetooth MAC address or USB descriptor serial) only while the unit id
/// is all zero; see `docs/CONFIGURATION.md` for how that maps to `serial:` vs
/// `unit:` configuration keys.
pub(in crate::inventory) fn backfill_direct_serial(
    model_info: &mut Option<DeviceModelInfo>,
    outcome: &mut CacheOutcome,
    os_serial: Option<&str>,
) {
    let Some(direct_serial) = os_serial.and_then(normalize_serial_number) else {
        return;
    };
    if let Some(model) = model_info.as_mut()
        && model.serial_number.is_none()
        && !unit_id_is_physical(model.unit_id)
    {
        model.serial_number = Some(direct_serial.clone());
    }
    match outcome {
        CacheOutcome::Fresh(_, cached) | CacheOutcome::Update(_, cached) => {
            if let Some(model) = &mut cached.probe.model_info
                && model.serial_number.is_none()
                && !unit_id_is_physical(model.unit_id)
            {
                model.serial_number = Some(direct_serial);
            }
        }
        _ => {}
    }
}

/// Probe a HID++ channel that doesn't host a Bolt receiver — for
/// Bluetooth-direct, USB-C, or otherwise wired devices that present
/// themselves as a HID++ device rather than a receiver (P2.4).
///
/// Addresses the device at index `0xff` (HID++'s "self" slot) and reads
/// the same battery + model-info features the Bolt path uses. Yields no
/// inventory when the channel doesn't respond to HID++ at `0xff` (in which
/// case it's neither a receiver nor a direct device we recognise) — healthy
/// only if that rejection rests on a completed feature walk or a HID++ 1.0
/// answer, so a device that merely failed to answer is settled as a failed
/// probe instead.
pub(super) async fn probe_direct(
    channel: Arc<HidppChannel>,
    info: &NodeInfo,
    pass: PassContext<'_>,
) -> NodeProbe {
    // A transport that reported a permanent disconnect will never answer, and
    // a still-fresh cached probe would not ask: serving it would report the
    // dead channel healthy, so the ledger would never retire it. Windows can
    // drop and re-create a Bluetooth HID node at the same path faster than one
    // reconciliation, so node-vanish retirement does not cover this either.
    if !channel.is_connected() {
        debug!(
            vid = format_args!("{:04x}", info.vendor_id),
            pid = format_args!("{:04x}", info.product_id),
            "channel disconnected — failed probe, keeping last-known identity"
        );
        return failed_probe(info);
    }
    let id = CacheKey::Direct(info.id.clone());
    let returning = match pass.cache.get(&id) {
        Some(_) => None,
        None => returning_walk(&channel, pass).await,
    };
    let cached = pass.cache.get(&id).or(returning.as_ref());
    // A direct device's HID node is present (it is the candidate), so probe it
    // as online: reuse the cached probe while fresh, otherwise probe. Whether
    // the device behind it is linked is the probe's answer, not this call's.
    let (mut probe, outcome) = probe_or_reuse(
        &channel,
        ProbeTarget {
            index: DIRECT_DEVICE_INDEX,
            registers: None,
        },
        Some(id),
        cached,
        true,
        pass.now,
        pass.subscriptions,
    )
    .await;
    // A HID++ 1.0 answer settles the node as surely as a completed walk: the
    // device answered, in a protocol this path does not list (#2161). Taking
    // it for a transient failure retires and reopens the channel every few
    // passes for as long as the device stays plugged in (#2432).
    if probe.is_hidpp10() {
        debug!(
            vid = format_args!("{:04x}", info.vendor_id),
            pid = format_args!("{:04x}", info.product_id),
            "slot 0xff answered as HID++ 1.0 — unsupported direct device; skipping"
        );
        return rejected_node();
    }
    let mut outcome = returned_outcome(returning, outcome, info, pass);
    // Hybrid peripheral discriminator. A genuine directly-attached device is
    // either wireless/Bluetooth — which reports a battery — or exposes a
    // configuration feature (buttons / pointer / lighting). A Bolt receiver's
    // secondary HID interface also answers DeviceInformation at 0xff, but
    // exposes neither battery nor those features, so it's filtered out here.
    // Without this guard a Bolt setup ends up with two entries in `device_list`:
    // the real mouse (via the Bolt path) and a phantom "direct device" pointing
    // at the receiver, which sits at index 0 and steals every DPI / SmartShift
    // write attempt. We reuse the capabilities the probe already derived from
    // the feature table — no extra round-trip.
    // A completed feature-table walk is what makes this probe's verdict
    // trustworthy: without it (the device never answered, or it did not answer
    // its refresh ping and the cache stood in) a rejection below would be
    // indistinguishable from a transient glitch, so the node is settled as a
    // failed probe and its last inventory replayed. A refresh that the device
    // answered but did not finish re-reading still counts: its cached walk is
    // complete, and the ping shows the channel works (#2107).
    let capabilities = probe.capabilities();
    let walk_succeeded = capabilities.is_some() && probe.refresh == Refresh::Answered;
    let caps = capabilities.unwrap_or_default();
    // An unlinked answer came from a battery feature too: a headset dongle
    // whose headset is off.
    let is_peripheral =
        probe.battery.is_some() || probe.unlinked || caps.buttons || caps.pointer || caps.lighting;
    // A walk that never completed says nothing about what this node is: the
    // discriminator below would read "no battery, no config feature" off an
    // empty probe and reject a real mouse as a receiver's secondary interface.
    // Settle it as a transient failure and keep the node's cache entry, so the
    // last-good inventory is replayed while the link recovers.
    if !walk_succeeded {
        debug!(
            vid = format_args!("{:04x}", info.vendor_id),
            pid = format_args!("{:04x}", info.product_id),
            "feature walk did not complete — transient probe failure, keeping last-known identity"
        );
        return failed_probe(info);
    }
    if !is_peripheral {
        debug!(
            vid = format_args!("{:04x}", info.vendor_id),
            pid = format_args!("{:04x}", info.product_id),
            has_model = probe.model_info.is_some(),
            "slot 0xff exposes no battery or config feature — likely a receiver \
             secondary interface; skipping"
        );
        return rejected_node();
    }

    // Direct devices have no receiver codename register. Prefer the device's
    // own 0x0005 marketing name; the Windows Bluetooth HID collection often
    // calls every pointing device simply `"Mouse"`.
    let codename = preferred_direct_codename(probe.marketing_name.as_deref(), &info.name);
    debug!(os_name = %info.name, name = %codename, "BT-direct / wired device recognised");
    backfill_direct_serial(
        &mut probe.model_info,
        &mut outcome,
        info.serial_number.as_deref(),
    );
    let inventory = DeviceInventory {
        receiver: ReceiverInfo {
            name: info.name.clone(),
            vendor_id: info.vendor_id,
            product_id: info.product_id,
            unique_id: None,
        },
        paired: vec![PairedDevice {
            slot: DIRECT_DEVICE_INDEX,
            codename: Some(codename),
            wpid: None,
            // No receiver pairing register here, so the kind comes from `0x0005`
            // with the identity registry as this path's register (the MX Creative
            // Keypad reports no DeviceType). Kind is just identity now; the UI
            // gates on the capabilities below, so a misread kind can't hide the
            // panels (#127).
            kind: resolve_device_kind(
                probe.kind,
                direct_identity_kind(info.vendor_id, info.product_id),
            ),
            // The HID node is present, but for a headset dongle that says
            // nothing about the headset: its battery feature does.
            online: !probe.unlinked,
            battery: probe.battery,
            model_info: probe.model_info,
            capabilities,
            settings_revision: pass.settings_revision(DIRECT_DEVICE_INDEX),
            hidpp10: false,
        }],
    };
    NodeProbe {
        inventory: Some(inventory),
        verdict: ProbeVerdict::Healthy { complete: true },
        outcomes: vec![outcome],
    }
}

/// A node that answered as something this path does not list: a receiver's
/// secondary interface, or a HID++ 1.0 device. The answer is authoritative, so
/// the node is healthy with no inventory. It is neither cached nor kept:
/// `Unkeyed` lets any prior entry for the node be evicted.
fn rejected_node() -> NodeProbe {
    NodeProbe {
        inventory: None,
        verdict: ProbeVerdict::Healthy { complete: true },
        outcomes: vec![CacheOutcome::Unkeyed],
    }
}

/// Report a device this host walked on another node as returned on `info`'s
/// node: it reached the host again, so its device-RAM settings must be
/// re-applied even if no snapshot ever showed it offline.
///
/// A walk the return check reused is stored under this node's key, which it
/// is not under yet: otherwise the next pass reads the identity again — with
/// the battery the cache hit re-read, when it had one to re-read. When the
/// check reused nothing — the device did not answer it within its budget, or
/// it lists another table — the full walk's own identity shows the return.
fn returned_outcome(
    returning: Option<Cached>,
    outcome: CacheOutcome,
    info: &NodeInfo,
    pass: PassContext<'_>,
) -> CacheOutcome {
    let route = DeviceRoute::Direct {
        vendor_id: info.vendor_id,
        product_id: info.product_id,
    };
    match (returning, outcome) {
        (Some(_), CacheOutcome::Update(key, cached)) | (Some(cached), CacheOutcome::Seen(key)) => {
            CacheOutcome::Returned { key, cached, route }
        }
        (None, CacheOutcome::Fresh(key, cached)) if walked_elsewhere(&key, &cached, pass) => {
            CacheOutcome::Returned { key, cached, route }
        }
        (_, outcome) => outcome,
    }
}

/// Whether `walk`, fresh on the node `key` new to the cache, read a unit this
/// host has a walk of from another node.
fn walked_elsewhere(key: &CacheKey, walk: &Cached, pass: PassContext<'_>) -> bool {
    !pass.cache.contains_key(key)
        && UnitIdentity::of(&walk.probe)
            .is_some_and(|unit| pass.direct_walks().of_unit(unit).is_some())
}

/// The walk a device on a node new to the cache made on a node it has left,
/// re-dated to this pass.
///
/// A Bluetooth device returns on a new OS node every time it powers on, so
/// without this each reconnect walked the whole feature table — tens of
/// round trips over the air — before the device was published and its
/// volatile settings re-applied. Its own `0x0003` unit id and model ids,
/// read live in two requests, prove the unit is the one that made the
/// walk. The table's head, two more, proves the table is the one walked: a
/// unit returning over another transport — Bluetooth, then a cable — or
/// after a firmware update lists another. `None` when no walk is known, the
/// device does not answer within the pass's `returning_check` timeout, or neither
/// matches: the node then gets a full probe.
async fn returning_walk(channel: &Arc<HidppChannel>, pass: PassContext<'_>) -> Option<Cached> {
    if !pass.direct_walks().any() {
        return None;
    }
    let budget = pass.timeouts.returning_check;
    timeout(budget, check_returning_walk(channel, pass))
        .await
        .unwrap_or_else(|_| {
            debug!(
                ?budget,
                "direct device's return check ran past its budget — walking it"
            );
            None
        })
}

/// [`returning_walk`]'s reads, with no bound of their own.
async fn check_returning_walk(
    channel: &Arc<HidppChannel>,
    pass: PassContext<'_>,
) -> Option<Cached> {
    let identity = UnitIdentity::read(channel, DIRECT_DEVICE_INDEX).await?;
    let walk = pass.direct_walks().of_unit(identity)?;
    let table = KnownTable {
        head: walk.probe.table_head?,
        // Proven above.
        unit: None,
    };
    if !table.still_listed(channel, DIRECT_DEVICE_INDEX).await {
        debug!(
            ?identity,
            "direct device returned listing another feature table — walking it"
        );
        return None;
    }
    debug!(
        ?identity,
        "direct device returned on a new node — reusing its walk"
    );
    Some(Cached {
        probed_at: pass.now,
        ..walk.clone()
    })
}

/// A probe that could not check the node. The ledger replays its last-good
/// inventory and counts the failure toward retiring the channel; the cache
/// entry is kept so the device's identity survives the outage.
fn failed_probe(info: &NodeInfo) -> NodeProbe {
    NodeProbe {
        inventory: None,
        verdict: ProbeVerdict::Failed,
        outcomes: vec![seen(Some(CacheKey::Direct(info.id.clone())))],
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::{Duration, Instant};

    use hidpp::channel::SEND_RESPONSE_TIMEOUT;

    use openlogi_core::device::{DeviceModelInfo, DeviceTransports};

    use super::*;
    use crate::backend::NodeId;
    use crate::channel::scripted::{
        ScriptedRawHidChannel, ping_reply, scripted_channel, scripted_node_info,
    };
    use crate::inventory::cache::{Cached, DepartedUnits};
    use crate::inventory::events::EventFeatureIndices;
    use crate::inventory::features::ProbedFeatures;
    use crate::inventory::probe::ProbeTimeouts;

    fn sample_model(serial: Option<&str>, unit_id: [u8; 4]) -> DeviceModelInfo {
        DeviceModelInfo {
            entity_count: 2,
            serial_number: serial.map(str::to_string),
            unit_id,
            transports: DeviceTransports::default(),
            model_ids: [0xb342, 0, 0],
            extended_model_id: 0,
        }
    }

    fn sample_cached(model: Option<DeviceModelInfo>) -> Cached {
        Cached {
            probe: ProbedFeatures {
                model_info: model,
                ..ProbedFeatures::default()
            },
            battery: None,
            events: EventFeatureIndices::default(),
            probed_at: Instant::now(),
            walked_at: Instant::now(),
        }
    }

    /// A returning device that goes quiet mid-check hands its node to the full
    /// probe at the check's own timeout, instead of spending the direct probe's
    /// budget on requests the walk after them needs: the first request alone
    /// could wait out `SEND_RESPONSE_TIMEOUT`.
    #[tokio::test]
    async fn a_return_check_on_a_quiet_device_ends_at_its_timeout() {
        let (raw, _) = ScriptedRawHidChannel::with_responder(ping_reply);
        let channel = scripted_channel(raw).await;
        let mut departed = DepartedUnits::default();
        departed.keep(sample_cached(Some(sample_model(
            Some("serial"),
            [1, 2, 3, 4],
        ))));
        let cache = HashMap::new();
        let timeouts = ProbeTimeouts {
            returning_check: Duration::from_millis(100),
            ..ProbeTimeouts::DEFAULT
        };
        let pass = PassContext {
            cache: &cache,
            departed: &departed,
            now: Instant::now(),
            subscriptions: None,
            timeouts: &timeouts,
        };

        let started = Instant::now();
        let walk = returning_walk(&channel, pass).await;
        let took = started.elapsed();

        assert!(
            walk.is_none(),
            "a device that never answers returns no walk"
        );
        assert!(
            took < SEND_RESPONSE_TIMEOUT,
            "the check ended at its own timeout, not a request's: took {took:?}"
        );
    }

    /// The outcome of a full walk of unit `[1, 2, 3, 4]` on a node new to the
    /// cache, after a return check that reused no walk, given the walks the
    /// host already holds.
    fn full_walk_outcome(
        cache: &HashMap<CacheKey, Cached>,
        departed: &DepartedUnits,
        node: &NodeInfo,
    ) -> CacheOutcome {
        let timeouts = ProbeTimeouts::DEFAULT;
        let pass = PassContext {
            cache,
            departed,
            now: Instant::now(),
            subscriptions: None,
            timeouts: &timeouts,
        };
        let walked = CacheOutcome::Fresh(
            CacheKey::Direct(node.id.clone()),
            sample_cached(Some(sample_model(None, [1, 2, 3, 4]))),
        );
        returned_outcome(None, walked, node, pass)
    }

    fn returned_route(outcome: &CacheOutcome) -> Option<&DeviceRoute> {
        match outcome {
            CacheOutcome::Returned { route, .. } => Some(route),
            _ => None,
        }
    }

    /// A Bluetooth mouse that powers back on between two snapshots and does
    /// not answer the return check in time is walked in full. It is still
    /// back — the walk reads a unit the host walked on the node it left — so
    /// its return is reported and its settings re-applied, though no snapshot
    /// showed it offline.
    #[test]
    fn a_full_walk_of_a_unit_walked_on_another_node_is_a_return() {
        let node = scripted_node_info("returned-after-a-slow-check");
        let mut departed = DepartedUnits::default();
        departed.keep(sample_cached(Some(sample_model(None, [1, 2, 3, 4]))));

        let outcome = full_walk_outcome(&HashMap::new(), &departed, &node);

        assert_eq!(
            returned_route(&outcome),
            Some(&DeviceRoute::Direct {
                vendor_id: node.vendor_id,
                product_id: node.product_id,
            }),
            "the return is reported for the node it came back on"
        );
        assert!(
            matches!(&outcome, CacheOutcome::Returned { key, .. } if *key == CacheKey::Direct(node.id.clone())),
            "and its fresh walk is stored under that node"
        );

        // The old node's entry, still inside its eviction grace, shows the
        // same return.
        let cache = HashMap::from([(
            CacheKey::Direct(NodeId::from("left-node".to_string())),
            sample_cached(Some(sample_model(None, [1, 2, 3, 4]))),
        )]);
        let outcome = full_walk_outcome(&cache, &DepartedUnits::default(), &node);
        assert!(returned_route(&outcome).is_some());
    }

    /// A full walk is no return when the host knows no walk of the unit — a
    /// device seen for the first time — or when the node is already cached,
    /// as when a stale entry is walked again.
    #[test]
    fn a_full_walk_of_an_unknown_unit_or_a_known_node_is_no_return() {
        let node = scripted_node_info("first-sighting");
        let mut other_unit = DepartedUnits::default();
        other_unit.keep(sample_cached(Some(sample_model(None, [9, 9, 9, 9]))));
        let outcome = full_walk_outcome(&HashMap::new(), &other_unit, &node);
        assert!(matches!(outcome, CacheOutcome::Fresh(..)), "first sighting");

        let cache = HashMap::from([(
            CacheKey::Direct(node.id.clone()),
            sample_cached(Some(sample_model(None, [1, 2, 3, 4]))),
        )]);
        let outcome = full_walk_outcome(&cache, &DepartedUnits::default(), &node);
        assert!(matches!(outcome, CacheOutcome::Fresh(..)), "re-walked node");
    }

    // Regression: direct peripherals with no HID++ serial and an all-zero unit id
    // need a stable `serial:` config key across Bluetooth reconnects.
    // Counter-proof: dropping the `model.serial_number = Some(...)` assignments
    // in `backfill_direct_serial` leaves `serial_number` as `None` here.
    #[test]
    fn direct_device_without_hidpp_serial_inherits_os_serial() {
        let mut model = Some(sample_model(None, [0; 4]));
        let key = CacheKey::Direct(NodeId::from("test-node".to_string()));
        let mut outcome = CacheOutcome::Fresh(key, sample_cached(model.clone()));

        backfill_direct_serial(&mut model, &mut outcome, Some("f4:73:35:43:c8:12"));

        assert_eq!(
            model.as_ref().and_then(|m| m.serial_number.as_deref()),
            Some("f4:73:35:43:c8:12")
        );
        match outcome {
            CacheOutcome::Fresh(_, cached) => {
                assert_eq!(
                    cached
                        .probe
                        .model_info
                        .as_ref()
                        .and_then(|m| m.serial_number.as_deref()),
                    Some("f4:73:35:43:c8:12")
                );
            }
            _ => panic!("expected Fresh outcome"),
        }
    }

    #[test]
    fn direct_device_in_update_outcome_inherits_os_serial() {
        let mut model = Some(sample_model(None, [0; 4]));
        let key = CacheKey::Direct(NodeId::from("test-node".to_string()));
        let mut outcome = CacheOutcome::Update(key, sample_cached(model.clone()));

        backfill_direct_serial(&mut model, &mut outcome, Some("f4:73:35:43:c8:12"));

        assert_eq!(
            model.as_ref().and_then(|m| m.serial_number.as_deref()),
            Some("f4:73:35:43:c8:12")
        );
        match outcome {
            CacheOutcome::Update(_, cached) => {
                assert_eq!(
                    cached
                        .probe
                        .model_info
                        .as_ref()
                        .and_then(|m| m.serial_number.as_deref()),
                    Some("f4:73:35:43:c8:12")
                );
            }
            _ => panic!("expected Update outcome"),
        }
    }

    #[test]
    fn direct_device_with_existing_hidpp_serial_is_not_overwritten() {
        let mut model = Some(sample_model(Some("1945LZ04A8"), [0xfc, 0, 0, 0]));
        let key = CacheKey::Direct(NodeId::from("test-node".to_string()));
        let mut outcome = CacheOutcome::Fresh(key, sample_cached(model.clone()));

        backfill_direct_serial(&mut model, &mut outcome, Some("f4:73:35:43:c8:12"));

        assert_eq!(
            model.as_ref().and_then(|m| m.serial_number.as_deref()),
            Some("1945LZ04A8")
        );
        match outcome {
            CacheOutcome::Fresh(_, cached) => {
                assert_eq!(
                    cached
                        .probe
                        .model_info
                        .as_ref()
                        .and_then(|m| m.serial_number.as_deref()),
                    Some("1945LZ04A8")
                );
            }
            _ => panic!("expected Fresh outcome"),
        }
    }

    #[test]
    fn direct_device_with_empty_or_whitespace_os_serial_remains_none() {
        let mut model = Some(sample_model(None, [0; 4]));
        let key = CacheKey::Direct(NodeId::from("test-node".to_string()));
        let mut outcome = CacheOutcome::Fresh(key, sample_cached(model.clone()));

        backfill_direct_serial(&mut model, &mut outcome, Some("  \0\0 "));

        assert!(
            model
                .as_ref()
                .and_then(|m| m.serial_number.as_deref())
                .is_none()
        );
    }

    // Regression: a stable non-zero unit id must not be displaced by host serial.
    // Counter-proof: removing the `!unit_id_is_physical(model.unit_id)` gate in
    // `backfill_direct_serial` sets `serial_number` and breaks the assertion below.
    #[test]
    fn direct_device_with_physical_unit_id_does_not_inherit_os_serial() {
        let mut model = Some(sample_model(None, [0xfc, 0, 0, 0]));
        let key = CacheKey::Direct(NodeId::from("test-node".to_string()));
        let mut outcome = CacheOutcome::Fresh(key, sample_cached(model.clone()));

        backfill_direct_serial(&mut model, &mut outcome, Some("f4:73:35:43:c8:12"));

        assert!(
            model
                .as_ref()
                .and_then(|m| m.serial_number.as_deref())
                .is_none(),
            "a physical unit id must keep the unit-keyed config identity"
        );
    }

    // Regression: settings under `unit:<hex>` must keep resolving after the PR's
    // transport-serial backfill runs on the same probe result.
    // Counter-proof: the same `!unit_id_is_physical` gate — when removed,
    // `resolve_device_key` answers `serial:…` with no saved entry and
    // `invert_scroll` is false even though `unit:fc000000` is set.
    #[test]
    fn direct_transport_serial_backfill_preserves_unit_keyed_settings() {
        use openlogi_core::config::Config;
        use openlogi_core::device_order::{DeviceIdentity, DeviceStableId};
        use openlogi_core::hid::DeviceRoute;

        let unit_id = [0xfc, 0, 0, 0];
        let mut model = Some(sample_model(None, unit_id));
        let key = CacheKey::Direct(NodeId::from("test-node".to_string()));
        let mut outcome = CacheOutcome::Fresh(key, sample_cached(model.clone()));
        backfill_direct_serial(&mut model, &mut outcome, Some("f4:73:35:43:c8:12"));

        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb342,
        };
        let serial = model.as_ref().and_then(|m| m.serial_number.as_deref());
        let stable = DeviceStableId::from_parts(Some(&route), 0xff, serial, unit_id);
        let identity = DeviceIdentity::from_parts(serial, unit_id);

        let mut config = Config::default();
        config.set_invert_scroll("unit:fc000000", true);

        let resolved = config
            .resolve_device_key(&stable, Some(&identity))
            .expect("physical unit identity resolves");
        assert_eq!(resolved.as_str(), "unit:fc000000");
        assert!(
            config.invert_scroll(resolved.as_str()),
            "unit-keyed settings must survive transport-serial backfill"
        );
    }
}
