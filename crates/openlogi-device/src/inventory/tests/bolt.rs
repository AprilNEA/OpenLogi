//! The Bolt receiver probe: slot completeness, and the register-phase wait against the I/O budget.

use super::*;
use hidpp::channel::RawHidChannel;

fn paired_slots(probe: &NodeProbe) -> Vec<u8> {
    let Some(inventory) = probe.inventory.as_ref() else {
        panic!("expected an inventory");
    };
    inventory.paired.iter().map(|d| d.slot).collect()
}

#[test]
fn bolt_probe_is_complete_when_count_matches_readable_slots() {
    // Two paired slots, both readable, and the pairing-count register agrees.
    // Empty slots are dropped in phase 1, so only occupied slots reach here;
    // `join` yields them in slot order, so the devices must come out ordered
    // without an explicit sort.
    let probe = assemble_bolt_probe(
        bolt_receiver_info(),
        Some(2),
        vec![bolt_slot(1), bolt_slot(2)],
    );
    assert_eq!(
        probe.verdict,
        ProbeVerdict::Healthy { complete: true },
        "a count matching the readable slots is authoritative and complete"
    );
    assert_eq!(paired_slots(&probe), vec![1, 2], "slots surface in order");
    assert_eq!(
        probe.outcomes.len(),
        2,
        "one cache outcome per readable slot"
    );
}

#[test]
fn bolt_probe_publishes_offline_duplicate_pairing_slot() {
    let unit_id = [0x4e, 0x51, 0x01, 0xc4];
    let probe = assemble_bolt_probe(
        bolt_receiver_info(),
        Some(2),
        vec![
            bolt_slot_with_identity(2, unit_id, true),
            bolt_slot_with_identity(3, unit_id, false),
        ],
    );

    assert_eq!(
        probe.verdict,
        ProbeVerdict::Healthy { complete: true },
        "every readable slot keeps the probe healthy"
    );
    assert_eq!(
        paired_slots(&probe),
        vec![2, 3],
        "Settings → Receivers must see both occupied slots"
    );
    assert_eq!(
        probe.outcomes.len(),
        2,
        "one cache outcome per readable slot"
    );
}

#[test]
fn bolt_probe_keeps_earlier_offline_duplicate_before_online_slot() {
    let unit_id = [0x4e, 0x51, 0x01, 0xc4];
    let probe = assemble_bolt_probe(
        bolt_receiver_info(),
        Some(2),
        vec![
            bolt_slot_with_identity(2, unit_id, false),
            bolt_slot_with_identity(3, unit_id, true),
        ],
    );

    assert_eq!(
        paired_slots(&probe),
        vec![2, 3],
        "both slots stay in the inventory the GUI folds"
    );
}

#[test]
fn bolt_probe_keeps_distinct_units_of_the_same_model() {
    let probe = assemble_bolt_probe(
        bolt_receiver_info(),
        Some(2),
        vec![
            bolt_slot_with_identity(2, [1, 2, 3, 4], true),
            bolt_slot_with_identity(3, [1, 2, 3, 5], false),
        ],
    );

    assert_eq!(
        paired_slots(&probe),
        vec![2, 3],
        "model equality without physical-identity equality is not enough to merge devices"
    );
}

#[test]
fn bolt_probe_keeps_unkeyed_slots_separate() {
    let unkeyed = |slot| {
        let (device, _) = bolt_slot_with_identity(slot, [0; 4], false);
        (device, CacheOutcome::Unkeyed)
    };
    let probe = assemble_bolt_probe(bolt_receiver_info(), Some(2), vec![unkeyed(2), unkeyed(3)]);

    assert_eq!(
        paired_slots(&probe),
        vec![2, 3],
        "all-zero identities are not strong enough to deduplicate"
    );
}

#[test]
fn bolt_probe_is_incomplete_when_a_counted_slot_is_unreadable() {
    // The receiver reports two paired devices but only one slot's pairing
    // register read this tick. Presenting that partial walk as the new truth is
    // the #218 regression: it must stay incomplete so the ledger replays the
    // last good snapshot instead of dropping the missing device.
    let probe = assemble_bolt_probe(bolt_receiver_info(), Some(2), vec![bolt_slot(1)]);
    assert_eq!(
        paired_slots(&probe),
        vec![1],
        "only the readable slot surfaces"
    );
    assert_eq!(
        probe.verdict,
        ProbeVerdict::Partial,
        "an incomplete Bolt walk is not authoritative, but the receiver answered"
    );
}

