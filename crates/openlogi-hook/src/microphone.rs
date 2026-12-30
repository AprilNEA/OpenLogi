//! Which applications record from a microphone, and their windows. Windows
//! implements it; every other platform answers that it cannot tell.

use std::time::Duration;

use crate::PointerTarget;

#[cfg(not(target_os = "windows"))]
mod unsupported;
#[cfg(not(target_os = "windows"))]
use unsupported as platform;

#[cfg(target_os = "windows")]
use crate::windows::microphone as platform;

/// The lower-case executable file names of the applications recording from a
/// microphone now, or `None` when the platform cannot tell. Windows only.
///
/// Blocking audio-service I/O: never call it from an input hook.
#[must_use]
pub fn recording_applications() -> Option<Vec<String>> {
    platform::recording_applications()
}

/// The foreground window, when `executable` (a lower-case file name) owns it.
/// Windows only.
#[must_use]
pub fn foreground_window_of(executable: &str) -> Option<PointerTarget> {
    platform::foreground_window_of(executable)
}

/// Bring this exact window to the foreground, restoring it when minimized,
/// and report whether it has focus afterwards. Windows only.
///
/// Waits briefly for the activation, so it must never run in an input hook.
#[must_use]
pub fn focus_window(window: PointerTarget) -> bool {
    platform::focus_window(window)
}

/// The topmost titled window that `executable` (a lower-case file name) owns.
/// Windows only.
#[must_use]
pub fn top_window_of(executable: &str) -> Option<PointerTarget> {
    platform::top_window_of(executable)
}

/// Whether `done` turns true within `polls` checks, sleeping `interval`
/// between two of them. The activation of a window completes asynchronously,
/// so the caller polls for it instead of trusting the request.
#[cfg_attr(
    all(not(target_os = "windows"), not(test)),
    expect(
        dead_code,
        reason = "only the Windows activation polls; its tests run everywhere"
    )
)]
pub(crate) fn poll_until(
    polls: u32,
    interval: Duration,
    mut done: impl FnMut() -> bool,
    mut sleep: impl FnMut(Duration),
) -> bool {
    for poll in 0..polls {
        if done() {
            return true;
        }
        if poll + 1 < polls {
            sleep(interval);
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    const STEP: Duration = Duration::from_millis(10);

    /// `done` turns true on check `ready` (counted from one), never on 0.
    fn poll(ready: u32) -> (bool, u32) {
        let checks = Cell::new(0);
        let sleeps = Cell::new(0);
        let done = poll_until(
            3,
            STEP,
            || {
                checks.set(checks.get() + 1);
                checks.get() == ready
            },
            |interval| {
                assert_eq!(interval, STEP);
                sleeps.set(sleeps.get() + 1);
            },
        );
        (done, sleeps.get())
    }

    #[test]
    fn an_activation_is_awaited_until_it_lands_or_the_polls_run_out() {
        assert_eq!(poll(1), (true, 0), "already in front");
        assert_eq!(poll(3), (true, 2), "on the last allowed check");
        assert_eq!(
            poll(0),
            (false, 2),
            "never, and no sleep after the last check"
        );
    }
}
