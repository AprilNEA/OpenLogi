//! Which device produced a `CGEvent`: the IOHID sender-id lookup behind the
//! event, and the IOKit registry walk that turns that id into device facts.
//!
//! Both rest on symbols no crate binds, so their `extern` declarations live
//! here, next to their only callers.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use core_foundation::base::{CFTypeRef, TCFType as _};
use core_foundation::number::CFNumber;
use core_foundation::string::{CFString, CFStringRef};
use core_graphics::event::CGEvent;
use foreign_types_shared::ForeignType as _;

use tracing::{debug, warn};

use crate::EventDevice;

/// Opaque `IOHIDEventRef` — the HID event backing a `CGEvent`.
type IOHIDEventRef = *mut std::ffi::c_void;

// Device-of-origin lookup. `CGEventCopyIOHIDEvent` (CoreGraphics) returns the
// HID event behind a CGEvent; `IOHIDEventGetSenderID` (IOKit) yields the
// registry id of the producing service. These are undocumented but long-stable
// symbols (Mac Mouse Fix / Karabiner use them) — the only reliable way to tell a
// hi-res mouse wheel from a trackpad, which carry identical CGEvent phase flags.
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCopyIOHIDEvent(event: *const std::ffi::c_void) -> IOHIDEventRef;
}
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDEventGetSenderID(event: IOHIDEventRef) -> u64;
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const std::ffi::c_void);
}

/// The registry id of the device that produced `event`, via its backing
/// IOHIDEvent. `None` for events with no HID backing (e.g. synthetic ones).
pub(super) fn event_sender_id(event: &CGEvent) -> Option<u64> {
    // SAFETY: `event.as_ptr()` is the live CGEventRef; `CGEventCopyIOHIDEvent`
    // returns a +1-retained IOHIDEvent (or null) which we release below.
    let hid = unsafe { CGEventCopyIOHIDEvent(event.as_ptr().cast()) };
    if hid.is_null() {
        return None;
    }
    // SAFETY: `hid` is a live IOHIDEvent for the duration of the call.
    let sender = unsafe { IOHIDEventGetSenderID(hid) };
    // SAFETY: balance the +1 retain from `CGEventCopyIOHIDEvent`.
    unsafe { CFRelease(hid) };
    Some(sender)
}

/// IOKit registry walk to read a device's HID usage page. `IORegistryEntryIDMatching`
/// builds a matching dict for the service id; `IOServiceGetMatchingService` resolves
/// it (and releases the dict); `IORegistryEntrySearchCFProperty` reads a property,
/// searching parents so the usage page on the owning `IOHIDDevice` is found.
type IoObjectT = u32;
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IORegistryEntryIDMatching(entry_id: u64) -> *mut std::ffi::c_void;
    fn IOServiceGetMatchingService(main_port: u32, matching: *const std::ffi::c_void) -> IoObjectT;
    fn IORegistryEntrySearchCFProperty(
        entry: IoObjectT,
        plane: *const std::ffi::c_char,
        key: CFStringRef,
        allocator: CFTypeRef,
        options: u32,
    ) -> CFTypeRef;
    fn IOObjectRelease(object: IoObjectT) -> i32;
}

const IO_REGISTRY_ITERATE_RECURSIVELY: u32 = 1;
const IO_REGISTRY_ITERATE_PARENTS: u32 = 2;

/// Resolve `sender_id` to its IO service, or `None`. Caller must
/// `IOObjectRelease` the result.
fn open_service(sender_id: u64) -> Option<IoObjectT> {
    // SAFETY: returns a +1 matching dict; `IOServiceGetMatchingService` consumes it.
    let matching = unsafe { IORegistryEntryIDMatching(sender_id) };
    if matching.is_null() {
        return None;
    }
    // SAFETY: `matching` is a valid +1 dict (consumed here); 0 = default main port.
    let service = unsafe { IOServiceGetMatchingService(0, matching) };
    (service != 0).then_some(service)
}

