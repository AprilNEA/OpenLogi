use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use core_graphics::event::CGEventFlags;
use objc2_core_foundation::{CFDictionary, CFNumber, CFString, CFType};
use openlogi_device_registry::UsbId;

use super::{
    HidModifiers, Installed, KEY_SLOTS, Keyboard, Offer, PRODUCT, PRODUCT_ID, Pressed,
    REPORT_DESCRIPTOR, REPORT_LEN, Report, Routed, SendError, Sink, VENDOR_ID, device, holds,
    is_virtual_keyboard_product, modifier_bits, modifier_flags, offer, repress_edges,
};
use crate::inject::KeyPhase;

const KEY_C: u8 = 0x06;
const KEY_V: u8 = 0x19;
const LEFT_ARROW: u8 = 0x50;
const COMMAND_USAGE: u8 = 0xe3;
const SHIFT_USAGE: u8 = 0xe1;
/// `kIOReturnNoDevice` (`0xe00002c0`).
const DEVICE_GONE: SendError = SendError(-536_870_208);

/// Rejects every send from the `fail_from`th on, as a device that went away
/// does.
#[derive(Clone, Default)]
pub(super) struct Recorder {
    sent: Arc<Mutex<Vec<Report>>>,
    attempts: Arc<AtomicUsize>,
    fail_from: Option<usize>,
}

impl Recorder {
    fn failing_from(attempt: usize) -> Self {
        Self {
            fail_from: Some(attempt),
            ..Self::default()
        }
    }

    pub(super) fn reports(&self) -> Vec<Report> {
        self.sent.lock().expect("recorder lock poisoned").clone()
    }

    pub(super) fn report_count(&self) -> usize {
        self.sent.lock().expect("recorder lock poisoned").len()
    }

    pub(super) fn attempt_count(&self) -> usize {
        self.attempts.load(Ordering::Relaxed)
    }
}

impl Sink for Recorder {
    fn send(&self, report: Report) -> Result<(), SendError> {
        let attempt = self.attempts.fetch_add(1, Ordering::Relaxed);
        if self.fail_from.is_some_and(|from| attempt >= from) {
            return Err(DEVICE_GONE);
        }
        self.sent
            .lock()
            .expect("recorder lock poisoned")
            .push(report);
        Ok(())
    }
}

fn report(modifiers: HidModifiers, keys: &[u8]) -> Report {
    let mut bytes = [0; REPORT_LEN];
    bytes[0] = modifiers.bits();
    bytes[2..2 + keys.len()].copy_from_slice(keys);
    Report(bytes)
}

fn pressed(modifiers: HidModifiers, keys: &[u8]) -> Pressed {
    let mut pressed = Pressed::EMPTY;
    pressed.modifiers = modifiers;
    pressed.keys[..keys.len()].copy_from_slice(keys);
    pressed
}

fn installed(recorder: &Recorder) -> Installed<Recorder> {
    Installed {
        id: 0,
        keyboard: Keyboard::new(recorder.clone()),
    }
}

#[test]
fn a_tap_presses_its_modifiers_around_the_key() {
    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    assert_eq!(
        keyboard.tap(KEY_C, HidModifiers::LEFT_COMMAND),
        Routed::Sent
    );
    assert_eq!(
        recorder.reports(),
        [
            report(HidModifiers::LEFT_COMMAND, &[]),
            report(HidModifiers::LEFT_COMMAND, &[KEY_C]),
            report(HidModifiers::LEFT_COMMAND, &[]),
            report(HidModifiers::empty(), &[]),
        ]
    );
    assert!(keyboard.pressed.is_empty());
}

#[test]
fn a_tap_without_modifiers_is_one_press_and_release() {
    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    assert_eq!(
        keyboard.tap(LEFT_ARROW, HidModifiers::empty()),
        Routed::Sent
    );
    assert_eq!(
        recorder.reports(),
        [
            report(HidModifiers::empty(), &[LEFT_ARROW]),
            report(HidModifiers::empty(), &[])
        ]
    );
}

