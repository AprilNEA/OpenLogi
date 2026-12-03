//! Thread-owned WH_KEYBOARD_LL recording hook.
#![expect(
    unsafe_code,
    reason = "the Win32 hook callback and message queue are native APIs"
)]

use std::{cell::RefCell, collections::HashSet};

use openlogi_core::binding::{
    KeyCombo, KeyboardUsage,
    shortcut_recording::{KeyEdge, PhysicalKey, RecordingError, ShortcutRecording},
};
use windows::Win32::Foundation::{LPARAM, LRESULT, WAIT_FAILED, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

thread_local! {
    static EVENTS: RefCell<Vec<(KBDLLHOOKSTRUCT, bool)>> = const { RefCell::new(Vec::new()) };
}

/// # Safety
/// Installed only as a low-level keyboard procedure. For HC_ACTION, lParam
/// points to a KBDLLHOOKSTRUCT valid for the duration of this callback.
unsafe extern "system" fn collect(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() {
        let pressed = match u32::try_from(message.0) {
            Ok(WM_KEYDOWN | WM_SYSKEYDOWN) => Some(true),
            Ok(WM_KEYUP | WM_SYSKEYUP) => Some(false),
            _ => None,
        };
        if let Some(pressed) = pressed {
            // SAFETY: HC_ACTION supplies this keyboard hook's live event.
            let data = unsafe { *(data.0 as *const KBDLLHOOKSTRUCT) };
            if !data.flags.contains(LLKHF_INJECTED) {
                EVENTS.with_borrow_mut(|queue| queue.push((data, pressed)));
            }
        }
    }
    // SAFETY: the original parameters remain valid, and the hook handle is ignored.
    unsafe { CallNextHookEx(None, code, message, data) }
}

pub(super) fn record(active: impl Fn() -> bool) -> Result<KeyCombo, RecordingError> {
    EVENTS.with_borrow_mut(Vec::clear);
    // SAFETY: collect has the low-level keyboard hook ABI and lives for the process lifetime.
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(collect), None, 0) }
        .map_err(|_| RecordingError::Unavailable)?;
    let mut ctrl = AltGr::default();
    let mut recording = ShortcutRecording::default();
    let mut held = HashSet::new();
    let mut msg = MSG::default();
    let result = 'listen: loop {
        if !active() {
            break Err(RecordingError::Cancelled);
        }
        // SAFETY: no handles to wait on. The timeout bounds cancellation while idle.
        if unsafe { MsgWaitForMultipleObjects(None, false, 40, QS_ALLINPUT) } == WAIT_FAILED {
            break Err(RecordingError::Unavailable);
        }
        // SAFETY: msg is writable. Peeking dispatches incoming low-level hook calls
        // on this worker. It has no windows or other message consumers.
        while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {}
        for (event, down) in EVENTS.take() {
            if !active() {
                break 'listen Err(RecordingError::Cancelled);
            }
            for (key, edge) in ctrl.translate(event, down).into_iter().flatten() {
                let edge = match edge {
                    KeyEdge::Down if !held.insert(key) => KeyEdge::Repeat,
                    KeyEdge::Up => {
                        held.remove(&key);
                        KeyEdge::Up
                    }
                    edge => edge,
                };
                if let Some(result) = recording.handle_with_layout(key, edge, |usage, _| {
                    openlogi_inject::windows_recorded_usage(usage, event.vkCode)
                }) {
                    break 'listen result;
                }
            }
        }
    };
    // SAFETY: this thread owns the still-installed hook and releases it exactly once.
    unsafe { UnhookWindowsHookEx(hook) }.map_err(|_| RecordingError::Unavailable)?;
    result
}

#[derive(Default)]
struct AltGr {
    pending_ctrl: Option<u32>,
    synthetic_ctrl: bool,
}

impl AltGr {
    fn translate(
        &mut self,
        data: KBDLLHOOKSTRUCT,
        down: bool,
    ) -> [Option<(PhysicalKey, KeyEdge)>; 2] {
        let mut edges = [None; 2];
        // Windows can flag the synthetic left Ctrl of AltGr with bit 9. Other
        // drivers deliver Ctrl and extended right Alt at the same timestamp.
        if data.scanCode == 0x21d {
            return edges;
        }
        let extended = data.flags.contains(LLKHF_EXTENDED);
        let left_ctrl = !extended && data.scanCode == 0x1d;
        if let Some(time) = self.pending_ctrl.take() {
            if down && extended && data.scanCode == 0x38 && data.time == time {
                self.synthetic_ctrl = true;
            } else {
                edges[0] = Some((physical(0x1d, false, 0xa2), KeyEdge::Down));
            }
        }
        if left_ctrl && down {
            self.pending_ctrl = Some(data.time);
            return edges;
        }
        if left_ctrl && !down && std::mem::take(&mut self.synthetic_ctrl) {
            return edges;
        }
        edges[1] = Some((
            physical(data.scanCode, extended, data.vkCode),
            if down { KeyEdge::Down } else { KeyEdge::Up },
        ));
        edges
    }
}

