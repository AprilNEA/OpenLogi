//! Translation of a tapped `CGEvent` into the crate's [`MouseEvent`] and
//! [`KeyEvent`] vocabulary: buttons, scroll deltas in the three encodings
//! macOS attaches to an axis, pointer deltas, and modifier flags.
//!
//! This runs inside the tap callback. Device identity comes from
//! [`super::sender`], which caches its registry walk per device.

use std::cell::RefCell;
use std::time::Instant;

use core_graphics::event::{CGEvent, CGEventField, CGEventFlags, CGEventType, EventField};
use openlogi_core::config::FunctionKey;
use tracing::debug;

use super::hid_watch::WheelEvidence;
use super::sender::{SenderDeviceInfo, event_sender_id, sender_device_info};
use super::senderless_button::{ButtonSender, SenderlessButtonResolver};
use crate::{ButtonId, KeyEvent, KeyModifiers, MouseEvent, ScrollDelta};

/// The numbering is Logi's convention. 5 is HID button 6, which a G-series
/// mouse in host mode sends for its G6.
fn button_number_to_id(n: i64) -> Option<ButtonId> {
    match n {
        0 => Some(ButtonId::LeftClick),
        1 => Some(ButtonId::RightClick),
        2 => Some(ButtonId::MiddleClick),
        3 => Some(ButtonId::Back),
        4 => Some(ButtonId::Forward),
        5 => Some(ButtonId::G6),
        _ => None,
    }
}

/// What a held button's press resolved to.
struct HeldSource {
    button: ButtonId,
    device: Option<crate::EventDevice>,
    /// The press named no device, so `device` is whichever last moved.
    guessed: bool,
}

thread_local! {
    /// Keyed by HID sender id.
    ///
    /// Some devices produce `CGEvent`s with no backing `IOHIDEvent` for a
    /// subset of their event types: a Bluetooth-direct MX Anywhere 3 attributes
    /// its Left/Right clicks and pointer moves normally, but every
    /// `OtherMouseDown`/`OtherMouseUp` (middle, back, forward) arrives with
    /// `CGEventCopyIOHIDEvent` returning null. Those events would otherwise be
    /// unattributable, and the remap policy fails closed on macOS — so the
    /// middle button silently does nothing.
    ///
    /// The attribution does not expire: a mouse left still for any length of
    /// time is still the device under the user's hand, and any other pointing
    /// device that moves replaces it, so the remap policy judges that device.
    static LAST_ATTRIBUTION: RefCell<Option<(u64, crate::EventDevice)>> =
        const { RefCell::new(None) };

    /// The identity each held button's press resolved to, so its release is
    /// judged as the same device even if another device moved in between.
    static HELD_SOURCES: RefCell<Vec<HeldSource>> = const { RefCell::new(Vec::new()) };

    /// The Logitech wheel the last wheel scroll with a resolved sender came
    /// from, and when: what a wheel scroll from a sender still being looked up
    /// is taken to be when that model connected again since, and never
    /// otherwise.
    static LAST_WHEEL: RefCell<Option<(Instant, crate::EventDevice)>> =
        const { RefCell::new(None) };
}

/// Whether two identities name the same model: what the HID watcher reads
/// off a device and what the sender walk reads off its parents agree on the
/// ids, if not always on the name.
fn same_model(a: &crate::EventDevice, b: &crate::EventDevice) -> bool {
    a.vendor_id == b.vendor_id && a.product_id == b.product_id
}

/// Remember `device` as the last wheel, when it is a Logitech one.
fn note_wheel(device: &crate::EventDevice, trackpad: bool) {
    if !trackpad && crate::source_is_remappable(Some(device)) {
        LAST_WHEEL.with_borrow_mut(|wheel| *wheel = Some((Instant::now(), device.clone())));
    }
}

