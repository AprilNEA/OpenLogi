//! Adjacent-Space switches with read-only, per-display Space confirmation.
//!
//! An animated switch types the user's own "Move left/right a space"
//! shortcut when it is enabled, so the Dock plays the slide it plays for the
//! keyboard (#1722, #1972). Otherwise, and for an instant switch, it posts
//! DockSwipe events. Their format follows yabai's SIP-enabled implementation:
//! <https://github.com/asmvik/yabai/blob/dd845723416f5fe92af49fad5ebab00369e07edd/src/space_manager.c#L927-L981>
//! A slide's frames follow Mac Mouse Fix's three-finger swipes instead, in
//! both of its event layouts, and are paced the way Logi Options+ drives its
//! three-finger swipe (see [`crate::inject::space_switch::slide`]).
//! No Dock injection, cursor warp, focus click, or symbolic-hotkey mutation.

use std::ffi::{c_int, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use block2::RcBlock;
use core_graphics::display::CGDisplay;
use objc2::msg_send;
use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, ProtocolObject};
use objc2_app_kit::{NSWorkspace, NSWorkspaceActiveSpaceDidChangeNotification};
use objc2_core_foundation::{
    CFArray, CFDictionary, CFNumber, CFRetained, CFString, CFType, CFUUID,
};
use objc2_core_graphics::{
    CGDisplayBounds, CGError, CGEvent, CGEventField, CGEventTapLocation, CGEventType,
    CGGetDisplaysWithPoint,
};
use objc2_foundation::{
    NSNotification, NSNotificationCenter, NSObjectProtocol, NSProcessInfo, NSUserDefaults,
    ns_string,
};
use openlogi_core::config::PanTuning;

use super::super::DesktopSwitch;
use super::super::pan::PanAxis;
use super::super::space_switch::{
    self, Backend, Direction, Failure, Lease, Pace, PostGate, SlideFrame, SlidePhase, SpaceState,
};
use super::{app_services, app_services_symbol};

static BUSY: AtomicBool = AtomicBool::new(false);
/// Whether a switch slides. The host publishes the user's choice here
/// through [`set_desktop_switch`]; until it does, switches stay instant.
static SLIDE: AtomicBool = AtomicBool::new(false);

pub(in crate::inject) fn set_desktop_switch(switch: DesktopSwitch) {
    SLIDE.store(switch == DesktopSwitch::Animated, Ordering::Relaxed);
}

fn desktop_switch() -> DesktopSwitch {
    if SLIDE.load(Ordering::Relaxed) {
        DesktopSwitch::Animated
    } else {
        DesktopSwitch::Instant
    }
}

pub(super) fn previous_desktop() {
    start(Direction::Previous);
}
pub(super) fn next_desktop() {
    start(Direction::Next);
}

fn start(direction: Direction) {
    let Some(lease) = Lease::acquire(&BUSY) else {
        tracing::debug!(?direction, "Space switch already pending — skipped");
        return;
    };
    // Capture the display before scheduling. A moved cursor must not retarget
    // a delayed action to another monitor; `post` checks it again.
    let Some(display_id) = cursor_display() else {
        tracing::warn!(?direction, "Space switch: cursor display unavailable");
        return;
    };
    // Read once: a setting changed mid-switch applies to the next one.
    let switch = desktop_switch();
    let result = space_switch::spawn_ordered(move |gate| {
        let _lease = lease;
        autoreleasepool(|_| {
            let result = Native::new(display_id, switch)
                .and_then(|mut native| space_switch::run(&mut native, direction, gate));
            match result {
                Ok(outcome) => {
                    tracing::debug!(
                        display_id,
                        ?direction,
                        ?switch,
                        ?outcome,
                        "Space switch result"
                    );
                }
                Err(error) => tracing::warn!(
                    display_id,
                    ?direction,
                    ?error,
                    "Space switch unconfirmed — no retry"
                ),
            }
        });
    });
    if let Err(error) = result {
        tracing::warn!(?error, "Space switch preparation failed — no retry");
    }
}

fn cursor_display() -> Option<u32> {
    let event = CGEvent::new(None)?;
    let point = CGEvent::location(Some(&event));
    // Only a mirror set's displays overlap, so every display a point lies
    // on fits here, far above any real mirror set.
    let mut displays = [0; 8];
    let capacity = u32::try_from(displays.len()).ok()?;
    let mut count = 0;
    // SAFETY: the buffer holds `capacity` IDs and count is a valid writable
    // output.
    let error =
        unsafe { CGGetDisplaysWithPoint(point, capacity, displays.as_mut_ptr(), &raw mut count) };
    if error != CGError::Success {
        return None;
    }
    let hits = displays.get(..usize::try_from(count).ok()?)?;
    mirror_set(hits.iter().map(|&display| Quartz.root(display)))
}

/// The one mirror set all of `roots` name, as its root display. A mirror
/// set is one desktop with one row of Spaces, so a cursor on its primary and
/// its mirrors at once still has one target (#2147). No display, or displays
/// of two different sets, fail closed rather than guessing a target.
fn mirror_set(roots: impl IntoIterator<Item = u32>) -> Option<u32> {
    let mut roots = roots.into_iter();
    let root = roots.next().filter(|&root| root != 0)?;
    roots.all(|other| other == root).then_some(root)
}

/// The two questions Quartz answers about a display's mirror set. A seam so
/// [`MirrorSets::root`] is testable without a mirrored display.
trait MirrorSets {
    /// The primary of `display`'s hardware mirror set, or `display` itself
    /// outside one (`CGDisplayPrimaryDisplay`).
    fn primary(&self, display: u32) -> u32;

    /// The display `display` copies, or 0 when it copies none
    /// (`CGDisplayMirrorsDisplay`).
    fn mirrors(&self, display: u32) -> u32;

