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
use std::marker::{PhantomData, PhantomPinned};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::time::{Duration, Instant};

use block2::RcBlock;
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFAllocatorRef, CFType, CFTypeRef, TCFType as _};
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::number::CFNumber;
use core_foundation::runloop::{CFRunLoop, CFRunLoopRef, kCFRunLoopDefaultMode};
use core_foundation::string::{CFString, CFStringRef};
use objc2_core_foundation::{CFRetained, CFRunLoop as WatcherLoop};
use tracing::warn;

use crate::EventDevice;

macro_rules! opaque_hid_type {
    ($name:ident) => {
        #[repr(C)]
        struct $name {
            _data: [u8; 0],
            _marker: PhantomData<(*mut u8, PhantomPinned)>,
        }
    };
}
opaque_hid_type!(OpaqueHidManager);
opaque_hid_type!(OpaqueHidDevice);
opaque_hid_type!(OpaqueHidElement);
opaque_hid_type!(OpaqueHidValue);

type IOHIDManagerRef = *mut OpaqueHidManager;
type IOHIDDeviceRef = *mut OpaqueHidDevice;
type IOHIDElementRef = *mut OpaqueHidElement;
type IOHIDValueRef = *mut OpaqueHidValue;
type IOReturn = i32;
/// `IOHIDDeviceCallback`: context, result, sender, device.
type DeviceCallback = extern "C" fn(*mut c_void, IOReturn, *mut c_void, IOHIDDeviceRef);
/// `IOHIDValueCallback`: context, result, sender, value.
type ValueCallback = extern "C" fn(*mut c_void, IOReturn, *mut c_void, IOHIDValueRef);

const IO_RETURN_SUCCESS: IOReturn = 0;
const HID_PAGE_GENERIC_DESKTOP: u32 = 0x01;
const HID_USAGE_MOUSE: u32 = 0x02;
const HID_USAGE_WHEEL: u32 = 0x38;
const HID_PAGE_BUTTON: u32 = 0x09;

// `objc2-io-kit` binds these, but it is not an `openlogi-hook` dependency;
// every Core Foundation value they return is adopted by a `core-foundation`
// wrapper instead of being released by hand.
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOHIDManagerCreate(allocator: CFAllocatorRef, options: u32) -> IOHIDManagerRef;
    fn IOHIDManagerSetDeviceMatching(manager: IOHIDManagerRef, matching: CFDictionaryRef);
    fn IOHIDManagerSetInputValueMatching(manager: IOHIDManagerRef, matching: CFDictionaryRef);
    fn IOHIDManagerScheduleWithRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        mode: CFStringRef,
    );
    fn IOHIDManagerUnscheduleFromRunLoop(
        manager: IOHIDManagerRef,
        run_loop: CFRunLoopRef,
        mode: CFStringRef,
    );
    fn IOHIDManagerOpen(manager: IOHIDManagerRef, options: u32) -> IOReturn;
    fn IOHIDManagerClose(manager: IOHIDManagerRef, options: u32) -> IOReturn;
    fn IOHIDManagerRegisterDeviceMatchingCallback(
        manager: IOHIDManagerRef,
        callback: DeviceCallback,
        context: *mut c_void,
    );
    fn IOHIDManagerRegisterDeviceRemovalCallback(
        manager: IOHIDManagerRef,
        callback: DeviceCallback,
        context: *mut c_void,
    );
    fn IOHIDManagerRegisterInputValueCallback(
        manager: IOHIDManagerRef,
        callback: ValueCallback,
        context: *mut c_void,
    );
    fn IOHIDDeviceGetProperty(device: IOHIDDeviceRef, key: CFStringRef) -> CFTypeRef;
    fn IOHIDDeviceCopyMatchingElements(
        device: IOHIDDeviceRef,
        matching: CFDictionaryRef,
        options: u32,
    ) -> CFArrayRef;
    fn IOHIDDeviceGetValue(
        device: IOHIDDeviceRef,
        element: IOHIDElementRef,
        value: *mut IOHIDValueRef,
    ) -> IOReturn;
    fn IOHIDElementGetUsagePage(element: IOHIDElementRef) -> u32;
    fn IOHIDElementGetUsage(element: IOHIDElementRef) -> u32;
    fn IOHIDElementGetDevice(element: IOHIDElementRef) -> IOHIDDeviceRef;
    fn IOHIDValueGetElement(value: IOHIDValueRef) -> IOHIDElementRef;
    fn IOHIDValueGetIntegerValue(value: IOHIDValueRef) -> isize;
}