#[test]
fn bolt_probe_is_incomplete_when_the_count_register_is_unanswered() {
    // A parked/unresponsive receiver channel returns no pairing count. Even with
    // slots surfaced from arrival events, the walk can't be trusted as the whole
    // truth, so it stays incomplete and the ledger keeps the prior snapshot.
    let probe = assemble_bolt_probe(bolt_receiver_info(), None, vec![bolt_slot(1), bolt_slot(2)]);
    assert_eq!(paired_slots(&probe), vec![1, 2]);
    assert_eq!(
        probe.verdict,
        ProbeVerdict::Failed,
        "no count register means we couldn't fully check"
    );
}

/// The Logi Bolt receiver's product id.
const BOLT_RECEIVER_PID: u16 = 0xc548;

/// The unit id [`bolt_receiver_with_a_silent_slot`] reports for slot 1.
const SILENT_SLOT_UNIT_ID: [u8; 4] = [0xde, 0xad, 0xbe, 0xef];

/// A Bolt receiver with one paired mouse in slot 1. The receiver answers
/// every register read at once — no arrival events, so the drain runs to its
/// deadline and the slot is read from the pairing register — while the mouse
/// itself, addressed at its slot index, never answers: a slot whose feature
/// walk runs to its own budget and falls back to the cache.
fn bolt_receiver_with_a_silent_slot(request: &[u8]) -> Option<Vec<u8>> {
    let [_, device, sub_id, address, sub_register, ..] = *request else {
        return None;
    };
    if device != 0xff {
        return None;
    }
    let short = |data: [u8; 3]| Some(vec![0x10, 0xff, sub_id, address, data[0], data[1], data[2]]);
    let long = |data: &[u8]| {
        let mut report = vec![0x11, 0xff, 0x83, address];
        report.extend_from_slice(data);
        report.resize(20, 0);
        Some(report)
    };
    match (sub_id, address) {
        // Notifications (wireless notifications already on) and Connections
        // (one pairing) happen to read the same.
        (0x81, 0x00 | 0x02) => short([0x00, 0x01, 0x00]),
        // Register writes (the arrival trigger) are acknowledged.
        (0x80, _) => short([0x00, 0x00, 0x00]),
        // Unique id: sixteen ASCII bytes.
        (0x83, 0xfb) => long(b"0000000012345678"),
        (0x83, 0xb5) => match sub_register {
            // Slot 1's pairing information: a mouse, online, wpid c09d.
            0x51 => long(&[0x51, 0x02, 0x9d, 0xc0, 0xde, 0xad, 0xbe, 0xef]),
            // Slot 1's codename.
            0x61 => long(&[
                0x61, 0x01, 0x08, b'M', b'X', b' ', b'P', b'r', b'o', b'b', b'e',
            ]),
            // Every other slot is empty: an error reply, no sub-register byte.
            _ => Some(vec![0x10, 0xff, 0x8f, 0x83, 0xb5, 0x08, 0x00]),
        },
        _ => None,
    }
}

/// A Bolt receiver node whose register phase no other test shares.
fn bolt_receiver_node(tag: &str) -> NodeInfo {
    let mut info = scripted_node_info(&format!("{tag}-{}", std::process::id()));
    info.product_id = BOLT_RECEIVER_PID;
    info
}

/// Timeouts shrunk to test scale, in the production proportions: the slot
/// probe and the drain fit the receiver budget with room, and the register
/// lock wait is long enough for a holder to release inside it.
///
/// The room is 400 ms, which one scheduling stall on a loaded CI runner can
/// take (#2414). A test that checks what the probe assembled, not when it
/// gives up, widens `receiver` well past the silent slot's wait.
fn quick_timeouts() -> ProbeTimeouts {
    ProbeTimeouts {
        register_lock: Duration::from_secs(2),
        receiver: Duration::from_millis(900),
        direct: Duration::from_millis(900),
        arrival_drain: Duration::from_millis(100),
        bolt_slot_probe: Duration::from_millis(400),
        unifying_slot_probe: Duration::from_millis(400),
        unifying_cached_slot_probe: Duration::from_millis(100),
    }
}

