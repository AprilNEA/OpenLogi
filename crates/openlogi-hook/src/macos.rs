//! macOS `CGEventTap` implementation of the OS-level mouse hook.
#![expect(
    unsafe_code,
    reason = "the event tap uses Core Graphics / Core Foundation C APIs, and workspace observation uses typed Objective-C notification APIs"
)]

mod foreground;
mod grant;
pub(crate) mod pointer;
pub(crate) mod probe;
mod secure_input;
mod sender;
mod senderless_button;
mod translate;
mod watchdog;

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use core_foundation::runloop::{
    CFRunLoop, CFRunLoopRunResult, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement,
    CGEventTapProxy, CGEventType, CallbackResult,
};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
use objc2_app_kit::NSWorkspace;
use objc2_application_services::{AXIsProcessTrusted, AXIsProcessTrustedWithOptions};
use tracing::{debug, error, warn};

use crate::{
    CursorPosition, Delivery, EventDisposition, EventTapInfo, ForegroundApp, HookBackend,
    HookError, HookEvent, MouseEvent, TapLocation,
};
pub use foreground::ForegroundApplicationObserver;
use foreground::observe_frontmost_application;
pub(crate) use foreground::{frontmost_safari_pid, watch_frontmost_application_activations};
use grant::{ProbeCue, can_filter_events};
pub(crate) use secure_input::{secure_input_app, secure_input_enabled};
use senderless_button::SenderlessButtonResolver;
use translate::{VERTICAL, translate, translate_key};
use watchdog::{
    CALLBACK_POLL_INTERVAL, CallbackActivity, CallbackWatchdog, LIFECYCLE_POLL_INTERVAL,
    LifecycleDecision, LifecycleExitReason, LifecycleObservation, LifecycleWatchdog, PowerEpoch,
    RearmBudget, TapPhase, Transition, WatchdogSignals,
};

/// Everything `Hook` needs to control the background thread.
pub(crate) struct HookInner {
    thread: thread::JoinHandle<()>,
    lifecycle_watchdog: thread::JoinHandle<()>,
    run_loop: CFRunLoop,
    /// Lifecycle signals re-checked at the top of every run-loop slice.
    /// `run_loop.stop()` only interrupts the loop while it is *inside* a
    /// `run_in_mode` slice; a stop landing in the gap between slices is
    /// dropped, so the stop latch — not the CF stop alone — is the reliable
    /// shutdown signal. The independent lifecycle watchdog keeps observing
    /// that latch until the tap thread proves the tap is gone.
    signals: Arc<WatchdogSignals>,
}

// SAFETY: CFRunLoop is a Core Foundation ref-counted object. The CF
// documentation states that CFRunLoop objects can be passed between
// threads; only CFRunLoopRun must be called on the owning thread.
unsafe impl Send for HookInner {}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    // `core-graphics` exposes only the enable-true operation, and does not
    // expose the state read used to budget re-arms.
    fn CGEventTapEnable(tap: core_foundation::mach_port::CFMachPortRef, enable: bool);
    fn CGEventTapIsEnabled(tap: core_foundation::mach_port::CFMachPortRef) -> bool;
}

const FREEZE_HAZARD_EXIT_CODE: i32 = 78;

/// Event types the HID tap observes. Pointer *Dragged variants are required
/// because a held button makes the OS emit those instead of `MouseMoved`.
/// The macOS backend: a `CGEventTap` serviced by a private run-loop thread.
pub(crate) struct Backend;

impl HookBackend for Backend {
    type Running = HookInner;

    /// Create the event tap and run loop on a dedicated thread.
    fn start(
        cb: impl Fn(HookEvent) -> EventDisposition + Send + Sync + 'static,
    ) -> Result<HookInner, HookError> {
        if !Self::has_accessibility() {
            return Err(HookError::AccessibilityDenied);
        }

        // Seed the press-time snapshot before the tap can receive input. Later
        // NSWorkspace activation notifications refresh it off the tap thread.
        let _ = Self::frontmost_app();

        // Wrap in Arc so the closure handed to CGEventTap::new captures it by
        // clone rather than by move — avoids a second Box allocation.
        let cb: Arc<dyn Fn(HookEvent) -> EventDisposition + Send + Sync> = Arc::new(cb);

        let signals = Arc::new(WatchdogSignals::default());
        let lifecycle_watchdog = spawn_lifecycle_watchdog(Arc::clone(&signals))?;
        let (rl_tx, rl_rx) = mpsc::channel::<CFRunLoop>();

        let thread = {
            let thread_signals = Arc::clone(&signals);
            match thread::Builder::new()
                .name("openlogi-hook".into())
                .spawn(move || thread_main(cb, rl_tx, thread_signals))
            {
                Ok(thread) => thread,
                Err(error) => {
                    signals.publish(Transition::SpawnFailed);
                    lifecycle_watchdog.thread().unpark();
                    let _ = lifecycle_watchdog.join();
                    return Err(HookError::MacOsTap(error.to_string()));
                }
            }
        };

        // Block until the background thread confirms the run loop is live, or
        // reports failure by dropping its sender.
        let Ok(run_loop) = rl_rx.recv() else {
            let error = HookError::MacOsTap(
                "background thread exited before the run loop started; \
                 CGEventTapCreate likely returned null"
                    .into(),
            );
            if let Err(panic) = thread.join() {
                error!(?panic, "hook thread panicked during startup");
            }
            lifecycle_watchdog.thread().unpark();
            if let Err(panic) = lifecycle_watchdog.join() {
                error!(?panic, "hook lifecycle watchdog panicked during startup");
            }
            return Err(error);
        };

        Ok(HookInner {
            thread,
            lifecycle_watchdog,
            run_loop,
            signals,
        })
    }

    /// Signal the run loop to stop and join the background thread.
    fn stop(inner: HookInner) {
        // Latch stop before waking either thread. The lifecycle watchdog stays
        // armed across the blocking join and accepts only `ThreadExited` as proof
        // that explicit shutdown completed.
        inner.signals.request_stop();
        inner.lifecycle_watchdog.thread().unpark();
        inner.run_loop.stop();
        if let Err(e) = inner.thread.join() {
            error!("hook thread panicked on shutdown: {e:?}");
        }
        inner.lifecycle_watchdog.thread().unpark();
        if let Err(e) = inner.lifecycle_watchdog.join() {
            error!("hook lifecycle watchdog panicked on shutdown: {e:?}");
        }
    }

    /// Check whether this process can still install the hook's event tap.
    ///
    /// `AXIsProcessTrusted()` alone is not that answer: it keeps returning `true`
    /// after the user *deletes* the app's row from System Settings → Privacy &
    /// Security → Accessibility, so a hook that believes it would never learn it
    /// had been revoked, would keep re-arming a tap macOS no longer lets it
    /// service, and would wedge clicks machine-wide until reboot (#674). Only
    /// creating a filtering tap tracks the live grant, so both are consulted: the
    /// trust read short-circuits the probe for a process that was never granted.
    /// While the tap is live, [`ProbeCue`] decides when this runs at all.
    fn has_accessibility() -> bool {
        // SAFETY: takes no arguments and only reads the current trust state — the
        // non-prompting counterpart of `AXIsProcessTrustedWithOptions`.
        let trusted = unsafe { AXIsProcessTrusted() };
        trusted && can_filter_events()
    }