/// A mouse the manager reports, retained, with the identity read when it
/// arrived.
#[derive(Clone)]
pub(super) struct HidDevice {
    device: CFType,
    identity: EventDevice,
}

// SAFETY: an IOHIDDevice is a Core Foundation object, whose retain and release
// are thread-safe. Only the watcher thread calls into the device; other
// threads see a `HidDevice` only inside the shared state, where they read its
// identity, a plain Rust value.
unsafe impl Send for HidDevice {}

impl HidDevice {
    /// Retain `device` and read its identity. Runs on the watcher thread.
    fn arrived(device: IOHIDDeviceRef) -> Self {
        // SAFETY: a live device handed to a manager callback; this takes its
        // own retain.
        let retained = unsafe { CFType::wrap_under_get_rule(device.cast_const().cast()) };
        Self {
            device: retained,
            identity: EventDevice {
                vendor_id: property_u32(device, "VendorID"),
                product_id: property_u32(device, "ProductID"),
                product_name: device_string(device, "Product"),
            },
        }
    }

    fn as_device(&self) -> IOHIDDeviceRef {
        self.device.as_CFTypeRef().cast_mut().cast()
    }

    /// The current value of each of the device's elements for button
    /// `usage` — `None` for one that could not be read — or `None` when its
    /// elements could not be listed at all. Empty when it has no such button.
    /// Watcher thread only.
    fn button_values(&self, usage: u32) -> Option<Vec<Option<isize>>> {
        let device = self.as_device();
        // SAFETY: `device` is retained by `self`; null matches all elements.
        let elements = unsafe { IOHIDDeviceCopyMatchingElements(device, std::ptr::null(), 0) };
        if elements.is_null() {
            return None;
        }
        // SAFETY: `elements` is a non-null +1 CFArray owned from here on.
        let elements: CFArray = unsafe { CFArray::wrap_under_create_rule(elements) };
        let values = elements
            .get_all_values()
            .into_iter()
            .map(|element| element.cast_mut().cast::<OpaqueHidElement>())
            .filter(|&element| {
                // SAFETY: `element` is retained by `elements`, which outlives this use.
                unsafe {
                    IOHIDElementGetUsagePage(element) == HID_PAGE_BUTTON
                        && IOHIDElementGetUsage(element) == usage
                }
            })
            .map(|element| current_value(device, element))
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
struct WatcherRunLoop(CFRetained<WatcherLoop>);

// SAFETY: the only calls made through this from another thread are
// `CFRunLoopPerformBlock` and `CFRunLoopWakeUp`, which Core Foundation
// documents as callable from any thread to schedule work on the loop.
unsafe impl Send for WatcherRunLoop {}
// SAFETY: as above; neither call needs exclusive access.
unsafe impl Sync for WatcherRunLoop {}

/// One device's values for a button, as [`HidWatch::poll_button`] reports
/// them: its identity, and [`HidDevice::button_values`].
pub(super) type ButtonValues = (EventDevice, Option<Vec<Option<isize>>>);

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

/// How long one watcher run-loop slice lasts before it re-checks for stop.
const WATCH_SLICE: Duration = Duration::from_millis(500);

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
            // write, and ends within a slice of `stop`.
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
        let read = RcBlock::new(move || {
            // Released before the reads, so the tap's evidence reads are not
            // turned away while IOKit answers.
            let devices = watched
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .devices
                .clone();
            let values = devices
                .iter()
                .map(|device| (device.identity.clone(), device.button_values(usage)))
                .collect();
            // The tap may have stopped waiting; then nobody wants the answer.
            let _ = answer.try_send(values);
        });
        // SAFETY: the run loop is live (retained), the mode is the static
        // default-mode string the watcher runs in, and Core Foundation copies
        // the block before this returns.
        unsafe {
            run_loop.0.perform_block(
                objc2_core_foundation::kCFRunLoopDefaultMode.map(|mode| &**mode),
                Some(&read),
            );
        }
        run_loop.0.wake_up();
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
    }
}