    /// The display `display`'s mirror set is drawn from, or `display` itself
    /// when it mirrors nothing. A hardware set resolves to its primary first,
    /// then to the display that primary copies, so either answer reporting
    /// the set is enough.
    fn root(&self, display: u32) -> u32 {
        let primary = match self.primary(display) {
            0 => display,
            primary => primary,
        };
        match self.mirrors(primary) {
            0 => primary,
            source => source,
        }
    }
}

/// The live display configuration.
struct Quartz;

impl MirrorSets for Quartz {
    fn primary(&self, display: u32) -> u32 {
        CGDisplay::new(display).primary_display()
    }

    fn mirrors(&self, display: u32) -> u32 {
        CGDisplay::new(display).mirrors_display()
    }
}

struct Observer {
    center: Retained<NSNotificationCenter>,
    token: Retained<ProtocolObject<dyn NSObjectProtocol>>,
}

impl Observer {
    fn new() -> (Self, mpsc::Receiver<()>) {
        let (send, receive) = mpsc::sync_channel(1);
        let workspace = NSWorkspace::sharedWorkspace();
        let center = workspace.notificationCenter();
        let block: RcBlock<dyn Fn(NonNull<NSNotification>)> = RcBlock::new(move |_| {
            // Deliberately coalesce wakeups; the authoritative state is queried
            // after every wake. No locks, blocking, or panics in this callback.
            let _ = send.try_send(());
        });
        // SAFETY: immutable AppKit notification name, exact block ABI, and a
        // Send + Sync sender. A nil queue invokes the block on the posting thread.
        let token = unsafe {
            center.addObserverForName_object_queue_usingBlock(
                Some(NSWorkspaceActiveSpaceDidChangeNotification),
                Some(&workspace),
                None,
                &block,
            )
        };
        (Self { center, token }, receive)
    }
}

impl Drop for Observer {
    fn drop(&mut self) {
        // SAFETY: this token belongs to this center and is removed exactly once.
        unsafe { self.center.removeObserver(self.token.as_ref()) };
    }
}

fn display_uuid(api: &Api, display: u32) -> Result<String, Failure> {
    // SAFETY: dynamically resolved CGDisplayCreateUUIDFromDisplayID accepts
    // a public CGDirectDisplayID and returns a Create-rule CFUUID or null.
    let uuid = NonNull::new(unsafe { (api.display_uuid)(display) }).ok_or(Failure::Unavailable)?;
    // SAFETY: adopt the Create-rule result once; release via CFRetained.
    let uuid = unsafe { CFRetained::from_raw(uuid) };
    Ok(CFUUID::new_string(None, Some(&uuid))
        .ok_or(Failure::Unavailable)?
        .to_string())
}

struct Native {
    api: &'static Api,
    display: u32,
    switch: DesktopSwitch,
    uuid: String,
    started: Instant,
    changed: mpsc::Receiver<()>,
    _observer: Observer,
}

impl Native {
    fn new(display: u32, switch: DesktopSwitch) -> Result<Self, Failure> {
        let api = API.as_ref().ok_or(Failure::Unavailable)?;
        let uuid = display_uuid(api, display)?;
        // Subscribe before the first state query and before any output event.
        let (observer, changed) = Observer::new();
        Ok(Self {
            api,
            display,
            switch,
            uuid,
            started: Instant::now(),
            changed,
            _observer: observer,
        })
    }
}

impl Backend for Native {
    fn state(&mut self) -> Result<SpaceState, Failure> {
        // Drain only an old wakeup BEFORE querying. A notification during or
        // after the query stays queued, including between query and recv_timeout.
        let _ = self.changed.try_recv();
        let state = self.api.state(&self.uuid).ok_or(Failure::Unavailable)?;
        tracing::debug!(display_id = self.display, current = state.current, spaces = ?state.ordered,
            "Space state observed");
        Ok(state)
    }

    fn post(&mut self, direction: Direction, gate: PostGate) -> Result<(), Failure> {
        let output = Output::prepare(self.switch, direction).ok_or(Failure::PostFailed)?;
        if cursor_display() != Some(self.display) {
            return Err(Failure::ContextChanged);
        }
        gate.commit(|| output.post())
    }

    fn elapsed(&self) -> Duration {
        self.started.elapsed()
    }

    fn wait_for_change(&mut self, remaining: Duration) {
        // Deadline wakeup is cleanup/reconciliation, never evidence of success.
        let _ = self.changed.recv_timeout(remaining);
    }
}

/// Every event of one switch. All of them are built before the first is
/// posted, so a failed allocation cannot leave the Dock in an unterminated
/// gesture. The shortcut builds its key edges the same way, when it posts.
enum Output {
    /// Began and Ended at full travel: the Dock switches at once.
    Instant([CFRetained<CGEvent>; 2]),
    /// A slide's frames, each with its time from the first.
    Slide(Vec<(Duration, CFRetained<CGEvent>)>),
    /// The user's enabled Space shortcut, typed as a keyboard types it. The
    /// Dock then slides exactly as it does for the keyboard. `fallback` is
    /// the slide to post instead if a held chord owns the shortcut's key.
    Shortcut {
        shortcut: super::symbolic_hotkey::SpaceShortcut,
        fallback: Vec<(Duration, CFRetained<CGEvent>)>,
    },
}

impl Output {
    fn prepare(switch: DesktopSwitch, direction: Direction) -> Option<Self> {
        match switch {
            DesktopSwitch::Instant => swipe_events(direction).map(Self::Instant),
            DesktopSwitch::Animated => {
                let frames = slide_events(direction)?;
                if let Some(shortcut) = super::symbolic_hotkey::space_shortcut(direction) {
                    return Some(Self::Shortcut {
                        shortcut,
                        fallback: frames,
                    });
                }
                tracing::debug!(?direction, "no usable Space shortcut — sliding");
                Some(Self::Slide(frames))
            }
        }
    }