#[test]
fn keypad_enter_does_not_release_a_held_main_return() {
    use crate::inject::macos::keycode::macos_to_hid_usage;

    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    let main = macos_to_hid_usage(0x24).expect("Return usage");
    let keypad = macos_to_hid_usage(0x4c).expect("keypad Enter usage");
    assert_eq!(keyboard.edge(main, KeyPhase::Down), Routed::Sent);
    assert_eq!(keyboard.tap(keypad, HidModifiers::empty()), Routed::Sent);
    assert_eq!(keyboard.edge(main, KeyPhase::Up), Routed::Sent);
    assert_eq!(
        recorder.reports(),
        [
            report(HidModifiers::empty(), &[0x28]),
            report(HidModifiers::empty(), &[0x28, 0x58]),
            report(HidModifiers::empty(), &[0x28]),
            report(HidModifiers::empty(), &[]),
        ]
    );
}

#[test]
fn a_tap_leaves_the_modifiers_a_held_chord_holds_down() {
    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    assert_eq!(keyboard.edge(COMMAND_USAGE, KeyPhase::Down), Routed::Sent);
    assert_eq!(
        keyboard.tap(KEY_C, HidModifiers::LEFT_COMMAND | HidModifiers::LEFT_SHIFT),
        Routed::Sent
    );
    let both = HidModifiers::LEFT_COMMAND | HidModifiers::LEFT_SHIFT;
    assert_eq!(
        recorder.reports(),
        [
            report(HidModifiers::LEFT_COMMAND, &[]),
            report(both, &[]),
            report(both, &[KEY_C]),
            report(both, &[]),
            report(HidModifiers::LEFT_COMMAND, &[]),
        ]
    );
    assert!(keyboard.pressed.holds(COMMAND_USAGE));
}

#[test]
fn a_tap_of_a_key_the_device_holds_is_declined() {
    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    assert_eq!(keyboard.edge(KEY_C, KeyPhase::Down), Routed::Sent);
    assert_eq!(
        keyboard.tap(KEY_C, HidModifiers::LEFT_COMMAND),
        Routed::Declined
    );
    assert_eq!(
        recorder.reports(),
        [report(HidModifiers::empty(), &[KEY_C])]
    );
}

#[test]
fn held_edges_press_and_release_in_pairs() {
    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    for (usage, phase) in [
        (COMMAND_USAGE, KeyPhase::Down),
        (SHIFT_USAGE, KeyPhase::Down),
        (KEY_V, KeyPhase::Down),
        (KEY_V, KeyPhase::Up),
        (SHIFT_USAGE, KeyPhase::Up),
        (COMMAND_USAGE, KeyPhase::Up),
    ] {
        assert_eq!(
            keyboard.edge(usage, phase),
            Routed::Sent,
            "{usage:#04x} {phase:?}"
        );
    }
    let both = HidModifiers::LEFT_COMMAND | HidModifiers::LEFT_SHIFT;
    assert_eq!(
        recorder.reports(),
        [
            report(HidModifiers::LEFT_COMMAND, &[]),
            report(both, &[]),
            report(both, &[KEY_V]),
            report(both, &[]),
            report(HidModifiers::LEFT_COMMAND, &[]),
            report(HidModifiers::empty(), &[]),
        ]
    );
}

/// A key the `CGEvent` path pressed is released there too.
#[test]
fn an_up_edge_the_device_did_not_press_is_declined() {
    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    assert_eq!(keyboard.edge(KEY_C, KeyPhase::Up), Routed::Declined);
    assert_eq!(keyboard.edge(COMMAND_USAGE, KeyPhase::Up), Routed::Declined);
    assert!(recorder.reports().is_empty());
}

