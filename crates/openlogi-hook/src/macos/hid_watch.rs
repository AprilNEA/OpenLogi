//! The mice IOKit reports, watched on a thread of their own: which are
//! connected, which arrived lately, and whose wheel just moved.
//!
//! The event tap reads this to attribute events whose HID sender cannot name
//! their device: a button macOS 27 reports with sender id zero, and a wheel
//! scroll whose sender is new and still being looked up, or zero. The manager
//! is never scheduled on the tap's run loop: every device arrival opens that
//! device, and an active HID tap whose thread stalls on it takes the agent
//! down with it. Every call into a device stays on the watcher thread too —
//! Apple documents no thread safety for `IOHIDDevice` — so the tap reads the
//! identities kept here, and asks the watcher, briefly, for button states.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2_core_foundation::{
    CFDictionary, CFIndex, CFNumber, CFRetained, CFRunLoop, CFRunLoopMode, CFRunLoopRunResult,
    CFString, CFType, kCFRunLoopDefaultMode,
};
use objc2_io_kit::{
    IOHIDDevice, IOHIDElement, IOHIDManager, IOHIDValue, IOReturn, kHIDPage_Button,
    kHIDPage_GenericDesktop, kHIDUsage_GD_Mouse, kHIDUsage_GD_Wheel, kIOHIDOptionsTypeNone,
    kIOReturnSuccess,
};
use tracing::warn;

use crate::EventDevice;

/// A mouse the manager reports, retained, with the identity read when it
/// arrived.
#[derive(Clone)]
struct HidDevice {
    device: CFRetained<IOHIDDevice>,
    identity: EventDevice,
}

// SAFETY: an IOHIDDevice is a Core Foundation object, whose retain and release
// are thread-safe. Only the watcher thread calls into the device; other
// threads see a `HidDevice` only inside the shared state, where they read its
// identity, a plain Rust value.
unsafe impl Send for HidDevice {}

impl HidDevice {
    /// Retain `device` and read its identity. Runs on the watcher thread.
    fn arrived(device: &IOHIDDevice) -> Self {
        Self {
            device: device.into(),
            identity: EventDevice {
                vendor_id: property_u32(device, "VendorID"),
                product_id: property_u32(device, "ProductID"),
                product_name: device_string(device, "Product"),
            },
        }
    }

    /// Whether this is the very device object `other` names.
    fn is(&self, other: &IOHIDDevice) -> bool {
        std::ptr::eq(&raw const *self.device, other)
    }

    /// The current value of each of the device's elements for button
    /// `usage` — `None` for one that could not be read — or `None` when its
    /// elements could not be listed at all. Empty when it has no such button.
    /// Watcher thread only.
    fn button_values(&self, usage: u32) -> Option<Vec<Option<CFIndex>>> {
        // SAFETY: no matching dictionary selects every element.
        let elements = unsafe { self.device.matching_elements(None, kIOHIDOptionsTypeNone) }?;
        // SAFETY: `IOHIDDeviceCopyMatchingElements` documents its members as
        // IOHIDElements.
        let elements = unsafe { elements.cast_unchecked::<IOHIDElement>() };
        let values = elements
            .iter()
            .filter(|element| element.usage_page() == kHIDPage_Button && element.usage() == usage)
            .map(|element| current_value(&self.device, &element))
            .collect();
        Some(values)
    }
}

/// How many recent arrivals and wheel movements are kept.
const HISTORY: usize = 16;

/// How long after a mouse's wheel moved a scroll the tap sees may be that
/// movement. The tap and the watcher hear of the same report independently,
/// moments apart.
const WHEEL_WINDOW: Duration = Duration::from_millis(100);

/// What the watcher thread maintains. The manager's callbacks are its only
/// writers.
#[derive(Default)]
struct Watched {
    devices: Vec<HidDevice>,
    arrivals: VecDeque<(Instant, EventDevice)>,
    wheel_moves: VecDeque<(Instant, EventDevice)>,
}