    /// Post every event, each frame of a slide at its time.
    fn post(&self) {
        match self {
            Self::Instant(events) => {
                for event in events {
                    CGEvent::post(CGEventTapLocation::SessionEventTap, Some(event));
                }
            }
            Self::Slide(frames) => post_slide(frames),
            Self::Shortcut { shortcut, fallback } => {
                if !shortcut.post() {
                    tracing::debug!("Space shortcut not typed — sliding");
                    post_slide(fallback);
                }
            }
        }
    }
}

fn post_slide(frames: &[(Duration, CFRetained<CGEvent>)]) {
    space_switch::pace(
        frames,
        &mut SessionTap {
            origin: Instant::now(),
        },
    );
}

/// Posts a slide's frames to the session event tap on the real clock.
struct SessionTap {
    origin: Instant,
}

impl Pace<CFRetained<CGEvent>> for SessionTap {
    fn now(&self) -> Duration {
        self.origin.elapsed()
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn post(&mut self, event: &CFRetained<CGEvent>) {
        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(event));
    }
}

/// The Dock swipe event layout this macOS reads. The one owner of that
/// version split, for instant switches and slides alike.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DockSwipeLayout {
    /// Private type-30 event fields, through macOS 26.
    Fields,
    /// An `IOHIDEvent` attached to the event, from macOS 27 (#1703).
    HidEvent,
}

static DOCK_SWIPE_LAYOUT: LazyLock<DockSwipeLayout> = LazyLock::new(|| {
    if NSProcessInfo::processInfo()
        .operatingSystemVersion()
        .majorVersion
        >= 27
    {
        DockSwipeLayout::HidEvent
    } else {
        DockSwipeLayout::Fields
    }
});

fn swipe_events(direction: Direction) -> Option<[CFRetained<CGEvent>; 2]> {
    match *DOCK_SWIPE_LAYOUT {
        DockSwipeLayout::HidEvent => hid_swipe_events(direction, natural_scrolling()),
        DockSwipeLayout::Fields => field_swipe_events(direction),
    }
}

fn field_swipe_events(direction: Direction) -> Option<[CFRetained<CGEvent>; 2]> {
    let make = |phase| {
        let event = CGEvent::new(None)?;
        // Establish the private DockControl type before setting its fields,
        // as required by CGEventSetIntegerValueField's API contract. This is
        // type 30 (also private field 55), not the generic Gesture type 29.
        CGEvent::set_type(Some(&event), CGEventType(30));
        // DockSwipe HID kind, horizontal motion, and balanced gesture phases.
        for (field, value) in [(110, 23), (123, 1), (132, phase)] {
            CGEvent::set_integer_value_field(Some(&event), CGEventField(field), value);
        }
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::EventSourceUserData,
            super::super::SYNTHETIC_EVENT_USER_DATA,
        );
        CGEvent::set_double_value_field(Some(&event), CGEventField(124), direction.sign());
        CGEvent::set_double_value_field(Some(&event), CGEventField(129), direction.sign() * 9999.0);
        Some(event)
    };
    // Prepare both phases before posting either: allocation failure cannot
    // leave an unterminated gesture. Send exactly one adjacent-Space swipe.
    Some([make(1)?, make(4)?])
}

/// The events of a slide in `direction`, each with its time from the first.
fn slide_events(direction: Direction) -> Option<Vec<(Duration, CFRetained<CGEvent>)>> {
    let frames = space_switch::slide(direction);
    match *DOCK_SWIPE_LAYOUT {
        DockSwipeLayout::HidEvent => hid_slide_events(&frames, natural_scrolling()),
        DockSwipeLayout::Fields => frames
            .into_iter()
            .map(|frame| Some((frame.at, slide_event(frame)?)))
            .collect(),
    }
}

/// One frame of a slide, in the fields a trackpad's three-finger swipe
/// fills. The layout follows Mac Mouse Fix's `TouchSimulator`, as proposed in
/// #1672.
fn slide_event(frame: SlideFrame) -> Option<CFRetained<CGEvent>> {
    let event = CGEvent::new(None)?;
    CGEvent::set_type(Some(&event), CGEventType(30));
    let phase = i64::from(slide_phase(frame.phase));
    // Dock swipe subtype, horizontal motion, and the phase in both slots the
    // trackpad path fills.
    for (field, value) in [(110, 23), (123, 1), (165, 1), (132, phase), (134, phase)] {
        CGEvent::set_integer_value_field(Some(&event), CGEventField(field), value);
    }
    CGEvent::set_double_value_field(Some(&event), CGEventField(41), 33_231.0);
    CGEvent::set_double_value_field(Some(&event), CGEventField(124), frame.progress);
    // The Dock also reads the progress as raw IEEE-754 f32 bits.
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField(135),
        i64::from(slide_progress_bits(frame.progress)),
    );
    let horizontal = f64::from(f32::from_bits(1));
    CGEvent::set_double_value_field(Some(&event), CGEventField(119), horizontal);
    CGEvent::set_double_value_field(Some(&event), CGEventField(139), horizontal);
    CGEvent::set_integer_value_field(Some(&event), CGEventField(136), 1);
    if frame.phase == SlidePhase::Ended {
        // An emphatic exit velocity toward the progress sign asks the Dock to
        // finish the switch rather than spring back, as the instant switch does.
        let velocity = frame.progress.signum() * 9999.0;
        CGEvent::set_double_value_field(Some(&event), CGEventField(129), velocity);
        CGEvent::set_double_value_field(Some(&event), CGEventField(130), velocity);
    }
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField::EventSourceUserData,
        super::super::SYNTHETIC_EVENT_USER_DATA,
    );
    Some(event)
}

/// A slide phase as the Dock reads it, in both event layouts.
const fn slide_phase(phase: SlidePhase) -> u32 {
    match phase {
        SlidePhase::Began => 1,
        SlidePhase::Changed => 2,
        SlidePhase::Ended => 4,
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "the Dock swipe field stores its progress as IEEE-754 f32 bits"
)]
fn slide_progress_bits(progress: f64) -> u32 {
    (progress as f32).to_bits()
}