/// A stale cache entry for the silent slot, so its walk runs and has
/// something to fall back to when it times out.
fn stale_silent_slot_cache() -> (CacheKey, HashMap<CacheKey, Cached>) {
    let key = CacheKey::Bolt {
        unit_id: SILENT_SLOT_UNIT_ID,
    };
    let mut entry = cache_entry();
    entry.probe = probed(Some(model(SILENT_SLOT_UNIT_ID, Some("SN-1"))), false);
    entry.probed_at = Instant::now()
        .checked_sub(REFRESH_INTERVAL + Duration::from_nanos(1))
        .expect("the process has been up longer than the refresh interval's worth of ticks");
    let cache = HashMap::from([(key.clone(), entry)]);
    (key, cache)
}

/// The register-phase wait sits outside the receiver's I/O budget: a probe
/// that waited for another process to release the phase — inside its wait
/// budget — still gets the whole I/O budget the receiver's worst case was
/// sized for, so a slow slot reaches its normal timeout-and-cache fallback
/// and the receiver settles healthy. Composed with the wait plus the I/O
/// exceeding the budget on purpose: under one deadline around both, this
/// probe failed — and two such failures retire a working receiver's channel.
#[tokio::test]
async fn a_receiver_probe_that_waited_for_its_register_phase_keeps_its_whole_io_budget() {
    let info = bolt_receiver_node("register-phase-wait");
    let timeouts = quick_timeouts();
    let lock_held_for = Duration::from_millis(600);
    // Another process (here: this test) holds the receiver's register phase,
    // releasing it inside the wait but late enough that wait + I/O outruns
    // the receiver budget.
    let held = host_lock::try_lock(&host_lock::node_lock_name(&info.id))
        .unwrap()
        .expect("the test takes the phase first");
    let release = tokio::spawn(async move {
        tokio::time::sleep(lock_held_for).await;
        drop(held);
    });
    let (raw, _handle) = ScriptedRawHidChannel::with_responder(bolt_receiver_with_a_silent_slot);
    let channel = scripted_channel(raw.presenting_as(BOLT_RECEIVER_PID)).await;
    let (key, cache) = stale_silent_slot_cache();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };

    let started = Instant::now();
    let probe = probe_one(info, channel, pass).await;
    release.await.unwrap();

    let io_floor = timeouts.arrival_drain + timeouts.bolt_slot_probe;
    assert!(
        lock_held_for + io_floor > timeouts.receiver,
        "the test must compose a wait and an I/O floor that together outrun the budget"
    );
    assert!(
        started.elapsed() >= lock_held_for + io_floor,
        "the probe waited for the phase and the slot ran to its own budget: {:?}",
        started.elapsed()
    );
    assert_eq!(
        probe.verdict,
        ProbeVerdict::Healthy { complete: true },
        "the wait must not have eaten into the I/O budget"
    );
    let inventory = probe.inventory.expect("the receiver answered");
    assert_eq!(
        inventory.receiver.unique_id.as_deref(),
        Some("0000000012345678")
    );
    assert_eq!(inventory.paired.len(), 1);
    let device = &inventory.paired[0];
    assert_eq!(device.slot, 1);
    assert_eq!(device.codename.as_deref(), Some("MX Probe"));
    assert!(device.online);
    assert_eq!(
        device.model_info.as_ref().map(|m| m.unit_id),
        Some(SILENT_SLOT_UNIT_ID),
        "the timed-out slot fell back to its cached probe"
    );
    assert!(
        matches!(probe.outcomes.as_slice(), [CacheOutcome::Seen(seen)] if *seen == key),
        "a timed-out slot keeps its cache entry alive without refreshing it"
    );
}

/// A receiver whose register phase stays held past the wait is deferred
/// without a byte of I/O: nothing was checked, so nothing is reported as
/// failed.
#[tokio::test]
async fn a_receiver_probe_defers_when_the_register_phase_is_held_past_the_wait() {
    let info = bolt_receiver_node("register-phase-held");
    let timeouts = ProbeTimeouts {
        register_lock: Duration::from_millis(100),
        ..quick_timeouts()
    };
    let _held = host_lock::try_lock(&host_lock::node_lock_name(&info.id))
        .unwrap()
        .expect("the test takes the phase first");
    let (raw, handle) = ScriptedRawHidChannel::with_responder(bolt_receiver_with_a_silent_slot);
    let channel = scripted_channel(raw.presenting_as(BOLT_RECEIVER_PID)).await;
    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };

    let probe = probe_one(info, channel, pass).await;

    assert_eq!(probe.verdict, ProbeVerdict::Deferred);
    assert!(probe.inventory.is_none());
    assert!(probe.outcomes.is_empty());
    assert!(
        handle.written_reports().is_empty(),
        "a deferred probe must not touch the receiver"
    );
}

