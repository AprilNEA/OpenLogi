//! When a due refresh of a known device repeats its feature-table walk, and
//! when the ping alone will do.

use std::sync::Mutex;

use hidpp::channel::HidppChannel;
use openlogi_core::device::UnitId;

use super::*;
use crate::channel::scripted::{feature_error, ping_reply};

/// HID++ 2.0 error codes: one a retry can clear, and one that is an answer.
const BUSY: u8 = 0x08;
const UNSUPPORTED: u8 = 0x09;

/// The scripted mouse's feature table after the root.
const FEATURES: [u16; 6] = [0x0001, 0x0003, 0x0005, 0x2121, 0x2201, 0x6501];
const UNIT_ID: UnitId = UnitId::new([1, 2, 3, 4]);
const SERIAL: &[u8; 12] = b"MOUSE-B-0001";

/// One call the scripted mouse refuses: feature, function, error code.
type Refusal = (u16, u8, u8);

/// A direct mouse with a serial number, a marketing type and name, an
/// invertible wheel, no Gestures2 thumb wheel, and no battery, refusing
/// `refusal`.
fn mouse(request: &[u8], refusal: Option<Refusal>) -> Vec<u8> {
    const NAME: &[u8] = b"Mouse B";
    if let Some(pong) = ping_reply(request) {
        return pong;
    }
    let feature = match request[2] {
        0 => 0x0000,
        index => FEATURES[usize::from(index) - 1],
    };
    let function = request[3] >> 4;
    if let Some((_, _, error)) = refusal.filter(|&(f, call, _)| (f, call) == (feature, function)) {
        return feature_error(request, error);
    }
    let mut response = vec![0; 20];
    response[..4].copy_from_slice(&request[..4]);
    response[0] = 0x11;
    match (feature, function) {
        (0x0000, 0) => {
            let id = u16::from_be_bytes([request[4], request[5]]);
            let index = FEATURES
                .iter()
                .position(|&feature| feature == id)
                .map_or(0, |position| position + 1);
            response[4] = u8::try_from(index).unwrap();
        }
        (0x0001, 0) => response[4] = u8::try_from(FEATURES.len()).unwrap(),
        (0x0001, 1) => {
            let id = FEATURES[usize::from(request[4]) - 1];
            response[4..6].copy_from_slice(&id.to_be_bytes());
        }
        // One entity, and a serial number to read.
        (0x0003, 0) => {
            response[4] = 1;
            response[5..9].copy_from_slice(UNIT_ID.as_bytes());
            response[18] = 1;
        }
        (0x0003, 2) => response[4..16].copy_from_slice(SERIAL),
        (0x0005, 0) => response[4] = u8::try_from(NAME.len()).unwrap(),
        (0x0005, 1) => response[4..4 + NAME.len()].copy_from_slice(NAME),
        // Device type 3: mouse.
        (0x0005, 2) => response[4] = 3,
        // Multiplier 8; the inversion flag.
        (0x2121, 0) => response[4..6].copy_from_slice(&[8, 0x08]),
        // The descriptor table ends at its first field.
        (0x6501, 0) => response[4] = 0x01,
        _ => panic!("unexpected request: {request:02x?}"),
    }
    response
}

/// The scripted mouse on a direct node, and the probe cache kept for it.
struct Bench {
    node: NodeInfo,
    channel: Arc<HidppChannel>,
    refusal: Arc<Mutex<Option<Refusal>>>,
    requests: Arc<AtomicUsize>,
    cache: HashMap<CacheKey, Cached>,
    now: Instant,
}

impl Bench {
    async fn new(id: &str) -> Self {
        let refusal = Arc::new(Mutex::new(None));
        let requests = Arc::new(AtomicUsize::new(0));
        let (raw, _) = ScriptedRawHidChannel::with_dynamic_responder({
            let (refusal, requests) = (Arc::clone(&refusal), Arc::clone(&requests));
            move |request| {
                requests.fetch_add(1, Ordering::Relaxed);
                Some(mouse(request, *refusal.lock().unwrap()))
            }
        });
        Self {
            node: scripted_node_info(id),
            channel: scripted_channel(raw).await,
            refusal,
            requests,
            cache: HashMap::new(),
            now: Instant::now(),
        }
    }

