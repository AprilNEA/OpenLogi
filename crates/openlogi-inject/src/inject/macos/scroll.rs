//! Synthetic scroll on macOS: the one-tick scroll actions, the fractional wheel, and the continuous smooth-scroll phases.

use crate::inject::{QuantizedScroll, ScrollQuantizer, SmoothScrollPhase};
use core_graphics::event::{CGEvent, EventField, ScrollEventUnit};
use objc2::AnyThread;
use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSEvent, NSEventModifierFlags};
use objc2_foundation::{NSUserDefaults, ns_string};
use openlogi_core::binding::ScrollDirection;
use openlogi_core::config::KeyModifiers;
use openlogi_core::scroll::ScrollDelta;
use std::sync::{LazyLock, Mutex};

use super::event::SyntheticEvent;

// Ordinary and smoothed pixel streams keep independent fractional remainders;
// merging them would let one stream's fraction change the other's next event.
static PIXEL_SCROLL_QUANTIZER: LazyLock<Mutex<ScrollQuantizer>> =
    LazyLock::new(|| Mutex::new(ScrollQuantizer::default()));
static SMOOTH_SCROLL_QUANTIZER: LazyLock<Mutex<ScrollQuantizer>> =
    LazyLock::new(|| Mutex::new(ScrollQuantizer::default()));
static WHEEL_TICK_QUANTIZER: LazyLock<Mutex<ScrollQuantizer>> =
    LazyLock::new(|| Mutex::new(ScrollQuantizer::default()));

const POINTS_PER_LINE: i32 = 10;

// `core-graphics` 0.25 does not expose these `CGEventTypes.h` fields.
const SCROLL_PHASE: u32 = 99; // kCGScrollWheelEventScrollPhase
const MOMENTUM_PHASE: u32 = 123; // kCGScrollWheelEventMomentumPhase

// The private window-server type field, and the type it gives a wheel event
// that zooms the screen (WebKit's `CoreGraphicsTestSPI.h`). `core-graphics`
// models `CGEventType` as a closed enum without it, so the type is written
// through the field, and a stamped event is never read back with `get_type`.
const EVENT_TYPE: u32 = 55; // kCGSEventTypeField
const ZOOM_EVENT_TYPE: i64 = 28; // kCGSEventZoom

/// A hardware wheel zooms the screen while the keys held match Accessibility
/// Zoom's scroll gesture; a scroll event posted at the HID tap does not, so
/// the gesture stopped working whenever the wheel was diverted (#2383). The
/// injector therefore posts a zoom itself, as Logi Options+ does for its own
/// wheel output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WheelEventKind {
    Scroll,
    Zoom,
}

impl WheelEventKind {
    fn current() -> Self {
        Self::for_modifiers(NSEvent::modifierFlags_class())
    }

    /// The kind the modifiers `held` make of a wheel event.
    fn for_modifiers(held: NSEventModifierFlags) -> Self {
        // Plain scrolling never reads the preferences.
        if !held.intersects(ZoomGesture::KEYS) {
            return Self::Scroll;
        }
        // Posting runs on worker and hook threads with no pool of their own.
        autoreleasepool(|_| match ZoomGesture::read() {
            Some(gesture) if gesture.engaged_by(held) => Self::Zoom,
            _ => Self::Scroll,
        })
    }

    /// Runs once the scroll fields are set: a zoom carries the same deltas a scroll
    /// does.
    fn stamp(self, event: &CGEvent) {
        if self == Self::Zoom {
            event.set_integer_value_field(EVENT_TYPE, ZOOM_EVENT_TYPE);
        }
    }
}

/// Whether a wheel event carrying `event_flags` (its `CGEventFlags` bits)
/// zooms the screen: the gesture Accessibility Zoom is configured with is
/// engaged by the modifiers the event itself records.
///
/// Software scroll inversion leaves those turns alone. Options+ reverses wheel
/// scrolling and still zooms the direction Accessibility Zoom expects, because
/// the zoom is read from the same signal the reversal would flip. The event's
/// own flags are what the window server judges it by, and reading them needs
/// no query of the live modifier state from the capture thread.
#[must_use]
pub fn zoom_gesture_engaged_by(event_flags: u64) -> bool {
    // The device-independent modifier bits share one layout in `CGEventFlags`
    // and `NSEventModifierFlags`.
    let held = usize::try_from(event_flags).map_or_else(
        |_| NSEventModifierFlags::empty(),
        NSEventModifierFlags::from_bits_truncate,
    );
    WheelEventKind::for_modifiers(held) == WheelEventKind::Zoom
}

