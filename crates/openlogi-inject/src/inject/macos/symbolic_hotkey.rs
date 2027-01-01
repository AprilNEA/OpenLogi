use std::ffi::{c_int, c_uint, c_ushort, c_void};

use core_graphics::event::CGEventFlags;

use super::super::space_switch::Direction;
use super::super::with_held_modifiers;
use super::event::SyntheticEvent;
use super::keyboard::{held_key_down, keystroke, needs_arrow_flags};
use super::{app_services_symbol, virtual_keyboard};

/// "Save picture of screen as a file", ⌘⇧3 by default.
const SCREENSHOT_TO_FILE: u32 = 28;
/// "Copy picture of selected area to the clipboard", ⌃⌘⇧4 by default.
const SELECTED_AREA_TO_CLIPBOARD: u32 = 31;
/// "Move left a space", ⌃← by default.
const SPACE_LEFT: u32 = 79;
/// "Move right a space", ⌃→ by default.
const SPACE_RIGHT: u32 = 81;

pub(super) fn screenshot() {
    post_symbolic_hotkey(SCREENSHOT_TO_FILE);
}

pub(super) fn capture_region() {
    post_symbolic_hotkey(SELECTED_AREA_TO_CLIPBOARD);
}

pub(super) struct SpaceShortcut {
    virtual_key: u16,
    flags: CGEventFlags,
}

/// Read-only: unlike the screenshot hotkeys, a disabled Space shortcut is
/// never enabled — the caller slides through DockSwipe events instead.
/// Typing the shortcut lets the Dock play the same slide it plays for the
/// keyboard, which synthesized swipe frames only approximate (#1722, #1972).
pub(super) fn space_shortcut(direction: Direction) -> Option<SpaceShortcut> {
    let hotkey = match direction {
        Direction::Previous => SPACE_LEFT,
        Direction::Next => SPACE_RIGHT,
    };
    let cgs = cgs_hotkey_api()?;
    // SAFETY: resolved AppServices symbol called with its expected signature.
    if !unsafe { (cgs.is_enabled)(hotkey) } {
        tracing::debug!(hotkey, "Space shortcut disabled");
        return None;
    }
    let (virtual_key, modifiers) = hotkey_value(cgs, hotkey)?;
    Some(SpaceShortcut {
        virtual_key,
        flags: CGEventFlags::from_bits_truncate(u64::from(modifiers)),
    })
}

impl SpaceShortcut {
    /// The events are built and posted under the held-chord lock, so a
    /// modifier another binding holds is lifted only for the keystroke and
    /// restored before the lock is released, and every event is built before
    /// the first is posted.
    ///
    /// Returns `false`, posting nothing, when a held chord keeps the shortcut's own
    /// key down: its key-up would end that hold early.
    pub(super) fn post(&self) -> bool {
        with_held_modifiers(|held| {
            if held_key_down(self.virtual_key) {
                tracing::debug!("a held chord owns the Space shortcut's key");
                return false;
            }
            let Some(edges) = keystroke(self.virtual_key, self.flags, held) else {
                tracing::warn!("could not build the Space shortcut's key events");
                return false;
            };
            let needs_flags = needs_arrow_flags(self.virtual_key, self.flags);
            for edge in edges {
                if needs_flags || !virtual_keyboard::edge(edge.virtual_key, edge.phase) {
                    edge.event.post();
                }
            }
            true
        })
    }
}

fn hotkey_value(cgs: CgsHotkeyApi, hotkey: u32) -> Option<(u16, u32)> {
    let mut key_equivalent = 0_u16;
    let mut virtual_key = 0_u16;
    let mut modifiers = 0_u32;

    // SAFETY: resolved AppServices symbols are called with their
    // expected signatures and valid out-parameters.
    let err = unsafe {
        (cgs.get_value)(
            hotkey,
            &raw mut key_equivalent,
            &raw mut virtual_key,
            &raw mut modifiers,
        )
    };
    if err != 0 {
        tracing::warn!(hotkey, err, "CGSGetSymbolicHotKeyValue failed");
        return None;
    }
    Some((virtual_key, modifiers))
}

fn post_symbolic_hotkey(hotkey: u32) {
    let Some(cgs) = cgs_hotkey_api() else {
        tracing::warn!(hotkey, "CGS symbolic hotkey API unavailable");
        return;
    };
    let Some((virtual_key, modifiers)) = hotkey_value(cgs, hotkey) else {
        return;
    };

    // SAFETY: resolved AppServices symbol called with its expected
    // signature.
    let was_enabled = unsafe { (cgs.is_enabled)(hotkey) };
    let _restore = if was_enabled {
        None
    } else {
        // SAFETY: resolved AppServices symbol called with its expected
        // signature.
        let err = unsafe { (cgs.set_enabled)(hotkey, true) };
        if err != 0 {
            tracing::warn!(hotkey, err, "CGSSetSymbolicHotKeyEnabled(true) failed");
        }
        // Restore even when the enable call reported an error: the SPI may
        // have changed state before returning it, and this preserves the
        // old unconditional best-effort disable behavior.
        Some(HotkeyRestore {
            hotkey,
            set_enabled: cgs.set_enabled,
        })
    };

    post_key(virtual_key, modifiers);
}

fn post_key(vk: u16, modifiers: u32) {
    let flags = CGEventFlags::from_bits_truncate(u64::from(modifiers));
    for edge in SyntheticEvent::tap(vk, flags).into_iter().flatten() {
        edge.post_to_session();
    }
}

#[derive(Clone, Copy)]
struct CgsHotkeyApi {
    get_value: CgsGetSymbolicHotKeyValueFn,
    is_enabled: CgsIsSymbolicHotKeyEnabledFn,
    set_enabled: CgsSetSymbolicHotKeyEnabledFn,
}

