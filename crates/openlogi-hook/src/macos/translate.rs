//! Translation of a tapped `CGEvent` into the crate's [`MouseEvent`] and
//! [`KeyEvent`] vocabulary: buttons, scroll deltas in the three encodings
//! macOS attaches to an axis, pointer deltas, and modifier flags.
//!
//! This runs inside the tap callback. Device identity comes from
//! [`super::sender`], which caches its registry walk per device.

use std::cell::RefCell;

use core_graphics::event::{CGEvent, CGEventField, CGEventFlags, CGEventType, EventField};
use tracing::debug;

use super::sender::{event_sender_id, sender_device_info};
use super::senderless_button::{ButtonSender, SenderlessButtonResolver};
use crate::{ButtonId, KeyEvent, KeyModifiers, MouseEvent, ScrollDelta};

/// Translate a raw OS button number to a [`ButtonId`].
///
/// Logi's convention: button 0 = left, 1 = right, 2 = middle, 3 = back,
/// 4 = forward. Numbers ≥5 don't map to a `ButtonId` we track.
fn button_number_to_id(n: i64) -> Option<ButtonId> {
    match n {
        0 => Some(ButtonId::LeftClick),
        1 => Some(ButtonId::RightClick),
        2 => Some(ButtonId::MiddleClick),
        3 => Some(ButtonId::Back),
        4 => Some(ButtonId::Forward),
        _ => None,
    }
}

thread_local! {
    /// Last successful device attribution, keyed by the HID sender id it came
    /// from.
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
    static LAST_ATTRIBUTION: RefCell<Option<(u64, crate::EventDevice, bool)>> =
        const { RefCell::new(None) };

    /// The identity each held button's press resolved to, so its release is
    /// judged as the same device even if another device moved in between.
    static HELD_SOURCES: RefCell<Vec<(ButtonId, Option<crate::EventDevice>)>> =
        const { RefCell::new(Vec::new()) };
}

/// Record a successful attribution for later unattributed events and return
/// whether its source is remappable (cached so steady-state pointer motion
/// never re-evaluates the policy or allocates).
fn remember_attribution(sender: u64, device: &crate::EventDevice) -> bool {
    let effective_sender = if sender == 0 {
        // A sender-less press of the same device must not wipe the real sender
        // id a pointer move or earlier button already recorded.
        LAST_ATTRIBUTION.with_borrow(|slot| {
            slot.as_ref()
                .filter(|(_, existing, _)| existing == device)
                .map_or(0, |(id, _, _)| *id)
        })
    } else {
        sender
    };
    let remappable = crate::source_is_remappable(Some(device));
    LAST_ATTRIBUTION.with_borrow_mut(|slot| {
        *slot = Some((effective_sender, device.clone(), remappable));
    });
    remappable
}

/// The last attributed non-zero sender id, if one is known.
fn last_attribution_source() -> Option<u64> {
    LAST_ATTRIBUTION.with_borrow(|slot| {
        slot.as_ref()
            .and_then(|(sender, _, _)| (*sender != 0).then_some(*sender))
    })
}

/// The device the tap most recently attributed an event to.
fn last_attribution() -> Option<crate::EventDevice> {
    LAST_ATTRIBUTION.with_borrow(|slot| slot.as_ref().map(|(_, device, _)| device.clone()))
}

/// Whether the last attributed device may be remapped.
fn last_attribution_remappable() -> bool {
    LAST_ATTRIBUTION.with_borrow(|slot| slot.as_ref().is_some_and(|(_, _, remappable)| *remappable))
}

/// Resolve a pointer move's source policy and identity. A non-zero sender
/// updates (or reuses) the cached attribution without cloning on unchanged
/// moves. A sender-less move (macOS 27's sender id 0, or no IOHIDEvent) reuses
/// the last known policy, matching the button fallback, and carries no source
/// id (an active Pan still accepts it when one side is unattributed, while a
/// second mouse's attributed move stays rejected).
fn resolve_move_source(
    sender: Option<u64>,
    lookup: impl FnOnce(u64) -> crate::EventDevice,
) -> (bool, Option<u64>) {
    let Some(sender_id) = sender.filter(|sender| *sender != 0) else {
        return (last_attribution_remappable(), None);
    };
    let cached = LAST_ATTRIBUTION.with_borrow(|slot| {
        slot.as_ref()
            .filter(|(id, _, _)| *id == sender_id)
            .map(|(_, _, remappable)| *remappable)
    });
    if let Some(remappable) = cached {
        return (remappable, Some(sender_id));
    }
    let device = lookup(sender_id);
    let remappable = remember_attribution(sender_id, &device);
    (remappable, Some(sender_id))
}

