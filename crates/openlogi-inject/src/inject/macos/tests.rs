use std::sync::PoisonError;

use core_graphics::event::{CGEventFlags, CGEventType, EventField};
use openlogi_core::binding::{Action, KeyboardUsage, Shortcut};

use super::{
    HELD_KEY_PRESSES, LOCK_SCREEN_CHORD, TYPED_TEXT_KEYS, clear_posted_cg_events, combo,
    held_key_event, hid_usage_to_macos, key_event, post_key, take_posted_cg_events, text_events,
    typed_text_key, virtual_keyboard,
};
use super::{
    JOINING_EVENT_USER_DATA, PostedCgEvent, execute, forget_keyboard_modifiers, is_synthetic_event,
    join_keyboard_modifiers, joined_key, keyboard_modifier_changed, tagged_key_event,
};
use crate::inject::{HeldKey, HeldModifiers, KeyPhase, KeyboardModifiers, parse_shortcut};

const CONTROL: CGEventFlags = CGEventFlags::CGEventFlagControl;
const FN: CGEventFlags = CGEventFlags::CGEventFlagSecondaryFn;
const PAD: CGEventFlags = CGEventFlags::CGEventFlagNumericPad;
const LEFT_ARROW: u16 = 0x7b;
const RIGHT_ARROW: u16 = 0x7c;
/// Shift as a keyboard's left Shift key reports it, `NX_DEVICELSHIFTKEYMASK`
/// included.
const LEFT_SHIFT: CGEventFlags = CGEventFlags::from_bits_retain(0x2_0002);

/// Reverting `macos.rs` `post_key`'s `needs_arrow_flags` guard restores the bug:
/// ⌃←/⌃→ go through the installed virtual HID keyboard and lose arrow flags.
#[test]
fn post_key_control_arrows_use_cg_events_without_virtual_hid() {
    clear_posted_cg_events();
    let fake_vk = virtual_keyboard::FakeVirtualKeyboard::install();
    for &(vk, flags) in &[(LEFT_ARROW, CONTROL), (RIGHT_ARROW, CONTROL | FN)] {
        clear_posted_cg_events();
        post_key(vk, flags);
        assert_eq!(
            fake_vk.hid_report_count(),
            0,
            "virtual HID must not carry ⌃←/⌃→ (reverts at `macos.rs` `post_key` guard)"
        );
        let posted = take_posted_cg_events();
        let arrows: Vec<_> = posted
            .iter()
            .filter(|edge| edge.keycode == i64::from(vk))
            .collect();
        assert_eq!(
            arrows.len(),
            2,
            "balanced key-down and key-up CGEvents for the arrow"
        );
        assert!(arrows.iter().any(|edge| edge.down));
        assert!(arrows.iter().any(|edge| !edge.down));
        for edge in arrows {
            assert!(
                edge.flags.contains(CONTROL | FN | PAD),
                "arrow flags must reach WindowServer as CGEvents"
            );
        }
    }
}

/// The tap sees the modifier key `vk` change on a keyboard that reports `flags`.
fn modifier_event(vk: u16, flags: CGEventFlags, virtual_keyboard: bool) {
    let event = key_event(vk, CGEventFlags::empty(), KeyPhase::Down).expect("a key event");
    event.set_flags(flags);
    keyboard_modifier_changed(&event, virtual_keyboard);
}

/// What `execute` posts as `CGEvent`s for a button bound to Up while the
/// keyboard's left Shift is down. The caller's fake virtual keyboard keeps
/// tests that set the keyboard's modifiers apart.
fn press_up_with_shift(
    _serial: &virtual_keyboard::FakeVirtualKeyboard,
    keyboard: KeyboardModifiers,
) -> Vec<PostedCgEvent> {
    clear_posted_cg_events();
    modifier_event(0x38, LEFT_SHIFT, false);
    execute(&Action::CustomShortcut(parse_shortcut("Up")), keyboard);
    forget_keyboard_modifiers();
    take_posted_cg_events()
}