type CgsGetSymbolicHotKeyValueFn =
    unsafe extern "C" fn(c_uint, *mut c_ushort, *mut c_ushort, *mut c_uint) -> c_int;
type CgsIsSymbolicHotKeyEnabledFn = unsafe extern "C" fn(c_uint) -> bool;
type CgsSetSymbolicHotKeyEnabledFn = unsafe extern "C" fn(c_uint, bool) -> c_int;

struct HotkeyRestore {
    hotkey: u32,
    set_enabled: CgsSetSymbolicHotKeyEnabledFn,
}

impl Drop for HotkeyRestore {
    fn drop(&mut self) {
        // SAFETY: this is the same resolved AppServices function and hotkey
        // id used to open the temporary enable window.
        let err = unsafe { (self.set_enabled)(self.hotkey, false) };
        if err != 0 {
            tracing::warn!(
                hotkey = self.hotkey,
                err,
                "CGSSetSymbolicHotKeyEnabled(false) failed"
            );
        }
    }
}

fn cgs_hotkey_api() -> Option<CgsHotkeyApi> {
    let get_value = app_services_symbol(c"CGSGetSymbolicHotKeyValue")?;
    let is_enabled = app_services_symbol(c"CGSIsSymbolicHotKeyEnabled")?;
    let set_enabled = app_services_symbol(c"CGSSetSymbolicHotKeyEnabled")?;

    // SAFETY: the symbols, when present, have the private SPI
    // signatures declared above.
    Some(unsafe {
        CgsHotkeyApi {
            get_value: std::mem::transmute::<*mut c_void, CgsGetSymbolicHotKeyValueFn>(get_value),
            is_enabled: std::mem::transmute::<*mut c_void, CgsIsSymbolicHotKeyEnabledFn>(
                is_enabled,
            ),
            set_enabled: std::mem::transmute::<*mut c_void, CgsSetSymbolicHotKeyEnabledFn>(
                set_enabled,
            ),
        }
    })
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicU32, Ordering};

    use core_graphics::event::{CGEventFlags, CGEventType, EventField};

    use super::super::{event::posted, virtual_keyboard::FakeVirtualKeyboard};
    use super::{HotkeyRestore, SpaceShortcut, post_key};

    const CONTROL: CGEventFlags = CGEventFlags::CGEventFlagControl;
    const FN: CGEventFlags = CGEventFlags::CGEventFlagSecondaryFn;
    const PAD: CGEventFlags = CGEventFlags::CGEventFlagNumericPad;

    /// Reverting `symbolic_hotkey.rs` `SpaceShortcut::post`'s `needs_flags ||`
    /// guard routes arrow edges through the virtual HID keyboard again.
    #[test]
    fn space_shortcut_control_arrows_use_cg_events_without_virtual_hid() {
        posted::clear();
        let fake_vk = FakeVirtualKeyboard::install();
        for &(vk, flags) in &[(0x7b, CONTROL), (0x7c, CONTROL | FN)] {
            posted::clear();
            let shortcut = SpaceShortcut {
                virtual_key: vk,
                flags,
            };
            assert!(shortcut.post());
            assert_eq!(
                fake_vk.hid_report_count(),
                0,
                "virtual HID must not carry Space-shortcut arrows (reverts at \
                 `symbolic_hotkey.rs` `SpaceShortcut::post` guard)"
            );
            let events = posted::take();
            let arrows: Vec<_> = events
                .iter()
                .filter(|edge| {
                    edge.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE)
                        == i64::from(vk)
                })
                .collect();
            assert_eq!(
                arrows.len(),
                2,
                "balanced arrow key-down and key-up CGEvents"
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
                assert!(edge.get_flags().contains(CONTROL | FN | PAD));
            }
        }
    }

    #[test]
    fn a_system_hotkey_goes_out_as_a_tagged_press_and_release() {
        posted::clear();
        let flags = CGEventFlags::CGEventFlagCommand | CGEventFlags::CGEventFlagShift;
        post_key(
            0x14,
            u32::try_from(flags.bits()).expect("a hotkey's mask is 32 bits"),
        );
        let events = posted::take();
        let kinds: Vec<_> = events.iter().map(|event| event.get_type() as u32).collect();
        assert_eq!(
            kinds,
            [CGEventType::KeyDown as u32, CGEventType::KeyUp as u32]
        );
        for event in &events {
            assert_eq!(
                event.get_integer_value_field(EventField::KEYBOARD_EVENT_KEYCODE),
                0x14
            );
            assert_eq!(event.get_flags(), flags);
            assert_eq!(
                event.get_integer_value_field(EventField::EVENT_SOURCE_USER_DATA),
                crate::SYNTHETIC_EVENT_USER_DATA
            );
        }
    }

    static RESTORED_HOTKEY: AtomicU32 = AtomicU32::new(0);

    unsafe extern "C" fn record_restore(hotkey: u32, enabled: bool) -> i32 {
        if !enabled {
            RESTORED_HOTKEY.store(hotkey, Ordering::Relaxed);
        }
        0
    }

    #[test]
    fn temporary_enable_is_restored_during_unwind() {
        RESTORED_HOTKEY.store(0, Ordering::Relaxed);
        let result = catch_unwind(AssertUnwindSafe(|| {
            let _restore = HotkeyRestore {
                hotkey: super::SCREENSHOT_TO_FILE,
                set_enabled: record_restore,
            };
            panic!("exercise unwind cleanup");
        }));

        assert!(result.is_err());
        assert_eq!(
            RESTORED_HOTKEY.load(Ordering::Relaxed),
            super::SCREENSHOT_TO_FILE
        );
    }
}
