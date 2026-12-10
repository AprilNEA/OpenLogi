use std::sync::Arc;
use std::time::{Duration, Instant};

use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus, LockKey};
use openlogi_fixture::RequestMatch;
use tokio::sync::mpsc;

use super::Enumerator;
use super::cache::{CACHE_MISS_GRACE, CacheKey, REFRESH_INTERVAL};
use super::events::{HidppEventSource, event_channel, observed_event_channel};
use super::replay_test_support::{
    BOLT_CHANNEL, BOLT_UID, BoltSlot, DIRECT_CHANNEL, HEADSET_CHANNEL, HEADSET_PRODUCT_ID,
    HIDPP20_RECEIVER_CHANNEL, HIDPP20_RECEIVER_UID, adc_error, adc_reading, battery_only_fixture,
    bolt_fixture, connection_notification, direct_fixture, headset_fixture,
    hidpp20_receiver_device, hidpp20_receiver_fixture, hidpp20_receiver_route_fixture,
    hidpp20_receiver_stalled_walk_fixture, lock_key_fixture, malformed_dpi_fixture,
    setting_fixture, short, voltage_reading,
};
use crate::replay::{ChannelConnection, NodePresence, OpenOutcome, ReplayBackend, ReplayTopology};
use crate::{ChannelRegistry, DeviceRoute, get_dpi};
use openlogi_core::device::{DeviceInventory, PairedDevice, ReceiverInfo};

#[tokio::test]
async fn empty_receiver_inventory_preserves_its_selected_open_error_after_channels_close() {
    let fixture = bolt_fixture("pairing-open-error", &[], 1);
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .unwrap(),
    );
    let identities = crate::pairing::ReceiverIdentityCache::default();
    let mut enumerator =
        Enumerator::with_backend(backend.clone()).with_receiver_identity_cache(identities.clone());
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    let inventory = enumerator.enumerate().await.unwrap();
    assert_eq!(inventory.len(), 1);
    assert!(inventory[0].paired.is_empty());
    assert_eq!(inventory[0].receiver.unique_id.as_deref(), Some(BOLT_UID));
    // Pairing retains identity evidence after exclusive ownership closes the
    // inventory channels. It must not need a paired-device route to do so.
    drop(enumerator);
    backend
        .set_open_outcome(&node_id, OpenOutcome::Denied)
        .unwrap();
    let (_commands, command_rx) = mpsc::unbounded_channel();
    let (events, mut event_rx) = mpsc::unbounded_channel();
    let result = crate::pairing::run_pairing_with_inventory(
        &*backend,
        crate::pairing::ReceiverSelector::ReceiverUid {
            product_id: 0xc548,
            uid: BOLT_UID.to_ascii_lowercase(),
        },
        command_rx,
        events,
        Some(&identities),
    )
    .await;
    assert!(matches!(result, Err(crate::pairing::PairingError::Hid(_))));
    assert!(matches!(
        event_rx.recv().await,
        Some(crate::pairing::PairingEvent::Failed(
            crate::pairing::PairingError::Hid(_)
        ))
    ));
    assert_eq!(backend.open_count(&node_id).unwrap(), 2);
    backend.require_complete().unwrap();
}

#[tokio::test]
async fn receiver_identity_evidence_is_removed_on_confirmed_disconnect() {
    let fixture = bolt_fixture("pairing-identity-disconnect", &[], 1);
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .unwrap(),
    );
    let identities = crate::pairing::ReceiverIdentityCache::default();
    let mut enumerator =
        Enumerator::with_backend(backend.clone()).with_receiver_identity_cache(identities.clone());
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    assert_eq!(enumerator.enumerate().await.unwrap().len(), 1);
    assert_eq!(
        identities.identity(&node_id),
        Some((0xc548, BOLT_UID.into()))
    );
    backend
        .set_node_presence(&node_id, NodePresence::Absent)
        .unwrap();
    backend
        .set_channel_connection(BOLT_CHANNEL, ChannelConnection::Disconnected)
        .unwrap();
    assert!(enumerator.enumerate().await.unwrap().is_empty());
    assert!(identities.identity(&node_id).is_none());
    backend.require_complete().unwrap();
}

#[tokio::test]
async fn a_missing_receiver_uid_requests_repair_without_retiring_a_healthy_channel() {
    let mut fixture = bolt_fixture("uid-repair", &[], 2);
    fixture.cassette.exchanges[1].response = Some(vec![0x10, 0xff, 0x8f, 0x83, 0xfb, 0x02, 0]);
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .unwrap(),
    );
    let mut enumerator = Enumerator::with_backend(backend.clone());
    let (first, _, healthy) = enumerator.enumerate_reporting_completeness().await.unwrap();
    assert!(healthy, "a missing UID must not suspend healthy devices");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].receiver.unique_id, None);
    assert!(
        enumerator.retry_needed_last_tick(),
        "identity needs a bounded repair pass"
    );
    let (second, _, healthy) = enumerator.enumerate_reporting_completeness().await.unwrap();
    assert!(healthy);
    assert_eq!(second[0].receiver.unique_id.as_deref(), Some(BOLT_UID));
    assert!(!enumerator.retry_needed_last_tick());
    assert_eq!(backend.open_count(&node_id).unwrap(), 1);
    backend.require_complete().unwrap();
}

