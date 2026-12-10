//! Keys the window server never turns into an event.
//!
//! macOS has no `kVK_*` for F21, so a keyboard that sends it reaches no event
//! tap at all. The G915 X's G9 is one. This listener reads those usages from
//! Logitech keyboards through `IOHIDManager` and feeds them into the same
//! [`HookEvent::Key`] path as the tap.
//!
//! It stays apart from the tap on purpose. It only listens, on its own
//! run-loop thread, so it cannot hold up system input and needs none of the
//! tap's watchdogs. There is nothing to suppress: macOS drops these keys
//! anyway. It needs Input Monitoring, which it checks and never prompts for;
//! the agent owns that prompt. Without the grant the tap runs as usual.
//!
//! IOKit keeps reporting while Secure Event Input hides keys from the tap, so
//! the listener drops a press then itself: a bound key stays as silent as the
//! tap's keys while a password is typed.

use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use core_graphics::event::CGEventFlags;
use objc2_core_foundation::{
    CFDictionary, CFNumber, CFRetained, CFRunLoop, CFString, CFTimeInterval, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{CGEventSource, CGEventSourceStateID};
use objc2_io_kit::{
    IOHIDAccessType, IOHIDCheckAccess, IOHIDDevice, IOHIDManager, IOHIDRequestType, IOHIDValue,
    IOReturn, kIOHIDOptionsTypeNone, kIOReturnSuccess,
};
use openlogi_core::config::FunctionKey;
use tracing::{error, warn};

use super::translate::modifiers_from_flags;
use crate::{EventDisposition, HookEvent, KeyEvent, KeyModifiers};

/// Logitech's USB vendor id. Other keyboards keep their F21 untouched.
const LOGITECH_VENDOR_ID: i32 = 0x046D;
/// HID Generic Desktop page and its Keyboard usage.
const GENERIC_DESKTOP_PAGE: i32 = 0x01;
const KEYBOARD_USAGE: i32 = 0x06;
/// HID Keyboard/Keypad page.
const KEYBOARD_PAGE: u32 = 0x07;
/// How long a stop can wait for the run loop to notice it.
const RUN_LOOP_SLICE: Duration = Duration::from_millis(500);

type Callback = Arc<dyn Fn(HookEvent) -> EventDisposition + Send + Sync>;

/// One key's press and release, from the stream of HID values.
///
/// A keyboard's several interfaces can each report the same usage, and a
/// value can repeat, so only a real change of state counts.
#[derive(Default)]
struct KeyEdges {
    f21_held: bool,
}

impl KeyEdges {
    /// The keycode and press state `(page, usage, value)` changes, if any.
    /// `secure` is asked only for a press: one made under Secure Event Input
    /// is dropped, so its release is never delivered either.
    fn observe(
        &mut self,
        page: u32,
        usage: u32,
        value: isize,
        secure: impl FnOnce() -> bool,
    ) -> Option<(u16, bool)> {
        if page != KEYBOARD_PAGE || usage != u32::from(FunctionKey::F21.hid_usage()) {
            return None;
        }
        let pressed = value != 0;
        if pressed == self.f21_held || (pressed && secure()) {
            return None;
        }
        self.f21_held = pressed;
        Some((FunctionKey::F21.keycode(), pressed))
    }

    /// The release a removed keyboard will never send, if a key is held.
    fn device_removed(&mut self) -> Option<(u16, bool)> {
        std::mem::take(&mut self.f21_held).then_some((FunctionKey::F21.keycode(), false))
    }
}

/// What the HID callback reads, owned by the listener thread.
struct Listener {
    edges: std::cell::RefCell<KeyEdges>,
    cb: Callback,
}

/// The modifiers held right now: a HID value carries none.
fn current_modifiers() -> KeyModifiers {
    let flags = CGEventSource::flags_state(CGEventSourceStateID::CombinedSessionState);
    modifiers_from_flags(CGEventFlags::from_bits_truncate(flags.0))
}

/// Handles one HID value on the listener thread.
unsafe extern "C-unwind" fn on_value(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    value: NonNull<IOHIDValue>,
) {
    // SAFETY: `context` is the `Listener` on `listen`'s stack, which outlives
    // the manager's run-loop scheduling, and this runs on that same thread.
    let listener = unsafe { &*context.cast::<Listener>() };
    // SAFETY: IOKit passes a value that is live for this call.
    let value = unsafe { value.as_ref() };
    let element = value.element();
    let edge = listener.edges.borrow_mut().observe(
        element.usage_page(),
        element.usage(),
        value.integer_value(),
        super::secure_input_enabled,
    );
    if let Some(edge) = edge {
        listener.deliver(edge);
    }
}

/// Releases a key held on a keyboard that just went away.
unsafe extern "C-unwind" fn on_device_removed(
    context: *mut c_void,
    _result: IOReturn,
    _sender: *mut c_void,
    _device: NonNull<IOHIDDevice>,
) {
    // SAFETY: as in `on_value`.
    let listener = unsafe { &*context.cast::<Listener>() };
    let edge = listener.edges.borrow_mut().device_removed();
    if let Some(edge) = edge {
        listener.deliver(edge);
    }
}

impl Listener {
    /// Hands one key edge to the hook callback, which must not unwind into IOKit.
    fn deliver(&self, (keycode, pressed): (u16, bool)) {
        let event = HookEvent::Key(KeyEvent {
            keycode,
            pressed,
            modifiers: current_modifiers(),
        });
        if catch_unwind(AssertUnwindSafe(|| (self.cb)(event))).is_err() {
            error!("hook callback panicked on a HID key event");
        }
    }
}

/// The match for Logitech keyboards.
fn keyboard_matching() -> CFRetained<CFDictionary<CFString, CFNumber>> {
    let vendor = CFString::from_static_str("VendorID");
    let page = CFString::from_static_str("DeviceUsagePage");
    let usage = CFString::from_static_str("DeviceUsage");
    let vendor_id = CFNumber::new_i32(LOGITECH_VENDOR_ID);
    let usage_page = CFNumber::new_i32(GENERIC_DESKTOP_PAGE);
    let keyboard = CFNumber::new_i32(KEYBOARD_USAGE);
    CFDictionary::from_slices(
        &[&*vendor, &*page, &*usage],
        &[&*vendor_id, &*usage_page, &*keyboard],
    )
}

/// The listener thread: schedules the manager and services it until `stop`.
fn listen(cb: Callback, stop: &AtomicBool) {
    let Some(run_loop) = CFRunLoop::current() else {
        warn!("no run loop for the HID key listener");
        return;
    };
    // SAFETY: CoreFoundation initialises this constant at load and never
    // writes it again.
    let Some(mode) = (unsafe { kCFRunLoopDefaultMode }) else {
        warn!("no default run-loop mode for the HID key listener");
        return;
    };
    let listener = Listener {
        edges: std::cell::RefCell::default(),
        cb,
    };
    let manager = IOHIDManager::new(None, kIOHIDOptionsTypeNone);
    let matching = keyboard_matching();
    // SAFETY: the dictionary holds only CFString keys and CFNumber values, as
    // the matching API requires. `listener` outlives the scheduling: this
    // function unschedules before it returns.
    unsafe {
        manager.set_device_matching(Some(matching.as_opaque()));
        manager
            .register_input_value_callback(Some(on_value), (&raw const listener).cast_mut().cast());
        manager.register_device_removal_callback(
            Some(on_device_removed),
            (&raw const listener).cast_mut().cast(),
        );
        manager.schedule_with_run_loop(&run_loop, mode);
    }
    let opened = manager.open(kIOHIDOptionsTypeNone);
    if opened == kIOReturnSuccess {
        while !stop.load(Ordering::Acquire) {
            let slice: CFTimeInterval = RUN_LOOP_SLICE.as_secs_f64();
            CFRunLoop::run_in_mode(Some(mode), slice, false);
        }
        manager.close(kIOHIDOptionsTypeNone);
    } else {
        warn!(opened, "could not open the HID key listener");
    }
    // SAFETY: same run loop and mode as the schedule above.
    unsafe { manager.unschedule_from_run_loop(&run_loop, mode) };
}

/// The running listener.
pub(super) struct HidKeyListener {
    thread: thread::JoinHandle<()>,
    stop: Arc<AtomicBool>,
}

impl HidKeyListener {
    /// Starts listening, or returns `None` when it can't: the tap does not
    /// depend on this.
    pub(super) fn spawn(cb: Callback) -> Option<Self> {
        if !matches!(
            IOHIDCheckAccess(IOHIDRequestType::ListenEvent),
            IOHIDAccessType::Granted
        ) {
            warn!("Input Monitoring not granted: keys without a macOS keycode stay unbound");
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let thread_stop = Arc::clone(&stop);
        match thread::Builder::new()
            .name("openlogi-hid-keys".into())
            .spawn(move || listen(cb, &thread_stop))
        {
            Ok(thread) => Some(Self { thread, stop }),
            Err(error) => {
                warn!(%error, "could not start the HID key listener");
                None
            }
        }
    }

    /// Stops listening and waits for the thread to finish.
    pub(super) fn stop(self) {
        self.stop.store(true, Ordering::Release);
        if let Err(panic) = self.thread.join() {
            error!(?panic, "HID key listener panicked on shutdown");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const F21: u16 = FunctionKey::F21.keycode();
    const F21_USAGE: u32 = FunctionKey::F21.hid_usage() as u32;

    /// A value read while Secure Event Input is off.
    fn observe(edges: &mut KeyEdges, page: u32, usage: u32, value: isize) -> Option<(u16, bool)> {
        edges.observe(page, usage, value, || false)
    }

    #[test]
    fn a_press_and_release_give_one_edge_each() {
        let mut edges = KeyEdges::default();
        assert_eq!(
            observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 1),
            Some((F21, true))
        );
        assert_eq!(
            observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 0),
            Some((F21, false))
        );
    }

    #[test]
    fn a_repeated_value_is_not_a_second_press() {
        let mut edges = KeyEdges::default();
        observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 1);
        assert_eq!(observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 1), None);
        observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 0);
        assert_eq!(observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 0), None);
    }

    #[test]
    fn removing_a_keyboard_releases_a_held_key_once() {
        let mut edges = KeyEdges::default();
        observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 1);
        assert_eq!(edges.device_removed(), Some((F21, false)));
        assert_eq!(edges.device_removed(), None);
        // The next press after a reconnect is a real press.
        assert_eq!(
            observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 1),
            Some((F21, true))
        );
    }

    #[test]
    fn removing_a_keyboard_with_nothing_held_does_nothing() {
        assert_eq!(KeyEdges::default().device_removed(), None);
    }

    #[test]
    fn a_release_with_no_press_is_ignored() {
        let mut edges = KeyEdges::default();
        assert_eq!(observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 0), None);
    }

    #[test]
    fn other_keys_and_pages_are_ignored() {
        let mut edges = KeyEdges::default();
        // F20, which the tap already reports.
        let f20 = u32::from(FunctionKey::F20.hid_usage());
        assert_eq!(observe(&mut edges, KEYBOARD_PAGE, f20, 1), None);
        // The same usage number on the consumer page.
        assert_eq!(observe(&mut edges, 0x0C, F21_USAGE, 1), None);
    }

    #[test]
    fn a_press_under_secure_input_is_dropped_with_its_release() {
        let mut edges = KeyEdges::default();
        assert_eq!(edges.observe(KEYBOARD_PAGE, F21_USAGE, 1, || true), None);
        // Secure input ended while the key was down: no orphan release.
        assert_eq!(observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 0), None);
        assert_eq!(edges.device_removed(), None);
    }

    #[test]
    fn a_key_pressed_before_secure_input_still_releases() {
        let mut edges = KeyEdges::default();
        observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 1);
        assert_eq!(
            edges.observe(KEYBOARD_PAGE, F21_USAGE, 0, || true),
            Some((F21, false))
        );
    }

    #[test]
    fn secure_input_is_read_only_for_a_press() {
        let mut edges = KeyEdges::default();
        let unread = || -> bool { panic!("read for a value that is not a press") };
        // Other keys, which reach this callback on every keystroke.
        let f20 = u32::from(FunctionKey::F20.hid_usage());
        edges.observe(KEYBOARD_PAGE, f20, 1, unread);
        edges.observe(KEYBOARD_PAGE, F21_USAGE, 0, unread);
        observe(&mut edges, KEYBOARD_PAGE, F21_USAGE, 1);
        edges.observe(KEYBOARD_PAGE, F21_USAGE, 1, unread);
        edges.observe(KEYBOARD_PAGE, F21_USAGE, 0, unread);
    }
}
