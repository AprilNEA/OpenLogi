use std::sync::PoisonError;

use core_graphics::event::{CGEventFlags, CGEventType, EventField};
use openlogi_core::binding::{KeyboardUsage, Modifiers, Shortcut};

use super::{
    HELD_KEY_PRESSES, KeyEdge, TYPED_TEXT_KEYS, cg_flags, combo_key, held_key_event, key_event,
    keystroke, needs_arrow_flags, post_key, tap_to_app, text_events, typed_text_key,
};
use crate::inject::macos::{combo, event::posted, virtual_keyboard::FakeVirtualKeyboard};
use crate::inject::{HeldKey, KeyPhase, parse_shortcut};

const NONE: CGEventFlags = CGEventFlags::CGEventFlagNull;
const COMMAND: CGEventFlags = CGEventFlags::CGEventFlagCommand;
const CONTROL: CGEventFlags = CGEventFlags::CGEventFlagControl;
const SHIFT: CGEventFlags = CGEventFlags::CGEventFlagShift;
const OPTION: CGEventFlags = CGEventFlags::CGEventFlagAlternate;
const FN: CGEventFlags = CGEventFlags::CGEventFlagSecondaryFn;
const PAD: CGEventFlags = CGEventFlags::CGEventFlagNumericPad;
const LEFT_ARROW: u16 = 0x7b;
const RIGHT_ARROW: u16 = 0x7c;

#[test]
fn a_one_shot_chord_leaves_a_held_ordinary_key_alone() {
    let fake = FakeVirtualKeyboard::install();
    for (label, vk) in [("Space", 0x31), ("Left", LEFT_ARROW)] {
        let combo = label.parse().expect("chord");
        let hold = crate::inject::press_hold(&combo, openlogi_core::binding::HeldKeys::WholeChord);
        let before = fake.hid_report_count();
        posted::clear();
        post_key(vk, CONTROL);
        let events = posted::take();
        let after = fake.hid_report_count();
        drop(hold);
        assert_eq!(
            after, before,
            "a held {label} must not be tapped through HID"
        );
        assert!(
            events.is_empty(),
            "a held {label} must not be tapped through CGEvents"
        );
    }
}

/// Reverting `keyboard.rs` `post_key`'s `needs_arrow_flags` guard restores the bug:
/// ⌃←/⌃→ go through the installed virtual HID keyboard and lose arrow flags.
#[test]
fn post_key_control_arrows_use_cg_events_without_virtual_hid() {
    posted::clear();
    let fake_vk = FakeVirtualKeyboard::install();
    for &(vk, flags) in &[(LEFT_ARROW, CONTROL), (RIGHT_ARROW, CONTROL | FN)] {
        posted::clear();
        post_key(vk, flags);
        assert_eq!(
            fake_vk.hid_report_count(),
            0,
            "virtual HID must not carry ⌃←/⌃→ (reverts at `keyboard.rs` `post_key` guard)"
        );
        let events = posted::take();
        let arrows: Vec<_> = events
            .iter()
            .filter(|edge| {
                edge.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE) == i64::from(vk)
            })
            .collect();
        assert_eq!(
            arrows.len(),
            2,
            "balanced key-down and key-up CGEvents for the arrow"
        );
        assert!(
            arrows
                .iter()
                .any(|edge| matches!(edge.get_type(), CGEventType::KeyDown))
        );
        assert!(
            arrows
                .iter()
                .any(|edge| matches!(edge.get_type(), CGEventType::KeyUp))
        );
        for edge in arrows {
            assert!(
                edge.get_flags().contains(CONTROL | FN | PAD),
                "arrow flags must reach WindowServer as CGEvents"
            );
        }
    }
}

#[test]
fn only_control_left_and_right_require_the_cg_event_path() {
    for arrow in [0x7b, 0x7c] {
        assert!(needs_arrow_flags(arrow, CONTROL));
        assert!(needs_arrow_flags(arrow, CONTROL | FN));
        assert!(!needs_arrow_flags(arrow, NONE));
        assert!(!needs_arrow_flags(arrow, COMMAND | CONTROL));
        assert!(!needs_arrow_flags(arrow, CONTROL | SHIFT));
        assert!(!needs_arrow_flags(arrow, CONTROL | OPTION));
    }
    assert!(!needs_arrow_flags(0x7d, CONTROL));
    assert!(!needs_arrow_flags(0x7e, CONTROL));
    assert!(!needs_arrow_flags(0x14, CONTROL));
}