/// The device a wheel scroll from `sender` came from, and whether it is a
/// trackpad scroll; `phased` is whether the event carries a gesture or
/// momentum phase. `lookup` resolves a sender id; `evidence` reports what the
/// HID watcher saw since the time it is given.
///
/// Two kinds of hardware scroll arrive with a sender that names no device: a
/// mouse back from a sleep or reconnect returns under a new sender id whose
/// registry walk can take hundreds of milliseconds, and macOS 27 reports some
/// with sender id zero. Unattributed, neither would be reversed. A phaseless
/// one is a wheel's (trackpads and Magic Mouse phase theirs), and is
/// attributed in order of evidence:
///
/// 1. the one mouse the HID watcher just saw turn its wheel — unless the sender
///    is still being looked up and that mouse is the last Logitech wheel, not
///    seen connecting again since: its own sender is resolved, so the movement
///    belongs to an earlier scroll of its own;
/// 2. for a sender still being looked up — never sender zero, which has no
///    lookup to finish — the last Logitech wheel, but only when the watcher
///    saw that model connect again since and no other model did: a mouse back
///    from sleep is a new sender, and so is a second mouse used for the first
///    time, and only the first one arrives. No arrival seen — the watcher is
///    busy or slower than the scroll — attributes nothing.
fn wheel_source(
    sender: Option<u64>,
    phased: bool,
    lookup: impl FnOnce(u64) -> Option<SenderDeviceInfo>,
    evidence: impl FnOnce(Option<Instant>) -> WheelEvidence,
) -> (Option<crate::EventDevice>, bool) {
    // No HID event behind it: software posted it.
    let Some(sender) = sender else {
        return (None, phased);
    };
    if sender != 0
        && let Some(info) = lookup(sender)
    {
        note_wheel(&info.event_device, info.is_trackpad);
        return (Some(info.event_device), info.is_trackpad);
    }
    if phased {
        return (None, phased);
    }
    let last = LAST_WHEEL.with_borrow(Clone::clone);
    let evidence = evidence(last.as_ref().map(|(at, _)| *at));
    let already_resolved = |moved: &crate::EventDevice| {
        sender != 0
            && last
                .as_ref()
                .is_some_and(|(_, wheel)| same_model(wheel, moved))
            && !evidence
                .arrived
                .iter()
                .any(|arrived| same_model(arrived, moved))
    };
    if let Some(moved) = evidence.moved.filter(|moved| !already_resolved(moved)) {
        let trackpad = moved.is_trackpad_like();
        return (Some(moved), trackpad);
    }
    match last {
        Some((_, wheel))
            if sender != 0
                && !evidence.arrived.is_empty()
                && evidence
                    .arrived
                    .iter()
                    .all(|arrived| same_model(arrived, &wheel)) =>
        {
            (Some(wheel), false)
        }
        _ => (None, false),
    }
}

fn remember_attribution(sender: u64, device: &crate::EventDevice) {
    LAST_ATTRIBUTION.with_borrow_mut(|slot| *slot = Some((sender, device.clone())));
}

fn last_attribution() -> Option<crate::EventDevice> {
    LAST_ATTRIBUTION.with_borrow(|slot| slot.as_ref().map(|(_, device)| device.clone()))
}

/// Called from the pointer-move path so the fallback follows whichever device
/// last moved the pointer, even when no attributable button was clicked. The
/// device lookup only runs when the sender changes.
///
/// Returns whether [`last_attribution`] is now the device that moved. A sender
/// still being looked up is some device, just not the last one.
fn refresh_attribution(event: &CGEvent) -> bool {
    // Sender id 0 is a real HID event macOS 27 cannot attribute, not a device.
    let Some(sender) = event_sender_id(event).filter(|sender| *sender != 0) else {
        return false;
    };
    let unchanged =
        LAST_ATTRIBUTION.with_borrow(|slot| slot.as_ref().is_some_and(|(id, _)| *id == sender));
    if unchanged {
        return true;
    }
    let Some(info) = sender_device_info(sender) else {
        return false;
    };
    remember_attribution(sender, &info.event_device);
    true
}

/// `kCGEventUnacceleratedPointerMovementX` and `…Y`, which `EventField` does
/// not name.
const UNACCELERATED_DELTA_X: CGEventField = 170;
const UNACCELERATED_DELTA_Y: CGEventField = 171;

