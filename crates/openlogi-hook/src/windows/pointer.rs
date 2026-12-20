//! Read-only native HWND hit-testing and exact foreground identity checks.
#![expect(unsafe_code, reason = "read-only Win32 window and cursor queries")]

use std::sync::{Mutex, PoisonError};

use windows_sys::Win32::Foundation::{HWND, POINT};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetClassNameW, GetCursorPos, GetDesktopWindow, GetForegroundWindow,
    GetShellWindow, GetWindowThreadProcessId, WindowFromPoint,
};

use super::hook::application_for_process;
use crate::{PointerContext, PointerTarget};

/// The previous lookup's root window, keyed with its owning PID so a recycled
/// HWND cannot inherit another process's identity.
struct Resolved {
    window: usize,
    process_id: Option<i32>,
    context: PointerContext,
}

/// Pointer motion within one window repeats the same lookup; this skips the
/// desktop check and the process image query until the root window changes.
static LAST_RESOLVED: Mutex<Option<Resolved>> = Mutex::new(None);

pub(crate) fn pointer_context_supported() -> bool {
    true
}

impl PointerContext {
    /// **Windows only.** Whether this session can read the cursor at all. It
    /// cannot while another desktop takes the input — the lock screen, a UAC
    /// prompt, a disconnected remote session — and every
    /// [`pointer_context`](crate::pointer_context) lookup then reports
    /// [`PointerTarget::Unavailable`], for as long as the user is away.
    #[must_use]
    pub fn cursor_is_readable() -> bool {
        let mut point = POINT::default();
        // SAFETY: point is a live writable out-pointer.
        unsafe { GetCursorPos(&raw mut point) != 0 }
    }
}

fn process_id(window: HWND) -> Option<i32> {
    if window.is_null() {
        return None;
    }
    let mut pid = 0;
    // SAFETY: window is a native handle; pid is a live writable out-pointer.
    if unsafe { GetWindowThreadProcessId(window, &raw mut pid) } == 0 {
        return None;
    }
    i32::try_from(pid).ok().filter(|pid| *pid > 0)
}

pub(super) fn window_target(window: HWND) -> Option<PointerTarget> {
    Some(PointerTarget::Window {
        process_id: process_id(window)?,
        window_id: window as usize as u64,
    })
}

fn is_desktop(window: HWND) -> bool {
    // SAFETY: these getters have no preconditions and do not acquire ownership.
    let desktop = unsafe { GetDesktopWindow() };
    if window == desktop {
        return true;
    }
    // SAFETY: GetShellWindow has no preconditions.
    let shell = unsafe { GetShellWindow() };
    if shell.is_null() {
        return false;
    }
    if window == shell {
        return true;
    }
    // Explorer hosts desktop wallpaper/icons in WorkerW, but also owns ordinary
    // folders and the taskbar. Require both shell ownership and desktop class.
    let Some(shell_pid) = process_id(shell) else {
        return false;
    };
    if process_id(window) != Some(shell_pid) {
        return false;
    }
    matches!(class_name(window).as_deref(), Some("WorkerW" | "Progman"))
}

fn class_name(window: HWND) -> Option<String> {
    let mut class = [0u16; 128];
    // SAFETY: class is a live buffer of 128 code units, window is a native handle.
    let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), 128) };
    let len = usize::try_from(len).ok().filter(|len| *len > 0)?;
    Some(String::from_utf16_lossy(&class[..len]))
}

pub(crate) fn pointer_context() -> Option<PointerContext> {
    let mut point = POINT::default();
    // SAFETY: point is a live writable out-pointer. Use the same unscaled
    // Win32 coordinates for WindowFromPoint, not GPUI's logical cursor position.
    if unsafe { GetCursorPos(&raw mut point) } == 0 {
        return None;
    }
    // SAFETY: point is passed by value in screen coordinates.
    let child = unsafe { WindowFromPoint(point) };
    if child.is_null() {
        return None;
    }
    // SAFETY: child is a native HWND; GA_ROOT preserves owned popup identity.
    let window = unsafe { GetAncestor(child, GA_ROOT) };
    if window.is_null() {
        return None;
    }
    let process_id = process_id(window);
    if let Some(last) = LAST_RESOLVED
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        && last.window == window as usize
        && last.process_id == process_id
    {
        return Some(last.context.clone());
    }
    let context = resolve(window, process_id)?;
    *LAST_RESOLVED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Resolved {
        window: window as usize,
        process_id,
        context: context.clone(),
    });
    Some(context)
}

/// Classify a root window the cache has not seen under this owner.
fn resolve(window: HWND, process_id: Option<i32>) -> Option<PointerContext> {
    if is_desktop(window) {
        return Some(PointerContext {
            app: None,
            target: PointerTarget::Desktop,
        });
    }
    let process_id = process_id?;
    Some(PointerContext {
        app: Some(application_for_process(process_id.cast_unsigned())?),
        target: PointerTarget::Window {
            process_id,
            window_id: window as usize as u64,
        },
    })
}

pub(crate) fn pointer_target_is_focused(expected: PointerTarget) -> bool {
    // SAFETY: GetForegroundWindow has no preconditions and does not change focus.
    let foreground = unsafe { GetForegroundWindow() };
    let focused = window_target(foreground);
    if focused == Some(expected) {
        return true;
    }
    // Name both windows, so a log tells another application apart from
    // another window of the same one. Field expressions only run when debug
    // logging is on, so the class lookups cost nothing otherwise.
    let hovered_class = || match expected {
        PointerTarget::Window { window_id, .. } => usize::try_from(window_id)
            .ok()
            .and_then(|id| class_name(std::ptr::without_provenance_mut(id))),
        _ => None,
    };
    tracing::debug!(
        ?expected,
        hovered_class = ?hovered_class(),
        foreground = ?focused,
        foreground_class = ?class_name(foreground),
        "window under the pointer is not the foreground window"
    );
    false
}
