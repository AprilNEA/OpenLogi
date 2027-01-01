//! Linux `evdev` + `uinput` implementation of the OS-level mouse hook.
//!
//! Each physical mouse — a relative pointer with buttons — found under
//! `/dev/input/` is grabbed exclusively; a paired `uinput` virtual device
//! re-injects events the callback marks
//! [`crate::EventDisposition::PassThrough`]. Events marked
//! [`crate::EventDisposition::Suppress`] are consumed and never reach the desktop.
//!
//! Touch-driven devices (touchpads, touchscreens) and pointing sticks are
//! never grabbed, even though they advertise mouse buttons: the virtual
//! device mirrors only keys and relative axes, so a grab would swallow their
//! multitouch `EV_ABS` stream (and the input properties libinput keys
//! behavior on) with no way to re-inject it — killing the built-in pointer.
//!
//! A supervisor thread owns the per-mouse threads and grabs a mouse again
//! when its event node is re-created by a power cycle, a Bluetooth
//! reconnect, or a resume (see [`supervisor`]).
//!
//! # Permissions
//!
//! The process needs read access to `/dev/input/eventN` (typically the `input`
//! group) and read/write access to `/dev/uinput` (the `input` or `uinput` group,
//! or a `udev` rule granting access). Without the first, `start()` returns
//! [`crate::HookError::NoDeviceFound`]; without the second,
//! [`crate::HookError::Linux`].
#![expect(
    unsafe_code,
    reason = "the wake pipes, the /dev/input watch, and the Wayland toplevel listener call libc directly"
)]

mod button_debounce;
mod foreground;
mod function_keys;
pub(crate) mod pointer;
pub(crate) mod probe;
mod supervisor;
mod wheel;
#[cfg(test)]
mod xvfb;

use std::io;
use std::ops::ControlFlow;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant, SystemTime};

use evdev::uinput::VirtualDevice;
use evdev::{
    AbsoluteAxisCode, AttributeSetRef, Device, EventSummary, EventType, InputEvent, KeyCode,
    PropType, RelativeAxisCode,
};
use openlogi_core::binding::AgentButton;
use openlogi_inject::uinput;
use tracing::{debug, error, warn};
use x11rb::protocol::xproto::ConnectionExt as _;

use crate::{
    ButtonId, CursorPosition, Delivery, EventDevice, EventDisposition, ForegroundApp, HookBackend,
    HookError, HookEvent, LOGITECH_VENDOR_ID, MouseEvent,
};
use button_debounce::{ButtonChange, ButtonDebounce};
use foreground::{FRONTMOST, X11Source};
pub(crate) use foreground::{
    ForegroundApplicationObserver, watch_frontmost_application_activations,
};
use function_keys::FunctionKeys;
use wheel::{PassThroughWheel, WheelEvent};

/// 120 units per standard wheel tick, matching the Linux kernel's
/// `REL_WHEEL_HI_RES` convention and Windows HID semantics.
const HIRES_UNITS_PER_TICK: f32 = 120.0;

pub(crate) struct HookInner(supervisor::Running);

pub(crate) struct Backend;

impl HookBackend for Backend {
    type Running = HookInner;

    fn start(
        cb: impl Fn(HookEvent) -> EventDisposition + Send + Sync + 'static,
    ) -> Result<HookInner, HookError> {
        supervisor::start(Arc::new(cb)).map(HookInner)
    }

    fn stop(inner: HookInner) {
        inner.0.stop();
    }

    /// A device thread ending with its mouse does not stop the hook: the supervisor
    /// grabs the mouse again when it comes back. Only a supervisor that exited —
    /// which then also stopped every device thread — lets the agent retire and
    /// reinstall the hook.
    fn is_running(inner: &HookInner) -> bool {
        inner.0.is_running()
    }

    /// No Linux source reports an application name separate from its identifier, so
    /// the two are the same string here.
    fn frontmost_app() -> Option<ForegroundApp> {
        FRONTMOST.frontmost_app()
    }

    /// Native Wayland intentionally has no equivalent global-coordinate API.
    fn cursor_position() -> Option<CursorPosition> {
        let source = X11Source::connect()?;
        let reply = source.conn.query_pointer(source.root).ok()?.reply().ok()?;
        let root_width = source
            .conn
            .get_geometry(source.root)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .map(|geometry| geometry.width);
        Some(CursorPosition::X11Root {
            x: f64::from(reply.root_x),
            y: f64::from(reply.root_y),
            root_width,
        })
    }
}

/// `EPIPE` means the reading thread has already exited and closed its end,
/// so there is nothing left to wake: a device thread whose mouse went away
/// still gets a stop signal at shutdown.
fn signal_pipe(fd: &OwnedFd) {
    loop {
        // SAFETY: fd is a valid open pipe write end; writing one byte is safe.
        let ret = unsafe { libc::write(fd.as_raw_fd(), [0u8].as_ptr().cast(), 1) };
        if ret >= 0 {
            return;
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::BrokenPipe => return,
            _ => {}
        }
        error!("failed to signal hook thread pipe ({err}): hook thread may not wake");
        return;
    }
}

fn create_pipe() -> io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0i32; 2];
    // SAFETY: fds is a valid two-element array; pipe2() fills it with two new fds on success.
    // O_CLOEXEC prevents the fds from being inherited by forked children — without it a child
    // holding the write-end would prevent the hook thread's read-end from ever seeing EOF,
    // blocking clean shutdown.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: pipe2() succeeded, so both fds are valid open file descriptors we own.
    Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

fn find_mouse_devices() -> Vec<(std::path::PathBuf, Device)> {
    evdev::enumerate()
        .filter(|(path, d)| {
            let vendor = u32::from(d.input_id().vendor());
            let hookable = is_hookable_mouse(
                d.name(),
                d.supported_keys(),
                d.supported_relative_axes(),
                d.supported_absolute_axes(),
                d.properties(),
                vendor,
            );
            if !hookable
                && d.supported_keys()
                    .is_some_and(|keys| keys.contains(KeyCode::BTN_LEFT))
            {
                debug!(
                    "not hooking {} ({}): has mouse buttons but is not a managed Logitech relative-pointer mouse",
                    path.display(),
                    d.name().unwrap_or("unnamed"),
                );
            }
            hookable
        })
        .collect()
}