/// How far the mouse itself travelled, before pointer acceleration.
///
/// A swipe starts slowly, which is just when acceleration holds the pointer
/// back, so the pointer's own travel commits it late. The HID++ gesture path
/// measures raw travel against the same threshold. A posted event carries no
/// raw travel and keeps its pointer delta.
fn motion_delta(event: &CGEvent) -> (i32, i32) {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "per-event pointer deltas are small numbers, far within i32"
    )]
    let raw = |field| event.get_double_value_field(field).round() as i32;
    let travel = (raw(UNACCELERATED_DELTA_X), raw(UNACCELERATED_DELTA_Y));
    if travel != (0, 0) {
        return travel;
    }
    (
        raw(EventField::MOUSE_EVENT_DELTA_X),
        raw(EventField::MOUSE_EVENT_DELTA_Y),
    )
}

/// The device a pointer move may be held against, given whether the move
/// `named` one. A guessed press stays silent: the guess is the last mouse that
/// moved, so the mouse really held would look like the stranger and lose its
/// own swipe.
fn motion_source(named: bool) -> Option<crate::EventDevice> {
    let guessed = HELD_SOURCES.with_borrow(|held| held.iter().any(|source| source.guessed));
    (named && !guessed).then(last_attribution).flatten()
}

/// Sender id 0 (macOS 27) is resolved by polling which mouse holds the button.
fn button_event(
    button_number: i64,
    pressed: bool,
    event: &CGEvent,
    resolver: &mut SenderlessButtonResolver,
) -> Option<MouseEvent> {
    let id = button_number_to_id(button_number)?;
    let sender = ButtonSender::from_sender_id(event_sender_id(event), |sender_id| {
        Some(sender_device_info(sender_id)?.event_device)
    });
    let (device, invalidated_sources) = match sender {
        // Primary clicks are never remapped, so they are not worth a poll.
        ButtonSender::Unidentified if id.is_os_hook_button() => {
            let device = resolver.resolve(button_number, pressed, ButtonSender::Unidentified);
            (device, resolver.take_invalidated_sources())
        }
        ButtonSender::Device { sender_id, device } => {
            remember_attribution(sender_id, &device);
            (resolve_button_source(Some(device), id, pressed), Vec::new())
        }
        ButtonSender::Posted => (resolve_button_source(None, id, pressed), Vec::new()),
        // A sender whose registry walk is still out is some device, just not
        // one known yet: it borrows no other device's identity, so its click
        // passes through as from a device that is not remappable.
        ButtonSender::Pending => (
            resolve_button_source(Some(crate::EventDevice::default()), id, pressed),
            Vec::new(),
        ),
        ButtonSender::Unidentified => (None, Vec::new()),
    };
    Some(MouseEvent::Button {
        id,
        pressed,
        device,
        invalidated_sources,
    })
}

/// With no backing IOHIDEvent, a press falls back to the device the tap most
/// recently attributed, and a release to the identity its press resolved to,
/// rather than being dropped as unattributable.
fn resolve_button_source(
    attributed: Option<crate::EventDevice>,
    id: ButtonId,
    pressed: bool,
) -> Option<crate::EventDevice> {
    HELD_SOURCES.with_borrow_mut(|held| {
        let press = held
            .iter()
            .position(|source| source.button == id)
            .map(|index| held.swap_remove(index).device);
        if pressed {
            let guessed = attributed.is_none();
            let device = attributed.or_else(last_attribution);
            held.push(HeldSource {
                button: id,
                device: device.clone(),
                guessed,
            });
            device
        } else {
            attributed
                .or_else(|| press.flatten())
                .or_else(last_attribution)
        }
    })
}

/// `SecondaryFn` is deliberately ignored: it is firmware-internal and
/// unreliable as a trigger (function-key-remapper spec, Appendix A).
pub(super) fn modifiers_from_flags(bits: u64) -> KeyModifiers {
    let flags = CGEventFlags::from_bits_truncate(bits);
    KeyModifiers {
        shift: flags.contains(CGEventFlags::CGEventFlagShift),
        control: flags.contains(CGEventFlags::CGEventFlagControl),
        option: flags.contains(CGEventFlags::CGEventFlagAlternate),
        command: flags.contains(CGEventFlags::CGEventFlagCommand),
    }
}