// `IOHIDEventFieldBase(type)` is `type << 16`.
const HID_TYPE_VELOCITY: u32 = 9;
const HID_TYPE_DOCK_SWIPE: u32 = 23;
const HID_FIELD_MOTION: u32 = HID_TYPE_DOCK_SWIPE << 16 | 1;
const HID_FIELD_PROGRESS: u32 = HID_TYPE_DOCK_SWIPE << 16 | 2;
const HID_FIELD_FLAVOR: u32 = HID_TYPE_DOCK_SWIPE << 16 | 5;
const HID_FIELD_VELOCITY_X: u32 = HID_TYPE_VELOCITY << 16;
const HID_FIELD_VELOCITY_Y: u32 = HID_TYPE_VELOCITY << 16 | 1;
const HID_MOTION_HORIZONTAL: isize = 1;
const HID_MOTION_VERTICAL: isize = 2;
const HID_FLAVOR_DOCK_PRIMARY: isize = 3;
const HID_PHASE_BEGAN: u32 = 1;
const HID_PHASE_CHANGED: u32 = 2;
const HID_PHASE_ENDED: u32 = 4;
const HID_PHASE_CANCELLED: u32 = 8;
const HID_OPTION_PHASE_SHIFT: u32 = 24;
/// The end speed of a switch the Dock should finish at once.
const FULL_SPEED: f64 = 9999.0;

type SetHidEvent = unsafe extern "C" fn(*const CGEvent, *const c_void);

/// The private pieces a HID-backed DockSwipe needs, resolved once: a pan
/// builds one per frame.
struct HidApi {
    class: &'static AnyClass,
    attach: SetHidEvent,
}

static HID_API: LazyLock<Option<HidApi>> = LazyLock::new(|| {
    let class = AnyClass::get(c"HIDEvent")?;
    let attach = app_services::sky_light_symbol(c"SLEventSetIOHIDEvent")?;
    // SAFETY: the resolved SPI has the `void(CGEventRef, IOHIDEventRef)` ABI.
    let attach = unsafe { std::mem::transmute::<*mut c_void, SetHidEvent>(attach) };
    Some(HidApi { class, attach })
});

fn hid_event(class: &AnyClass, kind: u32) -> Option<Retained<AnyObject>> {
    // SAFETY: `-[HIDEvent initWithType:timestamp:senderID:]` takes (u32, u64, u64).
    unsafe {
        let this: Allocated<AnyObject> = msg_send![class, alloc];
        msg_send![this, initWithType: kind, timestamp: 0_u64, senderID: 0_u64]
    }
}

/// Whether trackpad/mouse scrolling is set to "natural" direction — read
/// fresh on every call since it's a user preference that can change at
/// runtime without restarting the agent. `com.apple.swipescrolldirection`
/// lives in `NSGlobalDomain`, which `standardUserDefaults` already searches
/// as the last entry in its domain list, and is absent (meaning on, the
/// macOS default since 10.7) until the user has touched the Trackpad/Mouse
/// settings pane at least once.
pub(in crate::inject) fn natural_scrolling() -> bool {
    let defaults = NSUserDefaults::standardUserDefaults();
    let key = ns_string!("com.apple.swipescrolldirection");
    defaults.objectForKey(key).is_none() || defaults.boolForKey(key)
}

/// macOS 27 reads the swipe's sign the opposite way from the legacy
/// field-based encoding, and only when natural scrolling is on (the default):
/// with it off, Next/Previous are inverted (#1703, reported against two
/// displays and 13/13 swipes on macOS 27.0.1). The factor that turns a
/// field-encoded progress into the one the attached event carries.
fn hid_sign(natural: bool) -> f64 {
    if natural { -1.0 } else { 1.0 }
}

/// One DockSwipe frame for macOS 27, which ignores the private fields and
/// reads an `IOHIDEvent` attached to the event instead: `motion` picks the
/// horizontal (Spaces) or vertical (Mission Control) swipe, and the end
/// phases carry a child velocity event, which macOS 27 requires. Private
/// fields follow Mac Mouse Fix's event investigation:
/// <https://github.com/noah-nuebling/mac-mouse-fix/commit/f92d2d53a>.
fn hid_swipe_event(
    motion: isize,
    phase: u32,
    progress: f64,
    velocity: f64,
) -> Option<CFRetained<CGEvent>> {
    let HidApi { class, attach } = HID_API.as_ref()?;
    let hid = hid_event(class, HID_TYPE_DOCK_SWIPE)?;
    // SAFETY: private `HIDEvent` setters taking (u32), (NSInteger, u32),
    // (double, u32) and (HIDEvent) respectively.
    unsafe {
        let _: () = msg_send![&*hid, setOptions: phase << HID_OPTION_PHASE_SHIFT];
        let _: () = msg_send![&*hid, setIntegerValue: motion, forField: HID_FIELD_MOTION];
        let _: () =
            msg_send![&*hid, setIntegerValue: HID_FLAVOR_DOCK_PRIMARY, forField: HID_FIELD_FLAVOR];
        let _: () = msg_send![&*hid, setDoubleValue: progress, forField: HID_FIELD_PROGRESS];
        if phase == HID_PHASE_ENDED || phase == HID_PHASE_CANCELLED {
            let child = hid_event(class, HID_TYPE_VELOCITY)?;
            let _: () =
                msg_send![&*child, setDoubleValue: velocity, forField: HID_FIELD_VELOCITY_X];
            let _: () =
                msg_send![&*child, setDoubleValue: velocity, forField: HID_FIELD_VELOCITY_Y];
            let _: () = msg_send![&*hid, appendEvent: &*child];
        }
    }
    let event = CGEvent::new(None)?;
    CGEvent::set_type(Some(&event), CGEventType(30));
    // SAFETY: both objects are live; SkyLight retains the HID event.
    unsafe { attach(&raw const *event, Retained::as_ptr(&hid).cast()) };
    CGEvent::set_integer_value_field(
        Some(&event),
        CGEventField::EventSourceUserData,
        super::super::SYNTHETIC_EVENT_USER_DATA,
    );
    Some(event)
}