/// Grabbing is only correct for devices whose full event stream the paired
/// virtual device can re-inject, i.e. relative pointers. Touch-driven
/// devices (touchpads, touchscreens) speak multitouch `EV_ABS`, which
/// [`build_virtual_device`] does not mirror — grabbing one swallows its
/// events and kills the pointer. Pointing sticks are relative pointers but
/// are excluded too: libinput derives their on-button scrolling from the
/// `POINTING_STICK` input property, which a re-injected uinput stream loses,
/// and built-in sticks are never OpenLogi's target hardware.
///
/// Only Logitech devices are grabbed: OpenLogi remaps Logitech mice, and an
/// exclusive grab on any other vendor's pointer (or a misclassified built-in
/// trackpad) would leave that device dead for the life of the agent (#484).
fn is_hookable_mouse(
    name: Option<&str>,
    keys: Option<&AttributeSetRef<KeyCode>>,
    rel_axes: Option<&AttributeSetRef<RelativeAxisCode>>,
    abs_axes: Option<&AttributeSetRef<AbsoluteAxisCode>>,
    props: &AttributeSetRef<PropType>,
    vendor_id: u32,
) -> bool {
    // Never hook one of our own uinput devices: the pass-through mice and
    // the action injector, which also advertises mouse buttons. An unnamed
    // device is fine — ours are always named.
    if name.is_some_and(uinput::is_own_device) {
        return false;
    }
    if vendor_id != LOGITECH_VENDOR_ID {
        return false;
    }
    // A mouse clicks and moves relatively; nothing else qualifies. This alone
    // rejects pure-ABS touchpads, keyboards with stray button bits, and
    // wheel-only devices like the action injector.
    let clicks = keys.is_some_and(|k| k.contains(KeyCode::BTN_LEFT));
    let moves = rel_axes.is_some_and(|r| {
        r.contains(RelativeAxisCode::REL_X) && r.contains(RelativeAxisCode::REL_Y)
    });
    if !clicks || !moves {
        return false;
    }
    // Combo devices that qualify as relative pointers but also expose a touch
    // surface must stay un-grabbed: their touch stream cannot be re-injected.
    let touches = keys
        .is_some_and(|k| k.contains(KeyCode::BTN_TOUCH) || k.contains(KeyCode::BTN_TOOL_FINGER))
        || abs_axes.is_some_and(|a| a.contains(AbsoluteAxisCode::ABS_MT_POSITION_X))
        || props.contains(PropType::BUTTONPAD)
        || props.contains(PropType::SEMI_MT)
        || props.contains(PropType::DIRECT);
    !touches && !props.contains(PropType::POINTING_STICK)
}

fn build_virtual_device(device: &Device) -> io::Result<evdev::uinput::VirtualDevice> {
    // Mirror the physical device's bus/vendor/product/version rather than
    // uinput's default sample ID (0x1234/0x5678): libinput and desktop
    // environments key per-device settings — pointer acceleration, scroll
    // behavior, GNOME's remembered mouse speed — off the reported vendor and
    // product ID. Leaving the sample ID in place made every re-injected mouse
    // look identical and unrecognized, so those settings silently fell back
    // to their defaults instead of the ones configured for this hardware
    // (issue #1075).
    let builder = uinput::builder(uinput::Device::PassThroughMouse)?.input_id(device.input_id());

    let builder = if let Some(keys) = device.supported_keys() {
        builder.with_keys(keys)?
    } else {
        builder
    };

    let builder = if let Some(axes) = device.supported_relative_axes() {
        builder.with_relative_axes(axes)?
    } else {
        builder
    };

    builder.build()
}

#[derive(Debug, PartialEq, Eq)]
enum PollResult {
    SourceReady,
    SourceClosed,
    DeadlineReached,
    StopRequested,
    Error,
}

fn poll_source_or_stop(
    source_fd: i32,
    stop_fd: Option<i32>,
    deadline: Option<Instant>,
) -> PollResult {
    const ERR_FLAGS: libc::c_short = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
    let mut fds = [
        libc::pollfd {
            fd: source_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: stop_fd.unwrap_or(-1),
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    loop {
        let timeout = deadline.map_or(-1, |at| {
            poll_timeout(at.saturating_duration_since(Instant::now()))
        });
        // SAFETY: fds is a valid two-element pollfd array.
        let ret = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if ret < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue; // interrupted by signal — retry
            }
            error!("poll() failed: {err}");
            return PollResult::Error;
        }
        if ret == 0 {
            return PollResult::DeadlineReached;
        }
        // An error/hangup on either fd (e.g. the grabbed device was unplugged →
        // POLLHUP) leaves it permanently "ready", so without this check neither
        // POLLIN branch fires and the loop spins at 100% CPU. Treat it as a stop
        // so the caller exits the thread and releases the grab.
        if fds[0].revents & ERR_FLAGS != 0 {
            return PollResult::SourceClosed;
        }
        if fds[1].revents & ERR_FLAGS != 0 {
            return PollResult::StopRequested; // stop pipe closed → shut down
        }
        if fds[1].revents & libc::POLLIN != 0 {
            return PollResult::StopRequested; // stop signal
        }
        if fds[0].revents & libc::POLLIN != 0 {
            return PollResult::SourceReady;
        }
    }
}

/// Rounded up to whole milliseconds so the thread never wakes before a
/// deadline.
fn poll_timeout(left: Duration) -> libc::c_int {
    libc::c_int::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(libc::c_int::MAX)
}

/// `wall_at` is the wall clock at `read_at`, the clock of the kernel's `report`
/// timestamp.
///
/// A report is timed by how long before the read it happened, so reports
/// that queue up behind a slow thread keep their spacing, within one read
/// and across reads: the button debouncer does not take a bounce read late
/// for a click, nor a double click read late for a bounce. The debouncer
/// itself runs on the monotonic clock, so a step of the wall clock mistimes
/// at most the reports of one read. A timestamp after `wall_at`, as after
/// the wall clock stepped back, counts as read at `read_at`.
fn report_time(read_at: Instant, wall_at: SystemTime, report: SystemTime) -> Instant {
    let age = wall_at.duration_since(report).unwrap_or_default();
    read_at.checked_sub(age).unwrap_or(read_at)
}

/// The physical device is grabbed, so these pass-through events can't reach
/// the desktop any other way. A uinput emit failure means the virtual device
/// is broken, so it breaks: the thread stops, and dropping the grab restores
/// normal input, rather than silently dropping events on every report.
fn emit_report(
    virtual_device: &mut VirtualDevice,
    pending: &mut Vec<InputEvent>,
    path: &std::path::Path,
) -> ControlFlow<()> {
    if pending.is_empty() {
        return ControlFlow::Continue(());
    }
    if let Err(e) = virtual_device.emit(pending) {
        error!(
            "uinput emit failed on {}: {e} — stopping hook for this device",
            path.display()
        );
        return ControlFlow::Break(());
    }
    pending.clear();
    ControlFlow::Continue(())
}