fn remember(history: &mut VecDeque<(Instant, EventDevice)>, at: Instant, device: EventDevice) {
    if history.len() == HISTORY {
        history.pop_front();
    }
    history.push_back((at, device));
}

/// What the watcher saw that may name the source of a wheel scroll whose
/// HID sender cannot.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct WheelEvidence {
    /// The one mouse whose wheel moved within [`WHEEL_WINDOW`] of the scroll;
    /// `None` when none did, or more than one.
    pub(super) moved: Option<EventDevice>,
    /// The mice that arrived since the time asked about.
    pub(super) arrived: Vec<EventDevice>,
}

/// The watcher thread's run loop, which the tap hands button reads to.
struct WatcherRunLoop(CFRetained<CFRunLoop>);

// SAFETY: the only calls made through this from another thread are
// `CFRunLoopPerformBlock` and `CFRunLoopWakeUp`, which Core Foundation
// documents as callable from any thread to schedule work on the loop.
unsafe impl Send for WatcherRunLoop {}
// SAFETY: as above; neither call needs exclusive access.
unsafe impl Sync for WatcherRunLoop {}

impl WatcherRunLoop {
    /// Run `work` on the watcher thread. It is queued, so it runs even when
    /// the loop is between two slices.
    fn perform(&self, work: impl Fn() + 'static) {
        // SAFETY: `default_mode` is the mode the watcher runs its loop in, and
        // Core Foundation copies the block before this returns.
        unsafe {
            self.0.perform_block(
                default_mode().map(|mode| &**mode),
                Some(&RcBlock::new(work)),
            );
        }
        self.0.wake_up();
    }
}

/// The run-loop mode the watcher schedules its manager and runs its loop in.
fn default_mode() -> Option<&'static CFRunLoopMode> {
    // SAFETY: reads a constant Core Foundation exports and never changes.
    unsafe { kCFRunLoopDefaultMode }
}

/// One device's values for a button, as [`HidWatch::poll_button`] reports
/// them: its identity, and [`HidDevice::button_values`].
pub(super) type ButtonValues = (EventDevice, Option<Vec<Option<CFIndex>>>);

/// How long the tap waits for the watcher to read a button's state. Far
/// inside the callback watchdog's budget; a watcher busy opening a device
/// misses it, and the press goes unattributed.
const POLL_WAIT: Duration = Duration::from_millis(20);

/// The mice IOKit reports, watched on their own thread until dropped.
pub(super) struct HidWatch {
    watched: Arc<Mutex<Watched>>,
    stop: Arc<AtomicBool>,
    /// Set once the manager is open.
    run_loop: Arc<OnceLock<WatcherRunLoop>>,
}

/// How long one watcher run-loop slice lasts, in seconds, before it re-checks
/// for stop. Dropping the [`HidWatch`] ends the slice at once; this only bounds
/// a stop that raced the run loop's publication.
const WATCH_SLICE: f64 = 60.0;