/// macOS 27's instant switch: Began and Ended at full travel.
fn hid_swipe_events(direction: Direction, natural: bool) -> Option<[CFRetained<CGEvent>; 2]> {
    let progress = hid_sign(natural) * direction.sign();
    Some([
        hid_swipe_event(HID_MOTION_HORIZONTAL, HID_PHASE_BEGAN, progress, 0.0)?,
        hid_swipe_event(
            HID_MOTION_HORIZONTAL,
            HID_PHASE_ENDED,
            progress,
            progress.signum() * FULL_SPEED,
        )?,
    ])
}

/// macOS 27's slide: every frame carries its cumulative progress in the
/// attached event, as Mac Mouse Fix posts its three-finger swipes on macOS 27.
fn hid_slide_events(
    frames: &[SlideFrame],
    natural: bool,
) -> Option<Vec<(Duration, CFRetained<CGEvent>)>> {
    let sign = hid_sign(natural);
    frames
        .iter()
        .map(|frame| {
            let phase = slide_phase(frame.phase);
            let progress = sign * frame.progress;
            let velocity = if phase == HID_PHASE_ENDED {
                progress.signum() * FULL_SPEED
            } else {
                0.0
            };
            Some((
                frame.at,
                hid_swipe_event(HID_MOTION_HORIZONTAL, phase, progress, velocity)?,
            ))
        })
        .collect()
}

/// Release velocity that makes the Dock run its own settle; onward on a commit
/// so its speed threshold can't snap the release back.
const DOCK_SETTLE_SPEED: f64 = 300.0;
/// Time step of a self-driven settle: the pace a trackpad's own Dock swipe
/// keeps (median 4.2 ms between events, measured on a 120 Hz Mac).
const SETTLE_FRAME: Duration = Duration::from_millis(4);

/// Whole Spaces a pan may land on each side of where it began: toward the
/// previous Spaces (positive progress) and toward the next (negative).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Room {
    previous: u32,
    next: u32,
}

/// Share of the next Space a pan reaches before it hands over to it: the Dock
/// finishes the last stretch itself while the hand keeps moving.
/// ponytail: fixed; move into `PanTuning` if a whole Space feels wrong.
const RELAY_AT: f64 = 0.99;
/// Release speed of a hand-over, so the Dock finishes the switch at once.
const RELAY_SPEED: f64 = FULL_SPEED;
/// How far a pan may stretch toward a side with no Space, as a share of one.
/// ponytail: guessed; tune if the edge feels too stiff or too loose.
const EDGE_STRETCH: f64 = 0.15;
/// Resume following even if the Dock never reports the switch.
const RELAY_TIMEOUT: Duration = Duration::from_millis(1500);

/// The progress a pan may show: up to the hand-over point toward a Space that
/// exists, a short stretch toward one that does not. Beyond the next Space the
/// Dock has nothing to draw, so a fast hand must not post progress past it.
fn reach(offset: f64, span: f64, room: Room) -> f64 {
    let limit = |has_room: bool| span * if has_room { RELAY_AT } else { EDGE_STRETCH };
    offset.clamp(-limit(room.next > 0), limit(room.previous > 0))
}

/// How many Spaces lie on each side of the current one.
fn room_of(state: &SpaceState) -> Option<Room> {
    let index = state.ordered.iter().position(|id| *id == state.current)?;
    Some(Room {
        previous: u32::try_from(index).ok()?,
        next: u32::try_from(state.ordered.len() - 1 - index).ok()?,
    })
}

/// The side (positive: previous) whose neighbouring Space a pan at `offset`
/// has reached far enough to hand over to, if that Space exists.
fn crossed(offset: f64, span: f64, room: Room) -> Option<f64> {
    let has_room = if offset > 0.0 {
        room.previous > 0
    } else {
        room.next > 0
    };
    (offset.abs() >= span * RELAY_AT && has_room).then(|| offset.signum())
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Release {
    phase: u32,
    target: f64,
    /// Settle speed from the tuning, 1 to 100.
    speed: u16,
}

/// A release this long after the hand last moved the pan is no flick: the
/// hand stopped first, which is how a trackpad reads it too.
const FLICK_WINDOW: Duration = Duration::from_millis(100);

/// The pan's motion per frame as it is let go: its last step, or none once the
/// hand has rested longer than [`FLICK_WINDOW`].
fn release_velocity(last_delta: f64, rested: Duration) -> f64 {
    if rested > FLICK_WINDOW {
        0.0
    } else {
        last_delta
    }
}

/// Land on the whole Space the pan is nearest to: the partial Space past the
/// last whole one counts once it reaches the commit distance, or when the pan
/// ends on a flick onward. A pan that lands where it began returns there.
fn release(offset: f64, velocity: f64, span: f64, room: Room, tuning: &PanTuning) -> Release {
    let spaces = offset / span;
    let whole = spaces.trunc();
    let flick = velocity.signum() == offset.signum()
        && velocity.abs() >= f64::from(tuning.flick_threshold_permille) / 1000.0;
    let distance = f64::from(tuning.commit_distance_percent) / 100.0;
    let onward = offset != 0.0 && ((spaces - whole).abs() >= distance || flick);
    let landed = (whole + if onward { offset.signum() } else { 0.0 })
        .clamp(-f64::from(room.next), f64::from(room.previous));
    if landed == 0.0 {
        Release {
            phase: HID_PHASE_CANCELLED,
            target: 0.0,
            speed: tuning.snap_back_speed,
        }
    } else {
        Release {
            phase: HID_PHASE_ENDED,
            target: landed * span,
            speed: tuning.commit_speed,
        }
    }
}

/// Post one pan frame. `sign` turns the pan's progress (positive toward the
/// previous Space, or up) into the sign the attached event carries.
fn post_frame(sign: f64, motion: isize, phase: u32, progress: f64, velocity: f64) {
    if let Some(event) = hid_swipe_event(motion, phase, sign * progress, sign * velocity) {
        CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&event));
    }
}