fn deliver_buttons(
    changes: impl IntoIterator<Item = ButtonChange>,
    source: &EventDevice,
    cb: &dyn Fn(HookEvent) -> EventDisposition,
    pending: &mut Vec<InputEvent>,
) {
    for change in changes {
        pending.extend(dispatch(
            change.into(),
            false,
            source,
            cb,
            &mut PointerMotion::default(),
        ));
    }
}

fn scroll(delta_x: f64, delta_y: f64) -> MouseEvent {
    // evdev delivers the wheel and the trackpad as distinct devices, so a wheel
    // event is always a mouse wheel — never a trackpad gesture.
    MouseEvent::Scroll {
        delta: crate::ScrollDelta::wheel_ticks(delta_x, delta_y),
        from_trackpad: false,
        device: None,
    }
}

fn translate(event: &evdev::InputEvent) -> Option<MouseEvent> {
    match event.destructure() {
        EventSummary::Key(_, key, value) => {
            let id = key_to_button(key)?;
            // `dispatch` names the device the event was read from.
            Some(MouseEvent::Button {
                id,
                pressed: value != 0,
                device: None,
                invalidated_sources: Vec::new(),
            })
        }
        EventSummary::RelativeAxis(_, axis, value) => {
            let v = f64::from(value);
            match axis {
                RelativeAxisCode::REL_WHEEL_HI_RES => {
                    Some(scroll(0.0, v / f64::from(HIRES_UNITS_PER_TICK)))
                }
                RelativeAxisCode::REL_HWHEEL_HI_RES => {
                    Some(scroll(v / f64::from(HIRES_UNITS_PER_TICK), 0.0))
                }
                RelativeAxisCode::REL_WHEEL => Some(scroll(0.0, v)),
                RelativeAxisCode::REL_HWHEEL => Some(scroll(v, 0.0)),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Anything that is not a function-row key comes back for the mouse path.
fn dispatch_key(
    keys: &mut FunctionKeys,
    event: InputEvent,
    cb: &dyn Fn(HookEvent) -> EventDisposition,
    pending: &mut Vec<InputEvent>,
) -> Option<InputEvent> {
    let Some(key) = keys.key(&event) else {
        return Some(event);
    };
    if cb(HookEvent::Key(key)) == EventDisposition::PassThrough {
        pending.push(event);
    }
    None
}

/// Applied at re-emission, on the original event, so the value written back is
/// in the same evdev units the device produced — no conversion, no rounding.
/// Both wheel axes carry vertical motion (`REL_WHEEL_HI_RES` on a hi-res wheel,
/// `REL_WHEEL` otherwise); on a hi-res wheel the `REL_WHEEL` companion is
/// negated as it is released, so both stay in agreement. Horizontal scrolling
/// is left alone: the setting reverses the wheel, not the thumb wheel.
fn invert_wheel(event: InputEvent, inverted: bool) -> InputEvent {
    if !inverted {
        return event;
    }
    match event.destructure() {
        EventSummary::RelativeAxis(
            _,
            axis @ (RelativeAxisCode::REL_WHEEL | RelativeAxisCode::REL_WHEEL_HI_RES),
            value,
        ) => InputEvent::new(EventType::RELATIVE.0, axis.0, value.saturating_neg()),
        _ => event,
    }
}

fn key_to_button(key: KeyCode) -> Option<ButtonId> {
    match key {
        KeyCode::BTN_LEFT => Some(ButtonId::LeftClick),
        KeyCode::BTN_RIGHT => Some(ButtonId::RightClick),
        KeyCode::BTN_MIDDLE => Some(ButtonId::MiddleClick),
        // BTN_BACK/BTN_SIDE both appear as the back thumb button across mice.
        KeyCode::BTN_BACK | KeyCode::BTN_SIDE => Some(ButtonId::Back),
        KeyCode::BTN_FORWARD | KeyCode::BTN_EXTRA => Some(ButtonId::Forward),
        // BTN_TASK is the closest generic match for a mode/DPI toggle button.
        KeyCode::BTN_TASK => Some(ButtonId::DpiToggle),
        // HID buttons 9 to 16 land on the unnamed codes past BTN_TASK. The
        // agent catches only those a flash-bindings mouse presses for an
        // action of its own; every other one passes through.
        key if NUMBERED_BUTTON_CODES.contains(&key.code()) => {
            let number = key.code() - NUMBERED_BUTTON_CODES.start() + 9;
            u8::try_from(number)
                .ok()
                .and_then(AgentButton::from_number)
                .map(ButtonId::Numbered)
        }
        _ => None,
    }
}

/// The evdev codes of HID mouse buttons 9 to 16: `BTN_MOUSE + 8` up to the
/// last code before `BTN_JOYSTICK`, as `hid-input` numbers a mouse's buttons.
const NUMBERED_BUTTON_CODES: std::ops::RangeInclusive<u16> = 0x118..=0x11f;

/// Gesture classification needs both axes from one kernel report. Native
/// motion is forwarded unchanged, at the same report boundary as before.
#[derive(Default)]
struct PointerMotion {
    dx: i32,
    dy: i32,
}

impl PointerMotion {
    fn take(&mut self) -> Option<MouseEvent> {
        let (delta_x, delta_y) = (std::mem::take(&mut self.dx), std::mem::take(&mut self.dy));
        (delta_x != 0 || delta_y != 0).then_some(MouseEvent::Moved { delta_x, delta_y })
    }
}

/// On a hi-res device, wheel events reach the callback only through
/// [`PassThroughWheel`], and low-res counts never do.
///
/// `invert` is the report's software-inversion setting, already narrowed by the
/// caller to vertical wheel events.
///
/// A button event names `source`, the device it was read from, so the agent can
/// tell it from the same button reported over HID++ (#2158).
fn dispatch(
    event: InputEvent,
    invert: bool,
    source: &EventDevice,
    cb: &dyn Fn(HookEvent) -> EventDisposition,
    motion: &mut PointerMotion,
) -> Option<InputEvent> {
    match event.destructure() {
        EventSummary::RelativeAxis(_, RelativeAxisCode::REL_X, value) => {
            motion.dx = motion.dx.saturating_add(value);
            return Some(event);
        }
        EventSummary::RelativeAxis(_, RelativeAxisCode::REL_Y, value) => {
            motion.dy = motion.dy.saturating_add(value);
            return Some(event);
        }
        EventSummary::Synchronization(_, evdev::SynchronizationCode::SYN_REPORT, _) => {
            if let Some(mouse) = motion.take() {
                let _ = cb(HookEvent::Mouse(mouse));
            }
            return None;
        }
        _ => {}
    }
    let delivery = translate(&event)
        .map(|mut mouse| {
            if let MouseEvent::Button { device, .. } = &mut mouse {
                *device = Some(source.clone());
            }
            mouse
        })
        .map_or_else(
            || Delivery::forwarded(invert),
            |mouse| Delivery::run(HookEvent::Mouse(mouse), invert, cb),
        );
    match delivery.disposition {
        EventDisposition::PassThrough => Some(invert_wheel(event, delivery.invert_native)),
        EventDisposition::Suppress => None,
    }
}

/// Ids only. Every hooked device is a Logitech relative-pointer mouse (see
/// `find_mouse_devices`), and without a name `source_is_remappable` stays
/// true for all of them, as it was before button events named a device.
fn event_source(device: &Device) -> EventDevice {
    EventDevice {
        vendor_id: Some(u32::from(device.input_id().vendor())),
        product_id: Some(u32::from(device.input_id().product())),
        product_name: None,
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "path/cb/stop/stop_rx are moved into the spawned thread and must not be refs"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one read loop over the grabbed node: buttons, keys and wheel share its reports"
)]
fn device_thread(
    path: std::path::PathBuf,
    mut device: Device,
    mut virtual_device: VirtualDevice,
    cb: Arc<dyn Fn(HookEvent) -> EventDisposition + Send + Sync>,
    stop: Arc<AtomicBool>,
    stop_rx: OwnedFd,
) {
    if let Err(e) = device.grab() {
        // Without the exclusive grab the desktop still receives the physical
        // events, so reading and re-injecting them here would duplicate every
        // one. Skip this device instead — it stays usable, just un-hooked.
        warn!(
            "failed to grab {} exclusively: {e} — skipping (left un-hooked)",
            path.display()
        );
        return;
    }

    let hires_scroll = device
        .supported_relative_axes()
        .is_some_and(|axes| axes.contains(RelativeAxisCode::REL_WHEEL_HI_RES));
    let source = event_source(&device);

    let device_fd = device.as_raw_fd();
    let stop_fd = stop_rx.as_raw_fd();
    let mut pending: Vec<evdev::InputEvent> = Vec::new();
    // libinput skips its wheel debouncing on the uinput pass-through device,
    // so the hook applies it before the callback sees the wheel.
    let mut wheel = PassThroughWheel::default();
    // The same for its button debouncing, before the callback sees a button.
    let mut buttons = ButtonDebounce::for_device(&device.input_id());
    // Read once per report so a hi-res event and its low-res companion never
    // disagree if the setting flips mid-report.
    let mut report_inverted: Option<bool> = None;
    let mut keys = FunctionKeys::default();
    let mut motion = PointerMotion::default();

    debug!("hook started on {}", path.display());

    'read: loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match poll_source_or_stop(device_fd, Some(stop_fd), buttons.deadline()) {
            PollResult::SourceReady => {}
            PollResult::DeadlineReached => {
                // A held button change is due, and no report came to carry it.
                deliver_buttons(buttons.expire(Instant::now()), &source, &*cb, &mut pending);
                if emit_report(&mut virtual_device, &mut pending, &path).is_break() {
                    break;
                }
                continue;
            }
            PollResult::SourceClosed => {
                warn!("hooked device closed or errored; stopping its thread");
                break;
            }
            PollResult::StopRequested | PollResult::Error => break,
        }

        let events: Vec<InputEvent> = match device.fetch_events() {
            Ok(iter) => iter.collect(),
            Err(e) => {
                error!("read error on {}: {e}", path.display());
                break;
            }
        };
        // Both clocks at the read, to time each report by its kernel timestamp.
        let (read_at, wall_at) = (Instant::now(), SystemTime::now());

        for event in events {
            if let EventSummary::Synchronization(..) = event.destructure() {
                // Movement belongs to this report and precedes its button
                // releases. Native axes still emit at the original SYN_REPORT.
                dispatch(event, false, &source, &*cb, &mut motion);
                let now = report_time(read_at, wall_at, event.timestamp());
                deliver_buttons(buttons.end_report(now), &source, &*cb, &mut pending);
                // `emit()` appends its own SYN_REPORT, so the incoming sync event is dropped
                // rather than re-emitted — pushing it would send a redundant second SYN_REPORT.
                let inverted = report_inverted
                    .take()
                    .unwrap_or_else(|| crate::inverts_scroll_from(Some(&source)));
                wheel.end_report(&mut pending, inverted);
                if emit_report(&mut virtual_device, &mut pending, &path).is_break() {
                    break 'read;
                }
            } else if let Ok(change) = ButtonChange::try_from(event) {
                // Debounced with the rest of its report, when the report ends.
                buttons.changed(change);
            } else {
                let Some(event) = dispatch_key(&mut keys, event, &*cb, &mut pending) else {
                    continue;
                };
                let wheel_event = WheelEvent::try_from(event).ok().filter(|_| hires_scroll);
                let mut released = None;
                let event = match wheel_event {
                    Some(WheelEvent::LowRes(axis, value)) => {
                        // Redundant for the callback. It goes out with the
                        // hi-res movement on its axis, or not at all.
                        wheel.low_res(axis, value);
                        continue;
                    }
                    Some(WheelEvent::HiRes(axis, value)) => {
                        let Some(event) = wheel.hi_res(axis, value, event.timestamp()) else {
                            // Held back while the wheel is at rest.
                            continue;
                        };
                        released = Some(axis);
                        event
                    }
                    None => event,
                };
                let is_vertical_wheel = matches!(
                    event.destructure(),
                    EventSummary::RelativeAxis(
                        _,
                        RelativeAxisCode::REL_WHEEL | RelativeAxisCode::REL_WHEEL_HI_RES,
                        _
                    )
                );
                let invert = is_vertical_wheel
                    && *report_inverted
                        .get_or_insert_with(|| crate::inverts_scroll_from(Some(&source)));
                if let Some(forwarded) = dispatch(event, invert, &source, &*cb, &mut motion) {
                    if let Some(axis) = released {
                        wheel.forwarded(axis);
                    }
                    pending.push(forwarded);
                }
            }
        }
    }

    // A release held as a possible bounce is still the user's: deliver it
    // before the grab goes, so a remapped button is not left held. What
    // `pending` still holds is a report that failed to emit or never ended,
    // and the thread stops either way, so an emit failure only adds to the log.
    if let Some(change) = buttons.release_held(Instant::now()) {
        pending.clear();
        deliver_buttons([change], &source, &*cb, &mut pending);
        let _ = emit_report(&mut virtual_device, &mut pending, &path);
    }
    end_capture(&mut keys, &*cb);
    debug!("hook stopped on {}", path.display());
    // Dropping `device` releases the exclusive grab, restoring normal input delivery.
}

fn end_capture(keys: &mut FunctionKeys, cb: &dyn Fn(HookEvent) -> EventDisposition) {
    for key in keys.release_held() {
        let _ = cb(HookEvent::Key(key));
    }
    // Every press on this callback thread loses its release when the node goes
    // away, including mouse buttons still physically down.
    let _ = cb(HookEvent::Mouse(MouseEvent::CaptureInterrupted));
}

#[cfg(test)]
mod tests {
    use std::assert_matches;

    use evdev::{EventType, InputEvent, KeyCode, RelativeAxisCode};

    use super::*;

    #[test]
    fn motion_axes_reach_gestures_as_one_report_without_losing_native_events() {
        use openlogi_core::binding::{GestureDirection, SwipeAccumulator};

        for (reports, count) in [
            (vec![(10, 1); 100], 2),
            (
                {
                    let mut reports = vec![(60, 0)];
                    reports.extend(std::iter::repeat_n((10, -3), 120));
                    reports
                },
                3,
            ),
        ] {
            let mut expected = SwipeAccumulator::default();
            expected.begin();
            expected.backdate_hold_for_test();
            let expected: Vec<_> = reports
                .iter()
                .filter_map(|&(x, y)| expected.accumulate(x, y))
                .collect();
            let actual = std::cell::RefCell::new(SwipeAccumulator::default());
            actual.borrow_mut().begin();
            actual.borrow_mut().backdate_hold_for_test();
            let fired = std::cell::RefCell::new(Vec::new());
            let seen = std::cell::RefCell::new(Vec::new());
            let mut motion = PointerMotion::default();
            let callback = |event| {
                if let HookEvent::Mouse(MouseEvent::Moved { delta_x, delta_y }) = event {
                    seen.borrow_mut().push((delta_x, delta_y));
                    fired
                        .borrow_mut()
                        .extend(actual.borrow_mut().accumulate(delta_x, delta_y));
                }
                EventDisposition::PassThrough
            };
            for &(x, y) in &reports {
                for (axis, value) in [(RelativeAxisCode::REL_X, x), (RelativeAxisCode::REL_Y, y)] {
                    let event = InputEvent::new(EventType::RELATIVE.0, axis.0, value);
                    assert_eq!(
                        dispatch(
                            event,
                            false,
                            &EventDevice::default(),
                            &callback,
                            &mut motion
                        ),
                        Some(event)
                    );
                }
                let sync = InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0);
                dispatch(sync, false, &EventDevice::default(), &callback, &mut motion);
            }
            assert_eq!(*fired.borrow(), expected);
            assert_eq!(*seen.borrow(), reports);
            assert_eq!(expected, vec![GestureDirection::Right; count]);
        }
    }

    #[test]
    fn ending_a_device_capture_cancels_mouse_presses_too() {
        let mut keys = FunctionKeys::default();
        keys.key(&InputEvent::new(EventType::KEY.0, KeyCode::KEY_F5.0, 1));
        let seen = std::cell::RefCell::new(Vec::new());
        end_capture(&mut keys, &|event| {
            seen.borrow_mut().push(event);
            EventDisposition::Suppress
        });
        assert_matches!(
            seen.borrow().as_slice(),
            [
                HookEvent::Key(crate::KeyEvent { pressed: false, .. }),
                HookEvent::Mouse(MouseEvent::CaptureInterrupted)
            ]
        );
    }

    #[test]
    fn key_to_button_maps_standard_mouse_buttons() {
        let cases = [
            (KeyCode::BTN_LEFT, ButtonId::LeftClick),
            (KeyCode::BTN_RIGHT, ButtonId::RightClick),
            (KeyCode::BTN_MIDDLE, ButtonId::MiddleClick),
            (KeyCode::BTN_BACK, ButtonId::Back),
            (KeyCode::BTN_SIDE, ButtonId::Back),
            (KeyCode::BTN_FORWARD, ButtonId::Forward),
            (KeyCode::BTN_EXTRA, ButtonId::Forward),
            (KeyCode::BTN_TASK, ButtonId::DpiToggle),
        ];
        for (key, expected) in cases {
            assert_eq!(
                key_to_button(key),
                Some(expected),
                "key_to_button({key:?}) should be {expected:?}"
            );
        }
    }

    #[test]
    fn key_to_button_numbers_buttons_nine_to_sixteen() {
        let numbered = |n| ButtonId::Numbered(AgentButton::from_number(n).unwrap());
        assert_eq!(key_to_button(KeyCode::new(0x118)), Some(numbered(9)));
        assert_eq!(key_to_button(KeyCode::new(0x11f)), Some(numbered(16)));
        assert_eq!(
            key_to_button(KeyCode::BTN_TRIGGER),
            None,
            "joystick buttons are not mouse buttons"
        );
        // Buttons 6 and 7 keep their back/forward meaning: a flash mouse's
        // own buttons pass through as the flash makes them.
        assert_eq!(key_to_button(KeyCode::BTN_FORWARD), Some(ButtonId::Forward));
        assert_eq!(key_to_button(KeyCode::BTN_BACK), Some(ButtonId::Back));
    }

    #[test]
    fn dispatch_key_follows_the_remappers_disposition() {
        let f1 = InputEvent::new(EventType::KEY.0, KeyCode::KEY_F1.0, 1);
        for (disposition, forwarded) in [
            (EventDisposition::PassThrough, vec![f1]),
            (EventDisposition::Suppress, vec![]),
        ] {
            let seen = std::cell::RefCell::new(Vec::new());
            let mut pending = Vec::new();
            let left = dispatch_key(
                &mut FunctionKeys::default(),
                f1,
                &|event| {
                    seen.borrow_mut().push(event);
                    disposition
                },
                &mut pending,
            );
            assert_eq!(left, None, "the key is the remapper's");
            assert_eq!(pending, forwarded);
            assert_matches!(
                seen.borrow().as_slice(),
                [HookEvent::Key(crate::KeyEvent {
                    key: openlogi_core::config::FunctionKey::F1,
                    pressed: true,
                    ..
                })]
            );
        }
    }

    #[test]
    fn dispatch_key_leaves_other_events_to_the_mouse_path() {
        let left = InputEvent::new(EventType::KEY.0, KeyCode::BTN_LEFT.0, 1);
        let mut pending = Vec::new();
        let routed = dispatch_key(
            &mut FunctionKeys::default(),
            left,
            &|_| panic!("a mouse button is not a function key"),
            &mut pending,
        );
        assert_eq!(routed, Some(left));
        assert!(pending.is_empty());
    }

    #[test]
    fn key_to_button_returns_none_for_non_mouse_keys() {
        assert_eq!(key_to_button(KeyCode::KEY_A), None);
        assert_eq!(key_to_button(KeyCode::KEY_LEFTSHIFT), None);
    }

    #[test]
    fn translate_btn_left_down_returns_button_pressed() {
        let event = InputEvent::new(EventType::KEY.0, KeyCode::BTN_LEFT.0, 1);
        assert_matches!(
            translate(&event),
            Some(MouseEvent::Button {
                id: ButtonId::LeftClick,
                pressed: true,
                device: None,
                invalidated_sources,
            }) if invalidated_sources.is_empty()
        );
    }

    #[test]
    fn translate_btn_left_up_returns_button_released() {
        let event = InputEvent::new(EventType::KEY.0, KeyCode::BTN_LEFT.0, 0);
        assert_matches!(
            translate(&event),
            Some(MouseEvent::Button {
                id: ButtonId::LeftClick,
                pressed: false,
                device: None,
                invalidated_sources,
            }) if invalidated_sources.is_empty()
        );
    }

    #[test]
    fn translate_btn_back_returns_back() {
        let event = InputEvent::new(EventType::KEY.0, KeyCode::BTN_BACK.0, 1);
        assert_matches!(
            translate(&event),
            Some(MouseEvent::Button {
                id: ButtonId::Back,
                pressed: true,
                device: None,
                invalidated_sources,
            }) if invalidated_sources.is_empty()
        );
    }

    #[test]
    fn translate_btn_side_returns_back() {
        let event = InputEvent::new(EventType::KEY.0, KeyCode::BTN_SIDE.0, 1);
        assert_matches!(
            translate(&event),
            Some(MouseEvent::Button {
                id: ButtonId::Back,
                pressed: true,
                device: None,
                invalidated_sources,
            }) if invalidated_sources.is_empty()
        );
    }

    #[test]
    fn translate_btn_forward_returns_forward() {
        let event = InputEvent::new(EventType::KEY.0, KeyCode::BTN_FORWARD.0, 1);
        assert_matches!(
            translate(&event),
            Some(MouseEvent::Button {
                id: ButtonId::Forward,
                pressed: true,
                device: None,
                invalidated_sources,
            }) if invalidated_sources.is_empty()
        );
    }

    #[test]
    fn translate_rel_x_leaves_motion_to_the_report() {
        let event = InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_X.0, 7);
        assert!(translate(&event).is_none());
    }

    #[test]
    fn translate_rel_y_leaves_motion_to_the_report() {
        let event = InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_Y.0, -4);
        assert!(translate(&event).is_none());
    }

    #[test]
    fn translate_rel_wheel_returns_scroll_y() {
        let event = InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_WHEEL.0, 3);
        let result = translate(&event);
        assert!(
            matches!(result, Some(MouseEvent::Scroll { delta, .. })
                if delta == crate::ScrollDelta::wheel_ticks(0.0, 3.0)),
            "expected a three-tick vertical scroll, got {result:?}"
        );
    }

    #[test]
    fn translate_rel_hwheel_returns_scroll_x() {
        let event = InputEvent::new(EventType::RELATIVE.0, RelativeAxisCode::REL_HWHEEL.0, -2);
        let result = translate(&event);
        assert!(
            matches!(result, Some(MouseEvent::Scroll { delta, .. })
                if delta == crate::ScrollDelta::wheel_ticks(-2.0, 0.0)),
            "expected a negative two-tick horizontal scroll, got {result:?}"
        );
    }

    #[test]
    fn translate_hires_wheel_returns_fractional_scroll_y() {
        // 60 hi-res units = 0.5 standard ticks
        let event = InputEvent::new(
            EventType::RELATIVE.0,
            RelativeAxisCode::REL_WHEEL_HI_RES.0,
            60,
        );
        let result = translate(&event);
        assert!(
            matches!(result, Some(MouseEvent::Scroll { delta, .. })
                if delta == crate::ScrollDelta::wheel_ticks(0.0, 0.5)),
            "expected a half-tick vertical scroll, got {result:?}"
        );
    }

    #[test]
    fn translate_hires_hwheel_returns_fractional_scroll_x() {
        let event = InputEvent::new(
            EventType::RELATIVE.0,
            RelativeAxisCode::REL_HWHEEL_HI_RES.0,
            -120,
        );
        let result = translate(&event);
        assert!(
            matches!(result, Some(MouseEvent::Scroll { delta, .. })
                if delta == crate::ScrollDelta::wheel_ticks(-1.0, 0.0)),
            "expected a negative one-tick horizontal scroll, got {result:?}"
        );
    }

    #[test]
    fn poll_wakes_at_the_deadline_for_data_and_for_a_stop() {
        let (device_rx, device_tx) = create_pipe().expect("device pipe");
        let (stop_rx, stop_tx) = create_pipe().expect("stop pipe");
        let (device_fd, stop_fd) = (device_rx.as_raw_fd(), stop_rx.as_raw_fd());

        let deadline = Instant::now() + Duration::from_millis(5);
        assert_eq!(
            poll_source_or_stop(device_fd, Some(stop_fd), Some(deadline)),
            PollResult::DeadlineReached
        );
        assert!(Instant::now() >= deadline);

        signal_pipe(&device_tx);
        let far = Instant::now() + Duration::from_secs(60);
        assert_eq!(
            poll_source_or_stop(device_fd, Some(stop_fd), Some(far)),
            PollResult::SourceReady
        );
        assert_eq!(
            poll_source_or_stop(device_fd, None, None),
            PollResult::SourceReady
        );

        signal_pipe(&stop_tx);
        assert_eq!(
            poll_source_or_stop(device_fd, Some(stop_fd), Some(far)),
            PollResult::StopRequested
        );
    }

    #[test]
    fn poll_timeout_rounds_up_to_whole_milliseconds() {
        assert_eq!(poll_timeout(Duration::ZERO), 0);
        assert_eq!(poll_timeout(Duration::from_nanos(1)), 1);
        assert_eq!(poll_timeout(Duration::from_millis(25)), 25);
        assert_eq!(poll_timeout(Duration::from_micros(25_001)), 26);
        assert_eq!(poll_timeout(Duration::MAX), libc::c_int::MAX);
    }

    #[test]
    fn report_time_counts_back_from_the_read() {
        let read_at = Instant::now();
        let wall_at = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let ms = Duration::from_millis;
        assert_eq!(report_time(read_at, wall_at, wall_at), read_at);
        assert_eq!(
            report_time(read_at, wall_at, wall_at.checked_sub(ms(40)).unwrap()),
            read_at.checked_sub(ms(40)).unwrap()
        );
        assert_eq!(report_time(read_at, wall_at, wall_at + ms(40)), read_at);
    }

    #[test]
    fn a_bounce_read_late_is_still_filtered() {
        use evdev::{BusType, InputId};

        let press = ButtonChange {
            button: KeyCode::BTN_LEFT,
            pressed: true,
        };
        let release = ButtonChange {
            pressed: false,
            ..press
        };
        let ms = Duration::from_millis;
        let start = Instant::now();
        let wall = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000);
        let mut buttons =
            ButtonDebounce::for_device(&InputId::new(BusType::BUS_USB, 0x046D, 0xB034, 0));

        buttons.changed(press);
        assert_eq!(buttons.end_report(report_time(start, wall, wall)), [press]);

        // The release at 1 ms and the press at 2 ms are read at 100 ms.
        let (read_at, wall_at) = (start + ms(100), wall + ms(100));
        buttons.changed(release);
        assert!(
            buttons
                .end_report(report_time(read_at, wall_at, wall + ms(1)))
                .is_empty()
        );
        buttons.changed(press);
        assert!(
            buttons
                .end_report(report_time(read_at, wall_at, wall + ms(2)))
                .is_empty()
        );
        assert!(buttons.expire(read_at).is_empty());
        assert_eq!(buttons.deadline(), None);
    }

    #[test]
    fn translate_non_mouse_key_returns_none() {
        let event = InputEvent::new(EventType::KEY.0, KeyCode::KEY_A.0, 1);
        assert!(translate(&event).is_none());
    }

    #[test]
    fn translate_sync_event_returns_none() {
        let event = InputEvent::new(EventType::SYNCHRONIZATION.0, 0, 0);
        assert!(translate(&event).is_none());
    }

    use evdev::{AbsoluteAxisCode, AttributeSet, PropType};

    struct Caps {
        name: Option<&'static str>,
        keys: Option<AttributeSet<KeyCode>>,
        rel: Option<AttributeSet<RelativeAxisCode>>,
        abs: Option<AttributeSet<AbsoluteAxisCode>>,
        props: AttributeSet<PropType>,
        vendor_id: u32,
    }

    impl Caps {
        fn mouse() -> Self {
            Self {
                name: Some("Logitech MX Master 3S"),
                keys: Some(
                    [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, KeyCode::BTN_MIDDLE]
                        .into_iter()
                        .collect(),
                ),
                rel: Some(
                    [
                        RelativeAxisCode::REL_X,
                        RelativeAxisCode::REL_Y,
                        RelativeAxisCode::REL_WHEEL,
                    ]
                    .into_iter()
                    .collect(),
                ),
                abs: None,
                props: AttributeSet::new(),
                vendor_id: LOGITECH_VENDOR_ID,
            }
        }

        fn is_hookable(&self) -> bool {
            is_hookable_mouse(
                self.name,
                self.keys.as_deref(),
                self.rel.as_deref(),
                self.abs.as_deref(),
                &self.props,
                self.vendor_id,
            )
        }
    }

    #[test]
    fn plain_mouse_is_hookable() {
        assert!(Caps::mouse().is_hookable());
    }

    #[test]
    fn unnamed_mouse_is_hookable() {
        let mut caps = Caps::mouse();
        caps.name = None;
        assert!(
            caps.is_hookable(),
            "a missing name must not exclude a device"
        );
    }

    #[test]
    fn non_logitech_mouse_is_not_hookable() {
        let mut caps = Caps::mouse();
        caps.name = Some("Apple SPI Trackpad");
        caps.vendor_id = 0x05ac;
        assert!(
            !caps.is_hookable(),
            "foreign vendors must never be exclusively grabbed"
        );
        caps.name = Some("Generic USB Mouse");
        caps.vendor_id = 0x1234;
        assert!(!caps.is_hookable());
    }

    #[test]
    fn touchpad_is_not_hookable() {
        // A libinput touchpad: clicks via BTN_LEFT but moves via multitouch
        // EV_ABS, no relative axes — the device class the old BTN_LEFT-only
        // filter wrongly grabbed, killing the built-in touchpad.
        let mut caps = Caps::mouse();
        caps.name = Some("ELAN0670:00 04F3:3150 Touchpad");
        caps.keys = Some(
            [
                KeyCode::BTN_LEFT,
                KeyCode::BTN_TOUCH,
                KeyCode::BTN_TOOL_FINGER,
            ]
            .into_iter()
            .collect(),
        );
        caps.rel = None;
        caps.abs = Some([AbsoluteAxisCode::ABS_MT_POSITION_X].into_iter().collect());
        caps.props = [PropType::POINTER, PropType::BUTTONPAD]
            .into_iter()
            .collect();
        assert!(!caps.is_hookable());
    }

    #[test]
    fn touch_keys_exclude_a_relative_pointer() {
        for touch_key in [KeyCode::BTN_TOUCH, KeyCode::BTN_TOOL_FINGER] {
            let mut caps = Caps::mouse();
            caps.keys = Some(
                [KeyCode::BTN_LEFT, KeyCode::BTN_RIGHT, touch_key]
                    .into_iter()
                    .collect(),
            );
            assert!(
                !caps.is_hookable(),
                "{touch_key:?} should mark the device as touch-driven"
            );
        }
    }

    #[test]
    fn multitouch_abs_axis_excludes_a_relative_pointer() {
        let mut caps = Caps::mouse();
        caps.abs = Some([AbsoluteAxisCode::ABS_MT_POSITION_X].into_iter().collect());
        assert!(!caps.is_hookable());
    }

    #[test]
    fn touch_props_exclude_a_relative_pointer() {
        for prop in [PropType::BUTTONPAD, PropType::SEMI_MT, PropType::DIRECT] {
            let mut caps = Caps::mouse();
            caps.props = [prop].into_iter().collect();
            assert!(
                !caps.is_hookable(),
                "{prop:?} should mark the device as touch-driven"
            );
        }
    }

    #[test]
    fn pointing_stick_is_not_hookable() {
        let mut caps = Caps::mouse();
        caps.name = Some("TPPS/2 Elan TrackPoint");
        caps.props = [PropType::POINTER, PropType::POINTING_STICK]
            .into_iter()
            .collect();
        assert!(!caps.is_hookable());
    }

    #[test]
    fn device_without_relative_motion_is_not_hookable() {
        // Buttons but no REL_X/REL_Y: keyboards with stray button bits and
        // wheel-only virtual devices (the action injector's shape).
        let mut caps = Caps::mouse();
        caps.rel = None;
        assert!(!caps.is_hookable());

        let mut caps = Caps::mouse();
        caps.rel = Some([RelativeAxisCode::REL_WHEEL].into_iter().collect());
        assert!(!caps.is_hookable());
    }

    #[test]
    fn device_without_buttons_is_not_hookable() {
        let mut caps = Caps::mouse();
        caps.keys = Some(
            [KeyCode::KEY_A, KeyCode::KEY_LEFTSHIFT]
                .into_iter()
                .collect(),
        );
        assert!(!caps.is_hookable());
    }

    #[test]
    fn own_virtual_devices_are_not_hookable() {
        for device in [
            uinput::Device::PassThroughMouse,
            uinput::Device::ActionInjector,
        ] {
            let mut caps = Caps::mouse();
            caps.name = Some(device.name());
            assert!(!caps.is_hookable(), "{device:?} must be excluded");
        }
    }

    #[test]
    fn stray_abs_axis_does_not_exclude_a_mouse() {
        // Some mice expose odd ABS codes (e.g. ABS_MISC for tilt); only the
        // multitouch position axis marks a touch surface.
        let mut caps = Caps::mouse();
        caps.abs = Some([AbsoluteAxisCode::ABS_MISC].into_iter().collect());
        assert!(caps.is_hookable());
    }

    #[test]
    fn dispatched_buttons_name_their_source_and_stay_remappable() {
        let source = EventDevice {
            vendor_id: Some(LOGITECH_VENDOR_ID),
            product_id: Some(0xb02a),
            product_name: None,
        };
        let seen = std::cell::RefCell::new(None);
        let event = InputEvent::new(EventType::KEY.0, KeyCode::BTN_BACK.0, 1);
        let forwarded = dispatch(
            event,
            false,
            &source,
            &|hook_event| {
                if let HookEvent::Mouse(MouseEvent::Button { device, .. }) = hook_event {
                    *seen.borrow_mut() = device;
                }
                EventDisposition::Suppress
            },
            &mut PointerMotion::default(),
        );
        assert!(forwarded.is_none());
        let device = seen.into_inner().expect("the button names its source");
        assert_eq!(device, source);
        assert!(crate::source_is_remappable(Some(&device)));
    }
}