/// Returns `None` for keys outside the function row before resolving their source.
/// Returns `None` for `FlagsChanged` (modifier state rides on the next key
/// event via its flags; a standalone flags change carries no key of interest to
/// the remapper), and for a key OpenLogi itself posted or typed through its
/// virtual HID keyboard: a shortcut bound to a remapped key must not fire that
/// key's own binding, or two keys bound to each other would loop.
pub(super) fn translate_key(etype: CGEventType, event: &CGEvent) -> Option<KeyEvent> {
    let pressed = match etype {
        CGEventType::KeyDown => true,
        CGEventType::KeyUp => false,
        _ => return None,
    };
    let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
    let key = FunctionKey::from_keycode(u16::try_from(keycode).ok()?)?;
    if event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA)
        == openlogi_inject::SYNTHETIC_EVENT_USER_DATA
        || from_virtual_keyboard(event)
    {
        return None;
    }
    Some(KeyEvent {
        key,
        pressed,
        modifiers: modifiers_from_flags(event.get_flags().bits()),
    })
}

/// Keys from OpenLogi's virtual HID keyboard carry no source user data, because
/// the HID event system, not OpenLogi, creates their `CGEvent`s; the device's
/// product name identifies them.
///
/// A sender whose registry walk is still out may be that keyboard, so it is
/// treated as one: its keys pass through unremapped rather than risk a
/// shortcut OpenLogi typed firing a binding.
fn from_virtual_keyboard(event: &CGEvent) -> bool {
    // Sender id zero is a physical key macOS 27 cannot attribute, not a
    // device whose walk is out.
    event_sender_id(event)
        .filter(|sender| *sender != 0)
        .is_some_and(|sender| {
            sender_device_info(sender).is_none_or(|info| {
                info.event_device
                    .product_name
                    .as_deref()
                    .is_some_and(openlogi_inject::is_virtual_keyboard_product)
            })
        })
}

pub(super) fn translate(
    etype: CGEventType,
    event: &CGEvent,
    resolver: &mut SenderlessButtonResolver,
) -> Option<MouseEvent> {
    // Skip events OpenLogi itself synthesised, so a remapped click or inverted
    // scroll we posted doesn't re-enter the hook as real input. Gate the field
    // read to events we synthesize — keeping the FFI call off the high-rate
    // pointer-move stream.
    let can_be_synthetic = matches!(
        etype,
        CGEventType::LeftMouseDown
            | CGEventType::LeftMouseUp
            | CGEventType::RightMouseDown
            | CGEventType::RightMouseUp
            | CGEventType::OtherMouseDown
            | CGEventType::OtherMouseUp
            | CGEventType::ScrollWheel
    );
    if can_be_synthetic
        && event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA)
            == openlogi_inject::SYNTHETIC_EVENT_USER_DATA
    {
        return None;
    }
    match etype {
        CGEventType::LeftMouseDown => button_event(0, true, event, resolver),
        CGEventType::LeftMouseUp => button_event(0, false, event, resolver),
        CGEventType::RightMouseDown => button_event(1, true, event, resolver),
        CGEventType::RightMouseUp => button_event(1, false, event, resolver),
        CGEventType::OtherMouseDown => {
            let n = event.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
            button_event(n, true, event, resolver)
        }
        CGEventType::OtherMouseUp => {
            let n = event.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
            button_event(n, false, event, resolver)
        }
        CGEventType::ScrollWheel => {
            // axis 1 = vertical scroll; axis 2 = horizontal scroll. Continuous
            // events carry pixel-precise distance; non-continuous events carry
            // line distance, including fractional lines in the 16.16 fields.
            // Preserve that distinction instead of handing consumers an
            // unlabelled number that cannot be safely interpolated.
            let continuous =
                event.get_integer_value_field(EventField::SCROLL_WHEEL_EVENT_IS_CONTINUOUS) != 0;
            let delta = if continuous {
                ScrollDelta::pixels(
                    precise_scroll_delta(event, HORIZONTAL),
                    precise_scroll_delta(event, VERTICAL),
                )
            } else {
                non_continuous_scroll_delta(event)
            };
            // Device identity is the reliable signal: a free-spinning Logitech
            // wheel sets the CGEvent phase, so phase alone misclassifies it as a
            // trackpad. Fall back to the phase heuristic only for a sender-less
            // (synthetic) event, which has no device to identify.
            let phase = event.get_integer_value_field(SCROLL_PHASE) != 0
                || event.get_integer_value_field(MOMENTUM_PHASE) != 0
                || event.get_integer_value_field(SCROLL_COUNT) != 0;
            let (device, from_trackpad) =
                wheel_source(event_sender_id(event), phase, sender_device_info, |since| {
                    resolver.hid().map_or_else(WheelEvidence::default, |hid| {
                        hid.wheel_evidence(Instant::now(), since)
                    })
                });
            Some(MouseEvent::Scroll {
                delta,
                from_trackpad,
                device,
            })
        }
        // Pointer movement feeds gesture-button swipe detection. While a button
        // is physically held the OS reports *Dragged rather than MouseMoved, so
        // a gesture button's hold-and-swipe arrives here as OtherMouseDragged.
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => {
            let named = refresh_attribution(event);
            let (delta_x, delta_y) = motion_delta(event);
            Some(MouseEvent::Moved {
                delta_x,
                delta_y,
                device: motion_source(named),
            })
        }
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            // The run-loop slice re-enables the tap (see `service_tap`); surface
            // the interruption so the runtime cancels any in-progress hold — a
            // button-up dropped during the gap must not later fire a phantom
            // swipe off ordinary cursor motion. Logged at debug, not warn:
            // TapDisabledByUserInput fires during ordinary heavy input bursts and
            // self-heals next slice, so it isn't worth a warning each time.
            debug!("CGEventTap disabled by OS (type={etype:?}); re-enabling, cancelling any hold");
            // The same gap can drop the button-up a cached sender-less
            // attribution was waiting for.
            resolver.cancel_all();
            Some(MouseEvent::CaptureInterrupted)
        }
        _ => None,
    }
}