impl HidWatch {
    /// Start the watcher thread. The caller does not wait for the manager to
    /// open — that opens every mouse — so until it has, and if it cannot,
    /// nothing is known and nothing is attributed from here.
    pub(super) fn start() -> Option<Self> {
        let watched = Arc::new(Mutex::new(Watched::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let run_loop = Arc::new(OnceLock::new());
        let spawned = {
            let watched = Arc::clone(&watched);
            let stop = Arc::clone(&stop);
            let run_loop = Arc::clone(&run_loop);
            std::thread::Builder::new()
                .name("openlogi-hook-hid".into())
                .spawn(move || watch(&watched, &stop, &run_loop))
        };
        match spawned {
            // Detached: the thread owns its manager and what the callbacks
            // write, and ends once it sees `stop`.
            Ok(_) => Some(Self {
                watched,
                stop,
                run_loop,
            }),
            Err(error) => {
                warn!(%error, "could not start the HID device watcher");
                None
            }
        }
    }

    /// Each connected mouse's values for button `usage`, read on the
    /// watcher thread; `None` when the manager is not open or the watcher
    /// does not answer within [`POLL_WAIT`].
    pub(super) fn poll_button(&self, usage: u32) -> Option<Vec<ButtonValues>> {
        let run_loop = self.run_loop.get()?;
        let (answer, answered) = mpsc::sync_channel(1);
        let watched = Arc::clone(&self.watched);
        run_loop.perform(move || {
            // Released before the reads, so the tap's evidence reads are not
            // turned away while IOKit answers.
            let devices = lock(&watched).devices.clone();
            let values = devices
                .iter()
                .map(|device| (device.identity.clone(), device.button_values(usage)))
                .collect();
            // The tap may have stopped waiting; then nobody wants the answer.
            let _ = answer.try_send(values);
        });
        answered.recv_timeout(POLL_WAIT).ok()
    }

    /// What may name the source of a wheel scroll seen at `now`, with the
    /// arrivals since `since`. Empty while the watcher is updating it.
    pub(super) fn wheel_evidence(&self, now: Instant, since: Option<Instant>) -> WheelEvidence {
        self.watched.try_lock().map_or_else(
            |_| WheelEvidence::default(),
            |watched| watched.evidence(now, since),
        )
    }
}

impl Watched {
    /// What may name the source of a wheel scroll seen at `now`: the one
    /// mouse whose wheel moved within [`WHEEL_WINDOW`] of it, and the mice
    /// that arrived after `since`.
    fn evidence(&self, now: Instant, since: Option<Instant>) -> WheelEvidence {
        let mut recent = self
            .wheel_moves
            .iter()
            .filter(|(at, _)| now.saturating_duration_since(*at) <= WHEEL_WINDOW)
            .map(|(_, device)| device);
        let moved = recent
            .next()
            .and_then(|first| recent.all(|other| other == first).then(|| first.clone()));
        let arrived = since.map_or_else(Vec::new, |since| {
            self.arrivals
                .iter()
                .filter(|(at, _)| *at > since)
                .map(|(_, device)| device.clone())
                .collect()
        });
        WheelEvidence { moved, arrived }
    }
}

/// Asks the watcher thread to stop, without waiting for it: this runs on
/// the tap thread as it tears down, inside the lifecycle watchdog's budget,
/// and closing the manager can wait on a device that is disconnecting.
impl Drop for HidWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(run_loop) = self.run_loop.get() {
            run_loop.perform(|| {
                if let Some(current) = CFRunLoop::current() {
                    current.stop();
                }
            });
        }
    }
}