#[cfg(test)]
mod scroll_inversion_tests {
    use std::cell::Cell;

    use super::*;
    use crate::ScrollDelta;

    fn rel(axis: RelativeAxisCode, value: i32) -> InputEvent {
        InputEvent::new(EventType::RELATIVE.0, axis.0, value)
    }

    fn value_of(event: InputEvent) -> i32 {
        event.value()
    }

    /// Both wheel axes are negated: a hi-res wheel reports `REL_WHEEL_HI_RES`
    /// and a detented one `REL_WHEEL`, and the Signature M650 this was
    /// verified against advertises both.
    #[test]
    fn inversion_negates_either_vertical_wheel_axis() {
        for axis in [
            RelativeAxisCode::REL_WHEEL,
            RelativeAxisCode::REL_WHEEL_HI_RES,
        ] {
            assert_eq!(value_of(invert_wheel(rel(axis, 120), true)), -120);
            assert_eq!(value_of(invert_wheel(rel(axis, -1), true)), 1);
        }
    }

    /// The setting must cost nothing when it is not in use.
    #[test]
    fn inversion_off_leaves_the_wheel_alone() {
        let event = rel(RelativeAxisCode::REL_WHEEL, 120);
        assert_eq!(value_of(invert_wheel(event, false)), 120);
    }