#[tokio::test]
async fn receiver_slots_interleave_on_one_channel_and_lifecycle_events_coalesce() {
    let slots = [
        BoltSlot {
            slot: 1,
            online: true,
        },
        BoltSlot {
            slot: 2,
            online: true,
        },
        BoltSlot {
            slot: 3,
            online: false,
        },
    ];
    let fixture = bolt_fixture("interleaved-slots", &slots, 1);
    let expected = fixture.inventory.clone();
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid multi-slot replay"),
    );
    let slot_one = backend
        .hold_next_response(
            BOLT_CHANNEL,
            RequestMatch::Hidpp20,
            &short(1, 0, 0x10, [0, 0, 0]),
        )
        .expect("known channel");
    let slot_two = backend
        .hold_next_response(
            BOLT_CHANNEL,
            RequestMatch::Hidpp20,
            &short(2, 0, 0x10, [0, 0, 0]),
        )
        .expect("known channel");
    let (notifier, mut events, observed) = observed_event_channel();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_event_notifier(notifier);
    enumerator.timeouts.arrival_drain = Duration::ZERO;

    let (inventory, ()) = tokio::join!(enumerator.enumerate(), async {
        tokio::join!(slot_one.request_written(), slot_two.request_written());
        slot_two.release();
        slot_one.release();
    });
    let inventory = inventory.expect("receiver probe succeeds");

    assert_eq!(inventory, [expected]);
    assert_eq!(backend.open_count(&node_id).expect("known node"), 1);
    assert_eq!(
        backend
            .channel_completion(BOLT_CHANNEL)
            .expect("known channel")
            .channel_open_count,
        1
    );
    assert!(
        backend
            .channel_completion(BOLT_CHANNEL)
            .expect("known channel")
            .written_reports
            .iter()
            .all(|report| report.get(1) != Some(&3)),
        "the sleeping slot must surface from pairing registers without feature probes"
    );
    backend
        .require_complete()
        .expect("all interleaved receiver exchanges consumed");

    let notification = connection_notification(1);
    assert_eq!(
        backend
            .emit_channel_report(BOLT_CHANNEL, &notification)
            .expect("known channel"),
        1
    );
    assert_eq!(
        backend
            .emit_channel_report(BOLT_CHANNEL, &notification)
            .expect("known channel"),
        1
    );
    observed.wait_for(2).await;
    assert_eq!(events.try_recv(), Ok(HidppEventSource::ReceiverConnection));
    assert_eq!(events.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

#[tokio::test]
async fn transient_open_failure_requests_one_bounded_repair() {
    let fixture = direct_fixture(OpenOutcome::Denied, 1);
    let expected = fixture.inventory.clone();
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid direct replay"),
    );
    let mut enumerator = Enumerator::with_backend(backend.clone());

    let (failed, complete, healthy) = enumerator
        .enumerate_reporting_completeness()
        .await
        .expect("a per-node open error is not a fatal enumeration error");
    assert!(failed.is_empty());
    assert!(!complete);
    assert!(!healthy);
    assert!(enumerator.retry_needed_last_tick());
    assert_eq!(backend.open_count(&node_id).expect("known node"), 1);

    backend
        .set_open_outcome(&node_id, OpenOutcome::Hidpp)
        .expect("known node");
    let (repaired, complete, healthy) = enumerator
        .enumerate_reporting_completeness()
        .await
        .expect("repair succeeds");

    assert_eq!(repaired, [expected]);
    assert!(complete);
    assert!(healthy);
    assert!(!enumerator.retry_needed_last_tick());
    assert_eq!(backend.open_count(&node_id).expect("known node"), 2);
    assert_eq!(
        backend
            .channel_completion(DIRECT_CHANNEL)
            .expect("known channel")
            .channel_open_count,
        1,
        "the denied attempt must not create a raw channel lifetime"
    );
    backend.require_complete().expect("repair probe consumed");
}

#[tokio::test]
async fn disconnected_stale_channel_replays_last_good_then_opens_a_replacement() {
    let fixture = bolt_fixture(
        "disconnected-channel",
        &[BoltSlot {
            slot: 1,
            online: true,
        }],
        2,
    );
    let expected = fixture.inventory.clone();
    let route = crate::DeviceRoute::Bolt {
        receiver_uid: BOLT_UID.to_string(),
        slot: 1,
    };
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid Bolt replay"),
    );
    let registry = ChannelRegistry::default();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_registry(registry.clone());
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    let initial = enumerator
        .enumerate()
        .await
        .expect("initial probe succeeds");
    assert_eq!(
        initial,
        std::slice::from_ref(&expected),
        "receiver completion: {:#?}",
        backend
            .channel_completion(BOLT_CHANNEL)
            .expect("known channel")
    );
    assert!(
        !enumerator.replaced_channels_last_tick(),
        "a first open replaces nothing"
    );
    let stale = registry.lookup(&route).expect("receiver route published");

    backend
        .set_channel_connection(BOLT_CHANNEL, ChannelConnection::Disconnected)
        .expect("known channel");
    let first_failure = enumerator.enumerate().await.expect("failed probe replays");
    assert_eq!(first_failure, std::slice::from_ref(&expected));
    assert!(enumerator.ledger.contains_last_good(&node_id));
    assert!(!stale.channel().is_connected());
    assert!(registry.is_current(&stale));
    assert!(!enumerator.replaced_channels_last_tick());

    let second_failure = enumerator
        .enumerate()
        .await
        .expect("second failed probe retires");
    assert_eq!(second_failure, std::slice::from_ref(&expected));
    assert!(enumerator.channels.is_retiring(&node_id));
    assert!(!registry.is_current(&stale));
    assert!(registry.lookup(&route).is_none());
    assert!(!enumerator.replaced_channels_last_tick());
    drop(stale);

    backend
        .set_channel_connection(BOLT_CHANNEL, ChannelConnection::Connected)
        .expect("known channel");
    let draining = enumerator
        .enumerate()
        .await
        .expect("quiescent retirement is deferred for one pass");
    assert_eq!(draining, std::slice::from_ref(&expected));
    assert!(!enumerator.replaced_channels_last_tick());
    let repaired = enumerator
        .enumerate()
        .await
        .expect("replacement probe succeeds");

    assert!(
        enumerator.replaced_channels_last_tick(),
        "the pass that reopens a retired channel must report the replacement"
    );
    assert_eq!(repaired, [expected]);
    let replacement = registry.lookup(&route).expect("replacement published");
    assert!(replacement.channel().is_connected());
    assert!(registry.is_current(&replacement));
    assert_eq!(backend.open_count(&node_id).expect("known node"), 2);
    let completion = backend
        .channel_completion(BOLT_CHANNEL)
        .expect("known channel");
    assert_eq!(completion.channel_open_count, 2);
    assert_eq!(
        backend
            .channel_lifetime_count(BOLT_CHANNEL)
            .expect("known channel"),
        1,
        "the disconnected lifetime must be retired before replacement"
    );
    completion
        .require_complete()
        .expect("both successful probe cassettes consumed");
}

/// A node the OS keeps listing but that stops answering — a wedged receiver,
/// or a powered-off Bluetooth mouse whose node lingers — keeps being retired
/// and reopened. Its replay grace runs out on the first reopen, so the agent
/// sees it go offline: no reopen after that is an unobserved reconnect, and
/// reporting one would re-apply every online device's settings and re-arm
/// every capture on each cycle.
#[tokio::test]
async fn reopening_a_channel_the_agent_saw_go_offline_reports_no_replacement() {
    let fixture = bolt_fixture(
        "persistently-dead-channel",
        &[BoltSlot {
            slot: 1,
            online: true,
        }],
        2,
    );
    let expected = fixture.inventory.clone();
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid Bolt replay"),
    );
    let registry = ChannelRegistry::default();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_registry(registry.clone());
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    let initial = enumerator
        .enumerate()
        .await
        .expect("initial probe succeeds");
    assert_eq!(initial, std::slice::from_ref(&expected));

    // Two retire/reopen cycles on a dead channel: the first reopen exhausts
    // the replay grace, the second finds the node already surfaced offline.
    backend
        .set_channel_connection(BOLT_CHANNEL, ChannelConnection::Disconnected)
        .expect("known channel");
    for _ in 0..16 {
        if backend.open_count(&node_id).expect("known node") == 3 {
            break;
        }
        enumerator
            .enumerate()
            .await
            .expect("a dead channel still enumerates");
        assert!(
            !enumerator.replaced_channels_last_tick(),
            "a reopen past the replay grace is not an unobserved reconnect"
        );
    }
    assert_eq!(
        backend.open_count(&node_id).expect("known node"),
        3,
        "the dead channel must have been reopened twice"
    );
    assert!(!enumerator.ledger.contains_last_good(&node_id));

    // The receiver answers again on the next reopen. The agent saw it go
    // offline, so its offline→online transition re-applies the settings.
    backend
        .set_channel_connection(BOLT_CHANNEL, ChannelConnection::Connected)
        .expect("known channel");
    let mut recovered = Vec::new();
    for _ in 0..16 {
        if backend.open_count(&node_id).expect("known node") == 4 {
            break;
        }
        recovered = enumerator
            .enumerate()
            .await
            .expect("the reopened channel enumerates");
        assert!(
            !enumerator.replaced_channels_last_tick(),
            "a node already surfaced offline comes back as a transition"
        );
    }
    assert_eq!(backend.open_count(&node_id).expect("known node"), 4);
    assert_eq!(recovered, [expected]);
    assert!(enumerator.ledger.contains_last_good(&node_id));
    backend
        .channel_completion(BOLT_CHANNEL)
        .expect("known channel")
        .require_complete()
        .expect("both successful probe cassettes consumed");
}