    /// Raise the Accessibility prompt + register the process. See
    /// [`super::Hook::prompt_accessibility`].
    ///
    /// The `kAXTrustedCheckOptionPrompt = true` option is what makes macOS surface
    /// the dialog and list the process in System Settings; without it this is just
    /// [`Self::has_accessibility`].
    fn prompt_accessibility() {
        use objc2_application_services::kAXTrustedCheckOptionPrompt;
        use objc2_core_foundation::{CFDictionary, kCFBooleanTrue};

        // SAFETY: both are framework-provided constants, live for the process
        // lifetime; reading them copies a `&'static` reference.
        let (key, value) = unsafe { (kAXTrustedCheckOptionPrompt, kCFBooleanTrue) };
        let Some(value) = value else { return };
        let options = CFDictionary::from_slices(&[key], &[value]);
        // SAFETY: the dictionary holds exactly the documented key/value types
        // (`kAXTrustedCheckOptionPrompt` → `CFBoolean`). The returned trust state is
        // observed separately via the watcher, so it is deliberately dropped here.
        let _trusted = unsafe { AXIsProcessTrustedWithOptions(Some(options.as_opaque())) };
    }

    /// See [`super::Hook::list_event_taps`].
    fn list_event_taps() -> Vec<EventTapInfo> {
        let mut count: u32 = 0;
        // SAFETY: a null `tap_list` with `max == 0` is the documented count-probe
        // form; it only writes `count`.
        let err = unsafe { CGGetEventTapList(0, std::ptr::null_mut(), &raw mut count) };
        if err != 0 || count == 0 {
            return Vec::new();
        }

        // SAFETY: `CGEventTapInformation` is a plain `repr(C)` POD; an all-zero bit
        // pattern is a valid instance (`enabled = false`, all numeric fields 0).
        // `CGGetEventTapList` overwrites each slot it fills.
        let mut taps: Vec<CGEventTapInformation> =
            vec![unsafe { std::mem::zeroed() }; count as usize];
        // SAFETY: `taps` holds exactly `count` initialised, correctly aligned slots
        // and stays alive for the call, and that same `count` is the maximum passed
        // in, so the C side cannot write past the allocation; the out-parameter
        // points at a live local it may only overwrite.
        let err = unsafe { CGGetEventTapList(count, taps.as_mut_ptr(), &raw mut count) };
        if err != 0 {
            return Vec::new();
        }
        // The second call may report fewer taps than the probe; never read past it.
        taps.truncate(count as usize);

        taps.into_iter()
            .map(|t| EventTapInfo {
                tap_id: t.event_tap_id,
                location: match t.tap_point {
                    0 => TapLocation::Hid,
                    1 => TapLocation::Session,
                    2 => TapLocation::AnnotatedSession,
                    other => TapLocation::Other(other),
                },
                // kCGEventTapOptionDefault == 0 (active); kCGEventTapOptionListenOnly == 1.
                active: t.options == 0,
                enabled: t.enabled,
                owner_pid: t.tapping_process,
                owner_name: process_name(t.tapping_process),
                target_pid: (t.process_being_tapped != 0).then_some(t.process_being_tapped),
            })
            .collect()
    }

    /// Read the frontmost application via `NSWorkspace`. Use its bundle
    /// identifier for profile matching, or its executable path when no bundle
    /// identifier is available. Use its localized name for the UI. Return `None`
    /// when no app is frontmost or neither identifier is available.
    ///
    /// `NSWorkspace` is `AnyThread`, so this is sound on the watcher thread. The
    /// reads return owned `Retained` values (no leak by construction), but the
    /// framework still autoreleases internal temporaries and `to_str` borrows its
    /// UTF-8 view from the pool — so an explicit `autoreleasepool` is required off
    /// the main thread, where no run loop drains one. (Without it the old raw path
    /// leaked the workspace/app/bundle-id objects: hundreds of MB across a workday.)
    fn frontmost_app() -> Option<ForegroundApp> {
        use objc2::rc::autoreleasepool;

        autoreleasepool(|pool| {
            let app = NSWorkspace::sharedWorkspace().frontmostApplication();
            observe_frontmost_application(app.as_deref(), pool)
        })
    }

    /// Read the global cursor position from a HID-state event source, which
    /// needs no tap and no permission.
    fn cursor_position() -> Option<CursorPosition> {
        let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()?;
        let point = CGEvent::new(source).ok()?.location();
        Some(CursorPosition {
            x: point.x,
            y: point.y,
        })
    }
}

fn hooked_event_types() -> Vec<CGEventType> {
    vec![
        CGEventType::LeftMouseDown,
        CGEventType::LeftMouseUp,
        CGEventType::RightMouseDown,
        CGEventType::RightMouseUp,
        CGEventType::OtherMouseDown,
        CGEventType::OtherMouseUp,
        CGEventType::ScrollWheel,
        CGEventType::MouseMoved,
        CGEventType::LeftMouseDragged,
        CGEventType::RightMouseDragged,
        CGEventType::OtherMouseDragged,
        // Function-key remapper: F1–F12/Esc arrive as KeyDown/KeyUp.
        CGEventType::KeyDown,
        CGEventType::KeyUp,
        CGEventType::FlagsChanged,
    ]
}

/// Whether this event is a mouse-wheel scroll software inversion applies to.
///
/// Trackpad scrolling is excluded by contract — the setting reverses one
/// mouse, not the system direction — and so is any source the hook would not
/// remap buttons for, so a second vendor's mouse is left alone.
fn wheel_scroll_to_invert(event: &HookEvent) -> bool {
    matches!(
        event,
        HookEvent::Mouse(MouseEvent::Scroll {
            delta,
            from_trackpad: false,
            device,
            ..
        }) if delta.y() != 0.0
            && crate::source_is_remappable(device.as_ref())
            // A wheel the zoom gesture takes zooms the screen; reversing it
            // here would reverse the zoom too, which Options+ never does.
            && !openlogi_inject::zoom_gesture_engaged()
    )
}

