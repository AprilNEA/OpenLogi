//! Keyboard-only listen tap on the recording worker's run loop.
#![expect(
    unsafe_code,
    reason = "Core Foundation exports its default mode as an extern static"
)]

use std::cell::{Cell, RefCell};
use std::time::Duration;

use core_foundation::runloop::{CFRunLoop, CFRunLoopRunResult, kCFRunLoopDefaultMode};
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
    ensure_recordable(crate::secure_input_enabled())?;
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
            let pump = |millis: u32| {
                let result =
                    CFRunLoop::run_in_mode(mode, Duration::from_millis(millis.into()), true);
                if disabled.get() {
                    return Err(RecordingError::Unavailable);
                }
                Ok(result)
            };
            let mut recording = super::fresh_recording(&active, keyboard_down, |millis| {
                ensure_recordable(crate::secure_input_enabled())?;
                let result = pump(millis)?;
                let pending = events.take();
                Ok(!pending.is_empty() || result == CFRunLoopRunResult::HandledSource)
            })?;
            while active() {
                pump(super::POLL_MS)?;
                let mut events = events.borrow_mut();
                let edges = events
                    .drain(..)
                    .filter_map(|(kind, event)| translate(kind, &event));
                if let Some(chord) =
                    record_batch(&mut recording, edges, &active, crate::secure_input_enabled)?
                {
                    return Ok(chord);
                }
            }
            Err(RecordingError::Cancelled)
        },
    )
    .map_err(|()| RecordingError::Unavailable)?
}

fn keyboard_down() -> bool {
    use objc2_core_graphics::{CGEventSource, CGEventSourceStateID};

    // The macOS virtual-key map contains 128 keys, including the sided modifiers.
    (0..128).any(|vk| CGEventSource::key_state(CGEventSourceStateID::HIDSystemState, vk))
}

fn record_batch(
    recording: &mut ShortcutRecording,
    edges: impl Iterator<Item = (PhysicalKey, KeyEdge)>,
    active: impl Fn() -> bool,
    secure_input: impl Fn() -> bool,
) -> Result<Option<KeyCombo>, RecordingError> {
    ensure_recordable(secure_input())?;
    for (key, edge) in edges {
        if !active() {
            return Err(RecordingError::Cancelled);
        }
        if let Some(result) =
            recording.handle_with_layout(key, edge, openlogi_inject::macos_recorded_usage)
        {
            ensure_recordable(secure_input())?;
            return result.map(Some);
        }
    }
    Ok(None)
}

fn ensure_recordable(secure_input: bool) -> Result<(), RecordingError> {
    if secure_input {
        Err(RecordingError::Unavailable)
    } else {
        Ok(())
    }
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
    fn secure_input_during_capture_discards_a_partial_chord() {
        let command = PhysicalKey::Usage(KeyboardUsage::try_new(0xe3).unwrap());
        let mut recording = ShortcutRecording::default();
        let down = [(command, KeyEdge::Down)].into_iter();
        assert_eq!(
            record_batch(&mut recording, down, || true, || false),
            Ok(None)
        );
        let up = [(command, KeyEdge::Up)].into_iter();
        assert_eq!(
            record_batch(&mut recording, up, || true, || true),
            Err(RecordingError::Unavailable)
        );
    }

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