/// The direct-device counterpart of the receiver case above. Windows can drop
/// and re-create a Bluetooth HID node faster than one reconciliation, so the
/// node never leaves the OS listing while its handle is dead. Node-vanish
/// retirement cannot fire, and a still-fresh cached probe asks the device
/// nothing: the transport's disconnect is the only evidence left, and the
/// probe must report it so the ledger retires the channel.
#[tokio::test]
async fn disconnected_direct_channel_replays_last_good_then_opens_a_replacement() {
    let fixture = direct_fixture(OpenOutcome::Hidpp, 1);
    let expected = fixture.inventory.clone();
    let route = crate::DeviceRoute::Direct {
        vendor_id: expected.receiver.vendor_id,
        product_id: expected.receiver.product_id,
    };
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid direct replay"),
    );
    let registry = ChannelRegistry::default();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_registry(registry.clone());
    let initial = enumerator
        .enumerate()
        .await
        .expect("initial probe succeeds");
    assert_eq!(initial, std::slice::from_ref(&expected));
    let stale = registry.lookup(&route).expect("direct route published");

    backend
        .set_channel_connection(DIRECT_CHANNEL, ChannelConnection::Disconnected)
        .expect("known channel");
    let first_failure = enumerator.enumerate().await.expect("failed probe replays");
    assert_eq!(first_failure, std::slice::from_ref(&expected));
    assert!(enumerator.ledger.contains_last_good(&node_id));
    assert!(!stale.channel().is_connected());
    assert!(registry.is_current(&stale));

    let second_failure = enumerator
        .enumerate()
        .await
        .expect("second failed probe retires");
    assert_eq!(second_failure, std::slice::from_ref(&expected));
    assert!(
        enumerator.channels.is_retiring(&node_id),
        "a disconnected direct channel must be retired, not served from the probe cache"
    );
    assert!(!registry.is_current(&stale));
    assert!(registry.lookup(&route).is_none());
    drop(stale);

    backend
        .set_channel_connection(DIRECT_CHANNEL, ChannelConnection::Connected)
        .expect("known channel");
    let draining = enumerator
        .enumerate()
        .await
        .expect("quiescent retirement is deferred for one pass");
    assert_eq!(draining, std::slice::from_ref(&expected));
    let repaired = enumerator
        .enumerate()
        .await
        .expect("replacement probe succeeds");

    assert_eq!(repaired, [expected]);
    let replacement = registry.lookup(&route).expect("replacement published");
    assert!(replacement.channel().is_connected());
    assert!(registry.is_current(&replacement));
    assert_eq!(backend.open_count(&node_id).expect("known node"), 2);
    assert_eq!(
        backend
            .channel_lifetime_count(DIRECT_CHANNEL)
            .expect("known channel"),
        1,
        "the disconnected lifetime must be retired before replacement"
    );
    backend
        .channel_completion(DIRECT_CHANNEL)
        .expect("known channel")
        .require_complete()
        .expect("the initial probe cassette is consumed");
}

/// Capture's liveness ping can find a direct channel dead while inventory
/// still publishes it and would need two failed probes, each up to its whole
/// timeout, to notice (#2020). A report retires it on the very next pass.
#[tokio::test]
async fn a_direct_channel_capture_reports_dead_retires_on_the_next_pass() {
    let fixture = direct_fixture(OpenOutcome::Hidpp, 1);
    let expected = fixture.inventory.clone();
    let route = crate::DeviceRoute::Direct {
        vendor_id: expected.receiver.vendor_id,
        product_id: expected.receiver.product_id,
    };
    let node_id = fixture.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid direct replay"),
    );
    let registry = ChannelRegistry::default();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_registry(registry.clone());
    let initial = enumerator
        .enumerate()
        .await
        .expect("initial probe succeeds");
    assert_eq!(initial, std::slice::from_ref(&expected));
    let stale = registry.lookup(&route).expect("direct route published");

    assert!(registry.report_dead(&stale));
    tokio::time::timeout(Duration::from_secs(1), enumerator.dead_channel_reported())
        .await
        .expect("a report wakes the inventory watcher");
    let reported = enumerator
        .enumerate()
        .await
        .expect("the reporting pass replays");
    assert_eq!(
        reported,
        std::slice::from_ref(&expected),
        "the device stays listed while its channel drains"
    );
    assert!(
        enumerator.channels.is_retiring(&node_id),
        "one pass retires a reported channel"
    );
    assert!(!registry.is_current(&stale));
    assert!(registry.lookup(&route).is_none());
    assert!(!registry.report_dead(&stale));
    assert!(
        registry.take_dead_reports().is_empty(),
        "a channel inventory already withdrew is not reported again"
    );
    drop(stale);

    let draining = enumerator
        .enumerate()
        .await
        .expect("quiescent retirement is deferred for one pass");
    assert_eq!(draining, std::slice::from_ref(&expected));
    let repaired = enumerator
        .enumerate()
        .await
        .expect("replacement probe succeeds");

    assert!(
        enumerator.replaced_channels_last_tick(),
        "the reopen must report the replacement so settings and captures re-apply"
    );
    assert_eq!(repaired, [expected]);
    let replacement = registry.lookup(&route).expect("replacement published");
    assert!(registry.is_current(&replacement));
    assert_eq!(backend.open_count(&node_id).expect("known node"), 2);
    enumerator
        .enumerate()
        .await
        .expect("the replacement keeps serving");
    assert!(
        !enumerator.replaced_channels_last_tick(),
        "only the pass that opens a replacement reports it"
    );
    backend
        .channel_completion(DIRECT_CHANNEL)
        .expect("known channel")
        .require_complete()
        .expect("the initial probe cassette is consumed");
}

