//! Which applications record from a microphone, and their windows.

use crate::PointerTarget;

#[cfg(target_os = "windows")]
use crate::windows::microphone as platform;

/// The lower-case executable file names of the applications recording from a
/// microphone now, or `None` when the platform cannot tell. Windows only.
///
/// Blocking audio-service I/O: never call it from an input hook.
#[must_use]
pub fn recording_applications() -> Option<Vec<String>> {
    #[cfg(target_os = "windows")]
    return platform::recording_applications();
    #[cfg(not(target_os = "windows"))]
    None
}

/// The foreground window, when `executable` (a lower-case file name) owns it.
/// Windows only.
#[must_use]
pub fn foreground_window_of(executable: &str) -> Option<PointerTarget> {
    #[cfg(target_os = "windows")]
    return platform::foreground_window_of(executable);
    #[cfg(not(target_os = "windows"))]
    {
        let _ = executable;
        None
    }
}

/// Bring this exact window to the foreground, restoring it when minimized,
/// and report whether it has focus afterwards. Windows only.
///
/// Waits briefly for the activation, so it must never run in an input hook.
#[must_use]
pub fn focus_window(window: PointerTarget) -> bool {
    #[cfg(target_os = "windows")]
    return platform::focus_window(window);
    #[cfg(not(target_os = "windows"))]
    {
        let _ = window;
        false
    }
}

/// The topmost titled window that `executable` (a lower-case file name) owns.
/// Windows only.
#[must_use]
pub fn top_window_of(executable: &str) -> Option<PointerTarget> {
    #[cfg(target_os = "windows")]
    return platform::top_window_of(executable);
    #[cfg(not(target_os = "windows"))]
    {
        let _ = executable;
        None
    }
}