/// The settle in flight, if any. A new pan takes its gesture over.
static SETTLING: Mutex<Option<Settle>> = Mutex::new(None);

struct Settle {
    abort: Arc<AtomicBool>,
    sign: f64,
    motion: isize,
    /// The display it runs on.
    uuid: String,
    release: Release,
    /// Ends with the progress it stopped at when aborted before it finished,
    /// leaving its gesture open; with `None` once it posted the end.
    thread: JoinHandle<Option<f64>>,
}

impl Settle {
    /// Stop the worker. When it left its gesture open, hand that progress
    /// back to `adopt` it, or end the gesture where it was going.
    fn stop(self, adopt: bool) -> Option<f64> {
        self.abort.store(true, Ordering::Relaxed);
        let open = self.thread.join().ok().flatten()?;
        if adopt {
            return Some(open);
        }
        post_frame(
            self.sign,
            self.motion,
            self.release.phase,
            self.release.target,
            0.0,
        );
        None
    }
}

/// Stop the settle in flight. A new pan on the same axis and display gets the
/// progress of the gesture it leaves open, and carries on with that very
/// gesture — so a hand that grabs a Space still moving can turn it back.
/// Anywhere else the settled gesture ends where it was going.
fn take_settling(motion: isize, uuid: &str) -> Option<f64> {
    let settle = SETTLING.lock().ok()?.take()?;
    let adopt = settle.motion == motion && settle.uuid == uuid;
    settle.stop(adopt)
}

/// Ease the pan to its target over `duration` on its own thread, then post the
/// ending phase there.
fn settle(
    sign: f64,
    motion: isize,
    uuid: String,
    from: f64,
    release: Release,
    duration: Duration,
    frame: Duration,
) {
    // One settle at a time: a second pan (another mouse) ending while one
    // runs ends that one first, so no worker outlives its slot.
    if let Some(running) = SETTLING.lock().ok().and_then(|mut slot| slot.take()) {
        running.stop(false);
    }
    let abort = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&abort);
    let thread = std::thread::spawn(move || {
        let started = Instant::now();
        let mut progress = from;
        loop {
            if flag.load(Ordering::Relaxed) {
                return Some(progress);
            }
            let t = started.elapsed().as_secs_f64() / duration.as_secs_f64();
            if t >= 1.0 {
                break;
            }
            let eased = 1.0 - (1.0 - t).powi(3);
            progress = from + (release.target - from) * eased;
            autoreleasepool(|_| post_frame(sign, motion, HID_PHASE_CHANGED, progress, 0.0));
            std::thread::sleep(frame);
        }
        autoreleasepool(|_| post_frame(sign, motion, release.phase, release.target, 0.0));
        None
    });
    if let Ok(mut slot) = SETTLING.lock() {
        *slot = Some(Settle {
            abort,
            sign,
            motion,
            uuid,
            release,
            thread,
        });
    }
}

/// The DockSwipe motion a pan along `axis` drives.
fn motion_of(axis: PanAxis) -> isize {
    match axis {
        PanAxis::Spaces => HID_MOTION_HORIZONTAL,
        PanAxis::Mission => HID_MOTION_VERTICAL,
    }
}

/// DockSwipe progress that one Space spans on a display with `spaces` Spaces.
fn space_span(spaces: usize) -> f64 {
    #[expect(clippy::cast_precision_loss, reason = "a handful of Spaces")]
    if spaces <= 1 {
        2.0
    } else {
        1.0 + 1.0 / (spaces - 1) as f64
    }
}

/// A live DockSwipe that follows pointer motion. Ends on drop, so the Dock is
/// never left mid-gesture.
pub(in crate::inject) struct Pan {
    axis: PanAxis,
    /// Turns the pan's progress into the sign the attached event carries,
    /// read once per pan from the natural-scrolling setting.
    sign: f64,
    /// Which way a Spaces pan follows the hand: like a trackpad swipe, with
    /// natural scrolling (right is previous) or against it.
    hand: f64,
    /// Progress per raw device count.
    scale: f64,
    /// Progress that one Space spans.
    span: f64,
    room: Room,
    tuning: PanTuning,
    offset: f64,
    last_delta: f64,
    /// When the hand last moved the pan, so a release after a rest is no flick.
    last_motion: Instant,
    pending: f64,
    began: bool,
    done: bool,
    /// The display, to see when a hand-over's switch is done.
    uuid: String,
    /// A hand-over in flight: the Space it left, and when.
    relay: Option<(u64, Instant)>,
}

impl Pan {
    /// See [`DockPan::supported`](crate::DockPan::supported).
    pub(in crate::inject) fn supported() -> bool {
        matches!(*DOCK_SWIPE_LAYOUT, DockSwipeLayout::HidEvent)
            && HID_API.is_some()
            && API.is_some()
    }

