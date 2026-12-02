//! Core Audio capture sessions, and the windows of the recording applications
//! and their activation.
#![expect(
    unsafe_code,
    reason = "Core Audio session enumeration, Win32 window queries and one foreground change"
)]

use std::marker::PhantomData;
use std::time::Duration;

use windows::Win32::Media::Audio::{
    AudioSessionStateActive, DEVICE_STATE_ACTIVE, IAudioSessionControl2, IAudioSessionManager2,
    IMMDeviceEnumerator, MMDeviceEnumerator, eCapture,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::core::Interface as _;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GW_HWNDNEXT, GetForegroundWindow, GetTopWindow, GetWindow, GetWindowTextLengthW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, SW_RESTORE, SetForegroundWindow,
    ShowWindow,
};

/// How long activation may take before the window counts as unfocused.
const ACTIVATION_POLLS: u32 = 20;
const ACTIVATION_POLL_INTERVAL: Duration = Duration::from_millis(10);

use super::hook::application_for_process;
use super::pointer::window_target;
use crate::PointerTarget;

/// A COM apartment entered on this thread, left on drop. It is declared
/// before the interfaces created under it, so they drop first.
struct ComApartment {
    owned: bool,
    _not_send: PhantomData<*const ()>,
}

impl ComApartment {
    fn enter() -> Self {
        // SAFETY: no reserved parameter and a single concurrency flag. Only a
        // success owes the `CoUninitialize` in `drop`.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        Self {
            owned: result.is_ok(),
            _not_send: PhantomData,
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: balances the successful `CoInitializeEx` in `enter`, on
            // the same thread because the guard is not `Send`.
            unsafe { CoUninitialize() };
        }
    }
}

pub(crate) fn recording_applications() -> Option<Vec<String>> {
    match recording_processes() {
        Ok(pids) => Some(pids.into_iter().filter_map(executable).collect()),
        Err(error) => {
            tracing::warn!(%error, "could not read the microphone sessions");
            None
        }
    }
}

fn recording_processes() -> windows::core::Result<Vec<u32>> {
    let _com = ComApartment::enter();
    // SAFETY: COM is initialized on this thread for the rest of the scope.
    let devices: IMMDeviceEnumerator =
        unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }?;
    // SAFETY: `devices` is a live interface.
    let endpoints = unsafe { devices.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }?;
    let mut pids = Vec::new();
    // SAFETY: `endpoints` is a live interface.
    let endpoint_count = unsafe { endpoints.GetCount() }?;
    for index in 0..endpoint_count {
        // SAFETY: `endpoints` is a live interface, `index` is under its count.
        let endpoint = unsafe { endpoints.Item(index) }?;
        // SAFETY: `endpoint` is live; session managers take no parameters.
        let manager: IAudioSessionManager2 = unsafe { endpoint.Activate(CLSCTX_ALL, None) }?;
        // SAFETY: `manager` is a live interface.
        let sessions = unsafe { manager.GetSessionEnumerator() }?;
        // SAFETY: `sessions` is a live interface.
        let session_count = unsafe { sessions.GetCount() }?;
        for index in 0..session_count {
            // SAFETY: `sessions` is a live interface, `index` is under its count.
            let session: IAudioSessionControl2 = unsafe { sessions.GetSession(index) }?.cast()?;
            // SAFETY: `session` is a live interface.
            if unsafe { session.GetState() }? == AudioSessionStateActive {
                // SAFETY: `session` is a live interface.
                pids.push(unsafe { session.GetProcessId() }?);
            }
        }
    }
    Ok(pids)
}

/// The lower-case executable file name of `pid`.
fn executable(pid: u32) -> Option<String> {
    let path = application_for_process(pid)?.id;
    path.rsplit('\\').next().map(str::to_owned)
}

/// `window`'s identity when `name` owns it.
fn window_of(window: HWND, name: &str) -> Option<PointerTarget> {
    let target = window_target(window)?;
    let PointerTarget::Window { process_id, .. } = target else {
        return None;
    };
    (executable(process_id.cast_unsigned())? == name).then_some(target)
}

pub(crate) fn foreground_window_of(name: &str) -> Option<PointerTarget> {
    // SAFETY: GetForegroundWindow has no preconditions.
    window_of(unsafe { GetForegroundWindow() }, name)
}

pub(crate) fn top_window_of(name: &str) -> Option<PointerTarget> {
    // SAFETY: a null parent asks for the topmost window of the desktop.
    let mut window = unsafe { GetTopWindow(std::ptr::null_mut()) };
    while !window.is_null() {
        // SAFETY: both queries accept any window handle, even a stale one.
        let titled = unsafe { IsWindowVisible(window) != 0 && GetWindowTextLengthW(window) > 0 };
        if titled && let Some(target) = window_of(window, name) {
            return Some(target);
        }
        // SAFETY: GetWindow accepts any handle and returns null past the last.
        window = unsafe { GetWindow(window, GW_HWNDNEXT) };
    }
    None
}

pub(crate) fn focus_window(expected: PointerTarget) -> bool {
    let PointerTarget::Window { window_id, .. } = expected else {
        return false;
    };
    let Ok(id) = usize::try_from(window_id) else {
        return false;
    };
    let window: HWND = std::ptr::without_provenance_mut(id);
    // The handle may have been destroyed or reused since dictation started:
    // require the same live window of the same process.
    // SAFETY: IsWindow accepts any value and only reports whether it is a window.
    if unsafe { IsWindow(window) } == 0 || window_target(window) != Some(expected) {
        return false;
    }
    // SAFETY: window is a live top-level HWND checked above.
    if unsafe { IsIconic(window) } != 0 {
        // SAFETY: as above.
        unsafe { ShowWindow(window, SW_RESTORE) };
    }
    // SAFETY: as above.
    if unsafe { SetForegroundWindow(window) } == 0 {
        // The foreground lock refused a background process. Sharing the
        // foreground thread's input state for the call lifts it.
        // SAFETY: GetForegroundWindow has no preconditions.
        let foreground = unsafe { GetForegroundWindow() };
        // SAFETY: foreground is a native handle; a null process-id pointer is allowed.
        let foreground_thread =
            unsafe { GetWindowThreadProcessId(foreground, std::ptr::null_mut()) };
        // SAFETY: no preconditions.
        let own_thread = unsafe { GetCurrentThreadId() };
        let attached = foreground_thread != 0
            && foreground_thread != own_thread
            // SAFETY: both are thread ids; the attachment is undone right after the call.
            && unsafe { AttachThreadInput(own_thread, foreground_thread, 1) } != 0;
        if attached {
            // SAFETY: as above, window is a live top-level HWND.
            unsafe { SetForegroundWindow(window) };
            // SAFETY: detaches the pair attached above.
            unsafe { AttachThreadInput(own_thread, foreground_thread, 0) };
        }
    }
    // Activation completes asynchronously, and the keystrokes must reach it.
    let activated = crate::microphone::poll_until(
        ACTIVATION_POLLS,
        ACTIVATION_POLL_INTERVAL,
        // SAFETY: GetForegroundWindow has no preconditions.
        || unsafe { GetForegroundWindow() } == window,
        std::thread::sleep,
    );
    if !activated {
        tracing::info!(?expected, "could not activate the dictation window");
    }
    activated
}