/// The I/O budget still bounds the probe on its own: a receiver whose slot
/// walk alone outruns it is a failed probe, for the ledger to replay through.
#[tokio::test]
async fn a_receiver_probe_whose_io_outruns_the_budget_is_failed() {
    let info = bolt_receiver_node("io-outruns-budget");
    let timeouts = ProbeTimeouts {
        receiver: Duration::from_millis(150),
        ..quick_timeouts()
    };
    let (raw, _handle) = ScriptedRawHidChannel::with_responder(bolt_receiver_with_a_silent_slot);
    let channel = scripted_channel(raw.presenting_as(BOLT_RECEIVER_PID)).await;
    let (_, cache) = stale_silent_slot_cache();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };

    let probe = probe_one(info, channel, pass).await;

    assert_eq!(probe.verdict, ProbeVerdict::Failed);
    assert!(probe.inventory.is_none());
}

fn bolt_receiver_with_an_unanswered_uid(request: &[u8]) -> Option<Vec<u8>> {
    if let [_, 0xff, 0x83, 0xfb, ..] = *request {
        return None;
    }
    bolt_receiver_with_a_silent_slot(request)
}

/// A receiver UID is optional metadata. Losing that reply must not cancel
/// the readable pairing table or prevent a slow slot from using its cache.
#[tokio::test]
async fn a_bolt_receiver_with_an_unanswered_uid_keeps_its_slots() {
    let info = bolt_receiver_node("unanswered-uid");
    let timeouts = ProbeTimeouts {
        receiver: Duration::from_secs(2),
        ..quick_timeouts()
    };
    let (raw, _handle) =
        ScriptedRawHidChannel::with_responder(bolt_receiver_with_an_unanswered_uid);
    let channel = scripted_channel(raw.presenting_as(BOLT_RECEIVER_PID)).await;
    let (key, cache) = stale_silent_slot_cache();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };

    let probe = probe_one(info, channel, pass).await;

    assert_eq!(
        probe.verdict,
        ProbeVerdict::Healthy { complete: true },
        "an unanswered UID must not make readable slots disappear"
    );
    let inventory = probe.inventory.expect("the pairing table answered");
    assert!(inventory.receiver.unique_id.is_none());
    assert_eq!(inventory.paired.len(), 1);
    let device = &inventory.paired[0];
    assert_eq!(device.slot, 1);
    assert!(device.online);
    assert_eq!(device.codename.as_deref(), Some("MX Probe"));
    assert_eq!(
        device.model_info.as_ref().map(|model| model.unit_id),
        Some(SILENT_SLOT_UNIT_ID),
        "the slow slot keeps its last-good capabilities and identity"
    );
    assert!(
        matches!(probe.outcomes.as_slice(), [CacheOutcome::Seen(seen)] if *seen == key),
        "optional UID failure must not expire the slot cache"
    );
}

fn bolt_receiver_with_an_unanswered_pairing_count(request: &[u8]) -> Option<Vec<u8>> {
    if let [_, 0xff, 0x81, 0x02, ..] = *request {
        return None;
    }
    bolt_receiver_with_a_silent_slot(request)
}

/// Check receiver liveness before metadata and stop when it does not answer.
/// A dead channel still fails without spending the full receiver budget.
#[tokio::test]
async fn a_bolt_receiver_with_an_unanswered_pairing_count_stops_before_metadata() {
    let info = bolt_receiver_node("unanswered-pairing-count");
    let timeouts = ProbeTimeouts {
        receiver: Duration::from_secs(2),
        ..quick_timeouts()
    };
    let (raw, handle) =
        ScriptedRawHidChannel::with_responder(bolt_receiver_with_an_unanswered_pairing_count);
    let channel = scripted_channel(raw.presenting_as(BOLT_RECEIVER_PID)).await;
    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };

    let started = Instant::now();
    let probe = probe_one(info, channel, pass).await;

    assert_eq!(probe.verdict, ProbeVerdict::Failed);
    assert!(probe.inventory.is_none());
    assert!(probe.outcomes.is_empty());
    assert_eq!(
        handle.written_reports(),
        vec![vec![0x10, 0xff, 0x81, 0x02, 0, 0, 0]],
        "a dead receiver must not receive metadata, arrival or slot requests"
    );
    assert!(
        started.elapsed() < timeouts.receiver,
        "liveness failure must settle before the whole-node deadline"
    );
}