/// Upper bound on one enumeration pass in the channel-replacement tests
/// below, so a pass that stops returning fails the test instead of hanging
/// it. A failing pass over the replay backend takes milliseconds.
const PASS_DEADLINE: Duration = Duration::from_secs(10);

/// One enumeration pass, bounded by [`PASS_DEADLINE`].
async fn bounded_pass(enumerator: &mut Enumerator) {
    tokio::time::timeout(PASS_DEADLINE, enumerator.enumerate())
        .await
        .expect("an enumeration pass stalled past its deadline")
        .expect("a pass still yields a snapshot");
}

/// A probed direct node on a replay backend, with its last-good inventory
/// established, for the channel-replacement tests below.
async fn probed_direct_node() -> (
    Arc<ReplayBackend>,
    ChannelRegistry,
    Enumerator,
    crate::backend::NodeId,
    crate::DeviceRoute,
) {
    let fixture = direct_fixture(OpenOutcome::Hidpp, 1);
    let node_id = fixture.node_id.clone();
    let route = crate::DeviceRoute::Direct {
        vendor_id: fixture.inventory.receiver.vendor_id,
        product_id: fixture.inventory.receiver.product_id,
    };
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid direct replay"),
    );
    let registry = ChannelRegistry::default();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_registry(registry.clone());
    bounded_pass(&mut enumerator).await;
    (backend, registry, enumerator, node_id, route)
}

/// Failed passes the node's channel generation `opens` sits through before
/// the enumerator retires it. Passes spent draining the previous generation
/// are not counted.
async fn failed_passes_until_retired(
    backend: &ReplayBackend,
    enumerator: &mut Enumerator,
    node_id: &crate::backend::NodeId,
    opens: usize,
) -> usize {
    let mut failed = 0;
    for _ in 0..64 {
        bounded_pass(enumerator).await;
        if backend.open_count(node_id).expect("known node") < opens {
            continue;
        }
        failed += 1;
        if enumerator.channels.is_retiring(node_id) {
            return failed;
        }
    }
    panic!("generation {opens} was never retired");
}

/// A replacement that fails the way the channel it replaced did is not a
/// cure, so it is held to twice the failures before it is replaced in turn:
/// a node the OS keeps listing but will not let us reach (while another
/// process holds Secure Event Input, #1799) must not churn handles every few
/// seconds.
#[tokio::test]
async fn a_replacement_that_keeps_failing_is_retired_after_twice_the_failures() {
    let (backend, _registry, mut enumerator, node_id, _route) = probed_direct_node().await;
    backend
        .set_channel_connection(DIRECT_CHANNEL, ChannelConnection::Disconnected)
        .expect("known channel");

    let original = failed_passes_until_retired(&backend, &mut enumerator, &node_id, 1).await;
    let replacement = failed_passes_until_retired(&backend, &mut enumerator, &node_id, 2).await;
    let next = failed_passes_until_retired(&backend, &mut enumerator, &node_id, 3).await;

    assert_eq!(
        original, 2,
        "the original channel retires at the base threshold"
    );
    assert_eq!(replacement, original * 2);
    assert_eq!(next, replacement * 2);
}

/// Capture reporting a channel dead is not the ledger's failure streak, even
/// when it lands mid-streak: the channel opened in its place starts from the
/// base threshold.
#[tokio::test]
async fn a_capture_reported_retirement_does_not_raise_the_threshold() {
    let (backend, registry, mut enumerator, node_id, route) = probed_direct_node().await;
    let stale = registry.lookup(&route).expect("direct route published");
    backend
        .set_channel_connection(DIRECT_CHANNEL, ChannelConnection::Disconnected)
        .expect("known channel");
    bounded_pass(&mut enumerator).await;
    assert!(
        !enumerator.channels.is_retiring(&node_id),
        "one failure is below the threshold"
    );
    assert!(registry.report_dead(&stale));
    tokio::time::timeout(Duration::from_secs(1), enumerator.dead_channel_reported())
        .await
        .expect("a report wakes the inventory watcher");
    bounded_pass(&mut enumerator).await;
    assert!(enumerator.channels.is_retiring(&node_id));
    drop(stale);

    let replacement = failed_passes_until_retired(&backend, &mut enumerator, &node_id, 2).await;

    assert_eq!(replacement, 2, "the replacement keeps the base threshold");
}

/// A receiver's channel carries every paired slot, so a silent device behind
/// it must not take the channel down for the others.
#[tokio::test]
async fn a_receiver_slot_capture_report_leaves_the_receiver_channel_published() {
    let fixture = bolt_fixture(
        "dead-report-receiver",
        &[BoltSlot {
            slot: 1,
            online: true,
        }],
        1,
    );
    let route = crate::DeviceRoute::Bolt {
        receiver_uid: BOLT_UID.to_string(),
        slot: 1,
    };
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid Bolt replay"),
    );
    let registry = ChannelRegistry::default();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_registry(registry.clone());
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    enumerator
        .enumerate()
        .await
        .expect("initial probe succeeds");
    let slot = registry.lookup(&route).expect("receiver route published");

    assert!(!registry.report_dead(&slot));

    assert!(registry.take_dead_reports().is_empty());
    assert!(registry.is_current(&slot));
}

#[tokio::test]
async fn vanished_direct_node_ages_out_independently_of_a_sleeping_receiver_slot() {
    let direct = direct_fixture(OpenOutcome::Hidpp, 1);
    let sleeping = bolt_fixture(
        "sleeping-slot",
        &[BoltSlot {
            slot: 1,
            online: false,
        }],
        6,
    );
    let direct_inventory = direct.inventory.clone();
    let sleeping_inventory = sleeping.inventory.clone();
    let direct_id = direct.node_id.clone();
    let sleeping_id = sleeping.node_id.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![direct.node, sleeping.node],
                channels: vec![direct.channel, sleeping.channel],
            },
            vec![direct.cassette, sleeping.cassette],
        )
        .expect("valid mixed replay"),
    );
    let mut enumerator = Enumerator::with_backend(backend.clone());
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    let initial = enumerator.enumerate().await.expect("mixed probe succeeds");
    assert!(initial.contains(&direct_inventory));
    assert!(
        initial.contains(&sleeping_inventory),
        "actual inventory: {initial:#?}; receiver completion: {:#?}",
        backend
            .channel_completion(BOLT_CHANNEL)
            .expect("known channel")
    );
    let direct_key = CacheKey::Direct(direct_id.clone());
    assert!(enumerator.cache.contains_key(&direct_key));

    backend
        .set_node_presence(&direct_id, NodePresence::Absent)
        .expect("known node");
    backend
        .set_channel_connection(DIRECT_CHANNEL, ChannelConnection::Disconnected)
        .expect("known channel");
    for miss in 1..=CACHE_MISS_GRACE {
        let inventory = enumerator
            .enumerate()
            .await
            .expect("sleeping receiver remains enumerable");
        assert_eq!(inventory, std::slice::from_ref(&sleeping_inventory));
        assert!(
            enumerator.cache.contains_key(&direct_key),
            "direct cache retired inside grace on miss {miss}"
        );
    }
    let after_grace = enumerator.enumerate().await.expect("cache grace advances");
    assert_eq!(after_grace, std::slice::from_ref(&sleeping_inventory));
    assert!(!enumerator.cache.contains_key(&direct_key));
    assert!(!enumerator.ledger.contains_last_good(&direct_id));
    assert!(enumerator.ledger.contains_last_good(&sleeping_id));
    assert_eq!(
        backend
            .channel_lifetime_count(DIRECT_CHANNEL)
            .expect("known channel"),
        0
    );

    backend
        .set_node_presence(&direct_id, NodePresence::Present)
        .expect("known node");
    backend
        .set_channel_connection(DIRECT_CHANNEL, ChannelConnection::Connected)
        .expect("known channel");
    backend
        .set_open_outcome(&direct_id, OpenOutcome::Denied)
        .expect("known node");
    let reappeared_but_denied = enumerator
        .enumerate()
        .await
        .expect("per-node reopen failure is bounded");
    assert_eq!(reappeared_but_denied, [sleeping_inventory]);
    assert_eq!(backend.open_count(&direct_id).expect("known node"), 2);
    assert_eq!(backend.open_count(&sleeping_id).expect("known node"), 1);
    backend
        .require_complete()
        .expect("receiver passes and initial direct probe consumed");
}

