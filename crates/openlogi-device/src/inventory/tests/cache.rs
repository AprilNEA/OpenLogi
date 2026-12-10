//! The probe cache: what it keys, when an entry ages out, and when a cached answer is reused.
use super::*;
use crate::channel::scripted::{feature_error, ping_reply, register_error};

#[test]
fn direct_codename_prefers_hidpp_marketing_name_over_generic_os_name() {
    assert_eq!(
        preferred_direct_codename(Some("Wireless Mouse MX Master 2S"), "Mouse"),
        "Wireless Mouse MX Master 2S"
    );
    assert_eq!(preferred_direct_codename(None, "Mouse"), "Mouse");
}

#[test]
fn cache_dirty_tracks_only_persistable_keys() {
    // A system whose devices never persist (direct-only, or Unifying) must not
    // rewrite probe-cache.json on every refresh pass: the file's content
    // wouldn't change.
    let mut e = Enumerator::with_backend(ScriptedBackend::new(Vec::new()));
    let unifying = CacheKey::UnifyingSlot {
        receiver_uid: "DA2699E1".into(),
        slot: 1,
    };
    e.apply_outcomes(vec![CacheOutcome::Fresh(unifying.clone(), cache_entry())]);
    assert!(
        !e.cache_dirty,
        "non-persistable fresh probe dirtied the cache"
    );

    // Its eviction is equally invisible to the persisted file.
    let nobody = HashSet::new();
    for _ in 0..=CACHE_MISS_GRACE {
        e.evict_unseen(&nobody, &nobody);
    }
    assert!(!e.cache.contains_key(&unifying), "entry should be evicted");
    assert!(!e.cache_dirty, "non-persistable eviction dirtied the cache");

    // A Bolt probe is what the file stores — that one dirties it.
    let bolt = CacheKey::Bolt {
        unit_id: [1, 2, 3, 4],
    };
    e.apply_outcomes(vec![CacheOutcome::Fresh(bolt, cache_entry())]);
    assert!(
        e.cache_dirty,
        "persistable fresh probe must dirty the cache"
    );
}

#[test]
fn cache_entry_survives_grace_then_evicts() {
    let mut e = Enumerator::with_backend(ScriptedBackend::new(Vec::new()));
    let key = CacheKey::Bolt {
        unit_id: [1, 2, 3, 4],
    };
    e.cache.insert(key.clone(), cache_entry());
    let nobody = HashSet::new();
    // Missing for the whole grace window: kept.
    for _ in 0..CACHE_MISS_GRACE {
        e.evict_unseen(&nobody, &nobody);
        assert!(
            e.cache.contains_key(&key),
            "evicted inside the grace window"
        );
    }
    // One miss past the grace: evicted.
    e.evict_unseen(&nobody, &nobody);
    assert!(
        !e.cache.contains_key(&key),
        "should evict past the grace window"
    );
}

#[test]
fn being_seen_resets_the_miss_counter() {
    let mut e = Enumerator::with_backend(ScriptedBackend::new(Vec::new()));
    let key = CacheKey::Bolt { unit_id: [9; 4] };
    e.cache.insert(key.clone(), cache_entry());
    let nobody = HashSet::new();
    let seen: HashSet<CacheKey> = std::iter::once(key.clone()).collect();
    e.evict_unseen(&nobody, &nobody); // miss 1
    e.evict_unseen(&seen, &nobody); // seen → counter reset
    for _ in 0..CACHE_MISS_GRACE {
        e.evict_unseen(&nobody, &nobody);
    }
    assert!(
        e.cache.contains_key(&key),
        "counter reset by a sighting, so still within grace"
    );
}

#[test]
fn cached_probe_is_reused_until_refresh_interval() {
    let probed_at = Instant::now();
    let cached = Cached {
        probe: ProbedFeatures::default(),
        battery: None,
        events: EventFeatureIndices::default(),
        probed_at,
        walked_at: Some(probed_at),
    };
    assert!(!is_stale(&cached, probed_at), "same instant is fresh");
    assert!(
        !is_stale(&cached, probed_at + Duration::from_secs(29)),
        "just under the window is still fresh"
    );
    assert!(
        !is_stale(&cached, probed_at + REFRESH_INTERVAL),
        "the window is inclusive: this exact age is still reused"
    );
    assert!(
        is_stale(
            &cached,
            probed_at + REFRESH_INTERVAL + Duration::from_nanos(1)
        ),
        "the probe is stale only after the window"
    );
}