#[test]
fn a_press_past_the_rollover_is_declined_and_so_is_its_release() {
    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    let keys: Vec<u8> = (0x04..).take(KEY_SLOTS).collect();
    for &key in &keys {
        assert_eq!(keyboard.edge(key, KeyPhase::Down), Routed::Sent);
    }
    assert_eq!(keyboard.edge(KEY_V, KeyPhase::Down), Routed::Declined);
    assert_eq!(keyboard.tap(KEY_V, HidModifiers::empty()), Routed::Declined);
    assert_eq!(keyboard.edge(KEY_V, KeyPhase::Up), Routed::Declined);
    assert_eq!(
        recorder.reports().last(),
        Some(&report(HidModifiers::empty(), &keys))
    );
}

#[test]
fn releasing_a_key_keeps_the_others_in_press_order() {
    let mut pressed = Pressed::EMPTY;
    for key in [0x04, 0x05, 0x06] {
        assert!(pressed.press(key));
    }
    pressed.release(0x05);
    assert_eq!(
        pressed.report(),
        report(HidModifiers::empty(), &[0x04, 0x06])
    );
    assert!(pressed.press(0x07));
    assert_eq!(
        pressed.report(),
        report(HidModifiers::empty(), &[0x04, 0x06, 0x07])
    );
}

#[test]
fn dropping_the_keyboard_releases_every_held_key() {
    let recorder = Recorder::default();
    let mut keyboard = Keyboard::new(recorder.clone());
    assert_eq!(keyboard.edge(COMMAND_USAGE, KeyPhase::Down), Routed::Sent);
    assert_eq!(keyboard.edge(KEY_C, KeyPhase::Down), Routed::Sent);
    drop(keyboard);
    assert_eq!(
        recorder.reports().last(),
        Some(&report(HidModifiers::empty(), &[]))
    );
}

#[test]
fn dropping_an_idle_keyboard_sends_nothing() {
    let recorder = Recorder::default();
    drop(Keyboard::new(recorder.clone()));
    assert_eq!(recorder.attempt_count(), 0);
}

#[test]
fn an_empty_slot_leaves_every_edge_to_the_cgevent_path() {
    let mut slot: Option<Installed<Recorder>> = None;
    assert_eq!(
        offer(&mut slot, |keyboard| keyboard
            .tap(KEY_C, HidModifiers::empty())),
        Offer::routed(false)
    );
}

#[test]
fn a_failed_down_edge_removes_the_device_and_falls_back() {
    let recorder = Recorder::failing_from(0);
    let mut slot = Some(installed(&recorder));
    assert_eq!(
        offer(&mut slot, |keyboard| keyboard.edge(KEY_C, KeyPhase::Down)),
        Offer::routed(false)
    );
    assert!(slot.is_none(), "a failed device must be removed");
    // Removal still tried to report the key released.
    assert_eq!(recorder.attempt_count(), 2);
}

#[test]
fn a_failed_up_edge_counts_as_released_by_the_removal() {
    let recorder = Recorder::failing_from(1);
    let mut slot = Some(installed(&recorder));
    assert!(offer(&mut slot, |keyboard| keyboard.edge(KEY_C, KeyPhase::Down)).carried);
    assert_eq!(
        offer(&mut slot, |keyboard| keyboard.edge(KEY_C, KeyPhase::Up)),
        Offer::routed(true)
    );
    assert!(slot.is_none());
}

#[test]
fn an_installation_stops_holding_the_slot_once_its_device_fails() {
    let recorder = Recorder::failing_from(1);
    let mut slot = Some(installed(&recorder));
    assert!(holds(slot.as_ref(), 0));
    assert!(
        !holds(slot.as_ref(), 1),
        "another installation's device is not this one's"
    );

    assert!(offer(&mut slot, |keyboard| keyboard.edge(KEY_C, KeyPhase::Down)).carried);
    assert!(holds(slot.as_ref(), 0));
    let _ = offer(&mut slot, |keyboard| keyboard.edge(KEY_V, KeyPhase::Down));
    assert!(
        !holds(slot.as_ref(), 0),
        "a removed device no longer carries keys"
    );
}