/// Read property `key` off `service` (searching parents), as a `+1` CFTypeRef the
/// caller owns. `None` if absent.
fn service_property(service: IoObjectT, key: &str) -> Option<CFTypeRef> {
    let cf_key = CFString::new(key);
    let plane = c"IOService";
    // SAFETY: `service` is live; `cf_key` is a valid CFStringRef; null allocator is
    // the documented default; returns a +1 CF value (or null).
    let prop = unsafe {
        IORegistryEntrySearchCFProperty(
            service,
            plane.as_ptr(),
            cf_key.as_concrete_TypeRef(),
            std::ptr::null(),
            IO_REGISTRY_ITERATE_RECURSIVELY | IO_REGISTRY_ITERATE_PARENTS,
        )
    };
    (!prop.is_null()).then_some(prop)
}

/// Cached device facts derived from the IOKit sender id behind a scroll event.
#[derive(Clone, Default)]
pub(super) struct SenderDeviceInfo {
    pub(super) event_device: EventDevice,
    pub(super) is_trackpad: bool,
}

/// Device facts for the registry id `sender_id`, read from the IOKit registry,
/// or `None` while the registry has no service under that id — one IOKit is
/// still publishing, which a later walk finds.
/// A trackpad presents a *mouse* HID interface for scrolling, so usage can't
/// separate it from a real wheel; product identity stays stable across wheel
/// modes, unlike CGEvent phase.
fn read_sender_device_info(sender_id: u64) -> Option<SenderDeviceInfo> {
    let service = open_service(sender_id)?;
    let string_prop = |k| {
        // SAFETY: a String property is a +1 CFString; wrap takes ownership.
        service_property(service, k)
            .map(|p| unsafe { CFString::wrap_under_create_rule(p.cast()) }.to_string())
    };
    let num_prop = |k| {
        service_property(service, k)
            .and_then(|p| {
                // SAFETY: `service_property` only yields a non-null, +1 CF
                // value, and every key passed below is published by IOKit as
                // a CFNumber, so the cast keeps the type; the create rule
                // hands that retain to the wrapper, which releases it on drop.
                unsafe { CFNumber::wrap_under_create_rule(p.cast()) }.to_i64()
            })
            .and_then(|n| u32::try_from(n).ok())
    };
    let product_name = string_prop("Product");
    let info = SenderDeviceInfo {
        is_trackpad: product_name
            .as_deref()
            .is_some_and(|p| p.to_lowercase().contains("trackpad")),
        event_device: EventDevice {
            vendor_id: num_prop("VendorID").or_else(|| num_prop("idVendor")),
            product_id: num_prop("ProductID").or_else(|| num_prop("idProduct")),
            product_name,
        },
    };
    // SAFETY: `service` is a live io_object_t we own.
    unsafe { IOObjectRelease(service) };
    Some(info)
}

/// How long the tap callback waits for a sender it has not seen before.
/// Long enough for the registry walk on a settled device, far inside the
/// callback watchdog's budget.
const NEW_SENDER_WAIT: Duration = Duration::from_millis(25);

/// A registry walk slower than this is logged: it is what the tap would have
/// stalled for had it walked the registry itself.
const SLOW_LOOKUP: Duration = Duration::from_millis(50);

/// How long a sender the registry had no service for waits before its next
/// event asks again. A device back from a power cycle can deliver events
/// before IOKit has published it; caching that miss would leave the
/// connection unattributed — and its wheel unreversed — until it ended.
const MISSING_RETRY: Duration = Duration::from_millis(100);

/// How long after a sender's first miss the registry may still publish it.
/// Past this it is a device the registry does not know, not one still coming
/// up, and is answered as one with no identity. Left missing, it would pass
/// for OpenLogi's own keyboard and its keys would never be remapped.
const MISSING_SETTLES: Duration = Duration::from_secs(5);

/// Device facts for the registry id `sender_id`, or `None` while its registry
/// walk has not answered.
///
/// Called from the tap callback, which must never block, so the walk runs on
/// a resolver thread. A device that reconnects comes back under a new sender
/// id, and IOKit is still publishing it then: the walk has taken past the
/// callback watchdog's budget there, and the watchdog exited the agent. The
/// callback waits [`NEW_SENDER_WAIT`] for a new sender, and while the walk is
/// still out treats its events as unattributed. Cached per id once found,
/// because identity never changes under one id.
pub(super) fn sender_device_info(sender_id: u64) -> Option<SenderDeviceInfo> {
    thread_local! {
        static SENDERS: RefCell<Option<Senders>> = const { RefCell::new(None) };
    }
    SENDERS.with_borrow_mut(|senders| {
        senders
            .get_or_insert_with(|| Senders::spawn(read_sender_device_info))
            .get(sender_id, NEW_SENDER_WAIT)
    })
}