#[test]
fn a_walk_is_repeated_only_after_the_rewalk_interval() {
    let walked_at = Instant::now();
    let mut cached = cache_entry();
    cached.walked_at = Some(walked_at);
    assert!(
        !walk_is_due(
            &cached,
            walked_at + REFRESH_INTERVAL + Duration::from_nanos(1)
        ),
        "a due refresh does not make the walk due"
    );
    assert!(
        !walk_is_due(&cached, walked_at + REWALK_INTERVAL),
        "the window is inclusive: this exact age is still reused"
    );
    assert!(
        walk_is_due(
            &cached,
            walked_at + REWALK_INTERVAL + Duration::from_nanos(1)
        ),
        "the walk is due only after the window"
    );
    cached.walked_at = None;
    assert!(
        walk_is_due(&cached, walked_at),
        "a walk this process never made is due at once"
    );
}

#[test]
fn unifying_cache_hits_use_only_the_battery_refresh_budget() {
    let cached = cache_entry();
    let timeouts = &ProbeTimeouts::DEFAULT;
    assert_eq!(
        unifying_probe_budget(Some(&cached), cached.probed_at, timeouts),
        UNIFYING_CACHED_SLOT_PROBE_TIMEOUT
    );
    assert_eq!(
        unifying_probe_budget(Some(&cached), cached.probed_at + REFRESH_INTERVAL, timeouts),
        UNIFYING_CACHED_SLOT_PROBE_TIMEOUT,
        "an entry aged exactly one refresh interval is still a cache hit"
    );
    assert_eq!(
        unifying_probe_budget(
            Some(&cached),
            cached.probed_at + REFRESH_INTERVAL + Duration::from_nanos(1),
            timeouts,
        ),
        UNIFYING_SLOT_PROBE_TIMEOUT,
        "stale entries still get enough time for a full feature walk"
    );
    assert_eq!(
        unifying_probe_budget(None, Instant::now(), timeouts),
        UNIFYING_SLOT_PROBE_TIMEOUT,
        "first sight still gets the full feature-walk budget"
    );
}

#[test]
fn live_cached_channel_survives_a_transient_enumeration_gap() {
    let enumerated = std::collections::HashSet::from([1_u8]);
    let cached_channels = [(1_u8, true), (2_u8, true), (3_u8, false)];
    let retained = retained_nodes(&enumerated, cached_channels);
    assert!(retained.contains(&1));
    assert!(retained.contains(&2));
    assert!(!retained.contains(&3));
    assert_eq!(retained, std::collections::HashSet::from([1, 2]));
}

#[tokio::test]
async fn successful_channel_open_resets_eviction_but_not_inventory_grace() {
    let info = scripted_node_info("replacement");
    let node = info.id.clone();
    let backend = ScriptedBackend::new(vec![(info.clone(), ScriptedOpen::UnresponsiveHidpp)]);
    let mut enumerator = Enumerator::with_backend(backend.clone());
    enumerator
        .ledger
        .settle(&node, true, Some(inventory(&[1]).remove(0)));
    let mut expired = None;
    for _ in 0..8 {
        expired = enumerator.ledger.settle(&node, false, None).inventory;
    }
    assert!(
        expired.is_none(),
        "retirement ticks must eventually stop publishing stale inventory"
    );

    let prepared = enumerator.prepare_nodes(backend.as_ref(), vec![info]).await;
    assert_eq!(prepared.active.len(), 1, "the replacement must open");
    let first_incomplete_probe = enumerator.ledger.settle_arrival_replay_failure(&node);

    assert!(!first_incomplete_probe.channel.retires());
    assert!(first_incomplete_probe.inventory.is_none());
}

/// A backend whose `open_hidpp` sleeps for a fixed delay before failing,
/// standing in for a slow BLE-direct connection handshake.
struct SlowOpenBackend {
    delay: Duration,
}

#[hidpp::async_trait]
impl crate::backend::HidBackend for SlowOpenBackend {
    async fn enumerate(&self) -> Result<Vec<NodeInfo>, crate::backend::BackendError> {
        Ok(Vec::new())
    }

    async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, crate::backend::BackendError> {
        Ok(Vec::new())
    }

    async fn open_hidpp(
        &self,
        _node: &NodeInfo,
    ) -> Result<Option<Arc<hidpp::channel::HidppChannel>>, crate::backend::BackendError> {
        tokio::time::sleep(self.delay).await;
        Err(crate::backend::BackendError::Disconnected)
    }

    async fn open_raw_writer(
        &self,
        _node: &NodeInfo,
    ) -> Result<Box<dyn crate::backend::RawWriter>, crate::backend::BackendError> {
        Err(crate::backend::BackendError::Backend(
            "slow-open test backend has no raw writer".into(),
        ))
    }