    fn refuse(&self, refusal: Option<Refusal>) {
        *self.refusal.lock().unwrap() = refusal;
    }

    fn key(&self) -> CacheKey {
        CacheKey::Direct(self.node.id.clone())
    }

    fn entry(&self) -> &Cached {
        &self.cache[&self.key()]
    }

    /// Probe the node and fold the outcome into the cache. Returns how many
    /// requests the device got.
    async fn pass(&mut self) -> usize {
        let before = self.requests.load(Ordering::Relaxed);
        let probe = probe_one(
            self.node.clone(),
            Arc::clone(&self.channel),
            PassContext {
                cache: &self.cache,
                now: self.now,
                subscriptions: None,
                timeouts: &ProbeTimeouts::DEFAULT,
            },
        )
        .await;
        assert!(probe.result.is_healthy(), "the mouse answers every pass");
        for outcome in probe.outcomes {
            if let CacheOutcome::Fresh(key, entry) | CacheOutcome::Update(key, entry) = outcome {
                self.cache.insert(key, entry);
            }
        }
        self.requests.load(Ordering::Relaxed) - before
    }

    /// [`Self::pass`] once the entry's refresh has come due.
    async fn due_pass(&mut self) -> usize {
        self.now += REFRESH_INTERVAL + Duration::from_nanos(1);
        self.pass().await
    }
}

/// The two clocks are separate: a ping restarts the refresh clock only.
/// Restarting the walk's too would let the regular scans postpone it forever.
#[tokio::test]
async fn ping_refreshes_cannot_postpone_an_expired_walk() {
    let mut bench = Bench::new("two-clocks").await;
    assert!(bench.pass().await > 1, "a first-sight probe walks");
    let walked = bench.now;

    loop {
        let requests = bench.due_pass().await;
        if bench.now - walked > REWALK_INTERVAL {
            assert!(requests > 1, "the expired walk is repeated");
            assert_eq!(bench.entry().walked_at, Some(bench.now));
            break;
        }
        assert_eq!(requests, 1, "{:?}: the ping alone", bench.now - walked);
        assert_eq!(
            bench.entry().walked_at,
            Some(walked),
            "a ping is not a walk"
        );
    }
}

/// A read the device refuses for good has been answered, so repeating the walk
/// for it would never end. A read it could not serve just then has not. Both
/// hold for a device seen for the first time and for one whose cached entry
/// could fill the gap.
async fn assert_only_a_lost_read_forces_a_rewalk(feature: u16, function: u8) {
    for (error, rewalks) in [(UNSUPPORTED, false), (BUSY, true)] {
        for first_sight in [true, false] {
            let mut bench = Bench::new("refused-read").await;
            if first_sight {
                bench.refuse(Some((feature, function, error)));
                bench.pass().await;
            } else {
                bench.pass().await;
                bench.refuse(Some((feature, function, error)));
                let key = bench.key();
                bench.cache.get_mut(&key).unwrap().walked_at = None;
                bench.due_pass().await;
            }
            bench.refuse(None);
            assert_eq!(
                bench.due_pass().await > 1,
                rewalks,
                "{feature:#06x} function {function} refused with {error:#04x}, \
                 first sight: {first_sight}"
            );
            assert_eq!(
                bench.due_pass().await,
                1,
                "a complete walk restores ping-only refreshes"
            );
        }
    }
}

#[tokio::test]
async fn only_a_lost_identity_read_forces_a_rewalk() {
    for (feature, function) in [(0x0003, 0), (0x0003, 2), (0x0005, 0), (0x0005, 2)] {
        assert_only_a_lost_read_forces_a_rewalk(feature, function).await;
    }
}