type Lookup = fn(u64) -> Option<SenderDeviceInfo>;

/// Where one sender's lookup stands. A sender has exactly one state, so it
/// cannot be waiting and answered at once.
enum SenderState {
    /// The resolver was asked and has not answered. Its events go through
    /// unattributed, and nothing asks again. `missed` is when the registry
    /// first had no service for it, if it was asked before.
    Pending {
        missed: Option<Instant>,
    },
    /// The registry had no service under this id. Its events go through
    /// unattributed until `retry_at`, when the next one asks again.
    Missing {
        missed: Instant,
        retry_at: Instant,
    },
    Known(SenderDeviceInfo),
}

/// A change to what the tap knows of the senders. [`Senders::transition`]
/// applies every one, so it is the only writer of the sender states and of the
/// resolver's presence.
enum Transition {
    /// The resolver was asked about a sender it has no answer for.
    Asked(u64),
    /// A walk for a sender finished, from the resolver or on the calling
    /// thread: its device facts, or `None` when the registry had no service.
    Answered(u64, Option<SenderDeviceInfo>),
    /// The resolver is gone: it could not be started, or its thread ended. It
    /// will never answer the senders it was asked about, so they are dropped
    /// back to unknown and the next event resolves them on the calling thread.
    ResolverLost,
}

/// What the tap thread knows of each sender, and the resolver thread that
/// walks the registry for the ones it does not.
struct Senders {
    states: HashMap<u64, SenderState>,
    /// `None` when the resolver could not be started or was lost: the walk
    /// then runs on the calling thread, as it did before there was one.
    resolver: Option<Resolver>,
    lookup: Lookup,
}

struct Resolver {
    requests: mpsc::Sender<u64>,
    results: mpsc::Receiver<(u64, Option<SenderDeviceInfo>)>,
}

impl Senders {
    fn spawn(lookup: Lookup) -> Self {
        let (requests, request_rx) = mpsc::channel::<u64>();
        let (result_tx, results) = mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("openlogi-hook-senders".into())
            .spawn(move || {
                for sender in request_rx {
                    let started = Instant::now();
                    let info = lookup(sender);
                    let elapsed = started.elapsed();
                    if elapsed >= SLOW_LOOKUP {
                        debug!(sender, ?elapsed, "slow IOKit sender lookup");
                    }
                    if result_tx.send((sender, info)).is_err() {
                        return;
                    }
                }
            });
        let resolver = match spawned {
            Ok(_) => Some(Resolver { requests, results }),
            Err(error) => {
                warn!(%error, "sender resolver thread failed to start — resolving on the tap");
                None
            }
        };
        Self {
            states: HashMap::new(),
            resolver,
            lookup,
        }
    }

    /// Apply `change`: the only place the states and the resolver change.
    fn transition(&mut self, change: Transition) {
        match change {
            Transition::Asked(sender) => {
                if !matches!(self.states.get(&sender), Some(SenderState::Known(_))) {
                    let missed = self.first_miss(sender);
                    self.states.insert(sender, SenderState::Pending { missed });
                }
            }
            Transition::Answered(sender, Some(info)) => {
                self.states.insert(sender, SenderState::Known(info));
            }
            Transition::Answered(sender, None) => {
                let now = Instant::now();
                let missed = self.first_miss(sender).unwrap_or(now);
                let state = if now.saturating_duration_since(missed) >= MISSING_SETTLES {
                    SenderState::Known(SenderDeviceInfo::default())
                } else {
                    SenderState::Missing {
                        missed,
                        retry_at: now + MISSING_RETRY,
                    }
                };
                self.states.insert(sender, state);
            }
            Transition::ResolverLost => {
                self.resolver = None;
                self.states
                    .retain(|_, state| matches!(state, SenderState::Known(_)));
            }
        }
    }

    /// When the registry first had no service for `sender`.
    fn first_miss(&self, sender: u64) -> Option<Instant> {
        match self.states.get(&sender)? {
            SenderState::Pending { missed } => *missed,
            SenderState::Missing { missed, .. } => Some(*missed),
            SenderState::Known(_) => None,
        }
    }