    fn watch(&self) -> Result<crate::backend::HotplugStream, crate::backend::BackendError> {
        Ok(Box::new(futures_lite::stream::empty()))
    }
}

/// BLE-direct devices measured 10-15s each to open, fully serialized, because
/// `prepare_nodes` opened one node at a time. Three nodes that each take
/// `DELAY` to open must finish in about one `DELAY`, not three.
///
/// Uses paused virtual time instead of a wall-clock ceiling: `SlowOpenBackend`
/// sleeps via `tokio::time::sleep`, so with time paused a serialized open
/// would need the runtime to auto-advance past three delays before this task
/// can resume, while a concurrent one only needs one — proving the property
/// directly rather than measuring scheduler latency, which a loaded CI
/// runner can blow through even when every open genuinely ran concurrently.
#[tokio::test(start_paused = true)]
async fn opening_multiple_nodes_does_not_serialize_a_slow_connection_handshake() {
    const DELAY: Duration = Duration::from_millis(150);

    let backend = Arc::new(SlowOpenBackend { delay: DELAY });
    let mut enumerator = Enumerator::with_backend(backend.clone());
    let candidates = vec![
        scripted_node_info("slow-a"),
        scripted_node_info("slow-b"),
        scripted_node_info("slow-c"),
    ];

    let start = tokio::time::Instant::now();
    let prepared = tokio::time::timeout(DELAY * 2, enumerator.prepare_nodes(&*backend, candidates))
        .await
        .expect("three concurrent opens must resolve within two delays of virtual time");
    let elapsed = start.elapsed();

    assert_eq!(
        prepared.open_failures.len(),
        3,
        "every node's open must still be attempted and reported"
    );
    assert!(
        elapsed < DELAY * 2,
        "opening three {DELAY:?}-latency nodes advanced virtual time by {elapsed:?} — they were serialized"
    );
}

/// A backend can report the same node twice in one enumeration pass (a
/// duplicate hotplug event, a receiver re-listing a slot). The cache stays
/// empty for every occurrence of a not-yet-cached node until the concurrent
/// opens finish, so without deduplicating `to_open` the duplicate would be
/// opened a second time and end up live through two channels — the exact
/// split-delivery state `ChannelCache` exists to prevent.
#[tokio::test]
async fn a_duplicate_candidate_opens_only_one_channel() {
    let info = scripted_node_info("duplicated");
    let backend = ScriptedBackend::new(vec![(info.clone(), ScriptedOpen::UnresponsiveHidpp)]);
    let mut enumerator = Enumerator::with_backend(backend.clone());

    let prepared = enumerator
        .prepare_nodes(backend.as_ref(), vec![info.clone(), info])
        .await;

    assert_eq!(
        prepared.active.len(),
        1,
        "a duplicate candidate must only ever open one live channel"
    );
}

/// A backend whose single node opens into the channel that `open` builds. The
/// channel always reports itself connected, whatever it does with requests.
struct DirectChannelBackend {
    node: NodeInfo,
    open: fn() -> ScriptedRawHidChannel,
}

#[hidpp::async_trait]
impl crate::backend::HidBackend for DirectChannelBackend {
    async fn enumerate(&self) -> Result<Vec<NodeInfo>, crate::backend::BackendError> {
        Ok(vec![self.node.clone()])
    }

    async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, crate::backend::BackendError> {
        self.enumerate().await
    }

    async fn open_hidpp(
        &self,
        _node: &NodeInfo,
    ) -> Result<Option<Arc<hidpp::channel::HidppChannel>>, crate::backend::BackendError> {
        Ok(Some(scripted_channel((self.open)()).await))
    }

    async fn open_raw_writer(
        &self,
        _node: &NodeInfo,
    ) -> Result<Box<dyn crate::backend::RawWriter>, crate::backend::BackendError> {
        Err(crate::backend::BackendError::Backend(
            "direct-channel test backend has no raw writer".into(),
        ))
    }

    fn watch(&self) -> Result<crate::backend::HotplugStream, crate::backend::BackendError> {
        Ok(Box::new(futures_lite::stream::empty()))
    }
}

/// A handle that looks alive yet can no longer reach the device: it rejects
/// every write.
fn rejecting_writes() -> ScriptedRawHidChannel {
    ScriptedRawHidChannel::with_failing_writes(|_| None, |_| true).0
}

/// A device that answers the protocol ping and fails every other request, as
/// a lossy link presents a walk whose replies go missing.
fn answering_only_its_ping() -> ScriptedRawHidChannel {
    ScriptedRawHidChannel::with_responder(|request| {
        ping_reply(request).or_else(|| Some(feature_error(request, 0x01)))
    })
    .0
}

