//! Keyboard-only listen tap on the recording worker's run loop.
#![expect(
    unsafe_code,
    reason = "Core Foundation exports its default mode as an extern static"
)]

use std::cell::{Cell, RefCell};
use std::time::Duration;

use core_foundation::runloop::{CFRunLoop, kCFRunLoopDefaultMode};
use core_graphics::event::{
    CGEvent, CGEventTap, CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventType,
    CallbackResult, EventField,
};
use openlogi_core::binding::{
    KeyCombo, KeyboardUsage,
    shortcut_recording::{KeyEdge, PhysicalKey, RecordingError, ShortcutRecording},
};

pub(super) fn record(active: impl Fn() -> bool) -> Result<KeyCombo, RecordingError> {
    if !objc2_core_graphics::CGPreflightListenEventAccess() {
        return Err(RecordingError::InputMonitoring);
    }
    let events = RefCell::new(Vec::new());
    let disabled = Cell::new(false);
    CGEventTap::with_enabled(
        CGEventTapLocation::HID,
        CGEventTapPlacement::HeadInsertEventTap,
        CGEventTapOptions::ListenOnly,
        vec![
            CGEventType::KeyDown,
            CGEventType::KeyUp,
            CGEventType::FlagsChanged,
        ],
        |_, kind, event| {
            if matches!(
                kind,
                CGEventType::TapDisabledByTimeout | CGEventType::TapDisabledByUserInput
            ) {
                disabled.set(true);
            } else {
                // Retain the event; resolving its sender can require an IOKit lookup.
                events.borrow_mut().push((kind, event.clone()));
            }
            CallbackResult::Keep
        },
        || {
            // SAFETY: the default mode is a process-lifetime Core Foundation constant.
            let mode = unsafe { kCFRunLoopDefaultMode };
            let mut recording = ShortcutRecording::default();
            while active() {
                CFRunLoop::run_in_mode(mode, Duration::from_millis(40), true);
                if disabled.get() {
                    return Err(RecordingError::Unavailable);
                }
                for (kind, event) in events.borrow_mut().drain(..) {
                    if !active() {
                        return Err(RecordingError::Cancelled);
                    }
                    if let Some((key, edge)) = translate(kind, &event)
                        && let Some(result) = recording.handle(key, edge)
                    {
                        return result;
                    }
                }
            }
            Err(RecordingError::Cancelled)
        },
    )
    .map_err(|()| RecordingError::Unavailable)?
}

fn translate(kind: CGEventType, event: &CGEvent) -> Option<(PhysicalKey, KeyEdge)> {
    if crate::macos::is_openlogi_keyboard_event(event) {
        return None;
    }
    let vk =
        u16::try_from(event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE)).ok()?;
    let usage =
        openlogi_inject::macos_to_hid_usage(vk).and_then(|code| KeyboardUsage::try_new(code).ok());
    let edge = match kind {
        CGEventType::FlagsChanged => {
            if openlogi_inject::macos_modifier_down(usage?.code(), event.get_flags())? {
                KeyEdge::Down
            } else {
                KeyEdge::Up
            }
        }
        CGEventType::KeyDown
            if event.get_integer_value_field(EventField::KEYBOARD_EVENT_AUTOREPEAT) != 0 =>
        {
            KeyEdge::Repeat
        }
        CGEventType::KeyDown => KeyEdge::Down,
        CGEventType::KeyUp => KeyEdge::Up,
        _ => return None,
    };
    Some((
        usage.map_or_else(|| PhysicalKey::Unknown(u32::from(vk)), PhysicalKey::Usage),
        edge,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core_graphics::{
        event::CGEventFlags,
        event_source::{CGEventSource, CGEventSourceStateID},
    };

    #[test]
    fn releasing_right_option_while_left_option_is_still_down() {
        let source = CGEventSource::new(CGEventSourceStateID::Private).unwrap();
        let event = CGEvent::new_keyboard_event(source, 0x3d, true).unwrap();
        let right_option = PhysicalKey::Usage(KeyboardUsage::try_new(0xe6).unwrap());
        for (sides, edge) in [(0x60, KeyEdge::Down), (0x20, KeyEdge::Up)] {
            event.set_flags(
                CGEventFlags::CGEventFlagAlternate | CGEventFlags::from_bits_retain(sides),
            );
            assert_eq!(
                translate(CGEventType::FlagsChanged, &event),
                Some((right_option, edge))
            );
        }
    }
}