/// Build a [`MouseEvent::Button`]. A nonzero HID sender keeps master's
/// press/release cache. Sender id 0 (macOS 27) is resolved by polling which
/// mouse holds the button. No HID backing falls back to the last attribution.
fn button_event(
    id: ButtonId,
    pressed: bool,
    button_number: i64,
    event: &CGEvent,
    resolver: &mut SenderlessButtonResolver,
) -> MouseEvent {
    let sender = ButtonSender::from_sender_id(event_sender_id(event), |sender_id| {
        sender_device_info(sender_id).event_device
    });
    let (device, invalidated_sources, source_id) = match sender {
        // Primary clicks are never remapped, so they are not worth a poll.
        ButtonSender::Unidentified if id.is_os_hook_button() => {
            let device = resolver.resolve(button_number, pressed, ButtonSender::Unidentified);
            let source_id = if let Some(device) = &device {
                remember_attribution(0, device);
                last_attribution_source()
            } else {
                None
            };
            (device, resolver.take_invalidated_sources(), source_id)
        }
        ButtonSender::Device { sender_id, device } => {
            remember_attribution(sender_id, &device);
            (
                resolve_button_source(Some(device), id, pressed),
                Vec::new(),
                Some(sender_id),
            )
        }
        ButtonSender::Posted => {
            let device = resolve_button_source(None, id, pressed);
            let source_id = if pressed && device.is_some() {
                last_attribution_source()
            } else {
                None
            };
            (device, Vec::new(), source_id)
        }
        ButtonSender::Unidentified => (None, Vec::new(), None),
    };
    MouseEvent::Button {
        id,
        pressed,
        device,
        source_id,
        invalidated_sources,
    }
}

/// Pick a button event's identity. With no backing IOHIDEvent, a press falls
/// back to the device the tap most recently attributed, and a release to the
/// identity its press resolved to, rather than being dropped as unattributable.
fn resolve_button_source(
    attributed: Option<crate::EventDevice>,
    id: ButtonId,
    pressed: bool,
) -> Option<crate::EventDevice> {
    HELD_SOURCES.with_borrow_mut(|held| {
        let press = held
            .iter()
            .position(|(held_id, _)| *held_id == id)
            .map(|index| held.swap_remove(index).1);
        if pressed {
            let device = attributed.or_else(last_attribution);
            held.push((id, device.clone()));
            device
        } else {
            attributed
                .or_else(|| press.flatten())
                .or_else(last_attribution)
        }
    })
}

/// Map the macOS modifier flags on a `CGEvent` to our [`KeyModifiers`].
/// `SecondaryFn` is deliberately ignored: it is firmware-internal and
/// unreliable as a trigger (function-key-remapper spec, Appendix A).
fn modifiers_from_flags(flags: CGEventFlags) -> KeyModifiers {
    KeyModifiers {
        shift: flags.contains(CGEventFlags::CGEventFlagShift),
        control: flags.contains(CGEventFlags::CGEventFlagControl),
        option: flags.contains(CGEventFlags::CGEventFlagAlternate),
        command: flags.contains(CGEventFlags::CGEventFlagCommand),
    }
}

/// Translate a keyboard `CGEvent` into a [`KeyEvent`]. Returns `None` for
/// non-key event types (the mouse path handles those), for `FlagsChanged`
/// (modifier state rides on the next key event via its flags; a standalone
/// flags change carries no key of interest to the remapper), and for a key
/// OpenLogi itself posted or typed through its virtual HID keyboard: a
/// shortcut bound to a remapped key must not fire that key's own binding, or
/// two keys bound to each other would loop.
pub(super) fn translate_key(etype: CGEventType, event: &CGEvent) -> Option<KeyEvent> {
    let pressed = match etype {
        CGEventType::KeyDown => true,
        CGEventType::KeyUp => false,
        // FlagsChanged: no key to remap here.
        _ => return None,
    };
    if event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA)
        == openlogi_inject::SYNTHETIC_EVENT_USER_DATA
        || from_virtual_keyboard(event)
    {
        return None;
    }
    let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
    let keycode = u16::try_from(keycode).ok()?;
    Some(KeyEvent {
        keycode,
        pressed,
        modifiers: modifiers_from_flags(event.get_flags()),
    })
}

/// Whether `event` came from OpenLogi's virtual HID keyboard. Its keys
/// carry no source user data, because the HID event system, not OpenLogi,
/// creates their `CGEvent`s; the device's product name identifies them.
fn from_virtual_keyboard(event: &CGEvent) -> bool {
    event_sender_id(event).is_some_and(|sender| {
        sender_device_info(sender)
            .event_device
            .product_name
            .as_deref()
            .is_some_and(openlogi_inject::is_virtual_keyboard_product)
    })
}