/// Set-1 scan positions to USB Keyboard/Keypad usages. E0 distinguishes the
/// editing cluster from the keypad even when Num Lock changes the virtual key.
fn physical(scan: u32, extended: bool, vk: u32) -> PhysicalKey {
    let code = match (extended, scan) {
        (false, 0x01) => 0x29,
        (false, 0x02..=0x0b) => 0x1e + (scan - 2),
        (false, 0x0c..=0x0f) => [0x2d, 0x2e, 0x2a, 0x2b][(scan - 0x0c) as usize],
        (false, 0x10..=0x1b) => [
            0x14, 0x1a, 0x08, 0x15, 0x17, 0x1c, 0x18, 0x0c, 0x12, 0x13, 0x2f, 0x30,
        ][(scan - 0x10) as usize],
        (false, 0x1c) => 0x28,
        (true, 0x1c) => 0x58,
        (false, 0x1d) => 0xe0,
        (true, 0x1d) => 0xe4,
        (false, 0x1e..=0x29) => [
            0x04, 0x16, 0x07, 0x09, 0x0a, 0x0b, 0x0d, 0x0e, 0x0f, 0x33, 0x34, 0x35,
        ][(scan - 0x1e) as usize],
        (false, 0x2a) => 0xe1,
        (false, 0x2b) => 0x31,
        (false, 0x2c..=0x35) => {
            [0x1d, 0x1b, 0x06, 0x19, 0x05, 0x11, 0x10, 0x36, 0x37, 0x38][(scan - 0x2c) as usize]
        }
        (true, 0x35) => 0x54,
        (false, 0x36) => 0xe5,
        (false, 0x37) => 0x55,
        (true, 0x37) => 0x46,
        (false, 0x38) => 0xe2,
        (true, 0x38) => 0xe6,
        (false, 0x39) => 0x2c,
        (false, 0x3b..=0x44) => 0x3a + (scan - 0x3b),
        (false, 0x47..=0x53) => [
            0x5f, 0x60, 0x61, 0x56, 0x5c, 0x5d, 0x5e, 0x57, 0x59, 0x5a, 0x5b, 0x62, 0x63,
        ][(scan - 0x47) as usize],
        (true, 0x47..=0x53) => [
            0x4a, 0x52, 0x4b, 0, 0x50, 0, 0x4f, 0, 0x4d, 0x51, 0x4e, 0x49, 0x4c,
        ][(scan - 0x47) as usize],
        (false, 0x57..=0x58) => 0x44 + (scan - 0x57),
        (true, 0x5b) => 0xe3,
        (true, 0x5c) => 0xe7,
        _ if (0x7c..=0x83).contains(&vk) => 0x68 + (vk - 0x7c),
        _ if vk == 0x92 => 0x67,
        _ => 0,
    };
    u8::try_from(code)
        .ok()
        .and_then(|id| KeyboardUsage::try_new(id).ok())
        .map_or_else(
            || PhysicalKey::Unknown(scan | (u32::from(extended) << 16)),
            PhysicalKey::Usage,
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::KBDLLHOOKSTRUCT_FLAGS;

    #[test]
    fn releasing_left_ctrl_records_it_without_a_second_key() {
        let mut filter = AltGr::default();
        let mut recording = ShortcutRecording::default();
        let ctrl = KBDLLHOOKSTRUCT {
            scanCode: 0x1d,
            vkCode: 0xa2,
            ..Default::default()
        };
        let mut feed = |down| {
            filter
                .translate(ctrl, down)
                .into_iter()
                .flatten()
                .find_map(|(key, edge)| recording.handle(key, edge))
        };
        assert_eq!(feed(true), None);
        assert_eq!(feed(false), Some(Ok("left_ctrl".parse().unwrap())));
    }

    #[test]
    fn altgr_drops_only_the_synthetic_control_pair() {
        for (alt_time, synthetic) in [(10, true), (11, false)] {
            let mut filter = AltGr::default();
            let mut result = Vec::new();
            for (scan, time, extended, down) in [
                (0x1d, 10, false, true),
                (0x38, alt_time, true, true),
                (0x38, 20, true, false),
                (0x1d, 20, false, false),
            ] {
                let data = KBDLLHOOKSTRUCT {
                    scanCode: scan,
                    time,
                    flags: if extended {
                        LLKHF_EXTENDED
                    } else {
                        KBDLLHOOKSTRUCT_FLAGS::default()
                    },
                    ..Default::default()
                };
                result.extend(filter.translate(data, down).into_iter().flatten());
            }
            let alt = PhysicalKey::Usage(KeyboardUsage::try_new(0xe6).unwrap());
            let ctrl = PhysicalKey::Usage(KeyboardUsage::try_new(0xe0).unwrap());
            if synthetic {
                assert_eq!(result, [(alt, KeyEdge::Down), (alt, KeyEdge::Up)]);
            } else {
                assert_eq!(
                    result,
                    [
                        (ctrl, KeyEdge::Down),
                        (alt, KeyEdge::Down),
                        (alt, KeyEdge::Up),
                        (ctrl, KeyEdge::Up)
                    ]
                );
            }
        }
    }
}