    #[test]
    fn inversion_leaves_horizontal_and_pointer_axes_alone() {
        for axis in [
            RelativeAxisCode::REL_HWHEEL,
            RelativeAxisCode::REL_HWHEEL_HI_RES,
            RelativeAxisCode::REL_X,
            RelativeAxisCode::REL_Y,
        ] {
            assert_eq!(value_of(invert_wheel(rel(axis, 7), true)), 7);
        }
    }

    /// `i32::MIN` has no positive counterpart; saturating keeps the scroll
    /// pinned at the extreme instead of wrapping it back to the same sign.
    #[test]
    fn inversion_saturates_instead_of_wrapping() {
        assert_eq!(
            value_of(invert_wheel(
                rel(RelativeAxisCode::REL_WHEEL, i32::MIN),
                true
            )),
            i32::MAX
        );
    }

    const NOTCHES: [(RelativeAxisCode, i32); 2] = [
        (RelativeAxisCode::REL_WHEEL, 1),
        (RelativeAxisCode::REL_WHEEL_HI_RES, 120),
    ];

    fn dispatch_wheel(
        event: InputEvent,
        invert: bool,
        disposition: EventDisposition,
    ) -> (Option<ScrollDelta>, Option<i32>) {
        let seen = Cell::new(None);
        let forwarded = dispatch(
            event,
            invert,
            &EventDevice::default(),
            &|hook_event| {
                if let HookEvent::Mouse(MouseEvent::Scroll { delta, .. }) = hook_event {
                    seen.set(Some(delta));
                }
                disposition
            },
            &mut PointerMotion::default(),
        );
        (seen.get(), forwarded.map(value_of))
    }