/// Negate the vertical scroll fields of `event`, in place.
///
/// Every field the reader might have used is negated, so the
/// value that reaches the desktop is the device's own magnitude with its sign
/// flipped. Re-synthesising the event from the normalised `delta_y` instead
/// would have to choose a unit, and a hi-res wheel reports pixels in one field
/// while a detented one reports lines in another — writing back the same
/// fields sidesteps the choice entirely.
///
/// Order matters: writing the line field makes CoreGraphics recompute the
/// fixed-point and point fields from it, so writing it last clobbered the
/// negated point delta and shrank an inverted scroll by a fifth (a three-line
/// notch's 30 px came out as 24). Every field is read before any is written,
/// the line field goes first, and the finer two follow it — even a zero one,
/// which the line write may have filled in.
fn invert_scroll_event(event: &CGEvent) {
    let lines = event.get_integer_value_field(VERTICAL.line);
    let finer =
        [VERTICAL.fixed, VERTICAL.point].map(|field| (field, event.get_double_value_field(field)));
    if lines != 0 {
        event.set_integer_value_field(VERTICAL.line, -lines);
    }
    for (field, value) in finer {
        if lines != 0 || value != 0.0 {
            event.set_double_value_field(field, -value);
        }
    }
}

/// Event shape [`CursorPin`] needs to keep the OS pointer anchored during
/// suppressed motion without reading `CGEvent::location` for non-pointer events.
#[derive(Clone, Copy, Debug)]
enum CursorPinInput {
    Moved(CursorPosition),
    ButtonDown(CursorPosition),
    ButtonUp(CursorPosition),
    CaptureInterrupted,
    WarpFailed,
    Other,
}
impl CursorPinInput {
    fn from_event(hook_event: &HookEvent, event: &CGEvent) -> Self {
        match hook_event {
            HookEvent::Mouse(MouseEvent::Moved { .. }) => Self::Moved(event_location(event)),
            HookEvent::Mouse(MouseEvent::Button { pressed: true, .. }) => {
                Self::ButtonDown(event_location(event))
            }
            HookEvent::Mouse(MouseEvent::Button { pressed: false, .. }) => {
                Self::ButtonUp(event_location(event))
            }
            HookEvent::Mouse(MouseEvent::CaptureInterrupted) => Self::CaptureInterrupted,
            HookEvent::Mouse(MouseEvent::Scroll { .. }) | HookEvent::Key(_) => Self::Other,
        }
    }
}

fn event_location(event: &CGEvent) -> CursorPosition {
    let point = event.location();
    CursorPosition {
        x: point.x,
        y: point.y,
    }
}

/// Pins WindowServer's internal HID cursor position while the callback
/// suppresses pointer movement (such as middle-button pan with
/// `pan_move_pointer = false`).
///
/// Returning `NULL` for `MouseMoved` / `*MouseDragged` at `kCGHIDEventTap`
/// hides the event from applications, but WindowServer still advances its own
/// internal cursor coordinates on each suppressed hardware delta. Without
/// warping back to the anchor, releasing the hold makes the pointer jump to
/// that drifted hardware position and long drags clamp against screen edges.
///
/// Kept pure so [`run_tap_callback`] and [`dispatch`] stay unit-testable
/// without warping the live OS cursor; [`thread_main`] performs the warp.
/// Phase of [`CursorPin`]: `Unknown` before any pointer location is observed
/// (or after a warp failure), `Tracking` during normal motion, and `Pinned`
/// while suppressed motion keeps the cursor anchored at `anchor`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum CursorPin {
    #[default]
    Unknown,
    Tracking {
        position: CursorPosition,
    },
    Pinned {
        anchor: CursorPosition,
    },
}

impl CursorPin {
    fn clear(&mut self) {
        let _ = self.transition(
            CursorPinInput::CaptureInterrupted,
            EventDisposition::PassThrough,
        );
    }

    fn on_warp_failed(&mut self) {
        let _ = self.transition(CursorPinInput::WarpFailed, EventDisposition::PassThrough);
    }

    fn on_event(
        &mut self,
        input: CursorPinInput,
        disposition: EventDisposition,
    ) -> Option<CursorPosition> {
        self.transition(input, disposition)
    }

    fn transition(
        &mut self,
        input: CursorPinInput,
        disposition: EventDisposition,
    ) -> Option<CursorPosition> {
        let (next, warp_to) = match (*self, input) {
            (state, CursorPinInput::Moved(loc)) => match disposition {
                EventDisposition::Suppress => {
                    let anchor = match state {
                        Self::Unknown => loc,
                        Self::Tracking { position } => position,
                        Self::Pinned { anchor } => anchor,
                    };
                    (Self::Pinned { anchor }, Some(anchor))
                }
                EventDisposition::PassThrough => (Self::Tracking { position: loc }, None),
            },
            (Self::Pinned { anchor }, CursorPinInput::ButtonUp(_))
                if disposition == EventDisposition::Suppress =>
            {
                (Self::Tracking { position: anchor }, Some(anchor))
            }
            (
                Self::Unknown | Self::Tracking { .. },
                CursorPinInput::ButtonDown(loc) | CursorPinInput::ButtonUp(loc),
            ) => (Self::Tracking { position: loc }, None),
            // An unrelated button press or passthrough release mid-pan leaves
            // the pinned anchor intact.
            (
                Self::Pinned { anchor },
                CursorPinInput::ButtonDown(_) | CursorPinInput::ButtonUp(_),
            ) => (Self::Pinned { anchor }, None),
            (Self::Pinned { anchor }, CursorPinInput::CaptureInterrupted) => {
                (Self::Tracking { position: anchor }, None)
            }
            (_, CursorPinInput::WarpFailed) => (Self::Unknown, None),
            (state, CursorPinInput::CaptureInterrupted | CursorPinInput::Other) => (state, None),
        };
        *self = next;
        warp_to
    }
}

/// Apply a requested cursor warp, clearing the pin anchor on failure so later
/// events stop claiming the cursor is still anchored or warping to a stale
/// coordinate. Normal passthrough motion recovers into `Tracking`.
fn apply_cursor_warp(
    pin: &mut CursorPin,
    warp_to: Option<CursorPosition>,
    warp: impl FnOnce(f64, f64) -> Result<(), crate::WarpError>,
) -> Result<(), crate::WarpError> {
    let Some(pos) = warp_to else {
        return Ok(());
    };
    if let Err(error) = warp(pos.x, pos.y) {
        pin.on_warp_failed();
        return Err(error);
    }
    Ok(())
}

/// Tap verdict plus any cursor warp [`CursorPin`] requested to keep
/// WindowServer's internal cursor anchored during suppressed motion.
struct TapOutcome {
    result: CallbackResult,
    warp_to: Option<CursorPosition>,
}

impl TapOutcome {
    const KEEP: Self = Self {
        result: CallbackResult::Keep,
        warp_to: None,
    };
}

