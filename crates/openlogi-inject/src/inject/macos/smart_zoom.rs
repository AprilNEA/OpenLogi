//! Smart Zoom: the gesture a trackpad's two-finger double tap sends.
//!
//! A trackpad delivers Smart Zoom as one gesture event (`kCGSEventGesture`)
//! whose HID event type field reads 22, with no phase and no magnitude:
//! unlike a pinch, it is a single toggle. The app under the pointer zooms in
//! on the content there, and the next one zooms back out. Both values were
//! read from a trackpad's own events with a listen-only event tap, and the
//! event below, posted at the HID tap, toggles Safari's zoom the same way.
//!
//! `core-graphics` models `CGEventType` as a closed enum without the gesture
//! type, so the type is written through its field, as `scroll.rs` does for
//! the zoom type.

use core_graphics::event::{CGEvent, CGEventTapLocation};
use core_graphics::event_source::{CGEventSource, CGEventSourceStateID};

use super::tag_synthetic;

const EVENT_TYPE: u32 = 55; // kCGSEventTypeField
const GESTURE_EVENT_TYPE: i64 = 29; // kCGSEventGesture
const GESTURE_HID_TYPE: u32 = 110; // the gesture's IOHID event type
/// The HID event type a trackpad's Smart Zoom double tap carries.
const SMART_ZOOM_HID_TYPE: i64 = 22;

/// The Smart Zoom event, positioned at the pointer (a fresh event reports the
/// current pointer location) and tagged as OpenLogi's own.
fn smart_zoom_event() -> Option<CGEvent> {
    let source = CGEventSource::new(CGEventSourceStateID::HIDSystemState).ok()?;
    let event = CGEvent::new(source).ok()?;
    event.set_integer_value_field(EVENT_TYPE, GESTURE_EVENT_TYPE);
    event.set_integer_value_field(GESTURE_HID_TYPE, SMART_ZOOM_HID_TYPE);
    tag_synthetic(&event);
    Some(event)
}

/// Toggle Smart Zoom on the content under the pointer.
pub(super) fn smart_zoom() {
    let Some(event) = smart_zoom_event() else {
        tracing::warn!("could not create the Smart Zoom gesture event");
        return;
    };
    event.post(CGEventTapLocation::HID);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_event_carries_the_trackpad_smart_zoom_fields() {
        let event = smart_zoom_event().expect("a Smart Zoom event");
        assert_eq!(
            event.get_integer_value_field(EVENT_TYPE),
            GESTURE_EVENT_TYPE
        );
        assert_eq!(
            event.get_integer_value_field(GESTURE_HID_TYPE),
            SMART_ZOOM_HID_TYPE
        );
    }
}