    /// Start a pan on the display under the cursor; `None` where
    /// [`Self::supported`] says no, or when the display is unavailable.
    pub(in crate::inject) fn begin(axis: PanAxis, tuning: PanTuning) -> Option<Self> {
        let tuning = tuning.clamped();
        if !Self::supported() {
            return None;
        }
        let api = API.as_ref()?;
        let display_id = cursor_display()?;
        let uuid = display_uuid(api, display_id).ok()?;
        let bounds = CGDisplayBounds(display_id);
        let (span, room, per_point, follow) = match axis {
            PanAxis::Spaces => {
                let state = api.state(&uuid)?;
                let room = room_of(&state)?;
                let span = space_span(state.ordered.len());
                let width = bounds.size.width + f64::from(tuning.space_gap);
                (span, room, span / width, tuning.follow_percent)
            }
            PanAxis::Mission => (
                1.0,
                Room {
                    previous: 1,
                    next: 1,
                },
                1.0 / bounds.size.height,
                tuning.mission_follow_percent,
            ),
        };
        // Taken over only once nothing above can fail: a settle stopped for a
        // pan that never starts would leave its gesture open.
        let carried = take_settling(motion_of(axis), &uuid);
        // A settle that finished its switch while it was stopped moved the
        // current Space: read the room again from there.
        let room = match axis {
            PanAxis::Spaces => api.state(&uuid).as_ref().and_then(room_of).unwrap_or(room),
            PanAxis::Mission => room,
        };
        let natural = natural_scrolling();
        tracing::debug!(?axis, ?room, span, ?carried, natural, "pan began");
        Some(Self {
            axis,
            // The pan counts positive toward the previous Space (or up),
            // against the field encoding's sign for it. macOS 27 flips only a
            // horizontal swipe with natural scrolling: Mission Control opens
            // upward whatever the setting.
            sign: match axis {
                PanAxis::Spaces => -hid_sign(natural),
                PanAxis::Mission => -hid_sign(true),
            },
            hand: if natural { 1.0 } else { -1.0 },
            scale: per_point * f64::from(follow) / 100.0,
            span,
            room,
            tuning,
            offset: carried.unwrap_or(0.0),
            last_delta: 0.0,
            last_motion: Instant::now(),
            pending: 0.0,
            began: carried.is_some(),
            uuid,
            relay: None,
            done: false,
        })
    }

    /// Feed raw device motion (`+x` right, `+y` down). Spaces go the way a
    /// trackpad swipe takes them (see `hand`); Mission Control opens as it
    /// goes up.
    pub(in crate::inject) fn push(&mut self, dx: i32, dy: i32) {
        self.pending += match self.axis {
            PanAxis::Spaces => self.hand * f64::from(dx) * self.scale,
            PanAxis::Mission => -f64::from(dy) * self.scale,
        };
        // The Dock takes no new gesture until a hand-over's switch is done;
        // keep the motion meanwhile and start the next gesture with it.
        if let Some((left, since)) = self.relay {
            let state = API.as_ref().and_then(|api| api.state(&self.uuid));
            let switched = state.as_ref().is_none_or(|state| state.current != left);
            if !switched && since.elapsed() < RELAY_TIMEOUT {
                return;
            }
            // Where the Dock actually landed decides the room from here on.
            if let Some(room) = state.as_ref().and_then(room_of) {
                self.room = room;
            }
            tracing::debug!(
                waited_ms = since.elapsed().as_millis(),
                switched,
                carry = self.pending,
                "pan hand-over done"
            );
            self.relay = None;
        }
        // Every mouse report becomes a frame: a trackpad sends its Dock swipe
        // at least as often, so there is nothing to coalesce.
        self.flush();
    }

    /// Let go: settle at the tuned speed.
    pub(in crate::inject) fn end(mut self) {
        self.finish(true);
    }

    fn motion(&self) -> isize {
        motion_of(self.axis)
    }

    fn flush(&mut self) {
        if self.pending == 0.0 {
            return;
        }
        let wanted = self.offset + std::mem::take(&mut self.pending);
        let shown = match self.axis {
            PanAxis::Spaces => reach(wanted, self.span, self.room),
            PanAxis::Mission => wanted,
        };
        self.last_delta = shown - self.offset;
        self.last_motion = Instant::now();
        self.offset = shown;
        if self.began && self.last_delta == 0.0 {
            return;
        }
        let phase = if self.began {
            HID_PHASE_CHANGED
        } else {
            HID_PHASE_BEGAN
        };
        post_frame(self.sign, self.motion(), phase, self.offset, 0.0);
        self.began = true;
        if self.axis == PanAxis::Spaces
            && let Some(toward) = crossed(self.offset, self.span, self.room)
        {
            self.land_and_go_on(toward, wanted - shown);
        }
    }

    /// The Dock switches at most one Space per gesture, whatever the progress
    /// says. So once the hand is [`RELAY_AT`] of the way to the next Space,
    /// end this gesture onto it and follow on with a new gesture from there.
    /// The stretch the Dock finishes by itself is not charged to the hand.
    fn land_and_go_on(&mut self, toward: f64, carry: f64) {
        let left = API
            .as_ref()
            .and_then(|api| api.state(&self.uuid))
            .map_or(0, |state| state.current);
        post_frame(
            self.sign,
            self.motion(),
            HID_PHASE_ENDED,
            self.offset,
            toward * RELAY_SPEED,
        );
        // What the hand moved past the hand-over point goes on from there.
        self.pending = carry;
        self.offset = 0.0;
        self.began = false;
        self.relay = Some((left, Instant::now()));
    }

    /// Post the ending phase, easing to the target when `animate` and the tuned
    /// speed is below the Dock's own.
    fn finish(&mut self, animate: bool) {
        if std::mem::replace(&mut self.done, true) {
            return;
        }
        // Released during a hand-over: the Dock is already landing on that Space.
        if self.relay.is_some() {
            return;
        }
        self.flush();
        if !self.began {
            return;
        }
        let release = release(
            self.offset,
            release_velocity(self.last_delta, self.last_motion.elapsed()),
            self.span,
            self.room,
            &self.tuning,
        );
        tracing::debug!(
            offset = self.offset,
            last_delta = self.last_delta,
            ?release,
            "pan released"
        );
        let duration =
            Duration::from_millis(u64::from(PanTuning::settle_duration_ms(release.speed)));
        if animate && !duration.is_zero() {
            settle(
                self.sign,
                self.motion(),
                self.uuid.clone(),
                self.offset,
                release,
                duration,
                SETTLE_FRAME,
            );
        } else {
            let velocity = if release.phase == HID_PHASE_ENDED {
                self.offset.signum() * DOCK_SETTLE_SPEED
            } else {
                0.0
            };
            post_frame(
                self.sign,
                self.motion(),
                release.phase,
                self.offset,
                velocity,
            );
        }
    }
}