/// Invoke the user callback under `catch_unwind`, always failing open.
fn run_tap_callback(
    cb: &dyn Fn(HookEvent) -> EventDisposition,
    etype: CGEventType,
    event: &CGEvent,
    resolver: &mut SenderlessButtonResolver,
    pin: &mut CursorPin,
) -> TapOutcome {
    let result = catch_unwind(AssertUnwindSafe(|| {
        // Mouse first, then keyboard; a given event type is one or the other.
        let hook_event = if let Some(mouse_event) = translate(etype, event, resolver) {
            HookEvent::Mouse(mouse_event)
        } else if let Some(key_event) = translate_key(etype, event) {
            HookEvent::Key(key_event)
        } else {
            return TapOutcome::KEEP;
        };
        // Decided before the callback consumes the event: a Logitech wheel
        // scroll (never a trackpad) is the only thing software inversion may
        // touch.
        let invert = crate::scroll_inversion() && wheel_scroll_to_invert(&hook_event);
        dispatch(cb, hook_event, invert, event, pin)
    }));
    if let Ok(outcome) = result {
        outcome
    } else {
        pin.clear();
        error!(
            "OS mouse-hook callback panicked — passing event through to \
             avoid wedging system input"
        );
        TapOutcome::KEEP
    }
}

/// Deliver `hook_event` to the callback and carry its verdict out on the
/// native `event`, reversing the event's vertical scroll first when software
/// inversion applies and the event is passed through (#1737).
///
/// Split out of [`run_tap_callback`] because `invert` hinges on the event's
/// source attribution, which only a real Logitech device produces; taking it
/// as an argument lets a synthetic event exercise the inversion path.
fn dispatch(
    cb: &dyn Fn(HookEvent) -> EventDisposition,
    hook_event: HookEvent,
    invert: bool,
    event: &CGEvent,
    pin: &mut CursorPin,
) -> TapOutcome {
    let pin_input = CursorPinInput::from_event(&hook_event, event);
    let delivery = Delivery::run(hook_event, invert, cb);
    if delivery.invert_native {
        invert_scroll_event(event);
    }
    let warp_to = pin.on_event(pin_input, delivery.disposition);
    let result = match delivery.disposition {
        EventDisposition::PassThrough => CallbackResult::Keep,
        EventDisposition::Suppress => CallbackResult::Drop,
    };
    TapOutcome { result, warp_to }
}

/// Sibling watchdog: if the callback is still entered past the budget, abort
/// the agent so macOS tears the tap down and system input recovers.
fn spawn_callback_watchdog(
    signals: Arc<WatchdogSignals>,
    callback_activity: Arc<CallbackActivity>,
) -> std::io::Result<()> {
    thread::Builder::new()
        .name("openlogi-hook-watchdog".into())
        .spawn(move || {
            let mut watchdog =
                CallbackWatchdog::watching_since(signals.now_millis(), power_epoch());
            loop {
                let phase = signals.phase();
                if matches!(phase, TapPhase::TapStopped | TapPhase::ThreadExited) {
                    return;
                }
                thread::sleep(CALLBACK_POLL_INTERVAL);
                let entered = callback_activity.entered_at_ms();
                let Some(stuck) = watchdog.evaluate(signals.now_millis(), entered, power_epoch)
                else {
                    continue;
                };
                // Re-sample: a fresh high-frequency event may have rewritten
                // the complete activity state during the budget check.
                if callback_activity.entered_at_ms() != entered {
                    continue;
                }
                if signals.phase() != TapPhase::Armed {
                    continue;
                }
                error!(
                    stalled_ms = duration_millis(stuck.stalled),
                    watched_ms = duration_millis(stuck.watched),
                    "OS mouse-hook callback stuck past budget — exiting agent to \
                     restore system input (HID CGEventTap freeze hazard)"
                );
                // A live callback owns the tap thread, so no in-process
                // teardown can make progress. Process death releases its Mach
                // port and removes the tap from the system event chain.
                #[expect(
                    clippy::exit,
                    reason = "this watchdog thread has no caller to return to and the stuck callback owns the active HID tap, which serialises every pointer event machine-wide; only process death makes macOS tear the tap down"
                )]
                std::process::exit(FREEZE_HAZARD_EXIT_CODE);
            }
        })
        .map(|_| ())
}

/// The kernel's last sleep and wake instants, for [`PowerEpoch`]. A failed
/// read yields the zero epoch, which never differs from itself, so the
/// watchdog then charges every gap in full — the behaviour before #952.
fn power_epoch() -> PowerEpoch {
    PowerEpoch {
        slept_us: kernel_instant_us(c"kern.sleeptime"),
        woke_us: kernel_instant_us(c"kern.waketime"),
    }
}

/// One `timeval` sysctl as microseconds since the epoch; zero when unreadable.
fn kernel_instant_us(name: &std::ffi::CStr) -> i64 {
    let mut value = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let mut len = std::mem::size_of::<libc::timeval>();
    // SAFETY: `name` is NUL-terminated; `value` and `len` describe a live,
    // correctly sized buffer the kernel fills up to `len` before storing the
    // byte count back into `len`. Nothing is written (null new value, 0).
    let rc = unsafe {
        libc::sysctlbyname(
            name.as_ptr(),
            (&raw mut value).cast(),
            &raw mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || len != std::mem::size_of::<libc::timeval>() {
        return 0;
    }
    value
        .tv_sec
        .saturating_mul(1_000_000)
        .saturating_add(i64::from(value.tv_usec))
}

/// What the lifecycle watchdog reads about the tap thread. Phase is read
/// before progress: the tap thread marks progress before it publishes a
/// phase, so a phase this read sees comes with a mark at least that fresh.
fn observe(signals: &WatchdogSignals) -> LifecycleObservation {
    LifecycleObservation {
        phase: signals.phase(),
        stop_requested: signals.stop_requested(),
        tap_progress_at: signals.tap_progress_at(),
        power: power_epoch(),
    }
}

/// Independent lifecycle watchdog for paths that never enter the Rust tap
/// callback (for example, TCC revocation wedging `CFRunLoopRunInMode` or the
/// Accessibility query itself).
///
/// This thread is started before the tap thread, uses only atomics and a
/// monotonic clock, and remains armed after a stop request. It deliberately
/// does not call `has_accessibility()`: that query can itself stop returning
/// after TCC revocation. It disarms only after the tap thread reports that the
/// tap was synchronously disabled and destroyed, or (for explicit shutdown)
/// after that thread has exited.
fn spawn_lifecycle_watchdog(
    signals: Arc<WatchdogSignals>,
) -> Result<thread::JoinHandle<()>, HookError> {
    thread::Builder::new()
        .name("openlogi-hook-lifecycle-watchdog".into())
        .spawn(move || {
            let mut watchdog = LifecycleWatchdog::default();
            loop {
                let observation = observe(&signals);
                match watchdog.evaluate(signals.now(), observation) {
                    LifecycleDecision::Continue => {
                        thread::park_timeout(LIFECYCLE_POLL_INTERVAL);
                    }
                    LifecycleDecision::Complete => return,
                    LifecycleDecision::Exit {
                        reason,
                        watched,
                        stalled,
                    } => {
                        // The tap thread runs on while this one decides: it may
                        // have completed, or come back from a late slice and
                        // marked progress (#2210). Exit only for the stall the
                        // decision was made on.
                        let fresh = observe(&signals);
                        if !watchdog.still_stalled(fresh) {
                            continue;
                        }
                        let phase = fresh.phase;
                        let reason = match reason {
                            LifecycleExitReason::TapThreadStalled if phase == TapPhase::Arming => {
                                "HID tap creation or activation stopped making progress"
                            }
                            LifecycleExitReason::TapThreadStalled if phase == TapPhase::Probing => {
                                "HID tap capability probe stopped making progress"
                            }
                            LifecycleExitReason::TapThreadStalled => {
                                "HID tap thread stopped making progress while tap remained active"
                            }
                            LifecycleExitReason::StopTimedOut => {
                                "hook stop requested but tap thread did not exit"
                            }
                        };
                        // `stalled` is uptime since the stall began; `watched` is
                        // the part this thread was running to see. A wide gap
                        // between them says the process itself was frozen.
                        // `largest_gap` is the longest this thread went between
                        // two looks at the stall: far above the 100 ms poll, it
                        // was not scheduled either, as under heavy CPU load.
                        error!(
                            reason,
                            stalled_ms = duration_millis(stalled),
                            watched_ms = duration_millis(watched),
                            largest_gap_ms = duration_millis(watchdog.largest_gap()),
                            ?phase,
                            "HID CGEventTap lifecycle did not make progress before deadline — \
                             exiting agent to restore system input"
                        );
                        #[expect(
                            clippy::exit,
                            reason = "the tap thread is wedged (TCC revocation can stall it inside CoreGraphics), so no unwinding path can reach it from this watchdog thread; a live HID tap left behind freezes all input until the process dies"
                        )]
                        std::process::exit(FREEZE_HAZARD_EXIT_CODE);
                    }
                }
            }
        })
        .map_err(|error| HookError::MacOsTap(format!("could not spawn tap watchdog: {error}")))
}

