//! Use the interactive desktop's Explorer automation object for elevated launches.
//! See <https://devblogs.microsoft.com/oldnewthing/20131118-00/?p=2643>.
use std::io;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
use std::path::Path;

use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
    CoUninitialize, IServiceProvider,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser,
    SVGIO_BACKGROUND, SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellWindows,
};
use windows::core::{BSTR, Interface as _};
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    GetTokenInformation, TOKEN_ELEVATION, TOKEN_QUERY, TokenElevation,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

#[derive(Debug, PartialEq, Eq)]
enum Launcher {
    Inherit,
    Explorer,
}

fn launcher(
    agent: io::Result<bool>,
    shell: impl FnOnce() -> io::Result<bool>,
) -> io::Result<Launcher> {
    if !agent? {
        return Ok(Launcher::Inherit);
    }
    if shell()? {
        return Err(io::Error::other("the desktop shell is elevated"));
    }
    Ok(Launcher::Explorer)
}

pub(super) fn desktop(gui: &Path) -> io::Result<()> {
    // SAFETY: The pseudo-handle is valid for the lifetime of the caller.
    let agent = elevated(unsafe { GetCurrentProcess() });
    match launcher(agent, shell_elevated)? {
        Launcher::Inherit => std::process::Command::new(gui).spawn().map(drop),
        Launcher::Explorer => explorer_launch(gui).map_err(io::Error::other),
    }
}

fn shell_elevated() -> io::Result<bool> {
    let mut pid = 0;
    // SAFETY: GetShellWindow returns a borrowed HWND. The PID buffer is writable.
    unsafe {
        let window = GetShellWindow();
        if window.is_null() || GetWindowThreadProcessId(window, &raw mut pid) == 0 {
            return Err(io::Error::other("no interactive desktop shell"));
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return Err(io::Error::last_os_error());
        }
        // OpenProcess transferred ownership. Only inspect elevation, never
        // duplicate a shell token or use it to create a process.
        let process = OwnedHandle::from_raw_handle(process);
        elevated(process.as_raw_handle())
    }
}

fn elevated(process: HANDLE) -> io::Result<bool> {
    let mut token = std::ptr::null_mut();
    let mut value = TOKEN_ELEVATION::default();
    let mut written = 0;
    // SAFETY: The caller keeps the process handle alive. Both output buffers
    // match their Win32 types and the token is owned on success.
    unsafe {
        if OpenProcessToken(process, TOKEN_QUERY, &raw mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = OwnedHandle::from_raw_handle(token);
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut value).cast(),
            u32::try_from(size_of::<TOKEN_ELEVATION>()).map_err(io::Error::other)?,
            &raw mut written,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(value.TokenIsElevated != 0)
}

fn explorer_launch(gui: &Path) -> windows::core::Result<()> {
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: Created only after successful initialization on this thread.
            unsafe { CoUninitialize() };
        }
    }

    let file = BSTR::from_wide(&gui.as_os_str().encode_wide().collect::<Vec<_>>());
    // SAFETY: The tray thread owns this apartment. Typed COM interfaces drop
    // before the apartment guard. All input variants live across their calls.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let _apartment = Apartment;
        let windows: IShellWindows = CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER)?;
        let empty = VARIANT::default();
        let mut hwnd = 0;
        let desktop = windows.FindWindowSW(
            &raw const empty,
            &raw const empty,
            SWC_DESKTOP,
            &raw mut hwnd,
            SWFO_NEEDDISPATCH,
        )?;
        let provider: IServiceProvider = desktop.cast()?;
        let service = SID_STopLevelBrowser;
        let browser: IShellBrowser = provider.QueryService(&raw const service)?;
        let view = browser.QueryActiveShellView()?;
        // The desktop view exposes its background via IDispatch. Asking
        // GetItemObject directly for IShellFolderViewDual returns E_NOINTERFACE.
        let background: windows::Win32::System::Com::IDispatch =
            view.GetItemObject(SVGIO_BACKGROUND)?;
        let folder: IShellFolderViewDual = background.cast()?;
        let shell: IShellDispatch2 = folder.Application()?.cast()?;
        let blank = VARIANT::from(BSTR::new());
        shell.ShellExecute(&file, &blank, &blank, &blank, &VARIANT::from(1_i32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Exercise the real shell automation interfaces on an interactive desktop.
    #[test]
    #[ignore = "opens the installed OpenLogi desktop via Windows Explorer"]
    fn tray_explorer_launch_smoke() {
        assert!(!shell_elevated().unwrap());
        let gui = std::path::PathBuf::from(std::env::var_os("ProgramFiles").unwrap())
            .join(r"OpenLogi\OpenLogi.exe");
        assert!(gui.is_file());
        explorer_launch(&gui).unwrap();
    }

    #[test]
    fn tray_launch_preserves_medium_integrity() {
        let unavailable = || Err(io::Error::other("unavailable"));
        assert_eq!(launcher(Ok(false), unavailable).unwrap(), Launcher::Inherit);
        assert_eq!(
            launcher(Ok(true), || Ok(false)).unwrap(),
            Launcher::Explorer
        );
        launcher(Ok(true), || Ok(true)).unwrap_err();
        launcher(Ok(true), unavailable).unwrap_err();
        launcher(unavailable(), || Ok(false)).unwrap_err();
    }
}
