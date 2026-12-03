//! The Win32 virtual keys for shortcut usages, used for playback and recording.

use openlogi_core::binding::KeyboardUsage;

pub(super) const VK_LCONTROL: u16 = 0xA2;
pub(super) const VK_LSHIFT: u16 = 0xA0;
pub(super) const VK_LMENU: u16 = 0xA4;
pub(super) const VK_LWIN: u16 = 0x5B;
pub(super) const VK_RCONTROL: u16 = 0xA3;
pub(super) const VK_RSHIFT: u16 = 0xA1;
pub(super) const VK_RMENU: u16 = 0xA5;
pub(super) const VK_RWIN: u16 = 0x5C;

/// Resolve a recorded typing key using the layout-translated VK from the hook.
#[must_use]
pub fn windows_recorded_usage(physical: KeyboardUsage, vk: u32) -> Option<KeyboardUsage> {
    if physical.ascii_char().is_none() {
        return Some(physical);
    }
    let vk = u16::try_from(vk).ok()?;
    KeyboardUsage::typing_keys().find(|key| hid_usage_to_windows(key.code()) == Some(vk))
}

/// Translate a platform-neutral USB HID keyboard usage to a Win32 virtual key.
pub(super) fn hid_usage_to_windows(usage: u8) -> Option<u16> {
    match usage {
        0x04..=0x1d => Some(u16::from(b'A' + usage - 0x04)),
        0x1e..=0x26 => Some(u16::from(b'1' + usage - 0x1e)),
        0x27 => Some(u16::from(b'0')),
        0x3a..=0x45 => Some(0x70 + u16::from(usage - 0x3a)),
        0x68..=0x6f => Some(0x7c + u16::from(usage - 0x68)),
        // windows::Key::for_usage preserves keypad Enter's extended prefix;
        // VK_RETURN alone cannot distinguish it from the main Enter.
        0x28 | 0x58 => Some(0x0d),
        0x29 => Some(0x1b),
        0x2a => Some(0x08),
        0x2b => Some(0x09),
        0x2c => Some(0x20),
        0x2d => Some(0xbd),
        0x2e => Some(0xbb),
        0x2f => Some(0xdb),
        0x30 => Some(0xdd),
        0x31 => Some(0xdc),
        0x33 => Some(0xba),
        0x34 => Some(0xde),
        0x35 => Some(0xc0),
        0x36 => Some(0xbc),
        0x37 => Some(0xbe),
        0x38 => Some(0xbf),
        0x46 => Some(0x2c),
        0x49 => Some(0x2d),
        0x4a => Some(0x24),
        0x4b => Some(0x21),
        0x4c => Some(0x2e),
        0x4d => Some(0x23),
        0x4e => Some(0x22),
        0x4f => Some(0x27),
        0x50 => Some(0x25),
        0x51 => Some(0x28),
        0x52 => Some(0x26),
        // Keypad: VK_DIVIDE, VK_MULTIPLY, VK_SUBTRACT, VK_ADD.
        0x54 => Some(0x6f),
        0x55 => Some(0x6a),
        0x56 => Some(0x6d),
        0x57 => Some(0x6b),
        // VK_NUMPAD1..VK_NUMPAD9, VK_NUMPAD0, VK_DECIMAL.
        0x59..=0x61 => Some(0x61 + u16::from(usage - 0x59)),
        0x62 => Some(0x60),
        0x63 => Some(0x6e),
        // WinUser.h's VK_OEM_NEC_EQUAL, "'=' key on numpad": Windows has no
        // other virtual key for it.
        0x67 => Some(0x92),
        0xe0 => Some(VK_LCONTROL),
        0xe1 => Some(VK_LSHIFT),
        0xe2 => Some(VK_LMENU),
        0xe3 => Some(VK_LWIN),
        0xe4 => Some(VK_RCONTROL),
        0xe5 => Some(VK_RSHIFT),
        0xe6 => Some(VK_RMENU),
        0xe7 => Some(VK_RWIN),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_french_a_on_the_us_q_position_replays_as_vk_a() {
        let q = KeyboardUsage::try_new(0x14).unwrap();
        let recorded = windows_recorded_usage(q, 0x41).unwrap();
        assert_eq!(recorded.ascii_char(), Some('a'));
        assert_eq!(hid_usage_to_windows(recorded.code()), Some(0x41));
        // Num Lock can give the keypad the same VK as a navigation key.
        let keypad = KeyboardUsage::try_new(0x59).unwrap();
        assert_eq!(windows_recorded_usage(keypad, 0x23), Some(keypad));
        assert_eq!(windows_recorded_usage(q, 0xff), None);
    }
}
