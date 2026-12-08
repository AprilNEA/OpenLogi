//! Thread-owned WH_KEYBOARD_LL recording hook.
#![expect(
    unsafe_code,
    reason = "the Win32 hook callback and message queue are native APIs"
)]

use std::cell::RefCell;

use openlogi_core::binding::{KeyCombo, shortcut_recording::RecordingError};
use windows::Win32::Foundation::{LPARAM, LRESULT, WAIT_FAILED, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, MSG,
    MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_CANCEL, VK_OEM_CLEAR};

use super::{KeyEvent, WindowsRecording};
use crate::shortcut::{POLL_MS, fresh_recording};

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

pub(in crate::shortcut) fn record(active: impl Fn() -> bool) -> Result<KeyCombo, RecordingError> {
    EVENTS.with_borrow_mut(Vec::clear);
    // SAFETY: collect has the low-level keyboard hook ABI and lives for the process lifetime.
    let hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(collect), None, 0) }
        .map_err(|_| RecordingError::Unavailable)?;
    let result = listen(active);
    // SAFETY: this thread owns the still-installed hook and releases it exactly once.
    unsafe { UnhookWindowsHookEx(hook) }.map_err(|_| RecordingError::Unavailable)?;
    result
}

fn keyboard_down() -> bool {
    // Below Backspace, Cancel (Ctrl+Break) is the only keyboard virtual key.
    std::iter::once(VK_CANCEL)
        .chain(VK_BACK..=VK_OEM_CLEAR)
        .any(crate::windows::key_held)
}

fn pump(millis: u32) -> Result<(), RecordingError> {
    let mut msg = MSG::default();
    // SAFETY: no handles to wait on. The timeout bounds cancellation while idle.
    if unsafe { MsgWaitForMultipleObjects(None, false, millis, QS_ALLINPUT) } == WAIT_FAILED {
        return Err(RecordingError::Unavailable);
    }
    // SAFETY: msg is writable. Peeking dispatches incoming low-level hook calls
    // on this worker. It has no windows or other message consumers.
    while unsafe { PeekMessageW(&raw mut msg, None, 0, 0, PM_REMOVE) }.as_bool() {}
    Ok(())
}

fn listen(active: impl Fn() -> bool) -> Result<KeyCombo, RecordingError> {
    let mut recording: WindowsRecording = fresh_recording(&active, keyboard_down, |millis| {
        pump(millis)?;
        Ok(!EVENTS.take().is_empty())
    })?;
    while active() {
        pump(POLL_MS)?;
        for (event, down) in EVENTS.take() {
            if !active() {
                return Err(RecordingError::Cancelled);
            }
            let key = KeyEvent {
                scan: event.scanCode,
                extended: event.flags.contains(LLKHF_EXTENDED),
                vk: event.vkCode,
                time: event.time,
            };
            if let Some(result) =
                recording.handle(key, down, openlogi_inject::windows_recorded_usage)
            {
                return result;
            }
        }
    }
    Err(RecordingError::Cancelled)
}