/// A wired HID++ 1.0 mouse (the G700s of #757): it reads HID++ 2.0's protocol
/// ping as sub id `0x00` and answers with HID++ 1.0's invalid-sub-id error.
fn answering_as_hidpp10() -> ScriptedRawHidChannel {
    ScriptedRawHidChannel::with_responder(|request| Some(register_error(request, 0x01))).0
}

/// A due cache entry for a pointer device whose last walk completed, and is
/// due to be repeated.
fn stale_pointer_entry() -> Cached {
    let mut last_good = cache_entry();
    last_good.walked_at = None;
    last_good.probe.protocol = ProbedProtocol::Hidpp20 {
        capabilities: Capabilities {
            pointer: true,
            ..Capabilities::default()
        },
        incomplete: false,
    };
    last_good.probed_at = Instant::now()
        .checked_sub(REFRESH_INTERVAL + Duration::from_nanos(1))
        .expect("the refresh interval fits the monotonic clock");
    last_good
}

/// A due cache entry for a pointer device whose walk is not due yet, so its
/// refresh is the ping alone.
fn stale_pointer_entry_walked_recently() -> Cached {
    let mut last_good = stale_pointer_entry();
    last_good.walked_at = Some(Instant::now());
    last_good
}

/// An enumerator that already opened its one direct node, with `entry` cached
/// for it.
async fn enumerator_with_open_direct_node(
    node: NodeInfo,
    open: fn() -> ScriptedRawHidChannel,
    entry: Cached,
) -> Enumerator {
    let key = CacheKey::Direct(node.id.clone());
    let mut enumerator = Enumerator::with_backend(Arc::new(DirectChannelBackend { node, open }));
    // Served from a fresh entry, the pass that opens the channel asks nothing.
    let mut fresh = stale_pointer_entry();
    fresh.probed_at = Instant::now();
    enumerator.cache.insert(key.clone(), fresh);
    enumerator.enumerate().await.expect("a cache hit settles");
    enumerator.cache.insert(key, entry);
    enumerator
}

/// A stale direct-device probe whose refresh fails is a failed probe, not a
/// cache hit. Serving the cached answer in its place reports an unreachable
/// channel healthy, so the ledger never retires it and the device stays dead
/// until the agent restarts. A silent device takes the same branch once its
/// request times out; rejected writes reach it without waiting.
///
/// The ping is what fails, so this holds whether or not the refresh was also
/// going to repeat the walk.
#[tokio::test]
async fn a_failed_direct_reprobe_retires_the_channel() {
    for (tag, entry) in [
        ("unreachable-direct", stale_pointer_entry()),
        (
            "unreachable-direct-walked-recently",
            stale_pointer_entry_walked_recently(),
        ),
    ] {
        let info = scripted_node_info(tag);
        let node = info.id.clone();
        let mut enumerator = enumerator_with_open_direct_node(info, rejecting_writes, entry).await;

        enumerator
            .enumerate()
            .await
            .expect("a failed reprobe still settles");
        assert!(
            !enumerator.channels.is_retiring(&node),
            "{tag}: one failed reprobe is not yet evidence of a dead channel"
        );
        enumerator
            .enumerate()
            .await
            .expect("a failed reprobe still settles");
        assert!(
            enumerator.channels.is_retiring(&node),
            "{tag}: a second failed reprobe must retire the channel so it reopens"
        );
    }
}

/// A due refresh of a device whose walk is still trusted asks the device one
/// thing: the ping that shows its channel delivers replies. Repeating the
/// walk there sent an idle keyboard about 60 requests a minute (#2611).
#[tokio::test]
async fn a_due_refresh_of_a_recently_walked_device_sends_only_the_ping() {
    static REQUESTS: AtomicUsize = AtomicUsize::new(0);
    fn counting_requests() -> ScriptedRawHidChannel {
        ScriptedRawHidChannel::with_responder(|request| {
            REQUESTS.fetch_add(1, Ordering::Relaxed);
            ping_reply(request).or_else(|| Some(feature_error(request, 0x01)))
        })
        .0
    }

    let info = scripted_node_info("recently-walked-direct");
    let key = CacheKey::Direct(info.id.clone());
    let entry = stale_pointer_entry_walked_recently();
    let due_since = entry.probed_at;
    let mut enumerator = enumerator_with_open_direct_node(info, counting_requests, entry).await;

    let inventories = enumerator
        .enumerate()
        .await
        .expect("an answered refresh settles");
    assert_eq!(
        inventories.len(),
        1,
        "the device stays published from its walk"
    );
    assert_eq!(
        REQUESTS.load(Ordering::Relaxed),
        1,
        "the refresh is the ping alone"
    );
    assert!(
        enumerator
            .cache
            .get(&key)
            .is_some_and(|entry| entry.probed_at > due_since),
        "the answered ping restarts the refresh clock"
    );

    enumerator.enumerate().await.expect("a cache hit settles");
    assert_eq!(
        REQUESTS.load(Ordering::Relaxed),
        1,
        "a device that just answered is not asked again"
    );
}