/// Body of the watcher thread: open a manager for every mouse on this
/// thread's run loop and service its notifications until `stop`.
fn watch(watched: &Arc<Mutex<Watched>>, stop: &AtomicBool, published: &OnceLock<WatcherRunLoop>) {
    // SAFETY: a null allocator selects the process default; zero options are documented.
    let manager = unsafe { IOHIDManagerCreate(std::ptr::null(), 0) };
    if manager.is_null() {
        warn!("could not create IOHIDManager for the HID device watcher");
        return;
    }
    // SAFETY: `manager` is a non-null +1 CF object owned from here on.
    let _owner = unsafe { CFType::wrap_under_create_rule(manager.cast_const().cast()) };
    let usage = |page: u32, usage: u32, page_key, usage_key| {
        CFDictionary::from_CFType_pairs(&[
            (
                CFString::from_static_string(page_key),
                CFNumber::from(i64::from(page)),
            ),
            (
                CFString::from_static_string(usage_key),
                CFNumber::from(i64::from(usage)),
            ),
        ])
    };
    let mice = usage(
        HID_PAGE_GENERIC_DESKTOP,
        HID_USAGE_MOUSE,
        "DeviceUsagePage",
        "DeviceUsage",
    );
    let wheels = usage(
        HID_PAGE_GENERIC_DESKTOP,
        HID_USAGE_WHEEL,
        "UsagePage",
        "Usage",
    );
    let context = Arc::as_ptr(watched).cast_mut().cast::<c_void>();
    let run_loop = CFRunLoop::get_current();
    // SAFETY: `manager` is live and copies both matching dictionaries. The
    // callbacks' context is the watched state, which `watched` keeps alive
    // past the close below, after which no callback runs. The run loop and
    // the static mode outlive the schedule, which is undone before returning.
    let result = unsafe {
        IOHIDManagerSetDeviceMatching(manager, mice.as_concrete_TypeRef());
        IOHIDManagerSetInputValueMatching(manager, wheels.as_concrete_TypeRef());
        IOHIDManagerRegisterDeviceMatchingCallback(manager, device_matched, context);
        IOHIDManagerRegisterDeviceRemovalCallback(manager, device_removed, context);
        IOHIDManagerRegisterInputValueCallback(manager, wheel_moved, context);
        IOHIDManagerScheduleWithRunLoop(
            manager,
            run_loop.as_concrete_TypeRef(),
            kCFRunLoopDefaultMode,
        );
        IOHIDManagerOpen(manager, 0)
    };
    let open = result == IO_RETURN_SUCCESS;
    if open {
        if let Some(current) = WatcherLoop::current() {
            let _ = published.set(WatcherRunLoop(current));
        }
    } else {
        warn!(
            code = format_args!("{result:#x}"),
            "could not open IOHIDManager for the HID device watcher"
        );
    }
    while open && !stop.load(Ordering::Acquire) {
        CFRunLoop::run_in_mode(
            // SAFETY: framework-provided static CFStringRef, 'static.
            unsafe { kCFRunLoopDefaultMode },
            WATCH_SLICE,
            false,
        );
    }
    // SAFETY: the manager is live and scheduled on this run loop in this mode;
    // closing it ends its callbacks before the watched state can go away.
    unsafe {
        IOHIDManagerUnscheduleFromRunLoop(
            manager,
            run_loop.as_concrete_TypeRef(),
            kCFRunLoopDefaultMode,
        );
        if open {
            let _ = IOHIDManagerClose(manager, 0);
        }
    }
}