/// Convert a `CGEvent` to our [`MouseEvent`] vocabulary. Returns `None`
/// for event types we don't translate (e.g. move events, unknown buttons).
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
        CGEventType::LeftMouseDown => {
            Some(button_event(ButtonId::LeftClick, true, 0, event, resolver))
        }
        CGEventType::LeftMouseUp => {
            Some(button_event(ButtonId::LeftClick, false, 0, event, resolver))
        }
        CGEventType::RightMouseDown => {
            Some(button_event(ButtonId::RightClick, true, 1, event, resolver))
        }
        CGEventType::RightMouseUp => Some(button_event(
            ButtonId::RightClick,
            false,
            1,
            event,
            resolver,
        )),
        CGEventType::OtherMouseDown => {
            let n = event.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
            button_number_to_id(n).map(|id| button_event(id, true, n, event, resolver))
        }
        CGEventType::OtherMouseUp => {
            let n = event.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER);
            button_number_to_id(n).map(|id| button_event(id, false, n, event, resolver))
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
            let sender = event_sender_id(event);
            let device_info = sender.map(sender_device_info);
            let from_trackpad = device_info.as_ref().map_or(phase, |info| info.is_trackpad);
            Some(MouseEvent::Scroll {
                delta,
                from_trackpad,
                device: device_info.map(|info| info.event_device),
            })
        }
        // Pointer movement feeds gesture-button swipe detection. While a button
        // is physically held the OS reports *Dragged rather than MouseMoved, so
        // a gesture button's hold-and-swipe arrives here as OtherMouseDragged.
        CGEventType::MouseMoved
        | CGEventType::LeftMouseDragged
        | CGEventType::RightMouseDragged
        | CGEventType::OtherMouseDragged => {
            let (remappable, source_id) = resolve_move_source(event_sender_id(event), |sender| {
                sender_device_info(sender).event_device
            });
            let dx = event.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_X);
            let dy = event.get_integer_value_field(EventField::MOUSE_EVENT_DELTA_Y);
            #[expect(
                clippy::cast_possible_truncation,
                reason = "per-event pointer deltas are small integers, far within i32"
            )]
            Some(MouseEvent::Moved {
                delta_x: dx as i32,
                delta_y: dy as i32,
                remappable,
                source_id,
            })
        }
        CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput => {
            // The run-loop slice re-enables the tap (see `thread_main`); surface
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

/// The three delta encodings macOS attaches to one scroll axis: the coarse
/// integer line delta, the fixed-point delta, and the pixel-precise point
/// delta. An app reads whichever it prefers, so any transform must touch all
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

/// The pixel magnitude for continuous `axis`, preferring the point field and
/// falling back to the fixed-point field used by older producers.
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

    use super::{
        LAST_ATTRIBUTION, last_attribution, last_attribution_source, remember_attribution,
        resolve_button_source, resolve_move_source, translate_key,
    };
    use crate::ButtonId;

    fn key_down(vk: u16) -> CGEvent {
        let source = CGEventSource::new(CGEventSourceStateID::Private).expect("an event source");
        CGEvent::new_keyboard_event(source, vk, true).expect("a keyboard event")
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

    /// An unattributed press falls back to the last attribution, so a device
    /// whose CGEvents carry no backing IOHIDEvent for some event types is not
    /// dropped by the fail-closed remap policy.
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

    /// Unchanged senders reuse the cached policy without looking the device up
    /// again; sender-less moves fall back to that same policy, and a trackpad
    /// sender updates the cache to non-remappable.
    #[test]
    fn move_source_reuses_cached_policy_and_handles_senderless_events() {
        LAST_ATTRIBUTION.with_borrow_mut(|slot| *slot = None);
        assert_eq!(
            resolve_move_source(None, |_| panic!("senderless move needs no lookup")),
            (false, None)
        );
        assert_eq!(
            resolve_move_source(Some(0), |_| panic!("sender id 0 needs no lookup")),
            (false, None)
        );

        let mouse = device(0xb034, "MX Anywhere 2S");
        remember_attribution(7, &mouse);
        assert_eq!(
            resolve_move_source(Some(7), |_| panic!("cached sender must not be looked up")),
            (true, Some(7))
        );
        assert_eq!(
            resolve_move_source(Some(0), |_| panic!("senderless move reuses the policy")),
            (true, None)
        );

        let trackpad = crate::EventDevice {
            vendor_id: Some(0x05ac),
            product_id: Some(0x0265),
            product_name: Some("Magic Trackpad".into()),
        };
        assert_eq!(
            resolve_move_source(Some(9), |sender| {
                assert_eq!(sender, 9);
                trackpad
            }),
            (false, Some(9))
        );
        assert_eq!(
            resolve_move_source(None, |_| panic!("senderless moves now see the trackpad")),
            (false, None)
        );
    }

    #[test]
    fn senderless_press_preserves_a_known_sender_for_the_same_device() {
        LAST_ATTRIBUTION.with_borrow_mut(|slot| *slot = None);
        let mouse = device(0xb025, "MX Anywhere 3");
        assert!(remember_attribution(7, &mouse));
        assert_eq!(last_attribution_source(), Some(7));
        assert!(remember_attribution(0, &mouse));
        assert_eq!(
            last_attribution_source(),
            Some(7),
            "a senderless press must not erase the move's real sender id"
        );

        let other = device(0xb034, "MX Master 3S");
        remember_attribution(8, &other);
        assert_eq!(last_attribution_source(), Some(8));
        remember_attribution(0, &mouse);
        assert_eq!(
            last_attribution_source(),
            None,
            "senderless press for a different device drops the stale sender"
        );
    }

    /// A release keeps its press's identity even when another device was
    /// attributed while the button was held.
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
}
