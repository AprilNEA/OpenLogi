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
    arrives(&Live)
}

/// What Windows says about the windows and processes on the desktop.
trait Desktop {
    /// The process that owns the focused window, if there is one.
    fn focused(&self) -> Option<u32>;
    /// The process that owns the window under the pointer, if there is one.
    fn hovered(&self) -> Option<u32>;
    /// The integrity level of process `pid`, or the Win32 error that hid it.
    fn integrity_level(&self, pid: u32) -> Result<u32, u32>;
}

struct Live;

impl Desktop for Live {
    fn focused(&self) -> Option<u32> {
        // SAFETY: GetForegroundWindow has no preconditions and may return null.
        owner(unsafe { GetForegroundWindow() })
    }

    fn hovered(&self) -> Option<u32> {
        owner(hovered_window())
    }

    fn integrity_level(&self, pid: u32) -> Result<u32, u32> {
        integrity_level(pid)
    }
}

fn arrives(desktop: &impl Desktop) -> bool {
    // The hovered window is the one meant to scroll, so it counts as well.
    [desktop.focused(), desktop.hovered()]
        .into_iter()
        .flatten()
        .all(|pid| !outranks_this_process(desktop, pid))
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

/// The process that owns `window`, unless it is null or gone.
fn owner(window: HWND) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: a null or stale handle makes the call return 0; `pid` is a live
    // writable out-pointer.
    let thread = unsafe { GetWindowThreadProcessId(window, &raw mut pid) };
    (thread != 0).then_some(pid)
}

/// Whether process `pid` runs at a higher integrity level than this one, as an
/// elevated application does.
fn outranks_this_process(desktop: &impl Desktop, pid: u32) -> bool {
    let ours = desktop.integrity_level(std::process::id());
    match (desktop.integrity_level(pid), ours) {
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
    use windows_sys::Win32::Foundation::ERROR_INVALID_PARAMETER;

    use super::*;

    /// A desktop whose processes are named after their integrity level.
    #[derive(Default)]
    struct Fake {
        focused: Option<u32>,
        hovered: Option<u32>,
    }

    const LOW: u32 = 0x1000;
    const MEDIUM: u32 = 0x2000;
    const HIGH: u32 = 0x3000;
    const HIDDEN: u32 = 1;
    const GONE: u32 = 2;

    impl Desktop for Fake {
        fn focused(&self) -> Option<u32> {
            self.focused
        }

        fn hovered(&self) -> Option<u32> {
            self.hovered
        }

        fn integrity_level(&self, pid: u32) -> Result<u32, u32> {
            match pid {
                HIDDEN => Err(ERROR_ACCESS_DENIED),
                GONE => Err(ERROR_INVALID_PARAMETER),
                LOW | MEDIUM | HIGH => Ok(pid),
                _ => Ok(MEDIUM),
            }
        }
    }

    #[test]
    fn posted_scroll_target_boundary() {
        for (pid, reaches) in [
            (None, true),
            (Some(LOW), true),
            (Some(MEDIUM), true),
            (Some(HIGH), false),
            (Some(HIDDEN), false),
            (Some(GONE), true),
        ] {
            let focused = Fake {
                focused: pid,
                hovered: Some(MEDIUM),
            };
            let hovered = Fake {
                focused: Some(MEDIUM),
                hovered: pid,
            };
            assert_eq!(arrives(&focused), reaches, "focused {pid:x?}");
            assert_eq!(arrives(&hovered), reaches, "hovered {pid:x?}");
        }
        assert!(arrives(&Fake::default()), "an empty desktop");
    }

    #[test]
    fn a_process_does_not_outrank_itself() {
        assert!(!outranks_this_process(&Live, std::process::id()));
    }

    /// This process's integrity level according to Windows' own `whoami`, which
    /// lists it as the group `S-1-16-<level>`.
    fn level_from_whoami() -> u32 {
        let whoami = std::path::Path::new(&std::env::var_os("SystemRoot").unwrap())
            .join(r"System32\whoami.exe");
        let output = std::process::Command::new(whoami)
            .arg("/groups")
            .output()
            .unwrap();
        let groups = String::from_utf8_lossy(&output.stdout);
        let (_, label) = groups.split_once("S-1-16-").expect("an integrity label");
        let level = label.split_whitespace().next().expect("a level");
        level.parse().unwrap()
    }

    /// Process 4 is the System process, above even an elevated test run. A CI
    /// runner can work at the System level itself, and then nothing outranks it.
    #[test]
    fn the_system_process_outranks_anything_below_its_level() {
        const SYSTEM: u32 = 0x4000;
        let ours = level_from_whoami();
        assert_eq!(Live.integrity_level(std::process::id()), Ok(ours));
        assert_eq!(
            outranks_this_process(&Live, 4),
            ours < SYSTEM,
            "this process runs at {ours:#x}, process 4 reads as {:x?}",
            Live.integrity_level(4)
        );
    }

    /// Process ids are multiples of four, so nothing runs as 3. A window
    /// whose process just ended must not read as one that refuses input.
    #[test]
    fn a_process_that_is_gone_does_not_outrank_this_one() {
        assert!(!outranks_this_process(&Live, 3));
    }
}