/// The device rejects every report after those two.
fn holding_command_and_left_arrow() -> Option<Installed<Recorder>> {
    let recorder = Recorder::failing_from(2);
    let mut slot = Some(installed(&recorder));
    for usage in [COMMAND_USAGE, LEFT_ARROW] {
        assert!(offer(&mut slot, |keyboard| keyboard.edge(usage, KeyPhase::Down)).carried);
    }
    slot
}

/// The removal releases keys that other chords still hold; they must go
/// down again as `CGEvent`s, or their chords' releases would find them up.
#[test]
fn a_failure_during_a_hold_strands_the_keys_other_chords_hold() {
    let held = pressed(HidModifiers::LEFT_COMMAND, &[LEFT_ARROW]);

    let mut slot = holding_command_and_left_arrow();
    assert_eq!(
        offer(&mut slot, |keyboard| keyboard.edge(KEY_C, KeyPhase::Down)),
        Offer {
            carried: false,
            stranded: held,
        },
        "a failed down edge"
    );
    assert!(slot.is_none());

    let mut slot = holding_command_and_left_arrow();
    assert_eq!(
        offer(&mut slot, |keyboard| keyboard
            .tap(KEY_V, HidModifiers::LEFT_SHIFT)),
        Offer {
            carried: false,
            stranded: held,
        },
        "a failed tap leaves out its own modifiers"
    );

    let mut slot = holding_command_and_left_arrow();
    assert_eq!(
        offer(&mut slot, |keyboard| keyboard
            .edge(LEFT_ARROW, KeyPhase::Up)),
        Offer {
            carried: true,
            stranded: pressed(HidModifiers::LEFT_COMMAND, &[]),
        },
        "a failed up edge leaves out its own key"
    );
}

#[test]
fn stranded_keys_go_down_modifiers_first_with_the_flags_so_far() {
    let control = CGEventFlags::CGEventFlagControl;
    let both = control | CGEventFlags::CGEventFlagCommand;
    assert_eq!(
        repress_edges(pressed(
            HidModifiers::LEFT_COMMAND | HidModifiers::LEFT_CONTROL,
            &[LEFT_ARROW, KEY_C]
        )),
        [(0x3b, control), (0x37, both), (0x7b, both), (0x08, both)]
    );
    assert!(repress_edges(Pressed::EMPTY).is_empty());
}

/// A tap whose key-down never reached the device must still happen, as a
/// `CGEvent`; one whose key-down did must not happen twice.
#[test]
fn a_failed_tap_falls_back_only_when_its_key_never_went_down() {
    for (fail_from, delivered) in [(0, false), (1, false), (2, true), (3, true)] {
        let recorder = Recorder::failing_from(fail_from);
        let mut keyboard = Keyboard::new(recorder.clone());
        assert_eq!(
            keyboard.tap(KEY_C, HidModifiers::LEFT_COMMAND),
            Routed::Failed {
                delivered,
                stranded: Pressed::EMPTY,
                error: DEVICE_GONE
            },
            "failing from send {fail_from}"
        );
        let mut slot = Some(Installed { id: 0, keyboard });
        assert!(
            !offer(&mut slot, |keyboard| keyboard
                .tap(KEY_V, HidModifiers::empty()))
            .carried,
            "the device is still failing"
        );
        assert!(slot.is_none());
    }
}

#[test]
fn flags_map_to_the_left_modifier_bits() {
    assert_eq!(
        modifier_bits(CGEventFlags::CGEventFlagNull),
        HidModifiers::empty()
    );
    assert_eq!(
        modifier_bits(CGEventFlags::CGEventFlagCommand | CGEventFlags::CGEventFlagShift),
        HidModifiers::LEFT_COMMAND | HidModifiers::LEFT_SHIFT
    );
    assert_eq!(
        modifier_bits(CGEventFlags::CGEventFlagControl | CGEventFlags::CGEventFlagAlternate),
        HidModifiers::LEFT_CONTROL | HidModifiers::LEFT_OPTION
    );
    for bits in 0..=0x0f {
        let modifiers = HidModifiers::from_bits_retain(bits);
        assert_eq!(
            modifier_bits(modifier_flags(modifiers)),
            modifiers,
            "{bits:#06b}"
        );
    }
}