#[tokio::test]
async fn malformed_response_is_released_only_after_the_request_barrier() {
    let fixture = malformed_dpi_fixture();
    let node_id = fixture.node_id.clone();
    let route = fixture.route.clone();
    let held_request = fixture.held_request.clone();
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid malformed-response replay"),
    );
    let barrier = backend
        .hold_next_response(BOLT_CHANNEL, RequestMatch::Hidpp20, &held_request)
        .expect("known channel");
    let operation = tokio::spawn({
        let backend = Arc::clone(&backend);
        async move { get_dpi(&*backend, &route).await }
    });

    barrier.request_written().await;
    assert!(barrier.is_request_written());
    assert!(
        !operation.is_finished(),
        "the production DPI read must still await the held response"
    );
    assert!(
        backend
            .channel_completion(BOLT_CHANNEL)
            .expect("known channel")
            .is_complete(),
        "the written request consumes the cassette before response release"
    );
    barrier.release();

    operation
        .await
        .expect("DPI task joins")
        .expect_err("the released response carries a malformed error code");
    assert_eq!(backend.open_count(&node_id).expect("known node"), 1);
    assert_eq!(
        backend
            .channel_completion(BOLT_CHANNEL)
            .expect("known channel")
            .channel_open_count,
        1
    );
    backend
        .require_complete()
        .expect("malformed response cassette consumed");
}

/// Enumerate once and return the `(online, battery reading)` of the node
/// listed under `product_id`.
async fn battery_node_reading(
    enumerator: &mut Enumerator,
    product_id: u16,
) -> (bool, Option<BatteryInfo>) {
    let inventories = enumerator.enumerate().await.expect("node probe succeeds");
    let node = inventories
        .iter()
        .find(|inventory| inventory.receiver.product_id == product_id)
        .unwrap_or_else(|| panic!("node {product_id:#06x} listed: {inventories:#?}"));
    let device = &node.paired[0];
    (device.online, device.battery.clone())
}

/// Enumerate once and return the `(online, battery percentage)` of the node
/// listed under `product_id`.
async fn battery_node_state(enumerator: &mut Enumerator, product_id: u16) -> (bool, Option<u8>) {
    let (online, battery) = battery_node_reading(enumerator, product_id).await;
    (online, battery.and_then(|battery| battery.percentage))
}

/// Enumerate once and return the headset's `(online, battery percentage)`.
async fn headset_state(enumerator: &mut Enumerator) -> (bool, Option<u8>) {
    battery_node_state(enumerator, HEADSET_PRODUCT_ID).await
}

#[tokio::test]
async fn headset_dongle_goes_offline_while_its_headset_is_off() {
    // On, switched off (the G733 dongle's captured 0x05 answer), on again.
    let fixture = headset_fixture(&[
        adc_reading(3890, 0x01),
        adc_error(0x05),
        adc_reading(3885, 0x01),
    ]);
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid headset replay"),
    );
    let mut enumerator = Enumerator::with_backend(backend.clone());
    enumerator.timeouts.arrival_drain = Duration::ZERO;

    assert_eq!(headset_state(&mut enumerator).await, (true, Some(65)));
    assert_eq!(
        headset_state(&mut enumerator).await,
        (false, None),
        "an unlinked headset is offline and its last reading is cleared"
    );
    assert_eq!(headset_state(&mut enumerator).await, (true, Some(64)));
    backend
        .require_complete()
        .expect("every scripted headset exchange consumed");
}

#[tokio::test]
async fn headset_stale_reprobe_preserves_unavailable_link_state() {
    let offline = (false, None);
    let online = (true, Some(65));
    let cases = [
        (adc_error(0x05), offline, adc_error(0x08), offline),
        (adc_error(0x05), offline, adc_reading(3905, 0x0f), offline),
        (adc_reading(3890, 0x01), online, adc_error(0x08), online),
        (
            adc_reading(3890, 0x01),
            online,
            adc_reading(3905, 0x0f),
            online,
        ),
        (adc_reading(3890, 0x01), online, adc_error(0x05), offline),
        (adc_error(0x05), offline, adc_reading(3890, 0x01), online),
    ];
    for (initial, before, reprobed, after) in cases {
        let mut fixture = headset_fixture(&[initial]);
        let key = CacheKey::Direct(fixture.node.info.id.clone());
        // Repeat the immutable walk before the next ADC answer; recovery then uses the cache.
        fixture.cassette.exchanges.extend(
            headset_fixture(&[reprobed, adc_reading(3885, 0x01)])
                .cassette
                .exchanges,
        );
        let backend = Arc::new(
            ReplayBackend::new(
                ReplayTopology {
                    nodes: vec![fixture.node],
                    channels: vec![fixture.channel],
                },
                vec![fixture.cassette],
            )
            .expect("valid headset replay"),
        );
        let mut enumerator = Enumerator::with_backend(backend.clone());
        enumerator.timeouts.arrival_drain = Duration::ZERO;

        assert_eq!(headset_state(&mut enumerator).await, before);
        enumerator
            .cache
            .get_mut(&key)
            .expect("the initial probe is cached")
            .probed_at = Instant::now()
            .checked_sub(REFRESH_INTERVAL + Duration::from_nanos(1))
            .expect("the refresh interval fits the monotonic clock");
        assert_eq!(
            headset_state(&mut enumerator).await,
            after,
            "a full reprobe changes link state only when ADC supplies evidence"
        );
        assert_eq!(headset_state(&mut enumerator).await, (true, Some(64)));
        backend
            .require_complete()
            .expect("the full reprobe and recovery exchanges are consumed");
    }
}