/// Service the tap until it has to be released: an explicit stop, a stopped run
/// loop, a revoked permission, or a tap the OS will not keep enabled.
fn service_tap(tap: &CGEventTap<'_>, signals: &WatchdogSignals, probe: &ProbeCue) {
    // Service the tap in short slices instead of an unbounded
    // `run_current()`. Between slices, when the grant watch cues it, we
    // re-check that we may still filter events: an active tap at the HID
    // location that outlives its permission
    // wedges the *entire* system input stream — mouse and keyboard alike —
    // until reboot. If the user revokes access while we're live, tear the tap
    // down right here, on the tap's own thread, so input is restored even
    // when the UI thread is already stuck.
    //
    // `stop()` requests shutdown two ways: it sets the stop latch and calls
    // `run_loop.stop()`. The CF stop returns `Stopped` and breaks promptly
    // while a slice is running, but is a no-op if it lands in the gap
    // between slices (CFRunLoopStop only acts on a running loop). The latch,
    // checked at the top of every slice, is the reliable signal: in
    // that race the thread notices one 500 ms slice later instead of joining
    // forever.
    let mut rearm = RearmBudget::default();
    loop {
        if signals.stop_requested() {
            break;
        }
        signals.mark_tap_progress();
        match CFRunLoop::run_in_mode(
            // SAFETY: framework-provided static CFStringRef, 'static.
            unsafe { kCFRunLoopDefaultMode },
            Duration::from_millis(500),
            false,
        ) {
            CFRunLoopRunResult::Stopped | CFRunLoopRunResult::Finished => break,
            CFRunLoopRunResult::TimedOut | CFRunLoopRunResult::HandledSource => {}
        }
        // Everything below this point is a WindowServer or TCC round trip, not
        // tap servicing. Publish that so the lifecycle watchdog judges it
        // against `TAP_PROBE_BUDGET`: around a sleep transition these calls
        // have been measured at ~1.6 s, and charging them to the 1.5 s stall
        // budget force-exited a perfectly healthy agent (#952). The capability
        // probe itself runs only when the cue says the grant may have changed.
        signals.publish(Transition::EnterProbing);
        if probe.take() && !Backend::has_accessibility() {
            warn!(
                "Accessibility revoked while the event tap was live — \
                 disabling the tap to avoid wedging system input"
            );
            break;
        }
        // Observe both disable signals: the callback catches the documented
        // TapDisabledBy* notification, while the port state catches the
        // sleep/wake edge where CoreGraphics disables the tap without one.
        // Either one consumes the same bounded re-arm budget.
        let was_disabled = signals.take_os_disabled() || !tap_is_enabled(tap);
        if was_disabled && !rearm.allow(signals.now()) {
            error!(
                "the OS keeps disabling the HID tap — releasing it instead of \
                 re-arming a tap nothing is servicing"
            );
            break;
        }
        // Enabling is idempotent while the tap is already live. Only reached
        // while the live capability probe above still succeeds.
        tap.enable();
        signals.publish(Transition::Arm);
    }
}

