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

use super::{KeyEvent, WindowsRecording};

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
    let mut recording = WindowsRecording::default();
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
            let key = KeyEvent {
                scan: event.scanCode,
                extended: event.flags.contains(LLKHF_EXTENDED),
                vk: event.vkCode,
                time: event.time,
            };
            if let Some(result) =
                recording.handle(key, down, openlogi_inject::windows_recorded_usage)
            {
                break 'listen result;
            }
        }
    };
    // SAFETY: this thread owns the still-installed hook and releases it exactly once.
    unsafe { UnhookWindowsHookEx(hook) }.map_err(|_| RecordingError::Unavailable)?;
    result
}