/// [`zoom_gesture_engaged_by`] for a wheel report that comes with no event of
/// its own, judged by the keys `held`.
#[must_use]
pub fn zoom_gesture_engaged_while(held: KeyModifiers) -> bool {
    let KeyModifiers {
        shift,
        control,
        option,
        command,
    } = held;
    let held = [
        (shift, NSEventModifierFlags::Shift),
        (control, NSEventModifierFlags::Control),
        (option, NSEventModifierFlags::Option),
        (command, NSEventModifierFlags::Command),
    ]
    .into_iter()
    .filter_map(|(down, flag)| down.then_some(flag))
    .fold(NSEventModifierFlags::empty(), |all, flag| all | flag);
    WheelEventKind::for_modifiers(held) == WheelEventKind::Zoom
}

/// Accessibility Zoom's "Use scroll gesture with modifier keys to zoom".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ZoomGesture {
    modifiers: NSEventModifierFlags,
}

impl ZoomGesture {
    /// The keys Zoom compares; Caps Lock and the device-dependent bits take
    /// no part.
    const KEYS: NSEventModifierFlags = NSEventModifierFlags::Shift
        .union(NSEventModifierFlags::Control)
        .union(NSEventModifierFlags::Option)
        .union(NSEventModifierFlags::Command)
        .union(NSEventModifierFlags::Function);

    /// `None` while the gesture is off. Read on each use, so a change in System
    /// Settings applies without restarting the agent.
    fn read() -> Option<Self> {
        let defaults = NSUserDefaults::initWithSuiteName(
            NSUserDefaults::alloc(),
            Some(ns_string!("com.apple.universalaccess")),
        )?;
        if !defaults.boolForKey(ns_string!("closeViewScrollWheelToggle")) {
            return None;
        }
        let key = ns_string!("closeViewScrollWheelModifiersInt");
        // Zoom uses Control until another modifier is picked in Settings.
        let saved = if defaults.objectForKey(key).is_some() {
            NSEventModifierFlags::from_bits_truncate(
                usize::try_from(defaults.integerForKey(key)).ok()?,
            )
        } else {
            NSEventModifierFlags::Control
        };
        Self::with_modifiers(saved)
    }

    fn with_modifiers(saved: NSEventModifierFlags) -> Option<Self> {
        let modifiers = saved.intersection(Self::KEYS);
        (!modifiers.is_empty()).then_some(Self { modifiers })
    }

    /// Exactly the gesture's modifiers, as with a hardware wheel — another modifier
    /// on top scrolls instead.
    fn engaged_by(self, held: NSEventModifierFlags) -> bool {
        held.intersection(Self::KEYS) == self.modifiers
    }
}

/// A phaseless event stands in for a wheel's and zooms as one would; a
/// phased event is a gesture whose phases an app must see, and stays a
/// scroll.
fn post_wheel_event(event: &SyntheticEvent, phase: Option<SmoothScrollPhase>) {
    if phase.is_none() {
        WheelEventKind::current().stamp(event);
    }
    event.post();
}

pub(super) fn dispatch_scroll(direction: ScrollDirection) {
    let (horizontal, vertical) = direction.components(3);
    if let Some(event) = SyntheticEvent::scroll(ScrollEventUnit::PIXEL, vertical, horizontal) {
        post_wheel_event(&event, None);
    }
}

pub(in crate::inject) fn post_scroll(delta: ScrollDelta) {
    if let ScrollDelta::WheelTicks { x, y } = delta {
        if let Some(event) = wheel_scroll_event(x, y, wheel_ticks(x, y), None) {
            post_wheel_event(&event, None);
        }
        return;
    }

    post_continuous_scroll(delta, None, &PIXEL_SCROLL_QUANTIZER);
}

pub(in crate::inject) fn post_smooth_scroll(delta: ScrollDelta) {
    post_continuous_scroll(delta, None, &SMOOTH_SCROLL_QUANTIZER);
}

pub(in crate::inject) fn post_phased_scroll(delta: ScrollDelta, phase: SmoothScrollPhase) {
    post_continuous_scroll(delta, Some(phase), &SMOOTH_SCROLL_QUANTIZER);
}