/// A modifier key's edges become `FlagsChanged`, as a physical keyboard's do,
/// so only the flags tell its press from its release.
#[derive(Debug, PartialEq, Eq)]
enum Edge {
    Down,
    Up,
    Flags,
}
use Edge::{Down, Flags, Up};

/// Each edge's event as (virtual key, edge, flags). Also checks that the
/// key and phase the virtual keyboard is offered are the event's own, so
/// both paths type the same keystroke.
fn edges(edges: &[KeyEdge]) -> Vec<(i64, Edge, CGEventFlags)> {
    edges
        .iter()
        .map(|edge| {
            let event = &edge.event;
            let keycode = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
            assert_eq!(keycode, i64::from(edge.virtual_key));
            let down = match event.get_type() {
                CGEventType::KeyDown => true,
                CGEventType::KeyUp => false,
                CGEventType::FlagsChanged => event.get_flags().contains(match keycode {
                    0x37 => COMMAND,
                    0x38 => SHIFT,
                    0x3a => OPTION,
                    0x3b => CONTROL,
                    other => panic!("unexpected modifier key {other:#x}"),
                }),
                other => panic!("unexpected event type {other:?}"),
            };
            assert_eq!(edge.phase == KeyPhase::Down, down, "{keycode:#x}");
            let kind = match event.get_type() {
                CGEventType::FlagsChanged => Flags,
                _ if down => Down,
                _ => Up,
            };
            (keycode, kind, event.get_flags())
        })
        .collect()
}

/// The default "Move right a space" record is ⌃→ with the Fn bit, which
/// is how Apple keyboards report arrow keys.
#[test]
fn space_shortcut_presses_control_as_a_key_and_flags_the_arrow_like_a_keyboard() {
    assert!(needs_arrow_flags(0x7c, CONTROL | FN));
    let events = keystroke(0x7c, CONTROL | FN, Modifiers::empty()).expect("keyboard events");
    assert_eq!(
        edges(&events),
        [
            (0x3b, Flags, CONTROL),
            (0x7c, Down, CONTROL | FN | PAD),
            (0x7c, Up, CONTROL | FN | PAD),
            (0x3b, Flags, NONE),
        ]
    );
}

/// A custom ⌃← shortcut carries no Fn bit, but its arrow must be flagged
/// as the Spaces record expects, or the Space does not move (#2178).
#[test]
fn a_custom_arrow_shortcut_flags_the_arrow_like_a_keyboard() {
    assert!(needs_arrow_flags(0x7b, CONTROL));
    let events = keystroke(0x7b, CONTROL, Modifiers::empty()).expect("keyboard events");
    assert_eq!(
        edges(&events),
        [
            (0x3b, Flags, CONTROL),
            (0x7b, Down, CONTROL | FN | PAD),
            (0x7b, Up, CONTROL | FN | PAD),
            (0x3b, Flags, NONE),
        ]
    );
}

#[test]
fn keystroke_nests_several_modifiers_and_flags_only_arrows_as_numeric_pad() {
    assert!(!needs_arrow_flags(0x14, COMMAND | SHIFT));
    let events = keystroke(0x14, COMMAND | SHIFT, Modifiers::empty()).expect("keyboard events");
    assert_eq!(
        edges(&events),
        [
            (0x37, Flags, COMMAND),
            (0x38, Flags, COMMAND | SHIFT),
            (0x14, Down, COMMAND | SHIFT),
            (0x14, Up, COMMAND | SHIFT),
            (0x38, Flags, COMMAND),
            (0x37, Flags, NONE),
        ]
    );
}

/// A Tab that only carries Command's flag left Command down and the App
/// Switcher open (#2178).
#[test]
fn a_shortcut_releases_every_modifier_it_presses() {
    let events = keystroke(0x30, COMMAND, Modifiers::empty()).expect("keyboard events");
    assert_eq!(
        edges(&events),
        [
            (0x37, Flags, COMMAND),
            (0x30, Down, COMMAND),
            (0x30, Up, COMMAND),
            (0x37, Flags, NONE),
        ]
    );
    let events = keystroke(0x30, CONTROL | SHIFT, Modifiers::empty()).expect("keyboard events");
    assert_eq!(
        edges(&events),
        [
            (0x3b, Flags, CONTROL),
            (0x38, Flags, CONTROL | SHIFT),
            (0x30, Down, CONTROL | SHIFT),
            (0x30, Up, CONTROL | SHIFT),
            (0x38, Flags, CONTROL),
            (0x3b, Flags, NONE),
        ]
    );
}