/// [`bolt_receiver_with_a_silent_slot`], but slot 1's codename register holds
/// a 14-byte name and so returns only its first 13 bytes (#1960).
fn bolt_receiver_with_a_truncated_codename(request: &[u8]) -> Option<Vec<u8>> {
    if let [_, 0xff, 0x83, 0xb5, 0x61, ..] = *request {
        let mut report = vec![0x11, 0xff, 0x83, 0xb5, 0x61, 0x01, 14];
        report.extend_from_slice(b"MX Anywhere 3");
        return Some(report);
    }
    bolt_receiver_with_a_silent_slot(request)
}

/// [`bolt_receiver_with_a_silent_slot`], but slot 1's codename register holds
/// "MX Anywhere 3S" and answers each chunk read the way a Bolt receiver does
/// (#1962): chunk `0x01` with the length and 13 bytes, chunk `0x02` with the
/// rest.
fn bolt_receiver_with_a_two_chunk_codename(request: &[u8]) -> Option<Vec<u8>> {
    if let [_, 0xff, 0x83, 0xb5, 0x61, chunk, ..] = *request {
        let mut report = vec![0x11, 0xff, 0x83, 0xb5, 0x61, chunk];
        match chunk {
            0x01 => {
                report.push(14);
                report.extend_from_slice(b"MX Anywhere 3");
            }
            0x02 => report.push(b'S'),
            _ => return None,
        }
        report.resize(20, 0);
        return Some(report);
    }
    bolt_receiver_with_a_silent_slot(request)
}

/// With no `0x0005` name to prefer, the receiver register's two chunks still
/// give the whole name.
#[tokio::test]
async fn a_bolt_slot_without_a_marketing_name_reads_both_codename_chunks() {
    let info = bolt_receiver_node("two-chunk-codename");
    let timeouts = ProbeTimeouts {
        receiver: Duration::from_secs(3),
        ..quick_timeouts()
    };
    let (raw, _handle) =
        ScriptedRawHidChannel::with_responder(bolt_receiver_with_a_two_chunk_codename);
    let channel = scripted_channel(raw.presenting_as(BOLT_RECEIVER_PID)).await;
    let (_, cache) = stale_silent_slot_cache();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };

    let probe = probe_one(info, channel, pass).await;

    let inventory = probe.inventory.expect("the receiver answered");
    assert_eq!(
        inventory.paired[0].codename.as_deref(),
        Some("MX Anywhere 3S")
    );
}

/// The receiver register truncates a long name; the device's own `0x0005`
/// name, here from a fresh cache entry, is whole and wins.
#[tokio::test]
async fn a_bolt_slot_is_named_by_its_marketing_name_over_the_truncated_register() {
    let info = bolt_receiver_node("truncated-codename");
    let timeouts = ProbeTimeouts {
        receiver: Duration::from_secs(3),
        ..quick_timeouts()
    };
    let (raw, _handle) =
        ScriptedRawHidChannel::with_responder(bolt_receiver_with_a_truncated_codename);
    let channel = scripted_channel(raw.presenting_as(BOLT_RECEIVER_PID)).await;
    let mut entry = cache_entry();
    entry.probe = probed(Some(model(SILENT_SLOT_UNIT_ID, Some("SN-1"))), false);
    entry.probe.marketing_name = Some("MX Anywhere 3S".to_owned());
    let cache = HashMap::from([(
        CacheKey::Bolt {
            unit_id: SILENT_SLOT_UNIT_ID,
        },
        entry,
    )]);
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };

    let probe = probe_one(info, channel, pass).await;

    let inventory = probe.inventory.expect("the receiver answered");
    assert_eq!(
        inventory.paired[0].codename.as_deref(),
        Some("MX Anywhere 3S")
    );
}