/// The watched state a callback's `context` names, locked.
///
/// # Safety
///
/// `context` must be the pointer `watch` registered, whose state outlives
/// every callback.
unsafe fn watched<'a>(context: *mut c_void) -> std::sync::MutexGuard<'a, Watched> {
    // SAFETY: guaranteed by the caller.
    let watched = unsafe { &*context.cast_const().cast::<Mutex<Watched>>() };
    watched.lock().unwrap_or_else(PoisonError::into_inner)
}

extern "C" fn device_matched(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    if device.is_null() {
        return;
    }
    // Read before locking, so the tap is never kept from the state by IOKit.
    let arrived = HidDevice::arrived(device);
    let now = Instant::now();
    // SAFETY: registered by `watch` with its watched state as context.
    let mut watched = unsafe { watched(context) };
    if watched
        .devices
        .iter()
        .all(|known| known.as_device() != device)
    {
        let identity = arrived.identity.clone();
        watched.devices.push(arrived);
        remember(&mut watched.arrivals, now, identity);
    }
}

extern "C" fn device_removed(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    device: IOHIDDeviceRef,
) {
    // SAFETY: registered by `watch` with its watched state as context.
    let mut watched = unsafe { watched(context) };
    watched.devices.retain(|known| known.as_device() != device);
}

extern "C" fn wheel_moved(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    value: IOHIDValueRef,
) {
    if value.is_null() {
        return;
    }
    // SAFETY: a live value handed to the callback; its element and that
    // element's device are borrowed from it for this call.
    let (moved, device) = unsafe {
        let element = IOHIDValueGetElement(value);
        let device = if element.is_null() {
            std::ptr::null_mut()
        } else {
            IOHIDElementGetDevice(element)
        };
        (IOHIDValueGetIntegerValue(value) != 0, device)
    };
    if !moved || device.is_null() {
        return;
    }
    let now = Instant::now();
    // SAFETY: registered by `watch` with its watched state as context.
    let mut watched = unsafe { watched(context) };
    let identity = watched
        .devices
        .iter()
        .find(|known| known.as_device() == device)
        .map(|known| known.identity.clone());
    if let Some(identity) = identity {
        remember(&mut watched.wheel_moves, now, identity);
    }
}

fn current_value(device: IOHIDDeviceRef, element: IOHIDElementRef) -> Option<isize> {
    let mut value = std::ptr::null_mut();
    // SAFETY: device and element belong to the live device and element array.
    let result = unsafe { IOHIDDeviceGetValue(device, element, &raw mut value) };
    if result != IO_RETURN_SUCCESS || value.is_null() {
        return None;
    }
    // SAFETY: a successful read returned a live value borrowed from IOHIDDevice.
    Some(unsafe { IOHIDValueGetIntegerValue(value) })
}

fn property_u32(device: IOHIDDeviceRef, key: &str) -> Option<u32> {
    let value = device_property(device, key)?
        .downcast::<CFNumber>()?
        .to_i64()?;
    u32::try_from(value).ok()
}

/// Read a `CFString`-typed HID device property, e.g. `"Product"` — the same
/// key [`crate::EventDevice::is_trackpad_like`] matches on. Without it, a
/// device named here would always carry `product_name: None`, so a Logitech
/// touchpad exposing a mouse HID interface would pass the trackpad check by
/// omission and become remappable through `is_logitech()` alone.
fn device_string(device: IOHIDDeviceRef, key: &str) -> Option<String> {
    Some(
        device_property(device, key)?
            .downcast::<CFString>()?
            .to_string(),
    )
}

fn device_property(device: IOHIDDeviceRef, key: &str) -> Option<CFType> {
    let key = CFString::new(key);
    // SAFETY: `device` is live and `key` is a valid CFString for this call.
    let property = unsafe { IOHIDDeviceGetProperty(device, key.as_concrete_TypeRef()) };
    if property.is_null() {
        return None;
    }
    // SAFETY: a non-null Get-rule CF object; this takes its own retain.
    Some(unsafe { CFType::wrap_under_get_rule(property) })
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