/// Body of the background hook thread.
#[expect(
    clippy::needless_pass_by_value,
    reason = "rl_tx must be owned: dropping it signals the parent's recv() to return Err on failure paths"
)]
fn thread_main(
    cb: Arc<dyn Fn(HookEvent) -> EventDisposition + Send + Sync>,
    rl_tx: mpsc::Sender<CFRunLoop>,
    signals: Arc<WatchdogSignals>,
) {
    // Declared first so it drops last, after the tap, callback, source, and run
    // loop locals have unwound. The lifecycle watchdog treats this notification
    // as proof that an explicit stop has completed, not merely been requested.
    let _thread_exit = signals.thread_exit_guard();

    // A successful CGEventTapCreate may install the HID tap before returning,
    // so lifecycle monitoring must be armed before entering CoreGraphics.
    signals.publish(Transition::BeginArming);

    let callback_activity = Arc::new(CallbackActivity::default());
    let senderless_button_resolver = RefCell::new(SenderlessButtonResolver::new());
    let cursor_pin = RefCell::new(CursorPin::default());

    let tap_result = {
        let callback_signals = Arc::clone(&signals);
        let callback_activity = Arc::clone(&callback_activity);
        CGEventTap::new(
            CGEventTapLocation::HID,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            hooked_event_types(),
            move |_proxy: CGEventTapProxy, etype: CGEventType, event: &CGEvent| {
                if matches!(
                    etype,
                    CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
                ) {
                    // Consumed by the run-loop slice that decides whether to
                    // re-arm the tap.
                    callback_signals.note_os_disabled();
                }
                if matches!(
                    etype,
                    CGEventType::MouseMoved
                        | CGEventType::LeftMouseDragged
                        | CGEventType::RightMouseDragged
                        | CGEventType::OtherMouseDragged
                        | CGEventType::LeftMouseDown
                        | CGEventType::LeftMouseUp
                        | CGEventType::RightMouseDown
                        | CGEventType::RightMouseUp
                        | CGEventType::OtherMouseDown
                        | CGEventType::OtherMouseUp
                        | CGEventType::ScrollWheel
                ) {
                    crate::pointer::note_activity();
                }
                callback_activity.enter(callback_signals.now_millis());
                let outcome = run_tap_callback(
                    cb.as_ref(),
                    etype,
                    event,
                    &mut senderless_button_resolver.borrow_mut(),
                    &mut cursor_pin.borrow_mut(),
                );
                if let Err(error) = apply_cursor_warp(
                    &mut cursor_pin.borrow_mut(),
                    outcome.warp_to,
                    probe::warp_cursor,
                ) {
                    warn!(?error, "cursor pin warp failed — clearing pin anchor");
                }
                callback_activity.exit();
                outcome.result
            },
        )
    };

    let Ok(tap) = tap_result else {
        error!("CGEventTapCreate returned null — Accessibility may have been revoked");
        // Dropping rl_tx causes rl_rx.recv() on the parent to return Err,
        // which we surface as MacOsTap.
        return;
    };
    signals.mark_tap_progress();

    let Ok(loop_source) = tap.mach_port().create_runloop_source(0) else {
        error!("CFRunLoopSourceCreate failed for event tap");
        return;
    };
    signals.mark_tap_progress();

    let run_loop = CFRunLoop::get_current();

    // SAFETY: kCFRunLoopCommonModes is a static CF string constant that
    // lives for the duration of the process.
    unsafe {
        run_loop.add_source(&loop_source, kCFRunLoopCommonModes);
    }
    signals.mark_tap_progress();
    if let Err(error) =
        spawn_callback_watchdog(Arc::clone(&signals), Arc::clone(&callback_activity))
    {
        error!(%error, "could not spawn callback watchdog — refusing to arm HID tap");
        return;
    }
    signals.mark_tap_progress();
    tap.enable();
    signals.publish(Transition::Arm);

    if rl_tx.send(run_loop.clone()).is_err() {
        debug!("hook parent dropped before run loop was ready; stopping");
        disable_tap(&tap);
        // SAFETY: framework-provided static CFStringRef, 'static.
        run_loop.remove_source(&loop_source, unsafe { kCFRunLoopCommonModes });
        drop(loop_source);
        drop(tap);
        signals.publish(Transition::TapDestroyed);
        return;
    }

    // Armed on the tap thread and dropped with it, so the grant watch's
    // observers go away when the tap does.
    let probe = ProbeCue::arm();
    let motion = crate::pointer::MotionTracking::start();
    service_tap(&tap, &signals, &probe);
    drop(motion);
    // Every exit uses the short teardown budget, including a revoked grant
    // or exhausted re-arm budget that leaves the loop in `Probing`.
    signals.publish(Transition::BeginTeardown);

    // Detach the tap from the event stream synchronously before unwinding,
    // so input recovers immediately rather than whenever CF happens to
    // release the port.
    disable_tap(&tap);
    // SAFETY: framework-provided static CFStringRef, 'static.
    run_loop.remove_source(&loop_source, unsafe { kCFRunLoopCommonModes });
    drop(loop_source);
    drop(tap);
    signals.publish(Transition::TapDestroyed);
}

fn duration_millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Whether CoreGraphics currently considers `tap` enabled. Checked on the tap
/// thread so an unreported OS disable consumes the same budget as a callback.
fn tap_is_enabled(tap: &CGEventTap<'_>) -> bool {
    use core_foundation::base::TCFType as _;

    // SAFETY: the port is owned by `tap` and remains live for this call.
    unsafe { CGEventTapIsEnabled(tap.mach_port().as_concrete_TypeRef()) }
}

/// Disable an active tap synchronously. Dropping `CGEventTap` then invalidates
/// its Mach port on the same thread.
fn disable_tap(tap: &CGEventTap<'_>) {
    use core_foundation::base::TCFType as _;

    // SAFETY: the port is owned by `tap` and remains live for this call;
    // disabling is idempotent.
    unsafe { CGEventTapEnable(tap.mach_port().as_concrete_TypeRef(), false) };
}

/// Mirror of CoreGraphics' `CGEventTapInformation`. `#[repr(C)]` reproduces the
/// header layout (including the padding before `events_of_interest` and
/// `min_usec_latency`) so `CGGetEventTapList` writes into the right offsets.
#[repr(C)]
#[derive(Clone, Copy)]
struct CGEventTapInformation {
    event_tap_id: u32,
    tap_point: u32,
    options: u32,
    events_of_interest: u64,
    tapping_process: i32,
    process_being_tapped: i32,
    enabled: bool,
    min_usec_latency: f32,
    avg_usec_latency: f32,
    max_usec_latency: f32,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    // `core-graphics` doesn't bind the enumeration side (it ships the tap
    // *create/enable* path only), so we declare it ourselves. Passing a null
    // list with count 0 returns the number of taps via `event_tap_count`.
    fn CGGetEventTapList(
        max_number_of_taps: u32,
        tap_list: *mut CGEventTapInformation,
        event_tap_count: *mut u32,
    ) -> i32;
}

#[link(name = "System", kind = "dylib")]
unsafe extern "C" {
    // libproc; resolves a PID to its executable path. Returns the byte length
    // written, or <= 0 on failure (e.g. the process exited, or it's out of the
    // caller's permission scope).
    fn proc_pidpath(pid: i32, buffer: *mut std::ffi::c_void, buffersize: u32) -> i32;
}