/// [`bolt_receiver_with_a_two_chunk_codename`], but the reply to chunk `0x02`
/// is lost.
fn bolt_receiver_losing_the_second_codename_chunk(request: &[u8]) -> Option<Vec<u8>> {
    if let [_, 0xff, 0x83, 0xb5, 0x61, 0x02, ..] = *request {
        return None;
    }
    bolt_receiver_with_a_two_chunk_codename(request)
}

/// A lost reply to the optional second codename chunk costs a short wait
/// (plus the next register read's stale-reply grace), not the channel's
/// five-second default: the receiver probe still finishes inside a budget the
/// default alone would overrun, and the slot keeps the name's first 13 bytes.
#[tokio::test]
async fn a_lost_second_codename_chunk_keeps_the_probe_inside_its_budget() {
    let info = bolt_receiver_node("lost-codename-chunk");
    let timeouts = ProbeTimeouts {
        receiver: Duration::from_secs(3),
        ..quick_timeouts()
    };
    let (raw, _handle) =
        ScriptedRawHidChannel::with_responder(bolt_receiver_losing_the_second_codename_chunk);
    let channel = scripted_channel(raw.presenting_as(BOLT_RECEIVER_PID)).await;
    let (_, cache) = stale_silent_slot_cache();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };

    let probe = probe_one(info, channel, pass).await;

    let inventory = probe.inventory.expect("the receiver answered");
    assert_eq!(
        inventory.paired[0].codename.as_deref(),
        Some("MX Anywhere 3")
    );
}

/// A transport whose every write the OS turns away, as macOS does while
/// another process holds Secure Input (#1799). `reports_refusal` is whether
/// the transport can tell the caller that is why.
struct RefusingRawHidChannel {
    inner: ScriptedRawHidChannel,
    reports_refusal: bool,
}

#[hidpp::async_trait]
impl RawHidChannel for RefusingRawHidChannel {
    fn vendor_id(&self) -> u16 {
        self.inner.vendor_id()
    }

    fn product_id(&self) -> u16 {
        self.inner.product_id()
    }

    async fn write_report(
        &self,
        _src: &[u8],
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "kIOReturnNotPermitted 0xE00002E2",
        )
        .into())
    }

    async fn read_report(
        &self,
        buf: &mut [u8],
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        self.inner.read_report(buf).await
    }

    fn writes_refused(&self) -> bool {
        self.reports_refusal
    }

    fn supports_short_long_hidpp(&self) -> Option<(bool, bool)> {
        self.inner.supports_short_long_hidpp()
    }

    async fn get_report_descriptor(
        &self,
        buf: &mut [u8],
    ) -> Result<usize, Box<dyn std::error::Error + Send + Sync>> {
        self.inner.get_report_descriptor(buf).await
    }
}

async fn probe_through_refused_writes(tag: &str, reports_refusal: bool) -> NodeProbe {
    let info = bolt_receiver_node(tag);
    let timeouts = quick_timeouts();
    let (raw, _handle) = ScriptedRawHidChannel::with_responder(bolt_receiver_with_a_silent_slot);
    let channel = scripted_channel(RefusingRawHidChannel {
        inner: raw.presenting_as(BOLT_RECEIVER_PID),
        reports_refusal,
    })
    .await;
    let cache = HashMap::new();
    let pass = PassContext {
        cache: &cache,
        now: Instant::now(),
        subscriptions: None,
        timeouts: &timeouts,
    };
    probe_one(info, channel, pass).await
}

/// A probe the OS refused to send asked the node nothing, so it defers: the
/// ledger replays the last-good inventory and never retires the channel for
/// a spell that a reopened channel would sit through all the same (#1799).
#[tokio::test]
async fn a_probe_whose_writes_the_os_refuses_is_deferred() {
    let probe = probe_through_refused_writes("writes-refused", true).await;

    assert_eq!(probe.verdict, ProbeVerdict::Deferred);
    assert!(probe.inventory.is_none());
    assert!(probe.outcomes.is_empty());
}

/// The same failed writes from a transport that cannot name the refusal
/// stay an ordinary failure, for the ledger to count toward retirement.
#[tokio::test]
async fn failed_writes_without_a_refusal_still_fail_the_probe() {
    let probe = probe_through_refused_writes("writes-failed", false).await;

    assert!(!probe.verdict.is_healthy());
    assert_ne!(probe.verdict, ProbeVerdict::Deferred);
}
