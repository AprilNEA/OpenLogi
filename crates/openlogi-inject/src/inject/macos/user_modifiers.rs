//! The modifiers held on a real keyboard, and joining them to a shortcut.
//!
//! They are known from the keyboard's own events, which the hook's event tap
//! sees, and join a key as it passes that tap. Both happen in event order, so a
//! key posted just as the user lets go of Shift gets no Shift. Reading the
//! system's modifier state instead would mix in what OpenLogi posts, and a key
//! posted with a modifier flag leaves that modifier down in it.

use std::sync::atomic::{AtomicU64, Ordering};

use core_graphics::event::{CGEvent, CGEventFlags, EventField};

/// The keys of the chord modifiers: virtual key, flag, and the
/// `NX_DEVICE*KEYMASK` bit a keyboard's event carries while the key is down.
const KEYBOARD_KEYS: [(i64, CGEventFlags, u64); 8] = [
    (0x38, CGEventFlags::CGEventFlagShift, 0x02),
    (0x3c, CGEventFlags::CGEventFlagShift, 0x04),
    (0x3b, CGEventFlags::CGEventFlagControl, 0x01),
    (0x3e, CGEventFlags::CGEventFlagControl, 0x2000),
    (0x3a, CGEventFlags::CGEventFlagAlternate, 0x20),
    (0x3d, CGEventFlags::CGEventFlagAlternate, 0x40),
    (0x37, CGEventFlags::CGEventFlagCommand, 0x08),
    (0x36, CGEventFlags::CGEventFlagCommand, 0x10),
];

/// Source user-data of a key event that takes the keyboard's modifiers on its
/// way through the tap.
pub const JOINING_EVENT_USER_DATA: i64 = super::super::SYNTHETIC_EVENT_USER_DATA + 1;

/// The `NX_DEVICE*KEYMASK` bits of the modifier keys down on the keyboard.
static KEYBOARD: AtomicU64 = AtomicU64::new(0);

/// Whether OpenLogi posted the event whose source user-data is `user_data`.
#[must_use]
pub fn is_synthetic_event(user_data: i64) -> bool {
    matches!(
        user_data,
        super::super::SYNTHETIC_EVENT_USER_DATA | JOINING_EVENT_USER_DATA
    )
}

/// Take the state of the modifier key that `event`, a keyboard's
/// `FlagsChanged`, is about.
///
/// The event's flags may also show keys another keyboard holds, so they count
/// for this key alone. A key OpenLogi's virtual keyboard presses is not the
/// user's; one it releases is up.
pub fn keyboard_modifier_changed(event: &CGEvent, virtual_keyboard: bool) {
    let key = event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE);
    let Some(&(_, _, bit)) = KEYBOARD_KEYS.iter().find(|&&(vk, _, _)| vk == key) else {
        return;
    };
    if event.get_flags().bits() & bit == 0 {
        KEYBOARD.fetch_and(!bit, Ordering::Relaxed);
    } else if !virtual_keyboard {
        KEYBOARD.fetch_or(bit, Ordering::Relaxed);
    }
}

/// Forget the modifiers: the tap may have missed a release.
pub fn forget_keyboard_modifiers() {
    KEYBOARD.store(0, Ordering::Relaxed);
}

/// Add the keyboard's modifiers to `event` if it was posted to take them.
pub fn join_keyboard_modifiers(event: &CGEvent) {
    if event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA) == JOINING_EVENT_USER_DATA
    {
        event.set_flags(event.get_flags() | on_keyboard());
    }
}

/// The modifiers down on the keyboard. None while no tap runs, and none that
/// went down before it started.
pub(super) fn on_keyboard() -> CGEventFlags {
    let down = KEYBOARD.load(Ordering::Relaxed);
    KEYBOARD_KEYS
        .into_iter()
        .filter(|&(_, _, bit)| down & bit != 0)
        .fold(CGEventFlags::CGEventFlagNull, |held, (_, flag, _)| {
            held | flag
        })
}