/// Best-effort PID → executable file name via libproc.
fn process_name(pid: i32) -> Option<String> {
    // PROC_PIDPATHINFO_MAXSIZE is 4 * MAXPATHLEN (4 * 1024).
    const BUF_LEN: u32 = 4096;
    if pid <= 0 {
        return None;
    }
    let mut buf = vec![0u8; BUF_LEN as usize];
    // SAFETY: `buf` is a live, writable buffer of `BUF_LEN` bytes; the C side
    // writes at most that many and returns the length actually written.
    let len = unsafe { proc_pidpath(pid, buf.as_mut_ptr().cast(), BUF_LEN) };
    if len <= 0 {
        return None;
    }
    // `len > 0` here, so `unsigned_abs` is the value itself; widening to usize
    // is lossless and sidesteps the sign-loss cast lint.
    buf.truncate(len.unsigned_abs() as usize);
    let path = String::from_utf8_lossy(&buf);
    Some(path.rsplit('/').next().unwrap_or(&path).to_string())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use core_graphics::event::{CGMouseButton, ScrollEventUnit};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use core_graphics::geometry::CGPoint;

    use super::*;
    use crate::{ButtonId, ScrollDelta};

    #[test]
    fn tap_callback_suppresses_normally_and_passes_through_panics() {
        let source = CGEventSource::new(CGEventSourceStateID::Private)
            .expect("CGEventSourceCreate must succeed");
        let event = CGEvent::new(source).expect("CGEventCreate must succeed");
        let mut resolver = SenderlessButtonResolver::unavailable();
        let mut pin = CursorPin::default();

        let suppressed = run_tap_callback(
            &|_| EventDisposition::Suppress,
            CGEventType::MouseMoved,
            &event,
            &mut resolver,
            &mut pin,
        );
        assert!(matches!(suppressed.result, CallbackResult::Drop));
        assert!(suppressed.warp_to.is_some());

        let panicked = run_tap_callback(
            &|_| panic!("test callback panic"),
            CGEventType::MouseMoved,
            &event,
            &mut resolver,
            &mut pin,
        );
        assert!(matches!(panicked.result, CallbackResult::Keep));
        assert_eq!(panicked.warp_to, None);
        assert!(!matches!(pin, CursorPin::Pinned { .. }));
    }

    /// A detented wheel notch of `lines`, as a synthetic event.
    fn wheel_notch(lines: i32) -> CGEvent {
        let source = CGEventSource::new(CGEventSourceStateID::Private)
            .expect("CGEventSourceCreate must succeed");
        CGEvent::new_scroll_event(source, ScrollEventUnit::LINE, 1, lines, 0, 0)
            .expect("CGEventCreateScrollWheelEvent must succeed")
    }

    /// Every vertical field [`invert_scroll_event`] negates.
    fn vertical_fields(event: &CGEvent) -> (i64, f64, f64) {
        (
            event.get_integer_value_field(VERTICAL.line),
            event.get_double_value_field(VERTICAL.point),
            event.get_double_value_field(VERTICAL.fixed),
        )
    }

    /// Whether every vertical field of a [`wheel_notch`] now points down. The
    /// notch starts positive in all of them, so this holds after exactly one
    /// reversal: none leaves it positive, and a second would restore it.
    fn reversed_once(event: &CGEvent) -> bool {
        let (line, point, fixed) = vertical_fields(event);
        line < 0 && point < 0.0 && fixed < 0.0
    }

    /// Run a wheel notch through [`dispatch`] with a callback that answers
    /// `disposition`, returning the delta the callback saw, the tap's verdict
    /// and the native event as it would leave the tap.
    fn dispatch_notch(
        invert: bool,
        disposition: EventDisposition,
    ) -> (Option<ScrollDelta>, CallbackResult, CGEvent) {
        let event = wheel_notch(3);
        let mut resolver = SenderlessButtonResolver::unavailable();
        let mut pin = CursorPin::default();
        let hook_event = HookEvent::Mouse(
            translate(CGEventType::ScrollWheel, &event, &mut resolver)
                .expect("a wheel notch translates"),
        );
        let seen = Cell::new(None);
        let outcome = dispatch(
            &|hook_event| {
                if let HookEvent::Mouse(MouseEvent::Scroll { delta, .. }) = hook_event {
                    seen.set(Some(delta));
                }
                disposition
            },
            hook_event,
            invert,
            &event,
            &mut pin,
        );
        assert_eq!(outcome.warp_to, None);
        (seen.get(), outcome.result, event)
    }

    /// The delta [`translate`] reads from an untouched wheel notch.
    fn notch_delta() -> ScrollDelta {
        let mut resolver = SenderlessButtonResolver::unavailable();
        match translate(CGEventType::ScrollWheel, &wheel_notch(3), &mut resolver) {
            Some(MouseEvent::Scroll { delta, .. }) => delta,
            other => panic!("a wheel notch translates to a scroll, got {other:?}"),
        }
    }

    /// With inversion on, the callback sees the reversed delta whatever it
    /// decides, so an impulse the agent suppresses and replays is reversed
    /// too (#1737), and a forwarded event leaves the tap reversed exactly once.
    #[test]
    fn inverted_wheel_reaches_the_callback_reversed_and_the_desktop_reversed_once() {
        let delta = notch_delta();
        let untouched = vertical_fields(&wheel_notch(3));
        assert!(
            untouched.0 > 0 && untouched.1 > 0.0 && untouched.2 > 0.0,
            "the notch carries every vertical field: {untouched:?}"
        );

        let (seen, result, event) = dispatch_notch(true, EventDisposition::PassThrough);
        assert_eq!(seen, Some(delta.negate_y()));
        assert!(matches!(result, CallbackResult::Keep));
        assert!(
            reversed_once(&event),
            "forwarded {:?}, untouched {untouched:?}",
            vertical_fields(&event)
        );

        let (seen, result, event) = dispatch_notch(true, EventDisposition::Suppress);
        assert_eq!(seen, Some(delta.negate_y()));
        assert!(matches!(result, CallbackResult::Drop));
        assert_eq!(vertical_fields(&event), untouched);
    }

    /// With inversion off, neither the callback nor the desktop sees a change.
    #[test]
    fn wheel_is_left_alone_when_inversion_is_off() {
        let delta = notch_delta();
        let untouched = vertical_fields(&wheel_notch(3));
        for disposition in [EventDisposition::PassThrough, EventDisposition::Suppress] {
            let (seen, _, event) = dispatch_notch(false, disposition);
            assert_eq!(seen, Some(delta));
            assert_eq!(vertical_fields(&event), untouched);
        }
    }

    /// Every vertical field comes out negated with its magnitude intact: a
    /// line notch, and pixel scrolls with and without a whole line in them.
    #[test]
    fn invert_scroll_event_keeps_every_magnitude() {
        for (unit, amount) in [
            (ScrollEventUnit::LINE, 3),
            (ScrollEventUnit::PIXEL, 40),
            (ScrollEventUnit::PIXEL, 5),
        ] {
            let source = CGEventSource::new(CGEventSourceStateID::Private)
                .expect("CGEventSourceCreate must succeed");
            let event = CGEvent::new_scroll_event(source, unit, 1, amount, 0, 0)
                .expect("CGEventCreateScrollWheelEvent must succeed");
            let (line, point, fixed) = vertical_fields(&event);
            invert_scroll_event(&event);
            assert_eq!(
                vertical_fields(&event),
                (-line, -point, -fixed),
                "unit {unit}, amount {amount}"
            );
        }
    }

    const fn pos(x: f64, y: f64) -> CursorPosition {
        CursorPosition { x, y }
    }

    #[test]
    fn cursor_pin_anchors_suppressed_pan_and_warps_on_release() {
        let mut pin = CursorPin::default();

        // Ordinary cursor movement records position without warping.
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(480.0, 390.0)),
                EventDisposition::PassThrough,
            ),
            None
        );
        // Button press captures the exact pre-drag anchor without warping.
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonDown(pos(500.0, 400.0)),
                EventDisposition::Suppress,
            ),
            None
        );
        // Every suppressed drag warps back to the press anchor.
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(512.0, 408.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(500.0, 400.0))
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(530.0, 420.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(500.0, 400.0))
        );
        // Non-pointer events (scroll/key) leave the pin active and never warp.
        assert_eq!(
            pin.on_event(CursorPinInput::Other, EventDisposition::PassThrough),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(508.0, 395.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(500.0, 400.0))
        );
        // Suppressed release performs one final warp to absorb any micro-drift.
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonUp(pos(503.0, 401.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(500.0, 400.0))
        );
        // Next normal movement after release passes through without warping.
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(505.0, 402.0)),
                EventDisposition::PassThrough,
            ),
            None
        );
    }

    #[test]
    fn cursor_pin_does_not_warp_clean_click_or_passthrough_pan() {
        let mut pin = CursorPin::default();

        // Clean middle click with zero drags never warps.
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonDown(pos(300.0, 200.0)),
                EventDisposition::Suppress,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonUp(pos(300.0, 200.0)),
                EventDisposition::Suppress,
            ),
            None
        );

        // Pan with `pan_move_pointer = true` passes moves through and never warps.
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonDown(pos(300.0, 200.0)),
                EventDisposition::Suppress,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(340.0, 250.0)),
                EventDisposition::PassThrough,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonUp(pos(340.0, 250.0)),
                EventDisposition::Suppress,
            ),
            None
        );
    }

    #[test]
    fn cursor_pin_yields_to_passthrough_trackpad_motion_mid_pan() {
        let mut pin = CursorPin::default();

        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonDown(pos(500.0, 400.0)),
                EventDisposition::Suppress,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(510.0, 405.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(500.0, 400.0))
        );
        // Trackpad move passes through, clears the old pin, and moves the anchor.
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(700.0, 600.0)),
                EventDisposition::PassThrough,
            ),
            None
        );
        // Resuming suppressed pan pins at the trackpad's new position.
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(710.0, 605.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(700.0, 600.0))
        );
        // Moving trackpad again and then releasing the mouse must not snap back.
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(750.0, 650.0)),
                EventDisposition::PassThrough,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonUp(pos(750.0, 650.0)),
                EventDisposition::Suppress,
            ),
            None
        );
    }

    #[test]
    fn cursor_pin_clears_on_capture_interrupted_and_ignores_passthrough_buttons() {
        let mut pin = CursorPin::default();

        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonDown(pos(500.0, 400.0)),
                EventDisposition::Suppress,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(515.0, 410.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(500.0, 400.0))
        );
        // Unrelated passthrough button clicks mid-pan leave the anchor intact.
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonDown(pos(520.0, 415.0)),
                EventDisposition::PassThrough,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonUp(pos(520.0, 415.0)),
                EventDisposition::PassThrough,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(525.0, 420.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(500.0, 400.0))
        );
        // Tap disable/interruption clears the pin so a later release does not warp.
        assert_eq!(
            pin.on_event(
                CursorPinInput::CaptureInterrupted,
                EventDisposition::PassThrough,
            ),
            None
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonUp(pos(530.0, 425.0)),
                EventDisposition::Suppress,
            ),
            None
        );
    }

    #[test]
    fn dispatch_returns_press_anchor_for_suppressed_drag() {
        let source = CGEventSource::new(CGEventSourceStateID::Private)
            .expect("CGEventSourceCreate must succeed");
        let press_event = CGEvent::new_mouse_event(
            source.clone(),
            CGEventType::OtherMouseDown,
            CGPoint::new(240.0, 180.0),
            CGMouseButton::Center,
        )
        .expect("CGEventCreateMouseEvent must succeed");
        let drag_event = CGEvent::new_mouse_event(
            source,
            CGEventType::OtherMouseDragged,
            CGPoint::new(265.0, 195.0),
            CGMouseButton::Center,
        )
        .expect("CGEventCreateMouseEvent must succeed");

        let mut pin = CursorPin::default();
        let press_outcome = dispatch(
            &|_| EventDisposition::Suppress,
            HookEvent::Mouse(MouseEvent::Button {
                id: ButtonId::MiddleClick,
                pressed: true,
                device: None,
                source_id: Some(7),
                invalidated_sources: Vec::new(),
            }),
            false,
            &press_event,
            &mut pin,
        );
        assert!(matches!(press_outcome.result, CallbackResult::Drop));
        assert_eq!(press_outcome.warp_to, None);

        let drag_outcome = dispatch(
            &|_| EventDisposition::Suppress,
            HookEvent::Mouse(MouseEvent::Moved {
                delta_x: 25,
                delta_y: 15,
                remappable: true,
                source_id: Some(7),
            }),
            false,
            &drag_event,
            &mut pin,
        );
        assert!(matches!(drag_outcome.result, CallbackResult::Drop));
        assert_eq!(drag_outcome.warp_to, Some(pos(240.0, 180.0)));
    }

    #[test]
    fn cursor_pin_refuses_invalid_anchor_transitions() {
        let mut pin = CursorPin::default();
        assert_eq!(pin, CursorPin::Unknown);

        // Clearing or interrupting an unknown pin never fabricates an anchor.
        assert_eq!(
            pin.on_event(
                CursorPinInput::CaptureInterrupted,
                EventDisposition::PassThrough,
            ),
            None
        );
        assert_eq!(pin, CursorPin::Unknown);

        // A suppressed release without a pinned anchor never warps.
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonUp(pos(100.0, 100.0)),
                EventDisposition::Suppress,
            ),
            None
        );
        assert_eq!(
            pin,
            CursorPin::Tracking {
                position: pos(100.0, 100.0),
            }
        );

        // Pin at (100, 100) and verify an unrelated button press cannot replace it.
        assert_eq!(
            pin.on_event(
                CursorPinInput::Moved(pos(120.0, 110.0)),
                EventDisposition::Suppress,
            ),
            Some(pos(100.0, 100.0))
        );
        assert_eq!(
            pin,
            CursorPin::Pinned {
                anchor: pos(100.0, 100.0),
            }
        );
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonDown(pos(900.0, 800.0)),
                EventDisposition::PassThrough,
            ),
            None
        );
        assert_eq!(
            pin,
            CursorPin::Pinned {
                anchor: pos(100.0, 100.0),
            }
        );
    }

    #[test]
    fn cursor_pin_warp_failure() {
        let mut pin = CursorPin::default();
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonDown(pos(300.0, 200.0)),
                EventDisposition::Suppress,
            ),
            None
        );
        let warp_to = pin.on_event(
            CursorPinInput::Moved(pos(320.0, 210.0)),
            EventDisposition::Suppress,
        );
        assert_eq!(warp_to, Some(pos(300.0, 200.0)));

        let err = apply_cursor_warp(&mut pin, warp_to, |_x, _y| {
            Err(crate::WarpError::Rejected(std::io::Error::other(
                "mock warp failure",
            )))
        })
        .expect_err("failing warp must surface its error");
        assert!(matches!(
            &err,
            crate::WarpError::Rejected(source)
                if source.to_string().contains("mock warp failure")
        ));
        assert_eq!(
            pin,
            CursorPin::Unknown,
            "failed warp clears the stale pin anchor"
        );

        // Releasing after a failed warp must not attempt another warp to the old anchor.
        assert_eq!(
            pin.on_event(
                CursorPinInput::ButtonUp(pos(325.0, 215.0)),
                EventDisposition::Suppress,
            ),
            None
        );
        assert_eq!(
            pin,
            CursorPin::Tracking {
                position: pos(325.0, 215.0),
            },
            "subsequent pointer input recovers into Tracking"
        );
    }
}