#[tokio::test]
async fn headset_first_seen_while_off_is_listed_offline() {
    // No lighting or pointer feature: only the unlinked answer proves a
    // device, so the node must not be rejected as a receiver's side interface.
    let fixture = headset_fixture(&[adc_error(0x05)]);
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid headset replay"),
    );
    let mut enumerator = Enumerator::with_backend(backend.clone());
    enumerator.timeouts.arrival_drain = Duration::ZERO;

    assert_eq!(headset_state(&mut enumerator).await, (false, None));
    backend
        .require_complete()
        .expect("every scripted headset exchange consumed");
}

#[tokio::test]
async fn headset_switch_off_broadcast_requests_reconciliation_to_offline() {
    let fixture = headset_fixture(&[adc_reading(3890, 0x01), adc_error(0x05)]);
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid headset replay"),
    );
    let (notifier, mut events, observed) = observed_event_channel();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_event_notifier(notifier);
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    assert_eq!(headset_state(&mut enumerator).await, (true, Some(65)));

    // The broadcast a G733 dongle sent as its headset switched off (captured
    // as `11 ff 08 00 00 00 00`; 0x1F20 sits at index 2 in this fixture).
    let mut switched_off = vec![0x11, 0xff, 0x02, 0x00];
    switched_off.extend_from_slice(&[0; 16]);
    assert_eq!(
        backend
            .emit_channel_report(HEADSET_CHANNEL, &switched_off)
            .expect("known channel"),
        1
    );
    tokio::time::timeout(Duration::from_secs(2), observed.wait_for(1))
        .await
        .expect("the broadcast must be recognised as a reconciliation request");
    assert_eq!(events.try_recv(), Ok(HidppEventSource::AdcMeasurement));

    // The reconciliation it requests re-reads the battery and finds the
    // headset unlinked, without waiting for the recovery scan.
    assert_eq!(headset_state(&mut enumerator).await, (false, None));
    backend
        .require_complete()
        .expect("every scripted headset exchange consumed");
}

/// Probe a node whose only battery source is `feature_id` (at index 2), emit
/// that feature's event-`0` broadcast carrying `broadcast`, and return the
/// battery reading before and after the reconciliation it requests.
async fn battery_broadcast_refresh(
    feature_id: u16,
    answers: [Vec<u8>; 2],
    broadcast: [u8; 3],
    source: HidppEventSource,
) -> (Option<BatteryInfo>, Option<BatteryInfo>) {
    const PRODUCT_ID: u16 = 0xc08b;
    let fixture = battery_only_fixture(feature_id, PRODUCT_ID, "G502 HERO", &answers);
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid battery replay"),
    );
    let (notifier, mut events, observed) = observed_event_channel();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_event_notifier(notifier);
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    let (online, before) = battery_node_reading(&mut enumerator, PRODUCT_ID).await;
    assert!(online, "{feature_id:#06x} node listed online");

    let mut report = vec![0x11, 0xff, 0x02, 0x00];
    report.extend_from_slice(&broadcast);
    report.extend_from_slice(&[0; 13]);
    assert_eq!(
        backend
            .emit_channel_report(HEADSET_CHANNEL, &report)
            .expect("known channel"),
        1
    );
    tokio::time::timeout(Duration::from_secs(2), observed.wait_for(1))
        .await
        .expect("the broadcast must be recognised as a reconciliation request");
    assert_eq!(events.try_recv(), Ok(source));

    let (_, after) = battery_node_reading(&mut enumerator, PRODUCT_ID).await;
    backend
        .require_complete()
        .expect("every scripted battery exchange consumed");
    (before, after)
}

/// The `(percentage, status)` of a reading, for the assertions below. These
/// 0x1001 readings always carry a percentage.
fn charge(battery: Option<BatteryInfo>) -> Option<(u8, BatteryStatus)> {
    battery.map(|battery| {
        let percentage = battery
            .percentage
            .expect("a 0x1001 reading carries a percentage");
        (percentage, battery.status)
    })
}

/// The `(level, status)` of a `0x1000` reading, for the assertions below. The
/// fixture's battery reports no mileage, so its readings carry no percentage.
fn legacy_level(battery: Option<BatteryInfo>) -> Option<(BatteryLevel, BatteryStatus)> {
    battery.map(|battery| {
        assert_eq!(
            battery.percentage, None,
            "a 0x1000 reading without mileage carries no percentage"
        );
        (battery.level, battery.status)
    })
}

#[tokio::test]
async fn legacy_battery_broadcast_requests_reconciliation_to_a_fresh_reading() {
    // 0x1000 `getBatteryLevelStatus`: level 50 (good), next 20, discharging;
    // the broadcast reports the drop to 20 (low), which the reconciliation
    // re-reads.
    let (before, after) = battery_broadcast_refresh(
        0x1000,
        [
            short(0xff, 0x02, 0x00, [50, 20, 0x00]),
            short(0xff, 0x02, 0x00, [20, 5, 0x00]),
        ],
        [20, 5, 0x00],
        HidppEventSource::BatteryStatus,
    )
    .await;
    assert_eq!(
        (legacy_level(before), legacy_level(after)),
        (
            Some((BatteryLevel::Good, BatteryStatus::Discharging)),
            Some((BatteryLevel::Low, BatteryStatus::Discharging))
        )
    );
}

#[tokio::test]
async fn legacy_battery_broadcast_reports_a_charging_change() {
    // Plugged in: only the status byte moves to 1 (recharging), so the
    // reconciliation must surface "charging" with the same good level.
    let (before, after) = battery_broadcast_refresh(
        0x1000,
        [
            short(0xff, 0x02, 0x00, [50, 20, 0x00]),
            short(0xff, 0x02, 0x00, [50, 20, 0x01]),
        ],
        [50, 20, 0x01],
        HidppEventSource::BatteryStatus,
    )
    .await;
    assert_eq!(
        (legacy_level(before), legacy_level(after)),
        (
            Some((BatteryLevel::Good, BatteryStatus::Discharging)),
            Some((BatteryLevel::Good, BatteryStatus::Charging))
        )
    );
}

#[tokio::test]
async fn legacy_battery_broadcast_reports_charging_while_holding_the_level() {
    // Plugged in, and the firmware stops reporting: 0 while recharging. The
    // pre-charge good level is held, but the status must still change.
    let (before, after) = battery_broadcast_refresh(
        0x1000,
        [
            short(0xff, 0x02, 0x00, [50, 20, 0x00]),
            short(0xff, 0x02, 0x00, [0, 0, 0x01]),
        ],
        [0, 0, 0x01],
        HidppEventSource::BatteryStatus,
    )
    .await;
    assert_eq!(
        (legacy_level(before), legacy_level(after)),
        (
            Some((BatteryLevel::Good, BatteryStatus::Discharging)),
            Some((BatteryLevel::Good, BatteryStatus::Charging))
        )
    );
}