    /// Take the answers the resolver has ready, and notice it ending.
    fn drain(&mut self) {
        while let Some(received) = self
            .resolver
            .as_ref()
            .map(|resolver| resolver.results.try_recv())
        {
            match received {
                Ok((sender, info)) => self.transition(Transition::Answered(sender, info)),
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.transition(Transition::ResolverLost);
                }
            }
        }
    }

    /// Walk the registry for `sender` on the calling thread.
    fn resolve_here(&mut self, sender: u64) -> Option<SenderDeviceInfo> {
        let info = (self.lookup)(sender);
        self.transition(Transition::Answered(sender, info));
        self.known(sender)
    }

    fn known(&self, sender: u64) -> Option<SenderDeviceInfo> {
        match self.states.get(&sender) {
            Some(SenderState::Known(info)) => Some(info.clone()),
            Some(SenderState::Pending { .. } | SenderState::Missing { .. }) | None => None,
        }
    }

    /// The device facts behind `sender`, waiting up to `wait` for a sender
    /// seen for the first time. `None` while the walk is out or found no
    /// service.
    fn get(&mut self, sender: u64, wait: Duration) -> Option<SenderDeviceInfo> {
        self.drain();
        let first_sighting = match self.states.get(&sender) {
            Some(SenderState::Known(info)) => return Some(info.clone()),
            // Asked already: an earlier event waited for it once.
            Some(SenderState::Pending { .. }) => return None,
            Some(SenderState::Missing { retry_at, .. }) if Instant::now() < *retry_at => {
                return None;
            }
            // Asked again, without the wait: a sender may stay missing for a
            // while, and the tap must not stall on every retry.
            Some(SenderState::Missing { .. }) => false,
            None => true,
        };
        let asked = self
            .resolver
            .as_ref()
            .is_some_and(|resolver| resolver.requests.send(sender).is_ok());
        if !asked {
            self.transition(Transition::ResolverLost);
            return self.resolve_here(sender);
        }
        self.transition(Transition::Asked(sender));
        if !first_sighting {
            return None;
        }
        let deadline = Instant::now() + wait;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Some(received) = self
                .resolver
                .as_ref()
                .map(|resolver| resolver.results.recv_timeout(left))
            else {
                break;
            };
            match received {
                Ok((id, info)) => {
                    self.transition(Transition::Answered(id, info));
                    if id == sender {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.transition(Transition::ResolverLost);
                    return self.resolve_here(sender);
                }
            }
        }
        self.known(sender)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    /// Senders `>= SLOW` answer only once the test opens the gate.
    const SLOW: u64 = 100;
    static GATE: Mutex<()> = Mutex::new(());
    /// Every sender a lookup ran for, in order.
    static WALKED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    /// Senders `>= MISSING` have no registry service until [`PUBLISHED`].
    const MISSING: u64 = 1000;
    static PUBLISHED: AtomicBool = AtomicBool::new(false);

    fn lookup(sender: u64) -> Option<SenderDeviceInfo> {
        if (SLOW..MISSING).contains(&sender) {
            drop(GATE.lock());
        }
        WALKED.lock().expect("walked").push(sender);
        (sender < MISSING || PUBLISHED.load(Ordering::Acquire)).then(|| info_of(sender))
    }

    fn info_of(sender: u64) -> SenderDeviceInfo {
        SenderDeviceInfo {
            event_device: EventDevice {
                vendor_id: Some(0x046d),
                product_id: u32::try_from(sender).ok(),
                product_name: None,
            },
            is_trackpad: false,
        }
    }

    fn walks_of(sender: u64) -> usize {
        WALKED
            .lock()
            .expect("walked")
            .iter()
            .filter(|walked| **walked == sender)
            .count()
    }

    fn state_of(senders: &Senders, sender: u64) -> &'static str {
        match senders.states.get(&sender) {
            None => "unknown",
            Some(SenderState::Pending { .. }) => "pending",
            Some(SenderState::Missing { .. }) => "missing",
            Some(SenderState::Known(_)) => "known",
        }
    }

    #[test]
    fn a_new_sender_is_resolved_within_the_wait_and_then_cached() {
        let mut senders = Senders::spawn(lookup);
        let info = senders.get(1, Duration::from_secs(5)).expect("resolved");
        assert_eq!(info.event_device.product_id, Some(1));
        assert_eq!(state_of(&senders, 1), "known");
        assert_eq!(senders.states.len(), 1);
        assert!(senders.get(1, Duration::ZERO).is_some());
        assert_eq!(walks_of(1), 1, "an answered sender is not walked again");
    }

    /// A walk that outlasts the wait leaves the event unattributed, and later
    /// events from that sender do not wait again: the tap stalls once, for a
    /// bounded time, however long IOKit takes.
    #[test]
    fn a_slow_walk_never_holds_the_tap_past_one_bounded_wait() {
        let gate = GATE.lock().expect("gate");
        let mut senders = Senders::spawn(lookup);
        assert!(senders.get(SLOW, Duration::from_millis(20)).is_none());
        assert_eq!(state_of(&senders, SLOW), "pending");

        let started = Instant::now();
        assert!(senders.get(SLOW, Duration::from_secs(5)).is_none());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a pending sender is not waited for again"
        );

        drop(gate);
        let deadline = Instant::now() + Duration::from_secs(5);
        let info = loop {
            if let Some(info) = senders.get(SLOW, Duration::ZERO) {
                break info;
            }
            assert!(Instant::now() < deadline, "the walk's answer is picked up");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(
            info.event_device.product_id,
            Some(u32::try_from(SLOW).expect("u32"))
        );
        assert_eq!(state_of(&senders, SLOW), "known");
        assert_eq!(senders.states.len(), 1, "pending became known, not both");
    }

    /// Events from a sender whose walk is out ask the resolver once, not once
    /// per event.
    #[test]
    fn a_pending_sender_is_requested_once() {
        let sender = SLOW + 1;
        let gate = GATE.lock().expect("gate");
        let mut senders = Senders::spawn(lookup);
        for _ in 0..5 {
            assert!(senders.get(sender, Duration::from_millis(5)).is_none());
        }
        drop(gate);
        let deadline = Instant::now() + Duration::from_secs(5);
        while senders.get(sender, Duration::ZERO).is_none() {
            assert!(Instant::now() < deadline, "the walk's answer is picked up");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(walks_of(sender), 1);
    }

    /// The ends of a resolver's channels that the test keeps alive: dropping
    /// `requests` makes the next request fail, and dropping `answers` ends the
    /// resolver's answers.
    struct Ends {
        #[expect(dead_code, reason = "held so the resolver's request end stays open")]
        requests: Option<mpsc::Receiver<u64>>,
        answers: Option<mpsc::Sender<(u64, Option<SenderDeviceInfo>)>>,
    }

    /// Senders over a resolver whose request end is `taking_requests` and
    /// whose answer end is `answering`, with the live ends in [`Ends`].
    fn senders_over(taking_requests: bool, answering: bool) -> (Senders, Ends) {
        let (requests, request_rx) = mpsc::channel();
        let (result_tx, results) = mpsc::channel();
        let senders = Senders {
            states: HashMap::new(),
            resolver: Some(Resolver { requests, results }),
            lookup,
        };
        let ends = Ends {
            requests: taking_requests.then_some(request_rx),
            answers: answering.then_some(result_tx),
        };
        (senders, ends)
    }

    /// A resolver that cannot be asked is lost, and the sender is walked on
    /// the calling thread, as when no resolver could be started.
    #[test]
    fn a_resolver_that_refuses_a_request_is_lost_and_the_sender_walked_here() {
        let sender = 7;
        let (mut senders, _ends) = senders_over(false, true);
        let started = Instant::now();
        let info = senders.get(sender, Duration::from_secs(5)).expect("walked");
        assert_eq!(info.event_device.product_id, Some(7));
        assert!(started.elapsed() < Duration::from_secs(1), "no wait");
        assert!(senders.resolver.is_none());
        assert_eq!(state_of(&senders, sender), "known");
        assert_eq!(walks_of(sender), 1);
    }

    /// A sender asked about whose resolver then ends is not left pending
    /// forever: the loss is noticed on the next event, which walks it here.
    #[test]
    fn a_pending_sender_is_walked_here_once_the_resolver_is_lost() {
        let sender = 8;
        let (mut senders, _ends) = senders_over(true, false);
        senders.transition(Transition::Asked(sender));
        assert_eq!(state_of(&senders, sender), "pending");

        let started = Instant::now();
        let info = senders.get(sender, Duration::from_secs(5)).expect("walked");
        assert_eq!(info.event_device.product_id, Some(8));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a lost resolver is not waited for"
        );
        assert!(senders.resolver.is_none());
        assert_eq!(state_of(&senders, sender), "known");
        assert_eq!(walks_of(sender), 1);
    }

    /// The wait for a resolver that ends during it stops at once, instead of
    /// holding the tap for the rest of the wait.
    #[test]
    fn a_resolver_lost_during_the_wait_ends_it() {
        let sender = 9;
        let (mut senders, mut ends) = senders_over(true, true);
        let answers = ends.answers.take().expect("answer end");
        let ending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(answers);
        });
        let started = Instant::now();
        let info = senders.get(sender, Duration::from_secs(5)).expect("walked");
        assert_eq!(info.event_device.product_id, Some(9));
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the wait ended with the resolver"
        );
        assert!(senders.resolver.is_none());
        assert_eq!(state_of(&senders, sender), "known");
        ending.join().expect("ending thread");
    }

    /// Losing the resolver forgets what it was asked and keeps what it
    /// answered.
    #[test]
    fn losing_the_resolver_keeps_known_senders_and_drops_pending_ones() {
        let (mut senders, _ends) = senders_over(true, false);
        senders.transition(Transition::Answered(1, Some(info_of(1))));
        senders.transition(Transition::Asked(2));
        senders.transition(Transition::ResolverLost);
        assert_eq!(state_of(&senders, 1), "known");
        assert_eq!(state_of(&senders, 2), "unknown");
        assert!(senders.resolver.is_none());
    }

    /// Asking again about a sender never undoes its answer.
    #[test]
    fn asking_about_a_known_sender_leaves_it_known() {
        let (mut senders, _ends) = senders_over(true, false);
        senders.transition(Transition::Answered(3, Some(info_of(3))));
        senders.transition(Transition::Asked(3));
        assert_eq!(state_of(&senders, 3), "known");
    }

    /// A sender the registry has no service for yet is not cached as an
    /// unknown device: it is asked about again after [`MISSING_RETRY`],
    /// without stalling the tap again, and resolves once IOKit publishes it.
    #[test]
    fn a_sender_missing_from_the_registry_is_asked_again_until_found() {
        let sender = MISSING;
        let mut senders = Senders::spawn(lookup);
        assert!(senders.get(sender, Duration::from_secs(5)).is_none());
        assert_eq!(state_of(&senders, sender), "missing");
        assert!(senders.get(sender, Duration::from_secs(5)).is_none());
        assert_eq!(walks_of(sender), 1, "not asked again before the retry");

        PUBLISHED.store(true, Ordering::Release);
        std::thread::sleep(MISSING_RETRY);
        let started = Instant::now();
        assert!(senders.get(sender, Duration::from_secs(5)).is_none());
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a retry does not wait"
        );
        let deadline = Instant::now() + Duration::from_secs(5);
        let info = loop {
            if let Some(info) = senders.get(sender, Duration::ZERO) {
                break info;
            }
            assert!(Instant::now() < deadline, "the retry's answer is picked up");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(
            info.event_device.product_id,
            Some(u32::try_from(sender).expect("u32"))
        );
        assert_eq!(walks_of(sender), 2);
    }

    /// A sender the registry never publishes stops being asked about and is
    /// answered as a device with no identity, so its keys are remapped like
    /// any other keyboard's instead of passing for OpenLogi's own. Asking
    /// again does not restart the time it has been missing.
    #[test]
    fn a_sender_the_registry_never_publishes_settles_as_unidentified() {
        let (mut senders, _ends) = senders_over(true, true);
        senders.transition(Transition::Asked(4));
        senders.transition(Transition::Answered(4, None));
        assert_eq!(state_of(&senders, 4), "missing");
        assert!(senders.known(4).is_none());

        let now = Instant::now();
        let long_ago = now.checked_sub(MISSING_SETTLES).expect("host uptime");
        senders.states.insert(
            4,
            SenderState::Missing {
                missed: long_ago,
                retry_at: now,
            },
        );
        senders.transition(Transition::Asked(4));
        assert_eq!(state_of(&senders, 4), "pending");
        senders.transition(Transition::Answered(4, None));
        let info = senders.known(4).expect("settled");
        assert_eq!(info.event_device, EventDevice::default());
        assert!(!info.is_trackpad);
    }
}