/// Phaseless is the default for smoothed wheel output (see
/// [`SmoothScrollPhase`]). A phase is stamped only where a gesture is the
/// point, such as a horizontal swipe AppKit's recognisers must see.
fn post_continuous_scroll(
    delta: ScrollDelta,
    phase: Option<SmoothScrollPhase>,
    quantizer: &Mutex<ScrollQuantizer>,
) {
    let delta = frame_distance(delta, phase);
    if let ScrollDelta::WheelTicks { x, y } = delta {
        if phase.is_none() && x == 0.0 && y == 0.0 {
            return;
        }
        if let Some(event) = wheel_scroll_event(x, y, wheel_ticks(x, y), phase) {
            post_wheel_event(&event, phase);
        }
        return;
    }

    let Ok(mut quantizer) = quantizer.lock() else {
        tracing::warn!("macOS scroll quantizer mutex poisoned");
        return;
    };
    let delta = quantizer.quantize(delta, 1.0);
    drop(quantizer);

    // Sub-pixel frames quantize to zero; posting a phaseless one would only
    // flood the event stream. A phased zero-distance frame still carries its
    // phase, and a gesture's Ended or Cancelled must always arrive.
    if phase.is_none() && delta == QuantizedScroll::default() {
        return;
    }
    if let Some(event) = continuous_scroll_event(delta, phase) {
        post_wheel_event(&event, phase);
    }
}

/// AppKit completes a phased gesture (a row swipe) only from pixel events: on
/// line ticks it starts the swipe and snaps it back. A phased frame's wheel
/// ticks therefore become pixels at the points per line the continuous fields
/// carry.
fn frame_distance(delta: ScrollDelta, phase: Option<SmoothScrollPhase>) -> ScrollDelta {
    match delta {
        ScrollDelta::WheelTicks { x, y } if phase.is_some() => {
            let points = f64::from(POINTS_PER_LINE);
            ScrollDelta::pixels(x * points, y * points)
        }
        _ => delta,
    }
}

fn continuous_scroll_event(
    delta: QuantizedScroll,
    phase: Option<SmoothScrollPhase>,
) -> Option<SyntheticEvent> {
    let event = SyntheticEvent::scroll(ScrollEventUnit::PIXEL, delta.y, delta.x)?;
    set_continuous_scroll_fields(&event, delta);
    set_scroll_phase(&event, phase);
    Some(event)
}

/// Carries the fraction to the next event so the ticks of a stream add up to
/// its distance.
fn wheel_ticks(x: f64, y: f64) -> QuantizedScroll {
    let Ok(mut quantizer) = WHEEL_TICK_QUANTIZER.lock() else {
        tracing::warn!("macOS wheel-tick quantizer mutex poisoned");
        return QuantizedScroll::default();
    };
    quantizer.quantize(ScrollDelta::wheel_ticks(x, y), 1.0)
}

/// The signed 16.16 line distance keeps the fractional part instead of rounding
/// to whole lines.
///
/// `ticks` fills the integer line delta, which a device's wheel events always
/// carry: Chromium reads it — not the fixed-point distance — as the event's
/// `wheel_ticks` (`WebMouseWheelEventBuilder::Build`), and Blink derives the
/// legacy `wheelDelta` VS Code scrolls by from it, so a zero there leaves VS
/// Code still. It is written before the fixed-point delta so the fractional
/// distance every other reader uses stays the canonical one.
fn wheel_scroll_event(
    x: f64,
    y: f64,
    ticks: QuantizedScroll,
    phase: Option<SmoothScrollPhase>,
) -> Option<SyntheticEvent> {
    let event = SyntheticEvent::scroll(ScrollEventUnit::LINE, 0, 0)?;
    event.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1, ticks.y.into());
    event.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2, ticks.x.into());
    event.set_double_value_field(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1, y);
    event.set_double_value_field(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_2, x);
    event.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS, 0);
    set_scroll_phase(&event, phase);
    Some(event)
}

fn set_scroll_phase(event: &CGEvent, phase: Option<SmoothScrollPhase>) {
    if let Some(phase) = phase {
        event.set_integer_value_field(SCROLL_PHASE, scroll_phase_value(phase));
        event.set_integer_value_field(MOMENTUM_PHASE, 0);
    }
}

const fn scroll_phase_value(phase: SmoothScrollPhase) -> i64 {
    match phase {
        SmoothScrollPhase::Began => 1,
        SmoothScrollPhase::Changed => 2,
        SmoothScrollPhase::Ended => 4,
        SmoothScrollPhase::Cancelled => 8,
    }
}