#[tokio::test]
async fn voltage_battery_broadcast_requests_reconciliation_to_a_fresh_reading() {
    // 0x1001 `getBatteryInfo`: 3.70 V on battery, then 4.10 V after the
    // broadcast; the percentage is estimated from the voltage.
    let (before, after) = battery_broadcast_refresh(
        0x1001,
        [voltage_reading(3700, 0x00), voltage_reading(4100, 0x00)],
        [0x10, 0x04, 0x00],
        HidppEventSource::BatteryVoltage,
    )
    .await;
    assert!(
        matches!(
            (charge(before.clone()), charge(after.clone())),
            (
                Some((before, BatteryStatus::Discharging)),
                Some((after, BatteryStatus::Discharging))
            ) if after > before
        ),
        "{before:?} -> {after:?}"
    );
}

#[tokio::test]
async fn voltage_battery_broadcast_reports_charging_while_holding_the_percentage() {
    // Plugged in: flags bit 7 (external power), status 0 (charging). A
    // voltage under charge is no gauge, so the pre-charge estimate is held,
    // but the status must still change.
    let (before, after) = battery_broadcast_refresh(
        0x1001,
        [voltage_reading(3700, 0x00), voltage_reading(3900, 0x80)],
        [0x0f, 0x3c, 0x80],
        HidppEventSource::BatteryVoltage,
    )
    .await;
    let (percentage, status) = charge(before).expect("a reading before the broadcast");
    assert_eq!(status, BatteryStatus::Discharging);
    assert_eq!(charge(after), Some((percentage, BatteryStatus::Charging)));
}

/// Probe a [`setting_fixture`] node carrying `feature_id` (at index 3), emit
/// that feature's long `broadcasts` (each a function, then its payload) on
/// its channel in one burst, and return the node's settings revision before
/// and after the one reconciliation they request together.
async fn setting_broadcast_revisions(
    feature_id: u16,
    broadcasts: &[&[u8]],
    source: HidppEventSource,
) -> (u64, u64) {
    const PRODUCT_ID: u16 = 0xb369;
    // One battery read rides the probe, one the reconciliation.
    let fixture = setting_fixture(feature_id, PRODUCT_ID, "Settings Test Device", 2);
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid settings replay"),
    );
    let (notifier, mut events, observed) = observed_event_channel();
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_event_notifier(notifier);
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    let revision = async |enumerator: &mut Enumerator| {
        let inventories = enumerator.enumerate().await.expect("node probe succeeds");
        let node = inventories
            .iter()
            .find(|inventory| inventory.receiver.product_id == PRODUCT_ID)
            .unwrap_or_else(|| panic!("node listed: {inventories:#?}"));
        node.paired[0].settings_revision
    };
    let before = revision(&mut enumerator).await;

    for broadcast in broadcasts {
        let (function, payload) = broadcast.split_first().expect("a function id");
        let mut report = vec![0x11, 0xff, 0x03, function << 4];
        report.extend_from_slice(payload);
        report.resize(4 + 16, 0);
        assert_eq!(
            backend
                .emit_channel_report(HEADSET_CHANNEL, &report)
                .expect("known channel"),
            1
        );
    }
    tokio::time::timeout(Duration::from_secs(2), observed.wait_for(broadcasts.len()))
        .await
        .expect("each broadcast must be recognised as a reconciliation request");
    // However many arrived, one reconciliation is due.
    assert_eq!(events.try_recv(), Ok(source));
    assert_eq!(events.try_recv(), Err(mpsc::error::TryRecvError::Empty));

    let after = revision(&mut enumerator).await;
    backend
        .require_complete()
        .expect("the feature walk is the whole script");
    (before, after)
}

#[tokio::test]
async fn fn_lock_toggled_on_the_keyboard_moves_its_settings_revision() {
    // Fn+Esc on an MX Keys: 0x40a3 reports the new state unsolicited. The
    // payload is not decoded — the revision only says a re-read is due.
    assert_eq!(
        setting_broadcast_revisions(
            0x40a3,
            &[&[0x00, 0x00, 0x01, 0x00]],
            HidppEventSource::FnInversion
        )
        .await,
        (0, 1)
    );
}

#[tokio::test]
async fn a_dpi_button_moves_the_mouses_settings_revision() {
    // 0x2202 event 0: sensor 0 now at 1600 DPI.
    assert_eq!(
        setting_broadcast_revisions(
            0x2202,
            &[&[0x00, 0x00, 0x06, 0x40]],
            HidppEventSource::ExtendedDpi
        )
        .await,
        (0, 1)
    );
}

/// 0x2202 event 1: sensor 0, X axis, correction +100, perpendicular delta -1.
const CALIBRATION_COMPLETED: &[u8] = &[0x01, 0x00, 0x00, 0x00, 0x64, 0xff, 0xff];

#[tokio::test]
async fn a_finished_sensor_calibration_moves_the_mouses_settings_revision() {
    assert_eq!(
        setting_broadcast_revisions(
            0x2202,
            &[CALIBRATION_COMPLETED],
            HidppEventSource::ExtendedDpi
        )
        .await,
        (0, 1)
    );
}

#[tokio::test]
async fn a_dpi_button_and_a_calibration_in_one_burst_ask_for_one_reconciliation() {
    // Event 0 (sensor 0 now at 1600 DPI), then event 1: each moves the
    // revision, and together they queue one reconciliation request.
    assert_eq!(
        setting_broadcast_revisions(
            0x2202,
            &[&[0x00, 0x00, 0x06, 0x40], CALIBRATION_COMPLETED],
            HidppEventSource::ExtendedDpi
        )
        .await,
        (0, 2)
    );
}

#[tokio::test]
async fn a_disabled_key_change_from_elsewhere_moves_the_keyboards_settings_revision() {
    // 0x4521 function 2, unsolicited: software on another host replaced the
    // disabled-key set. Byte 0 would name Caps Lock and Windows, but it is
    // not decoded — the report only asks for the reconciliation, and the
    // revision tells clients to re-read the set.
    assert_eq!(
        setting_broadcast_revisions(
            0x4521,
            &[&[0x02, 0x11, 0x00, 0x00]],
            HidppEventSource::DisableKeys
        )
        .await,
        (0, 1)
    );
}

