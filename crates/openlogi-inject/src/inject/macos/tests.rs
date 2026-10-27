use core_graphics::event::{CGEventType, EventField};
use openlogi_core::binding::{MouseButton, Shortcut};

use super::event::posted;
use super::keycode::hid_usage_to_macos;
use super::{LOCK_SCREEN_CHORD, combo, dispatch_click};
use crate::inject::parse_shortcut;

#[test]
fn hid_usages_map_to_macos_virtual_keys() {
    assert_eq!(hid_usage_to_macos(0x04), Some(0x00));
    assert_eq!(hid_usage_to_macos(0x13), Some(0x23));
    assert_eq!(hid_usage_to_macos(0x50), Some(0x7b));
    assert_eq!(hid_usage_to_macos(0x3a), Some(0x7a));
    assert_eq!(hid_usage_to_macos(0x6f), Some(0x5a));
    assert_eq!(hid_usage_to_macos(0xff), None);
}

/// macOS and Linux only overlap on the letter-key chords: both `BrowserBack`
/// and `Redo` differ across the three backends by design, so each backend pins
/// its own rows independently.
#[test]
fn combo_table_pins_representative_shortcuts() {
    assert_eq!(combo(Shortcut::Copy).rendered_label(), "Cmd+C");
    assert_eq!(combo(Shortcut::Redo).rendered_label(), "Cmd+Shift+Z");
    assert_eq!(combo(Shortcut::BrowserBack).rendered_label(), "Cmd+[");
    assert_eq!(combo(Shortcut::NextTab).rendered_label(), "Ctrl+Tab");
    // An unresolved table entry makes a `Shortcut` silently no-op instead of
    // pressing anything (see `press_combo`'s warn-and-drop path). Iterates
    // `Shortcut::ALL` rather than a hand-copied list, so a newly added variant is
    // checked here automatically.
    for &shortcut in Shortcut::ALL {
        let key = combo(shortcut).key().code();
        assert!(
            hid_usage_to_macos(key).is_some(),
            "{shortcut:?} table entry has no macOS virtual-key mapping"
        );
    }
}

/// Lock Screen is the one chord outside the `combo` table, so the table loop
/// above never parses it.
#[test]
fn lock_screen_chord_parses_and_resolves() {
    let chord = parse_shortcut(LOCK_SCREEN_CHORD);
    assert_eq!(chord.rendered_label(), "Cmd+Ctrl+Q");
    assert!(
        hid_usage_to_macos(chord.key().code()).is_some(),
        "the Lock Screen chord has no macOS virtual-key mapping"
    );
}

/// Apps tell the buttons past the second apart only by their number, and the
/// hook skips the click only by its tag.
#[test]
fn a_click_goes_out_as_a_tagged_press_and_release_of_its_button() {
    use CGEventType::{
        LeftMouseDown, LeftMouseUp, OtherMouseDown, OtherMouseUp, RightMouseDown, RightMouseUp,
    };
    for (button, expected, number) in [
        (MouseButton::Left, [LeftMouseDown, LeftMouseUp], 0),
        (MouseButton::Right, [RightMouseDown, RightMouseUp], 1),
        (MouseButton::Middle, [OtherMouseDown, OtherMouseUp], 2),
        (MouseButton::Back, [OtherMouseDown, OtherMouseUp], 3),
        (MouseButton::Forward, [OtherMouseDown, OtherMouseUp], 4),
        (MouseButton::Button6, [OtherMouseDown, OtherMouseUp], 5),
        (MouseButton::Button7, [OtherMouseDown, OtherMouseUp], 6),
        (MouseButton::Button8, [OtherMouseDown, OtherMouseUp], 7),
        (MouseButton::Button9, [OtherMouseDown, OtherMouseUp], 8),
    ] {
        posted::clear();
        dispatch_click(button);
        let events = posted::take();
        let kinds: Vec<_> = events.iter().map(|event| event.get_type() as u32).collect();
        assert_eq!(kinds, expected.map(|kind| kind as u32), "{button:?}");
        for event in &events {
            assert_eq!(
                event.get_integer_value_field(EventField::MOUSE_EVENT_BUTTON_NUMBER),
                number,
                "{button:?}"
            );
            assert_eq!(
                event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
                crate::SYNTHETIC_EVENT_USER_DATA,
                "{button:?}"
            );
        }
    }
}