/// An app reads whichever encoding it prefers, so any transform must touch all
/// three.
#[derive(Clone, Copy)]
pub(super) struct ScrollAxisFields {
    pub(super) line: CGEventField,
    pub(super) fixed: CGEventField,
    pub(super) point: CGEventField,
}

pub(super) const VERTICAL: ScrollAxisFields = ScrollAxisFields {
    line: EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_1,
    fixed: EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_1,
    point: EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_1,
};
const HORIZONTAL: ScrollAxisFields = ScrollAxisFields {
    line: EventField::SCROLL_WHEEL_EVENT_DELTA_AXIS_2,
    fixed: EventField::SCROLL_WHEEL_EVENT_FIXED_POINT_DELTA_AXIS_2,
    point: EventField::SCROLL_WHEEL_EVENT_POINT_DELTA_AXIS_2,
};

// Phase fields aren't exposed by core-graphics 0.25; the raw ids come from
// `CGEventTypes.h`. A trackpad sets one of these; a mouse wheel never does.
const SCROLL_PHASE: CGEventField = 99; // kCGScrollWheelEventScrollPhase
const SCROLL_COUNT: CGEventField = 100; // kCGScrollWheelEventScrollCount
const MOMENTUM_PHASE: CGEventField = 123; // kCGScrollWheelEventMomentumPhase

/// The fixed-point field is used by older producers.
fn precise_scroll_delta(event: &CGEvent, axis: ScrollAxisFields) -> f64 {
    let point = event.get_double_value_field(axis.point);
    if point != 0.0 {
        return point;
    }
    let fixed = event.get_double_value_field(axis.fixed);
    if fixed != 0.0 {
        return fixed;
    }
    0.0
}

/// Preserve fractional line distance from a non-continuous high-resolution
/// wheel. `CGEventGetDoubleValueField` decodes the signed 16.16 field for us;
/// the integer line field is only the fallback for older event producers.
///
/// A producer may expose only point distance. Apple defines no universal
/// point-to-line ratio, so retain that event as pixels instead of inventing a
/// wheel-tick conversion or dropping it as a zero-line event.
fn non_continuous_scroll_delta(event: &CGEvent) -> ScrollDelta {
    let x = fractional_line_scroll_delta(event, HORIZONTAL);
    let y = fractional_line_scroll_delta(event, VERTICAL);
    if x != 0.0 || y != 0.0 {
        return ScrollDelta::wheel_ticks(x, y);
    }

    ScrollDelta::pixels(
        event.get_double_value_field(HORIZONTAL.point),
        event.get_double_value_field(VERTICAL.point),
    )
}