#[tokio::test]
async fn the_first_lock_key_broadcast_names_the_key_against_the_state_read_on_connection() {
    const PRODUCT_ID: u16 = 0xb36a;
    // Caps Lock is on when the keyboard connects. One battery read rides each
    // enumeration.
    let fixture = lock_key_fixture(PRODUCT_ID, "Lock Test Keyboard", 2, 0x02);
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid lock-key replay"),
    );
    let (notifier, mut events) = event_channel();
    let mut lock_keys = events.take_lock_keys().expect("lock keys not yet taken");
    let mut enumerator = Enumerator::with_backend(backend.clone()).with_event_notifier(notifier);
    enumerator.timeouts.arrival_drain = Duration::ZERO;
    enumerator.enumerate().await.expect("node probe succeeds");
    // The second pass reuses the cached probe and reads the lock state no
    // more: the device is still connected.
    enumerator.enumerate().await.expect("cache hit succeeds");
    backend
        .require_complete()
        .expect("one lock-state read per connection");

    // Caps Lock off, broadcast on the lock-key index.
    let mut report = vec![0x11, 0xff, 0x03, 0x00];
    report.extend_from_slice(&[0; 16]);
    assert_eq!(
        backend
            .emit_channel_report(HEADSET_CHANNEL, &report)
            .expect("known channel"),
        1
    );
    let update = tokio::time::timeout(Duration::from_secs(2), lock_keys.recv())
        .await
        .expect("the broadcast must name the key")
        .expect("the notifier is alive");
    assert_eq!((update.key, update.engaged), (LockKey::CapsLock, false));
    // Lock keys are not inventory.
    assert_eq!(events.try_recv(), Err(mpsc::error::TryRecvError::Empty));
}

/// How long a HID++ 2.0 receiver test waits on the replay before failing.
/// A guard against a hang only: far above every probe budget, so it never
/// decides a test that asserts on elapsed time.
const HIDPP20_RECEIVER_TEST_DEADLINE: Duration = Duration::from_secs(30);

/// Bounds a receiver test's wait, so an open, probe or cleanup that never
/// returns fails the test instead of holding the run until the job is killed.
async fn before_deadline<T>(wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(HIDPP20_RECEIVER_TEST_DEADLINE, wait)
        .await
        .expect("the receiver replay finishes before the test deadline")
}

fn hidpp20_receiver_backend(tag: &str, passes: &[&[u8]]) -> Arc<ReplayBackend> {
    let fixture = hidpp20_receiver_fixture(tag, passes);
    Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid HID++ 2.0 receiver replay"),
    )
}

fn hidpp20_receiver_inventory(paired: Vec<PairedDevice>) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Lightspeed Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc54f,
            unique_id: Some(HIDPP20_RECEIVER_UID.to_string()),
        },
        paired,
    }
}

#[tokio::test]
async fn hidpp20_receiver_lists_the_slots_that_answer_a_ping() {
    let backend = hidpp20_receiver_backend("answering-slot", &[&[1]]);
    let mut enumerator = Enumerator::with_backend(backend.clone());

    let inventory = before_deadline(enumerator.enumerate())
        .await
        .expect("receiver probe succeeds");

    assert_eq!(
        inventory,
        [hidpp20_receiver_inventory(vec![hidpp20_receiver_device(
            1, true
        )])]
    );
    // An unscripted request — a walk of a silent slot — fails completion.
    backend
        .require_complete()
        .expect("every slot was pinged and only slot 1 walked");
    assert!(
        backend
            .channel_completion(HIDPP20_RECEIVER_CHANNEL)
            .expect("known channel")
            .unmatched_requests
            .is_empty()
    );
}

#[tokio::test]
async fn hidpp20_receiver_keeps_a_known_slot_listed_offline_once_it_falls_silent() {
    let backend = hidpp20_receiver_backend("silent-known-slot", &[&[1], &[]]);
    let mut enumerator = Enumerator::with_backend(backend.clone());

    let online = before_deadline(enumerator.enumerate())
        .await
        .expect("first pass succeeds");
    let silent = before_deadline(enumerator.enumerate())
        .await
        .expect("second pass succeeds");

    assert_eq!(
        online,
        [hidpp20_receiver_inventory(vec![hidpp20_receiver_device(
            1, true
        )])]
    );
    assert_eq!(
        silent,
        [hidpp20_receiver_inventory(vec![hidpp20_receiver_device(
            1, false
        )])]
    );
    backend
        .require_complete()
        .expect("the silent pass reuses the cached walk");
}

#[tokio::test]
async fn hidpp20_receiver_skips_a_silent_slot_it_has_never_seen() {
    let backend = hidpp20_receiver_backend("empty-receiver", &[&[]]);
    let mut enumerator = Enumerator::with_backend(backend.clone());

    let inventory = before_deadline(enumerator.enumerate())
        .await
        .expect("receiver probe succeeds");

    assert_eq!(inventory, [hidpp20_receiver_inventory(Vec::new())]);
    backend.require_complete().expect("every slot was pinged");
}

fn hidpp20_route_backend(tag: &str, dpi_on_slot_one: bool) -> Arc<ReplayBackend> {
    let fixture = hidpp20_receiver_route_fixture(tag, dpi_on_slot_one);
    Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid HID++ 2.0 receiver route replay"),
    )
}

#[tokio::test]
async fn hidpp20_receiver_route_reaches_its_slot_through_the_matching_receiver() {
    let backend = hidpp20_route_backend("matching-route", true);
    let route = DeviceRoute::Hidpp20Receiver {
        receiver_uid: HIDPP20_RECEIVER_UID.to_ascii_lowercase(),
        slot: 1,
    };

    let dpi = before_deadline(get_dpi(&*backend, &route))
        .await
        .expect("DPI read on slot 1");

    assert_eq!(u32::from(dpi), 800);
    backend
        .require_complete()
        .expect("unit id matched, then slot 1 was read");
}

#[tokio::test]
async fn hidpp20_receiver_route_skips_a_receiver_with_another_unit_id() {
    let backend = hidpp20_route_backend("foreign-route", false);
    let route = DeviceRoute::Hidpp20Receiver {
        receiver_uid: "00000000".to_string(),
        slot: 1,
    };

    before_deadline(get_dpi(&*backend, &route))
        .await
        .expect_err("no connected receiver carries that unit id");
    backend
        .require_complete()
        .expect("only the unit id was read; slot 1 was never addressed");
}

#[tokio::test]
async fn hidpp20_receiver_stays_healthy_when_a_slot_stalls_mid_walk() {
    let fixture = hidpp20_receiver_stalled_walk_fixture("stalled-walk");
    let backend = Arc::new(
        ReplayBackend::new(
            ReplayTopology {
                nodes: vec![fixture.node],
                channels: vec![fixture.channel],
            },
            vec![fixture.cassette],
        )
        .expect("valid stalled-walk replay"),
    );
    let mut enumerator = Enumerator::with_backend(backend.clone());
    enumerator.timeouts.unifying_slot_probe = Duration::from_millis(200);
    let started = Instant::now();

    let inventory = before_deadline(enumerator.enumerate())
        .await
        .expect("receiver probe succeeds");

    // The slot answered its ping, so it is listed online; its walk timed out
    // within the slot budget, leaving no capabilities rather than failing the
    // receiver after the whole receiver budget.
    let mut device = hidpp20_receiver_device(1, true);
    device.capabilities = None;
    assert_eq!(inventory, [hidpp20_receiver_inventory(vec![device])]);
    assert!(started.elapsed() < Duration::from_secs(5));
    backend
        .require_complete()
        .expect("the stalled walk was asked once");
}