impl Drop for Pan {
    fn drop(&mut self) {
        self.finish(false);
    }
}

type Dictionary = CFDictionary<CFString, CFType>;
type MainConnection = unsafe extern "C" fn() -> c_int;
type CopySpaces = unsafe extern "C" fn(c_int) -> *mut CFArray;
type CurrentSpace = unsafe extern "C" fn(c_int, *const CFString) -> u64;
type DisplayUuid = unsafe extern "C" fn(u32) -> *mut CFUUID;

struct Api {
    connection: MainConnection,
    spaces: CopySpaces,
    current: CurrentSpace,
    display_uuid: DisplayUuid,
}

static API: LazyLock<Option<Api>> = LazyLock::new(|| {
    let connection = app_services::sky_light_symbol(c"SLSMainConnectionID")?;
    let spaces = app_services::sky_light_symbol(c"SLSCopyManagedDisplaySpaces")?;
    let current = app_services::sky_light_symbol(c"SLSManagedDisplayGetCurrentSpace")?;
    let display_uuid = app_services_symbol(c"CGDisplayCreateUUIDFromDisplayID")?;
    // SAFETY: the resolved SPI has the int(void) C ABI.
    let connection = unsafe { std::mem::transmute::<*mut c_void, MainConnection>(connection) };
    // SAFETY: the resolved SPI has the CFArrayRef(int) C ABI and Copy ownership.
    let spaces = unsafe { std::mem::transmute::<*mut c_void, CopySpaces>(spaces) };
    // SAFETY: the resolved SPI has the uint64_t(int, CFStringRef) C ABI.
    let current = unsafe { std::mem::transmute::<*mut c_void, CurrentSpace>(current) };
    // SAFETY: the resolved SPI has the CFUUIDRef(uint32_t) C ABI and Create ownership.
    let display_uuid = unsafe { std::mem::transmute::<*mut c_void, DisplayUuid>(display_uuid) };
    Some(Api {
        connection,
        spaces,
        current,
        display_uuid,
    })
});

impl Api {
    fn state(&self, uuid: &str) -> Option<SpaceState> {
        // SAFETY: resolved read-only SPI with no arguments.
        let connection = unsafe { (self.connection)() };
        if connection == 0 {
            return None;
        }
        // SAFETY: connection belongs to this process; Copy result is owned or null.
        let spaces = NonNull::new(unsafe { (self.spaces)(connection) })?;
        // SAFETY: adopt the Copy-rule result once.
        let spaces = unsafe { CFRetained::from_raw(spaces) };
        // SAFETY: SLSCopyManagedDisplaySpaces returns a CF-object array; each
        // element and dictionary value is runtime-downcast before use.
        let displays = unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(spaces) };
        // With separate Spaces disabled, WindowServer returns a single "Main"
        // record. Use that record, never an arbitrary other monitor's UUID.
        let single_display = displays.len() == 1;
        let mut selected = None;
        // #1086: several reports of "Space switch unconfirmed" came from
        // multi-display setups with "Displays have separate Spaces" off
        // (the default) — a configuration this match was never observed
        // against. Log every candidate's identifier so a debug run from an
        // affected setup can show what WindowServer actually reports there,
        // rather than guessing at the private SPI's undocumented shape.
        let mut seen = Vec::new();
        for value in displays {
            let display = dictionary(value)?;
            let identifier = get(&display, "Display Identifier")?
                .downcast::<CFString>()
                .ok()?;
            let name = identifier.to_string();
            let matched = name == uuid || (single_display && name == "Main");
            seen.push((name.clone(), matched));
            if !matched {
                continue;
            }
            if selected.is_some() {
                return None;
            }
            let spaces = array(get(&display, "Spaces")?)?;
            let ordered = spaces
                .into_iter()
                .map(|space| {
                    let space = dictionary(space)?;
                    // Unknown/system-only Space kinds must not be skipped: skipping
                    // would turn an adjacent gesture into a wrong-target request.
                    if !matches!(number(&space, "type")?, 0 | 4) {
                        return None;
                    }
                    number(&space, "id64")
                })
                .collect::<Option<Vec<_>>>()?;
            // SAFETY: identifier is a live CFString returned for this connection.
            let current = unsafe { (self.current)(connection, &raw const *identifier) };
            selected = Some(SpaceState {
                display: name,
                current,
                ordered,
            });
        }
        if selected.is_none() {
            tracing::debug!(
                uuid,
                single_display,
                candidates = ?seen,
                "Space state: no display matched the cursor's UUID"
            );
        }
        selected
    }
}

fn dictionary(value: CFRetained<CFType>) -> Option<CFRetained<Dictionary>> {
    let value = value.downcast::<CFDictionary>().ok()?;
    // SAFETY: managed-display/Space dictionaries use CFString keys and CF values.
    Some(unsafe { CFRetained::cast_unchecked::<Dictionary>(value) })
}

fn array(value: CFRetained<CFType>) -> Option<CFRetained<CFArray<CFType>>> {
    let value = value.downcast::<CFArray>().ok()?;
    // SAFETY: the Spaces list contains CF objects, individually downcast above.
    Some(unsafe { CFRetained::cast_unchecked::<CFArray<CFType>>(value) })
}

fn get(info: &Dictionary, key: &'static str) -> Option<CFRetained<CFType>> {
    info.get(&CFString::from_static_str(key))
}

fn number(info: &Dictionary, key: &'static str) -> Option<u64> {
    u64::try_from(get(info, key)?.downcast::<CFNumber>().ok()?.as_i64()?).ok()
}

#[cfg(test)]
mod tests;