/// The device has no handler for an output or feature report.
#[test]
fn the_descriptor_declares_one_input_report_of_report_len_bytes() {
    const INPUT: u8 = 0x80;
    const OUTPUT: u8 = 0x90;
    const FEATURE: u8 = 0xb0;
    const REPORT_SIZE: u8 = 0x74;
    const REPORT_COUNT: u8 = 0x94;
    const REPORT_ID: u8 = 0x84;
    let mut items = REPORT_DESCRIPTOR.iter().copied();
    let (mut size, mut count, mut input_bits) = (0_u32, 0_u32, 0_u32);
    while let Some(prefix) = items.next() {
        let len = match prefix & 0x03 {
            3 => 4,
            n => usize::from(n),
        };
        let data = items
            .by_ref()
            .take(len)
            .enumerate()
            .fold(0_u32, |value, (i, byte)| {
                value | (u32::from(byte) << (8 * i))
            });
        match prefix & 0xfc {
            REPORT_SIZE => size = data,
            REPORT_COUNT => count = data,
            INPUT => input_bits += size * count,
            OUTPUT | FEATURE => panic!("the descriptor declares a report the device cannot answer"),
            REPORT_ID => panic!("the report layout has no report ID byte"),
            _ => {}
        }
    }
    assert_eq!(input_bits, u32::try_from(REPORT_LEN * 8).unwrap());
}

#[test]
fn only_the_virtual_keyboard_product_is_recognised() {
    assert!(is_virtual_keyboard_product(PRODUCT));
    assert!(!is_virtual_keyboard_product(
        "Apple Internal Keyboard / Trackpad"
    ));
    assert!(!is_virtual_keyboard_product(""));
}

fn number_property(properties: &CFDictionary<CFString, CFType>, key: &str) -> Option<i32> {
    properties
        .get(&CFString::from_str(key))?
        .downcast::<CFNumber>()
        .ok()?
        .as_i32()
}

#[test]
fn the_device_properties_carry_its_vendor_and_product_id() {
    let properties = device::properties(
        PRODUCT,
        UsbId {
            vendor: VENDOR_ID,
            product: PRODUCT_ID,
        },
        REPORT_DESCRIPTOR,
    )
    .expect("the HID property keys are valid UTF-8");
    assert_eq!(
        number_property(&properties, "VendorID"),
        Some(i32::from(VENDOR_ID))
    );
    assert_eq!(
        number_property(&properties, "ProductID"),
        Some(i32::from(PRODUCT_ID))
    );
}

#[test]
fn the_device_ids_match_no_keyboard_it_could_be_mistaken_for() {
    /// Apple keyboard product IDs that `AppleHIDKeyboard.kext` binds its
    /// own keyboard drivers to on macOS 27. Karabiner-Elements' virtual
    /// keyboard reports 591 so that one of them takes it.
    const APPLE_KEYBOARD_DRIVER_IDS: [u16; 19] = [
        541, 542, 543, 544, 545, 546, 556, 557, 558, 569, 570, 571, 591, 592, 593, 597, 598, 599,
        0xf00b,
    ];
    assert_ne!(VENDOR_ID, 0);
    assert_ne!(PRODUCT_ID, 0);
    // `openlogi-hid` opens every Logitech device as a HID++ candidate.
    assert_ne!(VENDOR_ID, 0x046d);
    assert!(!APPLE_KEYBOARD_DRIVER_IDS.contains(&PRODUCT_ID));
}
