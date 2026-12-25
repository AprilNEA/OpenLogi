//! Whether Windows drops the scrolling this process posts.
//!
//! `SendInput` is subject to User Interface Privilege Isolation: while the
//! focused window runs at a higher integrity level, as Task Manager and
//! anything run as administrator do, Windows silently drops the wheel events
//! an ordinary process hands it, whichever window is under the pointer. Wheel
//! events from the device itself still arrive.

use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, GetLastError, HWND, POINT};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TokenIntegrityLevel,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetWindowThreadProcessId, WindowFromPoint,
};

/// See [`crate::posted_scroll_arrives`].
pub(in crate::inject) fn posted_scroll_arrives() -> bool {
    // SAFETY: GetForegroundWindow has no preconditions and may return null.
    let focused = unsafe { GetForegroundWindow() };
    // The hovered window is the one meant to scroll, so it counts as well.
    !outranks(focused) && !outranks(hovered_window())
}

/// The window under the pointer, or null.
fn hovered_window() -> HWND {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `point` is a live writable out-pointer.
    if unsafe { GetCursorPos(&raw mut point) } == 0 {
        return null_mut();
    }
    // SAFETY: `point` is passed by value in screen coordinates.
    unsafe { WindowFromPoint(point) }
}

/// Whether the process that owns `window` runs above this one. A window that
/// is gone, or none at all, does not.
fn outranks(window: HWND) -> bool {
    let mut pid = 0;
    // SAFETY: a null or stale handle makes the call return 0; `pid` is a live
    // writable out-pointer.
    let thread = unsafe { GetWindowThreadProcessId(window, &raw mut pid) };
    thread != 0 && outranks_this_process(pid)
}

/// Whether process `pid` runs at a higher integrity level than this one, as an
/// elevated application does.
fn outranks_this_process(pid: u32) -> bool {
    match (integrity_level(pid), integrity_level(std::process::id())) {
        (Ok(theirs), Ok(ours)) => theirs > ours,
        // Windows hides the processes of other accounts, such as one elevated
        // with an administrator's password. Not all of them run above this
        // one, but calling them lower would leave a captured wheel dead there.
        (Err(ERROR_ACCESS_DENIED), _) => true,
        _ => false,
    }
}

/// The integrity level of process `pid`, or the Win32 error that hid it.
fn integrity_level(pid: u32) -> Result<u32, u32> {
    // SAFETY: OpenProcess accepts a PID by value and returns a handle or null.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return Err(last_error());
    }
    // SAFETY: the handle was just opened, and nothing else owns it.
    let process = unsafe { OwnedHandle::from_raw_handle(process) };

    let mut token = null_mut();
    // SAFETY: the process handle is live and `token` is a writable out-pointer.
    if unsafe { OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &raw mut token) } == 0 {
        return Err(last_error());
    }
    // SAFETY: the handle was just opened, and nothing else owns it.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    // The label and the SID it points to, which has at most 68 bytes, in
    // storage aligned for both.
    let mut buffer = [0_u64; 16];
    let mut written = 0;
    // SAFETY: the token handle is live, `buffer` is writable for the size
    // passed, and `written` is a writable out-pointer.
    let read = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            128,
            &raw mut written,
        )
    };
    if read == 0 {
        return Err(last_error());
    }
    // SAFETY: the successful call wrote a TOKEN_MANDATORY_LABEL at the start of
    // the aligned buffer. Its SID lies in the same live buffer, and an
    // integrity SID ends in the level, so the last sub-authority exists.
    unsafe {
        let sid = (*buffer.as_ptr().cast::<TOKEN_MANDATORY_LABEL>()).Label.Sid;
        let last = u32::from(*GetSidSubAuthorityCount(sid)) - 1;
        Ok(*GetSidSubAuthority(sid, last))
    }
}

fn last_error() -> u32 {
    // SAFETY: GetLastError has no preconditions. Callers read it right after
    // the call that failed.
    unsafe { GetLastError() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_does_not_outrank_itself() {
        assert!(!outranks_this_process(std::process::id()));
    }

    /// Process 4 is the System process, above even an elevated test run.
    #[test]
    fn the_system_process_outranks_this_one() {
        assert!(outranks_this_process(4));
    }

    /// Process ids are multiples of four, so nothing runs as 3. A window
    /// whose process just ended must not read as one that refuses input.
    #[test]
    fn a_process_that_is_gone_does_not_outrank_this_one() {
        assert!(!outranks_this_process(3));
    }
}