#[test]
fn keystroke_leaves_shared_held_modifiers_down() {
    let mut held = Modifiers::empty();
    held.set(Modifiers::CONTROL, true);
    let events = keystroke(0x7c, CONTROL | FN, held).expect("keyboard events");
    assert_eq!(
        edges(&events),
        [
            (0x7c, Down, CONTROL | FN | PAD),
            (0x7c, Up, CONTROL | FN | PAD),
        ]
    );
}

/// A held modifier the shortcut does not use would make it a different
/// shortcut.
#[test]
fn keystroke_lifts_held_modifiers_the_shortcut_does_not_use() {
    let mut held = Modifiers::empty();
    held.set(Modifiers::CONTROL, true);
    held.set(Modifiers::SHIFT, true);
    let events = keystroke(0x7c, CONTROL | FN, held).expect("keyboard events");
    assert_eq!(
        edges(&events),
        [
            (0x38, Flags, CONTROL),
            (0x7c, Down, CONTROL | FN | PAD),
            (0x7c, Up, CONTROL | FN | PAD),
            (0x38, Flags, CONTROL | SHIFT),
        ]
    );

    let mut held = Modifiers::empty();
    held.set(Modifiers::SHIFT, true);
    let events = keystroke(0x7c, CONTROL | FN, held).expect("keyboard events");
    assert_eq!(
        edges(&events),
        [
            (0x38, Flags, NONE),
            (0x3b, Flags, CONTROL),
            (0x7c, Down, CONTROL | FN | PAD),
            (0x7c, Up, CONTROL | FN | PAD),
            (0x3b, Flags, NONE),
            (0x38, Flags, SHIFT),
        ]
    );
}

/// The hook skips OpenLogi's own key edges only by their tag.
#[test]
fn every_keystroke_edge_carries_the_synthetic_tag() {
    for edge in keystroke(0x7b, CONTROL | FN, Modifiers::empty()).expect("keyboard events") {
        assert_eq!(
            edge.event
                .get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
            crate::SYNTHETIC_EVENT_USER_DATA
        );
    }
}

#[test]
fn held_edges_carry_the_aggregate_modifier_state() {
    let mut modifiers = Modifiers::empty();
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

/// The user is holding a modifier: only the key goes down and up, carrying
/// the flag, to the frontmost app alone. A Command edge would release the
/// user's own hold system-wide, and at a tap location the flags would replace
/// the modifiers WindowServer reports held.
#[test]
fn a_tap_under_held_modifiers_posts_only_its_key_to_the_app() {
    let zoom_in = parse_shortcut("Cmd+=");
    let vk = combo_key(&zoom_in).expect("`=` has a macOS key");
    posted::clear();
    tap_to_app(vk, cg_flags(zoom_in.modifiers()), 42);
    let posted = posted::take_with_pids();
    let kinds: Vec<_> = posted
        .iter()
        .map(|(event, _)| event.get_type() as u32)
        .collect();
    assert_eq!(
        kinds,
        [CGEventType::KeyDown as u32, CGEventType::KeyUp as u32],
        "one key-down and one key-up"
    );
    for (event, pid) in &posted {
        assert_eq!(
            event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
            i64::from(vk),
            "no modifier key edge"
        );
        assert!(
            event.get_flags().contains(COMMAND),
            "the edge carries Command"
        );
        assert_eq!(*pid, Some(42), "the edge goes to the app alone");
    }
}

/// A key-up on a key a held chord keeps down would end that hold early, so a
/// tap posts nothing while a held `Cmd+-` keeps its key down.
#[test]
fn a_tap_skips_a_key_a_held_chord_keeps_down() {
    let zoom_out = parse_shortcut("Cmd+-");
    let vk = combo_key(&zoom_out).expect("`-` has a macOS key");
    HELD_KEY_PRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(zoom_out.key(), vk);
    posted::clear();
    tap_to_app(vk, cg_flags(zoom_out.modifiers()), 42);
    let posted = posted::take();
    HELD_KEY_PRESSES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .remove(&zoom_out.key());
    assert!(posted.is_empty(), "no edge on the held key");
}