fn set_continuous_scroll_fields(event: &CGEvent, delta: QuantizedScroll) {
    event.set_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS, 1);
    set_continuous_axis(
        event,
        delta.y,
        EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1,
        EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1,
        EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_1,
    );
    set_continuous_axis(
        event,
        delta.x,
        EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2,
        EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_2,
        EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_2,
    );
}

fn set_continuous_axis(
    event: &CGEvent,
    points: i32,
    line_field: u32,
    fixed_field: u32,
    point_field: u32,
) {
    const FIXED_POINT_SCALE: i64 = 1 << 16;
    let per_line = i64::from(POINTS_PER_LINE);
    let points = i64::from(points);
    // Write order is load-bearing: a scroll CGEvent keeps one canonical
    // distance, and writing the coarse integer *line* field makes it the
    // canonical value — the point delta is then re-derived from it at 8
    // points per line, discarding pixel precision (measured on macOS 15.7:
    // frames under 10 points arrived as zero and the rest quantized to
    // 8-point steps). Writing the point delta last keeps it authoritative.
    event.set_integer_value_field(line_field, points / per_line);
    event.set_integer_value_field(fixed_field, points * FIXED_POINT_SCALE / per_line);
    event.set_integer_value_field(point_field, points);
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_graphics::event::CGEventType;

    fn horizontal(x: i32) -> QuantizedScroll {
        QuantizedScroll { x, y: 0 }
    }

    /// A phase declares a trackpad gesture to AppKit/WebKit.
    #[test]
    fn smoothed_wheel_events_carry_no_phase() {
        let event = continuous_scroll_event(horizontal(10), None).expect("a scroll event");
        assert_eq!(event.get_integer_value_field(SCROLL_PHASE), 0);
        assert_eq!(
            event.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS),
            1
        );
    }

    /// Without the phases, terminal zero-distance frames included, swipe
    /// recognisers never see a gesture.
    #[test]
    fn phased_gesture_events_carry_every_phase() {
        for (phase, delta, expected) in [
            (SmoothScrollPhase::Began, horizontal(10), 1),
            (SmoothScrollPhase::Changed, horizontal(-10), 2),
            (SmoothScrollPhase::Ended, horizontal(0), 4),
            (SmoothScrollPhase::Cancelled, horizontal(0), 8),
        ] {
            let event = continuous_scroll_event(delta, Some(phase)).expect("a scroll event");
            assert_eq!(
                event.get_integer_value_field(SCROLL_PHASE),
                expected,
                "{phase:?}"
            );
            assert_eq!(event.get_integer_value_field(MOMENTUM_PHASE), 0);
            assert_eq!(
                event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
                crate::SYNTHETIC_EVENT_USER_DATA
            );
        }
    }

    /// AppKit snaps a row swipe back on line ticks.
    #[test]
    fn phased_wheel_ticks_go_out_as_pixels() {
        let ticks = ScrollDelta::wheel_ticks(-1.5, 0.25);
        for phase in [
            SmoothScrollPhase::Began,
            SmoothScrollPhase::Changed,
            SmoothScrollPhase::Ended,
            SmoothScrollPhase::Cancelled,
        ] {
            assert_eq!(
                frame_distance(ticks, Some(phase)),
                ScrollDelta::pixels(-15.0, 2.5),
                "{phase:?}"
            );
        }
        let ended = Some(SmoothScrollPhase::Ended);
        assert_eq!(
            frame_distance(ScrollDelta::wheel_ticks(0.0, 0.0), ended),
            ScrollDelta::pixels(0.0, 0.0)
        );
        assert_eq!(frame_distance(ticks, None), ticks);
        let pixels = ScrollDelta::pixels(3.0, -4.0);
        assert_eq!(frame_distance(pixels, ended), pixels);
    }

    #[test]
    fn wheel_event_preserves_fractional_distance_when_phased() {
        let fields = [
            EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1,
            EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_2,
        ];
        let phaseless = wheel_scroll_event(-0.025, 0.05, QuantizedScroll::default(), None)
            .expect("a wheel event");
        let before = fields.map(|field| phaseless.get_double_value_field(field));
        assert!((before[0] - 0.05).abs() < 1.0e-4);
        assert!((before[1] + 0.025).abs() < 1.0e-4);
        assert_eq!(phaseless.get_integer_value_field(SCROLL_PHASE), 0);

        let phased = wheel_scroll_event(
            -0.025,
            0.05,
            QuantizedScroll::default(),
            Some(SmoothScrollPhase::Changed),
        )
        .expect("a wheel event");
        let after = fields.map(|field| phased.get_double_value_field(field));
        assert!((after[0] - before[0]).abs() < f64::EPSILON);
        assert!((after[1] - before[1]).abs() < f64::EPSILON);
        assert_eq!(
            phased.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS),
            0
        );
        assert_eq!(
            phased.get_integer_value_field(SCROLL_PHASE),
            scroll_phase_value(SmoothScrollPhase::Changed)
        );
        assert_eq!(
            phased.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
            crate::SYNTHETIC_EVENT_USER_DATA
        );
    }

    #[test]
    fn wheel_event_carries_integer_ticks_beside_fractional_distance() {
        // Neither the rounded (-1, 2) nor the truncated (0, 1) distance, so
        // the test fails if writing the fixed-point fields replaces the
        // carried ticks with ones derived from the distance.
        let ticks = QuantizedScroll { x: -2, y: 3 };
        let event = wheel_scroll_event(-0.75, 1.6, ticks, None).expect("a wheel event");
        assert_eq!(
            event.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1),
            3
        );
        assert_eq!(
            event.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2),
            -2
        );
        let y =
            event.get_double_value_field(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1);
        let x =
            event.get_double_value_field(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_2);
        assert!((y - 1.6).abs() < 1.0e-4, "{y}");
        assert!((x + 0.75).abs() < 1.0e-4, "{x}");
    }

    #[test]
    fn zoom_gesture_engages_on_exactly_its_modifiers() {
        use NSEventModifierFlags as M;
        let control = ZoomGesture::with_modifiers(M::Control).expect("Control is a Zoom key");
        for (held, zooms) in [
            (M::Control, true),
            (M::Control | M::CapsLock, true),
            (M::Control | M::NumericPad, true),
            (M::empty(), false),
            (M::Option, false),
            (M::Control | M::Shift, false),
            (M::Control | M::Command, false),
            (M::Control | M::Function, false),
        ] {
            assert_eq!(control.engaged_by(held), zooms, "{held:?}");
        }

        let chord =
            ZoomGesture::with_modifiers(M::Control | M::Option).expect("both are Zoom keys");
        assert!(chord.engaged_by(M::Control | M::Option));
        assert!(!chord.engaged_by(M::Control));
        assert!(!chord.engaged_by(M::Option));

        assert_eq!(
            ZoomGesture::with_modifiers(M::Command | M::CapsLock),
            ZoomGesture::with_modifiers(M::Command)
        );
        assert_eq!(ZoomGesture::with_modifiers(M::CapsLock), None);
        assert_eq!(ZoomGesture::with_modifiers(M::empty()), None);
    }

    /// Core Graphics converts a 16.16 field to a double only for a scroll's type,
    /// so the zoom's fixed-point distance is checked as stored.
    #[test]
    fn zoom_stamp_retypes_wheel_events_and_keeps_their_deltas() {
        let ticks = QuantizedScroll { x: 0, y: 2 };
        let scroll = wheel_scroll_event(0.0, 1.5, ticks, None).expect("a wheel event");
        WheelEventKind::Scroll.stamp(&scroll);
        assert_eq!(
            scroll.get_integer_value_field(EVENT_TYPE),
            i64::from(CGEventType::ScrollWheel as u32)
        );

        let zoom = wheel_scroll_event(0.0, 1.5, ticks, None).expect("a wheel event");
        WheelEventKind::Zoom.stamp(&zoom);
        assert_eq!(zoom.get_integer_value_field(EVENT_TYPE), ZOOM_EVENT_TYPE);
        assert_eq!(
            zoom.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1),
            2
        );
        assert_eq!(
            zoom.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1),
            3 << 15,
            "1.5 lines in 16.16"
        );
        assert_eq!(
            zoom.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
            crate::SYNTHETIC_EVENT_USER_DATA
        );

        let pixels =
            continuous_scroll_event(QuantizedScroll { x: 0, y: 12 }, None).expect("a scroll event");
        WheelEventKind::Zoom.stamp(&pixels);
        assert_eq!(pixels.get_integer_value_field(EVENT_TYPE), ZOOM_EVENT_TYPE);
        assert_eq!(
            pixels.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_1),
            12
        );
    }
}