    fn wheel_delta(event: InputEvent) -> ScrollDelta {
        match translate(&event) {
            Some(MouseEvent::Scroll { delta, .. }) => delta,
            other => panic!("a wheel event translates to a scroll, got {other:?}"),
        }
    }

    /// An impulse the agent suppresses and replays is reversed too (#1737).
    #[test]
    fn inverted_wheel_reaches_the_callback_reversed_and_the_desktop_reversed_once() {
        for (axis, value) in NOTCHES {
            let event = rel(axis, value);
            let reversed = wheel_delta(event).negate_y();
            assert_eq!(
                dispatch_wheel(event, true, EventDisposition::PassThrough),
                (Some(reversed), Some(-value)),
                "{axis:?} passed through"
            );
            assert_eq!(
                dispatch_wheel(event, true, EventDisposition::Suppress),
                (Some(reversed), None),
                "{axis:?} suppressed"
            );
        }
    }

    #[test]
    fn wheel_is_left_alone_when_inversion_is_off() {
        for (axis, value) in NOTCHES {
            let event = rel(axis, value);
            let delta = wheel_delta(event);
            assert_eq!(
                dispatch_wheel(event, false, EventDisposition::PassThrough),
                (Some(delta), Some(value)),
                "{axis:?} passed through"
            );
            assert_eq!(
                dispatch_wheel(event, false, EventDisposition::Suppress),
                (Some(delta), None),
                "{axis:?} suppressed"
            );
        }
    }
}