/// The report in #2564. The key goes out without Shift: if the user lets go
/// before it passes the tap, a Shift it carried would stay down.
#[test]
fn a_recorded_shortcut_leaves_the_users_shift_to_the_tap() {
    let fake_vk = virtual_keyboard::FakeVirtualKeyboard::install();
    let posted = press_up_with_shift(&fake_vk, KeyboardModifiers::Join);
    assert_eq!(fake_vk.hid_report_count(), 0);
    assert_eq!(posted.len(), 2);
    for edge in posted {
        assert_eq!((edge.keycode, edge.flags), (0x7e, FN | PAD));
        assert_ne!(edge.user_data, crate::SYNTHETIC_EVENT_USER_DATA);
        assert!(is_synthetic_event(edge.user_data));
    }
}

#[test]
fn a_triggers_modifiers_leave_the_key_on_the_virtual_keyboard() {
    let fake_vk = virtual_keyboard::FakeVirtualKeyboard::install();
    assert_eq!(press_up_with_shift(&fake_vk, KeyboardModifiers::Omit), []);
    assert!(fake_vk.hid_report_count() > 0);
}

#[test]
fn the_tap_adds_what_the_keyboard_holds_when_the_key_passes() {
    let _serial = virtual_keyboard::FakeVirtualKeyboard::install();
    let flags_after_tap = |joins: bool| {
        let user_data = if joins {
            JOINING_EVENT_USER_DATA
        } else {
            crate::SYNTHETIC_EVENT_USER_DATA
        };
        let event = tagged_key_event(0x7e, CGEventFlags::empty(), KeyPhase::Down, user_data)
            .expect("a key event");
        join_keyboard_modifiers(&event);
        event.get_flags()
    };

    modifier_event(0x38, LEFT_SHIFT, false);
    assert_eq!(flags_after_tap(true), CGEventFlags::CGEventFlagShift);
    assert_eq!(flags_after_tap(false), CGEventFlags::empty());
    // Released before the key passes.
    modifier_event(0x38, CGEventFlags::empty(), false);
    assert_eq!(flags_after_tap(true), CGEventFlags::empty());
    // A flag no keyboard key backs is another program's, or our own.
    modifier_event(0x38, CGEventFlags::CGEventFlagShift, false);
    assert_eq!(flags_after_tap(true), CGEventFlags::empty());
    // Our virtual keyboard holds Control, and the event of the user's Shift
    // shows it too.
    let left_control = CGEventFlags::from_bits_retain(0x4_0001);
    modifier_event(0x3b, left_control, true);
    modifier_event(0x38, LEFT_SHIFT | left_control, false);
    assert_eq!(flags_after_tap(true), CGEventFlags::CGEventFlagShift);
    // The user presses Control as well. It is up once the virtual keyboard's
    // release shows it up.
    modifier_event(0x3b, LEFT_SHIFT | left_control, false);
    assert_eq!(
        flags_after_tap(true),
        CGEventFlags::CGEventFlagShift | CONTROL
    );
    modifier_event(0x3b, LEFT_SHIFT, true);
    assert_eq!(flags_after_tap(true), CGEventFlags::CGEventFlagShift);
    forget_keyboard_modifiers();
}

/// Dvorak-QWERTY ⌘ types a character with another key while Command is down.
#[test]
fn modifier_change_during_layout_lookup() {
    let _serial = virtual_keyboard::FakeVirtualKeyboard::install();
    let left_command = CGEventFlags::from_bits_retain(0x10_0008);
    let key_after = |before, during| {
        modifier_event(0x37, before, false);
        joined_key(false, |command| {
            modifier_event(0x37, during, false);
            Some(u16::from(command))
        })
    };

    let up = CGEventFlags::empty();
    assert_eq!(key_after(left_command, left_command), Some(1));
    assert_eq!(key_after(left_command, up), Some(0));
    assert_eq!(key_after(up, left_command), Some(1));
    forget_keyboard_modifiers();
}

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