/// The dictionary a manager matches HID usage `usage` of `page` with, under
/// the keys the matched object spells them by.
fn usage_matching(
    page: (&'static str, u32),
    usage: (&'static str, u32),
) -> CFRetained<CFDictionary<CFString, CFNumber>> {
    CFDictionary::from_slices(
        &[
            &*CFString::from_static_str(page.0),
            &*CFString::from_static_str(usage.0),
        ],
        &[
            &*CFNumber::new_i64(i64::from(page.1)),
            &*CFNumber::new_i64(i64::from(usage.1)),
        ],
    )
}

/// Body of the watcher thread: open a manager for every mouse on this
/// thread's run loop and service its notifications until `stop`.
fn watch(watched: &Arc<Mutex<Watched>>, stop: &AtomicBool, published: &OnceLock<WatcherRunLoop>) {
    let (Some(run_loop), Some(mode)) = (CFRunLoop::current(), default_mode()) else {
        warn!("the HID device watcher has no run loop to run on");
        return;
    };
    let manager = IOHIDManager::new(None, kIOHIDOptionsTypeNone);
    let mice = usage_matching(
        ("DeviceUsagePage", kHIDPage_GenericDesktop),
        ("DeviceUsage", kHIDUsage_GD_Mouse),
    );
    let wheels = usage_matching(
        ("UsagePage", kHIDPage_GenericDesktop),
        ("Usage", kHIDUsage_GD_Wheel),
    );
    let context = Arc::as_ptr(watched).cast_mut().cast::<c_void>();
    // SAFETY: both dictionaries hold documented matching keys with number
    // values, and the manager copies them. The callbacks' context is the
    // watched state, which `watched` keeps alive past the close below, after
    // which no callback runs. The run loop is this thread's own, and the
    // schedule is undone before returning.
    unsafe {
        manager.set_device_matching(Some(mice.as_opaque()));
        manager.set_input_value_matching(Some(wheels.as_opaque()));
        manager.register_device_matching_callback(Some(device_matched), context);
        manager.register_device_removal_callback(Some(device_removed), context);
        manager.register_input_value_callback(Some(wheel_moved), context);
        manager.schedule_with_run_loop(&run_loop, mode);
    }
    let result = manager.open(kIOHIDOptionsTypeNone);
    if result == kIOReturnSuccess {
        let _ = published.set(WatcherRunLoop(run_loop.clone()));
        // `Finished` means the loop has nothing left to wait for: running it
        // again would return at once, forever.
        while !stop.load(Ordering::Acquire)
            && CFRunLoop::run_in_mode(Some(mode), WATCH_SLICE, false)
                != CFRunLoopRunResult::Finished
        {}
    } else {
        warn!(
            code = format_args!("{result:#x}"),
            "could not open IOHIDManager for the HID device watcher"
        );
    }
    // SAFETY: the manager was scheduled on this run loop in this mode above.
    unsafe { manager.unschedule_from_run_loop(&run_loop, mode) };
    // Ends the callbacks before the watched state can go away.
    if result == kIOReturnSuccess {
        let _ = manager.close(kIOHIDOptionsTypeNone);
    }
}

fn lock(watched: &Mutex<Watched>) -> MutexGuard<'_, Watched> {
    watched.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The watched state a callback's `context` names, locked.
///
/// # Safety
///
/// `context` must be the pointer `watch` registered, whose state outlives
/// every callback.
unsafe fn watched<'a>(context: *mut c_void) -> MutexGuard<'a, Watched> {
    // SAFETY: guaranteed by the caller.
    lock(unsafe { &*context.cast_const().cast::<Mutex<Watched>>() })
}

unsafe extern "C-unwind" fn device_matched(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: NonNull<IOHIDDevice>,
) {
    // SAFETY: IOKit hands the callback a live device.
    let device = unsafe { device.as_ref() };
    // Read before locking, so the tap is never kept from the state by IOKit.
    let arrived = HidDevice::arrived(device);
    let now = Instant::now();
    // SAFETY: registered by `watch` with its watched state as context.
    let mut watched = unsafe { watched(context) };
    if !watched.devices.iter().any(|known| known.is(device)) {
        let identity = arrived.identity.clone();
        watched.devices.push(arrived);
        remember(&mut watched.arrivals, now, identity);
    }
}

unsafe extern "C-unwind" fn device_removed(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: NonNull<IOHIDDevice>,
) {
    // SAFETY: IOKit hands the callback a live device.
    let device = unsafe { device.as_ref() };
    // SAFETY: registered by `watch` with its watched state as context.
    let mut watched = unsafe { watched(context) };
    watched.devices.retain(|known| !known.is(device));
}

unsafe extern "C-unwind" fn wheel_moved(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    value: NonNull<IOHIDValue>,
) {
    // SAFETY: IOKit hands the callback a live value.
    let value = unsafe { value.as_ref() };
    if value.integer_value() == 0 {
        return;
    }
    let device = value.element().device();
    let now = Instant::now();
    // SAFETY: registered by `watch` with its watched state as context.
    let mut watched = unsafe { watched(context) };
    let identity = watched
        .devices
        .iter()
        .find(|known| known.is(&device))
        .map(|known| known.identity.clone());
    if let Some(identity) = identity {
        remember(&mut watched.wheel_moves, now, identity);
    }
}

fn current_value(device: &IOHIDDevice, element: &IOHIDElement) -> Option<CFIndex> {
    // The binding types the out-parameter as never null; a nullable pointer
    // of the same layout keeps a success that wrote nothing readable.
    let mut value = std::ptr::null::<IOHIDValue>();
    // SAFETY: `element` is one of `device`'s own, and `value` is a writable
    // out-pointer that lives through the call.
    let result = unsafe { device.value(element, NonNull::from(&mut value).cast()) };
    if result != kIOReturnSuccess {
        return None;
    }
    // SAFETY: a successful read leaves a value the live device owns, or the
    // null it started as.
    unsafe { value.as_ref() }.map(IOHIDValue::integer_value)
}

fn property_u32(device: &IOHIDDevice, key: &'static str) -> Option<u32> {
    let value = device_property(device, key)?.downcast::<CFNumber>().ok()?;
    u32::try_from(value.as_i64()?).ok()
}

/// Read a `CFString`-typed HID device property, e.g. `"Product"` — the same
/// key [`crate::EventDevice::is_trackpad_like`] matches on. Without it, a
/// device named here would always carry `product_name: None`, so a Logitech
/// touchpad exposing a mouse HID interface would pass the trackpad check by
/// omission and become remappable through `is_logitech()` alone.
fn device_string(device: &IOHIDDevice, key: &'static str) -> Option<String> {
    let value = device_property(device, key)?.downcast::<CFString>().ok()?;
    Some(value.to_string())
}

fn device_property(device: &IOHIDDevice, key: &'static str) -> Option<CFRetained<CFType>> {
    device.property(&CFString::from_static_str(key))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mouse(product_id: u32) -> EventDevice {
        EventDevice {
            vendor_id: Some(0x046d),
            product_id: Some(product_id),
            product_name: None,
        }
    }

    /// A wheel is named only when it alone moved inside the window; arrivals
    /// are those after the time asked about.
    #[test]
    fn evidence_names_the_one_wheel_that_just_moved() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut watched = Watched::default();
        remember(&mut watched.arrivals, at(0), mouse(1));
        remember(&mut watched.arrivals, at(500), mouse(2));
        remember(&mut watched.wheel_moves, at(1000), mouse(1));

        let evidence = watched.evidence(at(1050), Some(at(100)));
        assert_eq!(evidence.moved, Some(mouse(1)));
        assert_eq!(evidence.arrived, vec![mouse(2)]);
        assert_eq!(watched.evidence(at(1050), None).arrived, Vec::new());

        assert_eq!(
            watched
                .evidence(at(1000) + WHEEL_WINDOW + Duration::from_millis(1), None)
                .moved,
            None,
            "too long ago"
        );
        assert_eq!(
            watched.evidence(at(990), None).moved,
            Some(mouse(1)),
            "heard by the watcher just after the tap"
        );

        remember(&mut watched.wheel_moves, at(1010), mouse(2));
        assert_eq!(
            watched.evidence(at(1050), None).moved,
            None,
            "two wheels moved"
        );
    }

    /// Dropping the watch ends its thread at once, not a [`WATCH_SLICE`]
    /// later. Where the manager cannot be opened the thread has ended already.
    #[test]
    fn dropping_the_watch_ends_its_thread() {
        let watch = HidWatch::start().expect("watcher thread");
        let state = Arc::downgrade(&watch.watched);
        let opened = Instant::now() + Duration::from_secs(5);
        while watch.run_loop.get().is_none() && Instant::now() < opened {
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(watch);
        let deadline = Instant::now() + Duration::from_secs(5);
        while state.strong_count() > 0 {
            assert!(Instant::now() < deadline, "the watcher thread ends");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn history_keeps_the_latest_entries() {
        let now = Instant::now();
        let mut history = VecDeque::new();
        for product in 0..u32::try_from(HISTORY).expect("small") + 3 {
            remember(&mut history, now, mouse(product));
        }
        assert_eq!(history.len(), HISTORY);
        assert_eq!(history.front().map(|(_, device)| device), Some(&mouse(3)));
    }
}