/// The OS reuses node ids: the next device plugged in takes the `/dev/hidrawN`
/// the last one left, while that one's entry is still in its miss grace. The
/// walk of a device behind an earlier channel is therefore not trusted, or the
/// new device would carry the old one's identity and feature indexes until
/// [`REWALK_INTERVAL`] passed.
#[tokio::test]
async fn a_due_refresh_over_a_new_channel_repeats_the_walk() {
    static WALK_REQUESTS: AtomicUsize = AtomicUsize::new(0);
    fn counting_walk_requests() -> ScriptedRawHidChannel {
        ScriptedRawHidChannel::with_responder(|request| {
            ping_reply(request).or_else(|| {
                WALK_REQUESTS.fetch_add(1, Ordering::Relaxed);
                Some(feature_error(request, 0x01))
            })
        })
        .0
    }

    let info = scripted_node_info("reused-direct-node");
    let key = CacheKey::Direct(info.id.clone());
    let mut enumerator = Enumerator::with_backend(Arc::new(DirectChannelBackend {
        node: info,
        open: counting_walk_requests,
    }));
    // Walked over a channel that is gone: this enumerator has opened none yet.
    enumerator
        .cache
        .insert(key, stale_pointer_entry_walked_recently());

    enumerator
        .enumerate()
        .await
        .expect("an answered refresh settles");
    assert!(
        WALK_REQUESTS.load(Ordering::Relaxed) > 0,
        "the device behind the new channel must be walked"
    );
}

/// A stale direct-device probe whose device answers the ping but not the
/// re-read keeps its channel and stays published. The ping shows that the
/// channel delivers replies. Retiring it for a re-read that a lossy Bluetooth
/// link cut short ends control capture on a working device (#2107).
#[tokio::test]
async fn a_direct_reprobe_answered_by_its_ping_keeps_the_channel() {
    let info = scripted_node_info("lossy-direct");
    let node = info.id.clone();
    let backend = Arc::new(DirectChannelBackend {
        node: info,
        open: answering_only_its_ping,
    });
    let mut enumerator = Enumerator::with_backend(backend);
    enumerator
        .cache
        .insert(CacheKey::Direct(node.clone()), stale_pointer_entry());

    // Past the ledger's retirement threshold and its replay grace both.
    for pass in 1..=4 {
        let inventories = enumerator
            .enumerate()
            .await
            .expect("a reprobe the device answered settles");
        assert!(
            !enumerator.channels.is_retiring(&node),
            "pass {pass}: a channel that answers its ping is not dead"
        );
        assert_eq!(
            inventories.len(),
            1,
            "pass {pass}: the device stays published from its last complete walk"
        );
    }
    assert!(
        enumerator
            .cache
            .get(&CacheKey::Direct(node))
            .is_some_and(|entry| entry.probe.capabilities().is_some()),
        "the unfinished re-read must not replace the complete walk"
    );
}

/// A direct node that answers as HID++ 1.0 is settled, not failed. The answer
/// is definitive; counting it as a failure retired and reopened the channel
/// every few passes for as long as the device stayed plugged in (#2432).
#[tokio::test]
async fn a_direct_hidpp10_answer_keeps_the_channel() {
    let info = scripted_node_info("hidpp10-direct");
    let node = info.id.clone();
    let backend = Arc::new(DirectChannelBackend {
        node: info,
        open: answering_as_hidpp10,
    });
    let mut enumerator = Enumerator::with_backend(backend);

    // Past the ledger's retirement threshold and its replay grace both.
    for pass in 1..=4 {
        let inventories = enumerator
            .enumerate()
            .await
            .expect("a HID++ 1.0 answer settles");
        assert!(
            !enumerator.channels.is_retiring(&node),
            "pass {pass}: a channel whose device answered is not dead"
        );
        assert!(
            inventories.is_empty(),
            "pass {pass}: a direct HID++ 1.0 device is not listed yet (#2161)"
        );
    }
    assert!(
        !enumerator.cache.contains_key(&CacheKey::Direct(node)),
        "a rejected node is not cached"
    );
}