#[test]
fn held_edges_carry_the_aggregate_modifier_state() {
    let mut modifiers = HeldModifiers::default();
    let (_, flags) = held_key_event(HeldKey::Command, KeyPhase::Down, &mut modifiers)
        .expect("Command has a macOS virtual-key mapping");
    assert!(flags.contains(CGEventFlags::CGEventFlagCommand));

    let (_, flags) = held_key_event(HeldKey::Control, KeyPhase::Down, &mut modifiers)
        .expect("Control has a macOS virtual-key mapping");
    assert!(flags.contains(CGEventFlags::CGEventFlagCommand));
    assert!(flags.contains(CGEventFlags::CGEventFlagControl));

    let key = combo(Shortcut::Copy).key();
    let (_, flags) = held_key_event(HeldKey::Key(key), KeyPhase::Up, &mut modifiers)
        .expect("Copy's key has a macOS virtual-key mapping");
    assert!(flags.contains(CGEventFlags::CGEventFlagCommand));
    assert!(flags.contains(CGEventFlags::CGEventFlagControl));

    let (_, flags) = held_key_event(HeldKey::Command, KeyPhase::Up, &mut modifiers)
        .expect("Command has a macOS virtual-key mapping");
    assert!(!flags.contains(CGEventFlags::CGEventFlagCommand));
    assert!(flags.contains(CGEventFlags::CGEventFlagControl));
}

/// A key-down with no key-up leaves its key logically down, and an event
/// that inherits a held modifier types a shortcut instead of text.
#[test]
fn typed_text_releases_each_character_and_carries_no_modifier() {
    let events = text_events("aé", TYPED_TEXT_KEYS[0]).expect("keyboard events");
    let kinds: Vec<_> = events.iter().map(|event| event.get_type() as u32).collect();
    let (down, up) = (CGEventType::KeyDown as u32, CGEventType::KeyUp as u32);
    assert_eq!(kinds, [down, up, down, up]);
    let modifiers = CGEventFlags::CGEventFlagCommand
        | CGEventFlags::CGEventFlagControl
        | CGEventFlags::CGEventFlagShift
        | CGEventFlags::CGEventFlagAlternate;
    for event in &events {
        assert!(!event.get_flags().intersects(modifiers));
        assert_eq!(
            event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
            crate::SYNTHETIC_EVENT_USER_DATA
        );
    }
}

/// A key-up on a key a held chord keeps down would end that hold early.
#[test]
fn typed_text_skips_a_key_a_held_chord_keeps_down() {
    let usage = KeyboardUsage::try_from(0x04).expect("0x04 is a valid keyboard usage");
    HELD_KEY_PRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(usage, TYPED_TEXT_KEYS[0]);
    let key = typed_text_key();
    HELD_KEY_PRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&usage);
    assert_eq!(key, Some(TYPED_TEXT_KEYS[1]));
}

/// The hook skips a key edge only by this tag.
#[test]
fn posted_key_edges_carry_the_synthetic_tag() {
    for phase in [KeyPhase::Down, KeyPhase::Up] {
        let event =
            key_event(0x0c, CGEventFlags::CGEventFlagCommand, phase).expect("a keyboard event");
        assert_eq!(
            event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
            crate::SYNTHETIC_EVENT_USER_DATA
        );
    }
}

#[test]
fn keypad_events_keep_their_identity_on_both_edges() {
    let modifiers = CGEventFlags::CGEventFlagControl | CGEventFlags::CGEventFlagShift;
    // Events.h's keypad keycodes, including Enter; F20 (0x5a) sits in the
    // middle of this range but is not a keypad key.
    for vk in [
        0x41, 0x43, 0x45, 0x4b, 0x4c, 0x4e, 0x51, 0x52, 0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59,
        0x5b, 0x5c,
    ] {
        for phase in [KeyPhase::Down, KeyPhase::Up] {
            let event = key_event(vk, modifiers, phase).expect("a keyboard event");
            assert_eq!(
                event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
                i64::from(vk)
            );
            assert_eq!(
                event.get_flags(),
                modifiers | CGEventFlags::CGEventFlagNumericPad,
                "keycode {vk:#04x}, {phase:?}"
            );
        }
    }
    // Main Return, digits, punctuation, and modifiers must not acquire Pad.
    for vk in [0x24, 0x12, 0x1d, 0x1b, 0x18, 0x2f, 0x2c, 0x38, 0x3b, 0x5a] {
        for phase in [KeyPhase::Down, KeyPhase::Up] {
            let event = key_event(vk, modifiers, phase).expect("a keyboard event");
            assert_eq!(event.get_flags(), modifiers, "keycode {vk:#04x}");
        }
    }
}