fn fractional_line_scroll_delta(event: &CGEvent, axis: ScrollAxisFields) -> f64 {
    let fixed = event.get_double_value_field(axis.fixed);
    if fixed != 0.0 {
        return fixed;
    }
    line_scroll_delta(event, axis)
}

#[expect(
    clippy::cast_precision_loss,
    reason = "physical per-event line deltas are small integers, exactly represented by f64"
)]
fn line_scroll_delta(event: &CGEvent, axis: ScrollAxisFields) -> f64 {
    event.get_integer_value_field(axis.line) as f64
}

#[cfg(test)]
mod tests {
    use core_graphics::event::{CGEvent, CGEventType, EventField};
    use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};
    use openlogi_core::config::FunctionKey;

    use super::{
        LAST_ATTRIBUTION, LAST_WHEEL, SenderDeviceInfo, WheelEvidence, last_attribution,
        motion_source, remember_attribution, resolve_button_source, translate_key, wheel_source,
    };
    use crate::{ButtonId, EventDevice};

    fn key_down(vk: u16) -> CGEvent {
        let source = CGEventSource::new(CGEventSourceStateID::Private).expect("an event source");
        CGEvent::new_keyboard_event(source, vk, true).expect("a keyboard event")
    }

    /// macOS counts buttons from 0, so HID button 6 arrives as 5.
    #[test]
    fn hid_button_six_is_g6() {
        assert_eq!(super::button_number_to_id(5), Some(ButtonId::G6));
        assert_eq!(super::button_number_to_id(6), None);
    }

    #[test]
    fn a_move_reports_raw_travel_and_falls_back_to_the_pointers() {
        let source = CGEventSource::new(CGEventSourceStateID::Private).expect("an event source");
        let event = CGEvent::new(source).expect("an event");
        event.set_type(CGEventType::OtherMouseDragged);
        event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_X, 3);
        event.set_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y, -1);
        assert_eq!(super::motion_delta(&event), (3, -1), "a posted move");

        event.set_double_value_field(super::UNACCELERATED_DELTA_X, 9.0);
        event.set_double_value_field(super::UNACCELERATED_DELTA_Y, -4.0);
        assert_eq!(super::motion_delta(&event), (9, -4), "a hand's move");
    }

    #[test]
    fn a_move_names_its_mouse_unless_the_held_press_is_a_guess() {
        let mouse = |product_id| crate::EventDevice {
            vendor_id: Some(0x046d),
            product_id: Some(product_id),
            product_name: None,
        };
        let (held, other) = (mouse(0xb03c), mouse(0xb042));
        remember_attribution(7, &other);
        assert_eq!(motion_source(true), Some(other.clone()));
        assert_eq!(motion_source(false), None, "the move named nobody");

        resolve_button_source(Some(held.clone()), ButtonId::Back, true);
        assert_eq!(motion_source(true), Some(other.clone()));
        resolve_button_source(Some(held), ButtonId::Back, false);

        resolve_button_source(None, ButtonId::Back, true);
        assert_eq!(motion_source(true), None, "a guess accuses no mouse");
        resolve_button_source(None, ButtonId::Back, false);
        assert_eq!(motion_source(true), Some(other));
    }

    #[test]
    fn only_function_row_keys_are_translated() {
        for key in FunctionKey::ALL {
            let event = key_down(key.keycode());
            for (kind, pressed) in [(CGEventType::KeyDown, true), (CGEventType::KeyUp, false)] {
                let translated = translate_key(kind, &event).expect("a function-row key");
                assert_eq!(translated.key, key);
                assert_eq!(translated.pressed, pressed);
            }
            assert!(translate_key(CGEventType::FlagsChanged, &event).is_none());
        }
        for keycode in [0x00, 0x24, 0x5a] {
            let event = key_down(keycode);
            assert!(translate_key(CGEventType::KeyDown, &event).is_none());
            assert!(translate_key(CGEventType::KeyUp, &event).is_none());
        }
    }

    #[test]
    fn a_key_openlogi_posted_is_not_translated() {
        let event = key_down(0x7a);
        assert!(translate_key(CGEventType::KeyDown, &event).is_some());

        event.set_integer_value_field(
            EventField::EVENT_SOURCE_USER_DATA,
            openlogi_inject::SYNTHETIC_EVENT_USER_DATA,
        );
        assert!(translate_key(CGEventType::KeyDown, &event).is_none());
    }

    fn device(product_id: u32, name: &str) -> crate::EventDevice {
        crate::EventDevice {
            vendor_id: Some(crate::LOGITECH_VENDOR_ID),
            product_id: Some(product_id),
            product_name: Some(name.into()),
        }
    }

    /// A device whose CGEvents carry no backing IOHIDEvent for some event types
    /// must not be dropped by the fail-closed remap policy.
    #[test]
    fn last_attribution_backs_an_unattributed_press() {
        let mouse = device(0xb025, "MX Anywhere 3");
        LAST_ATTRIBUTION.with_borrow_mut(|slot| *slot = None);
        assert_eq!(resolve_button_source(None, ButtonId::Back, true), None);
        assert_eq!(resolve_button_source(None, ButtonId::Back, false), None);

        remember_attribution(1, &mouse);
        assert_eq!(last_attribution(), Some(mouse.clone()));
        assert_eq!(
            resolve_button_source(None, ButtonId::MiddleClick, true),
            Some(mouse)
        );
    }

    #[test]
    fn an_unattributed_release_keeps_its_press_identity() {
        let mouse = device(0xb025, "MX Anywhere 3");
        let other = device(0xb034, "MX Master 3S");
        remember_attribution(1, &mouse);
        assert_eq!(
            resolve_button_source(None, ButtonId::MiddleClick, true),
            Some(mouse.clone())
        );

        remember_attribution(2, &other);
        assert_eq!(
            resolve_button_source(None, ButtonId::MiddleClick, false),
            Some(mouse)
        );
        assert_eq!(
            resolve_button_source(None, ButtonId::MiddleClick, false),
            Some(other)
        );
    }

    fn info(vendor_id: u32, product_name: &str, is_trackpad: bool) -> SenderDeviceInfo {
        SenderDeviceInfo {
            event_device: EventDevice {
                vendor_id: Some(vendor_id),
                product_id: Some(0xb023),
                product_name: Some(product_name.to_string()),
            },
            is_trackpad,
        }
    }

    fn model(vendor_id: u32, product_id: u32) -> EventDevice {
        EventDevice {
            vendor_id: Some(vendor_id),
            product_id: Some(product_id),
            product_name: None,
        }
    }

    fn nothing_seen(_: Option<std::time::Instant>) -> WheelEvidence {
        WheelEvidence::default()
    }

    /// An unattributed phaseless wheel scroll — a sender still being looked
    /// up, or sender id zero — goes to the mouse the HID watcher saw turn its
    /// wheel; failing that, a resolving sender's goes to the last Logitech
    /// wheel only when that model connected again and no other did. A phased
    /// scroll and a posted event are never attributed this way.
    #[test]
    fn an_unattributed_wheel_scroll_follows_the_evidence() {
        LAST_WHEEL.with_borrow_mut(|wheel| *wheel = None);
        assert_eq!(
            wheel_source(Some(7), false, |_| None, nothing_seen),
            (None, false)
        );

        let mouse = info(0x046d, "MX Master 3", false);
        let mx = mouse.event_device.clone();
        assert_eq!(
            wheel_source(Some(7), false, |_| Some(mouse), nothing_seen),
            (Some(mx.clone()), false)
        );
        // Another vendor's wheel and a trackpad never become the last wheel.
        let _ = wheel_source(
            Some(8),
            false,
            |_| Some(info(0x05ac, "Mouse", false)),
            nothing_seen,
        );
        let _ = wheel_source(
            Some(9),
            true,
            |_| Some(info(0x046d, "Trackpad", true)),
            nothing_seen,
        );

        assert_eq!(
            wheel_source(Some(10), false, |_| None, nothing_seen),
            (None, false),
            "no arrival: a second mouse used for the first time is a new sender too"
        );
        let same_model_back = |_| WheelEvidence {
            arrived: vec![model(0x046d, 0xb023)],
            ..WheelEvidence::default()
        };
        assert_eq!(
            wheel_source(Some(10), false, |_| None, same_model_back),
            (Some(mx.clone()), false),
            "the last wheel reconnected: the resolving sender is it"
        );
        let newcomer = model(0x1532, 0x0084);
        let newcomer_arrived = |_| WheelEvidence {
            arrived: vec![newcomer.clone()],
            ..WheelEvidence::default()
        };
        assert_eq!(
            wheel_source(Some(10), false, |_| None, newcomer_arrived),
            (None, false),
            "another model connected since may be the sender"
        );
        let newcomer_turned = |_| WheelEvidence {
            moved: Some(newcomer.clone()),
            arrived: vec![newcomer.clone()],
        };
        assert_eq!(
            wheel_source(Some(10), false, |_| None, newcomer_turned),
            (Some(newcomer.clone()), false),
            "the wheel seen turning is the source"
        );

        // Sender id zero: only movement evidence names it.
        LAST_WHEEL.with_borrow_mut(|wheel| *wheel = None);
        let _ = wheel_source(
            Some(7),
            false,
            |_| Some(info(0x046d, "MX Master 3", false)),
            nothing_seen,
        );
        assert_eq!(
            wheel_source(Some(0), false, |_| unreachable!(), nothing_seen),
            (None, false)
        );
        let mx_turned = |_| WheelEvidence {
            moved: Some(mx.clone()),
            arrived: Vec::new(),
        };
        assert_eq!(
            wheel_source(Some(0), false, |_| unreachable!(), mx_turned),
            (Some(mx.clone()), false)
        );

        assert_eq!(
            wheel_source(Some(10), true, |_| None, nothing_seen),
            (None, true),
            "a phased scroll may be a trackpad's"
        );
        assert_eq!(
            wheel_source(None, false, |_| unreachable!(), |_| unreachable!()),
            (None, false)
        );
    }

    /// A second, already-connected mouse scrolled for the first time is a new
    /// sender with no arrival behind it: it is not taken for the inverted
    /// Logitech wheel scrolled before it, even with no evidence at all.
    #[test]
    fn pending_second_mouse_does_not_borrow_last_wheel() {
        LAST_WHEEL.with_borrow_mut(|wheel| *wheel = None);
        let mouse = info(0x046d, "MX Master 3", false);
        let _ = wheel_source(Some(20), false, |_| Some(mouse), nothing_seen);
        for second_sender in [21, 22] {
            assert_eq!(
                wheel_source(Some(second_sender), false, |_| None, nothing_seen),
                (None, false)
            );
        }
    }

    /// A pending second mouse scrolled right after the inverted Logitech one,
    /// before the watcher hears its report, is not taken for the first by the
    /// first's own report. Once the first reconnects it is the new sender, and
    /// stays it for every scroll until its lookup answers.
    #[test]
    fn pending_mouse_does_not_reuse_previous_wheel_report() {
        LAST_WHEEL.with_borrow_mut(|wheel| *wheel = None);
        let mouse = info(0x046d, "MX Master 3", false);
        let mx = mouse.event_device.clone();
        let _ = wheel_source(Some(30), false, |_| Some(mouse), nothing_seen);

        let first_mouse_report = |_| WheelEvidence {
            moved: Some(mx.clone()),
            arrived: Vec::new(),
        };
        assert_eq!(
            wheel_source(Some(31), false, |_| None, first_mouse_report),
            (None, false)
        );
        let another_connected = |_| WheelEvidence {
            moved: Some(mx.clone()),
            arrived: vec![model(0x046d, 0xb034)],
        };
        assert_eq!(
            wheel_source(Some(31), false, |_| None, another_connected),
            (None, false),
            "a new model connecting does not make the first mouse new"
        );

        let first_mouse_back = |since: Option<std::time::Instant>| WheelEvidence {
            moved: Some(mx.clone()),
            arrived: since.map(|_| model(0x046d, 0xb023)).into_iter().collect(),
        };
        let since = LAST_WHEEL.with_borrow(|wheel| wheel.as_ref().map(|(at, _)| *at));
        for _ in 0..2 {
            assert_eq!(
                wheel_source(Some(32), false, |_| None, first_mouse_back),
                (Some(mx.clone()), false)
            );
        }
        assert_eq!(
            LAST_WHEEL.with_borrow(|wheel| wheel.as_ref().map(|(at, _)| *at)),
            since,
            "attributing by evidence keeps the arrival in view for the next scroll"
        );
    }
}