/// The wheel reads decide settings the GUI offers: scroll inversion (`0x2121`)
/// and the MX Master 2S thumb wheel (`0x6501`). A lost read that counts as "no"
/// hides the setting for as long as the walk is trusted.
#[tokio::test]
async fn only_a_lost_wheel_read_forces_a_rewalk() {
    for (feature, function) in [(0x2121, 0), (0x6501, 0)] {
        assert_only_a_lost_read_forces_a_rewalk(feature, function).await;
    }
}

/// Mouse B took over the node id that mouse A left, so A's entry is still
/// cached, marked as not walked over this channel. B's walk loses its serial
/// read and borrows A's serial. Trusting that walk would apply A's settings
/// to B until [`REWALK_INTERVAL`] passed.
#[tokio::test]
async fn a_reused_direct_node_drops_a_borrowed_serial_at_the_next_refresh() {
    let mut bench = Bench::new("reused-node").await;
    let mut left_by_a = cache_entry();
    left_by_a.probe = probed(
        Some(model([9, 9, 9, 9].into(), Some("MOUSE-A-0001"))),
        false,
    );
    left_by_a.walked_at = None;
    left_by_a.probed_at = bench.now;
    bench.cache.insert(bench.key(), left_by_a);
    let serial = |bench: &Bench| {
        let model = bench.entry().probe.model_info.clone().unwrap();
        (model.unit_id, model.serial_number)
    };

    bench.refuse(Some((0x0003, 2, BUSY)));
    bench.due_pass().await;
    assert_eq!(
        serial(&bench),
        (UNIT_ID, Some("MOUSE-A-0001".to_owned())),
        "B's own serial was not read"
    );

    bench.refuse(None);
    bench.due_pass().await;
    assert_eq!(
        serial(&bench),
        (UNIT_ID, Some("MOUSE-B-0001".to_owned())),
        "the next refresh must read B's serial"
    );
}

/// A HID++ 2.0 receiver slot can be paired again with another device, and its
/// cache key would not change. Trusting the first device's walk would list the
/// second one under its identity until [`REWALK_INTERVAL`] passed.
#[tokio::test]
async fn a_due_refresh_of_a_hidpp20_slot_identifies_its_device_again() {
    const DEADLINE: Duration = Duration::from_secs(30);

    let paired_unit = Arc::new(Mutex::new(UNIT_ID));
    let (raw, _) = ScriptedRawHidChannel::with_dynamic_responder({
        let paired_unit = Arc::clone(&paired_unit);
        move |request| {
            let mut response = mouse(request, None);
            // `getDeviceInfo` on feature 0x0003, the table's second entry.
            if request[2] == 2 && request[3] >> 4 == 0 {
                response[5..9].copy_from_slice(paired_unit.lock().unwrap().as_bytes());
            }
            Some(response)
        }
    });
    let channel = tokio::time::timeout(DEADLINE, scripted_channel(raw))
        .await
        .expect("the scripted channel opens before the test deadline");

    let mut cache = HashMap::new();
    let mut now = Instant::now();
    for unit in [UNIT_ID, UnitId::new([5, 6, 7, 8])] {
        *paired_unit.lock().unwrap() = unit;
        let pass = PassContext {
            cache: &cache,
            now,
            subscriptions: None,
            timeouts: &ProbeTimeouts::DEFAULT,
        };
        let (device, outcome) = tokio::time::timeout(
            DEADLINE,
            probe_hidpp20_slot(&channel, &"695A8298".into(), 1, true, pass),
        )
        .await
        .expect("the slot probe finishes before the test deadline")
        .expect("an online slot is listed");
        assert_eq!(
            device.model_info.map(|model| model.unit_id),
            Some(unit),
            "a due probe must read the identity of the device paired now"
        );
        if let CacheOutcome::Fresh(key, entry) | CacheOutcome::Update(key, entry) = outcome {
            cache.insert(key, entry);
        }
        now += REFRESH_INTERVAL + Duration::from_nanos(1);
    }
}
