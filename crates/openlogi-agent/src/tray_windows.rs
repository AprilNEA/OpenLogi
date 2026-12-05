//! The agent's Windows notification-area (tray) icon.
//!
//! Mirrors the macOS menu-bar item ([`crate::tray`]): the always-on agent
//! hosts the tray, the GUI is on-demand. Without it the app has no visible
//! presence at all once the GUI window is closed — the agent keeps working
//! but the user has no way to tell, or to get the window back (#347).
//!
//! The menu is smaller than macOS's: Settings / About / Check-for-Updates go
//! through `openlogi://` deeplinks there, and Windows has no scheme
//! registration yet — so just "Show Main Window" (also the left-click action)
//! and "Quit OpenLogi". Show focuses the running GUI if there is one (a
//! second launch would exit on the `openlogi.lock` singleton) or spawns the
//! sibling `OpenLogi.exe` / `openlogi-desktop.exe`. Quit terminates the GUI
//! first — a surviving GUI's IPC retry loop would immediately respawn the
//! agent we are quitting — then exits.
//!
//! Everything runs on one dedicated thread: the hidden window, its message
//! pump, and the menu. The icon is re-added when a `TaskbarCreated`
//! broadcast finds it gone (an Explorer restart), and the glyph tracks the
//! taskbar theme (black on a light taskbar, white on a dark one) at install
//! time.

#![expect(
    unsafe_code,
    reason = "raw win32: Shell_NotifyIconW + a hidden window's message pump — localized here"
)]
use std::cell::RefCell;
use std::sync::atomic::{AtomicU32, Ordering};

use tracing::{debug, info, warn};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::HBRUSH;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CW_USEDEFAULT, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyIcon, DestroyMenu, DispatchMessageW, EnumWindows, GetCursorPos,
    GetMessageW, GetWindowThreadProcessId, HICON, IDI_APPLICATION, IsIconic, IsWindowVisible,
    LR_DEFAULTCOLOR, LoadIconW, MF_SEPARATOR, MF_STRING, MSG, RegisterClassW,
    RegisterWindowMessageW, SW_RESTORE, SetForegroundWindow, ShowWindow, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, TranslateMessage, WM_APP, WM_CONTEXTMENU,
    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_OVERLAPPED,
};

use crate::shutdown::{self, ShutdownRequestSender};

/// Tray callback message the icon posts to the hidden window.
const WM_TRAY: u32 = WM_APP + 1;
/// Menu command ids returned by `TrackPopupMenu`.
const ID_SHOW: usize = 1;
const ID_QUIT: usize = 2;

/// The `TaskbarCreated` broadcast id, resolved once the window exists. Zero
/// until then; real ids are never zero (`RegisterWindowMessageW` starts at
/// 0xC000).
static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    /// Where the win32 tray callback hands process termination to the async
    /// lifecycle. The callback and message pump share this one tray thread.
    static SHUTDOWN_TX: RefCell<Option<ShutdownRequestSender>> = const { RefCell::new(None) };
}

/// Host the tray icon on its own thread. No-op when the user disabled the
/// menu-bar/tray preference (same `show_in_menu_bar` setting macOS honors;
/// takes effect on the agent's next launch, as there).
///
/// Failures are logged, never fatal — the agent's real work (hook, HID++,
/// IPC) must not die because a shell icon couldn't be installed.
pub fn spawn(show_in_tray: bool, shutdown_tx: ShutdownRequestSender) {
    if !show_in_tray {
        info!("tray icon disabled by preference — agent stays invisible");
        return;
    }
    if let Err(e) = std::thread::Builder::new()
        .name("openlogi-tray".into())
        .spawn(move || run_tray_loop(shutdown_tx))
    {
        warn!(error = %e, "could not spawn the tray thread");
    }
}

/// Create the hidden window, install the icon, and pump messages for the
/// agent's lifetime.
fn run_tray_loop(shutdown_tx: ShutdownRequestSender) {
    SHUTDOWN_TX.with_borrow_mut(|slot| *slot = Some(shutdown_tx));
    let class_name = wide("OpenLogiAgentTray");
    // SAFETY: plain win32 registration/creation calls with pointers that
    // outlive the calls; the class name buffer lives until thread exit.
    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());
        let wc = WNDCLASSW {
            style: 0,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut::<core::ffi::c_void>() as HBRUSH,
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
        };
        if RegisterClassW(&raw const wc) == 0 {
            warn!("tray window class registration failed — no tray icon");
            return;
        }
        // A normal (never-shown) top-level window, not message-only: only
        // top-level windows receive the TaskbarCreated broadcast that tells
        // us to re-add the icon after an Explorer restart.
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide(openlogi_core::brand::Helper::Agent.display_name()).as_ptr(),
            WS_OVERLAPPED,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            warn!("tray window creation failed — no tray icon");
            return;
        }
        TASKBAR_CREATED.store(
            RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()),
            Ordering::Relaxed,
        );
        if add_tray_icon(hwnd) {
            info!("tray icon installed");
        } else {
            warn!("Shell_NotifyIconW(NIM_ADD) failed — no tray icon");
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&raw mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&raw const msg);
            DispatchMessageW(&raw const msg);
        }
    }
}

#[expect(
    clippy::cast_sign_loss,
    clippy::cast_possible_truncation,
    reason = "WM_TRAY packs the mouse message id into the low bits of LPARAM"
)]
unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TRAY => {
            match lparam as u32 {
                WM_LBUTTONUP => open_or_focus_gui(),
                // SAFETY: win32 dispatches this callback on the tray thread —
                // the one that created `hwnd` and pumps its messages — so the
                // handle is live for the whole call, and `TrackPopupMenu` gets
                // the owning thread it requires.
                WM_RBUTTONUP | WM_CONTEXTMENU => unsafe { show_menu(hwnd) },
                _ => {}
            }
            0
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            let mut shell = Shell { hwnd };
            match shell.readd() {
                Readd::StillPresent => debug!("TaskbarCreated, tray icon still present"),
                Readd::Restored => info!("tray icon re-added after TaskbarCreated"),
                Readd::Lost => {
                    warn!("Shell_NotifyIconW(NIM_ADD) failed after TaskbarCreated — no tray icon");
                }
            }
            0
        }
        // SAFETY: handing the system back the message it just delivered,
        // unchanged: `hwnd` is live for the duration of the callback and
        // `wparam`/`lparam` are the payload win32 paired with `msg`, which is
        // exactly what the default handler expects.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// What a `TaskbarCreated` broadcast found when it came to re-add the icon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Readd {
    /// The shell still had the icon; nothing was added.
    StillPresent,
    /// The icon was gone and is back.
    Restored,
    /// The icon was gone and the shell refused to add it again.
    Lost,
}

/// The two notification-area calls the `TaskbarCreated` handler makes. A
/// trait so the re-add decision runs against a test double: CI has no
/// Explorer to hold an icon.
trait NotifyArea {
    /// Refresh our icon in place (`NIM_MODIFY`). False when the shell does
    /// not have it.
    fn modify(&mut self) -> bool;
    /// Add our icon (`NIM_ADD`). False when the shell refused it.
    fn add(&mut self) -> bool;

    /// Answer a `TaskbarCreated` broadcast. Explorer sends it after a restart
    /// that dropped every icon, but other programs broadcast it too while our
    /// icon is still there (#2296). `NIM_ADD` fails on an icon that exists,
    /// so check with `NIM_MODIFY` first and add only an icon that is gone.
    fn readd(&mut self) -> Readd {
        if self.modify() {
            Readd::StillPresent
        } else if self.add() {
            Readd::Restored
        } else {
            Readd::Lost
        }
    }
}

/// The real notification area, addressed through our hidden window. Only
/// built in [`wnd_proc`], for the window it is running for.
struct Shell {
    hwnd: HWND,
}

impl NotifyArea for Shell {
    fn modify(&mut self) -> bool {
        // SAFETY: `self.hwnd` is the window whose procedure built this
        // `Shell`. It is live while that procedure runs, on the thread that
        // created it.
        unsafe { modify_tray_icon(self.hwnd) }
    }

    fn add(&mut self) -> bool {
        // SAFETY: as in `modify`; the same conditions under which
        // `run_tray_loop` first added the icon.
        unsafe { add_tray_icon(self.hwnd) }
    }
}

/// Our icon as the shell identifies it (`hWnd` + `uID`), with the tooltip
/// set (`NIF_TIP`). Each `Shell_NotifyIconW` call starts from this.
#[expect(
    clippy::cast_possible_truncation,
    reason = "NOTIFYICONDATAW is a few hundred bytes"
)]
fn notify_data(hwnd: HWND) -> NOTIFYICONDATAW {
    // SAFETY: NOTIFYICONDATAW is a plain C struct of integers, handles and
    // arrays; all-zero is its empty state.
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = 1;
    nid.uFlags = NIF_TIP;
    let tip = wide("OpenLogi");
    nid.szTip[..tip.len()].copy_from_slice(&tip);
    nid
}

/// Add the icon (`NIM_ADD`). False when the shell refused it, which includes
/// an icon that already exists: the re-add path checks first
/// ([`NotifyArea::readd`]).
unsafe fn add_tray_icon(hwnd: HWND) -> bool {
    add_icon_with(hwnd, |nid| {
        // SAFETY: `nid` is fully initialized and outlives the call.
        unsafe { Shell_NotifyIconW(NIM_ADD, nid) != 0 }
    })
}

/// Build the `NIM_ADD` payload, icon included, and hand it to `notify`. The
/// shell call is a parameter so the icon's lifetime can be checked without an
/// Explorer to add it to.
fn add_icon_with(hwnd: HWND, notify: impl FnOnce(&NOTIFYICONDATAW) -> bool) -> bool {
    // Lives across the shell call and is destroyed when this returns: the
    // shell keeps its own copy, and the next add builds a fresh icon.
    let icon = tray_icon();
    let mut nid = notify_data(hwnd);
    nid.uFlags |= NIF_MESSAGE | NIF_ICON;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = icon.handle;
    notify(&nid)
}

/// The tray glyph's `HICON`, destroyed on drop unless it is the shared stock
/// fallback.
///
/// `Shell_NotifyIconW` copies the icon it is handed, so the caller still owns
/// its own. Every add (startup, and each `TaskbarCreated` that finds the icon
/// gone) creates one, and each that is not destroyed holds a USER object and
/// three GDI bitmaps for the agent's lifetime: a shell that kept dropping the
/// icon took the agent to the 10,000-object GDI cap within hours.
struct TrayIcon {
    handle: HICON,
    /// False for the stock `IDI_APPLICATION` icon, which is shared and must
    /// never be destroyed.
    owned: bool,
}

impl Drop for TrayIcon {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: `handle` came from `CreateIconFromResourceEx` without
            // `LR_SHARED`, so it is ours to destroy, and nothing still uses it:
            // the shell took its copy before `Shell_NotifyIconW` returned.
            unsafe { DestroyIcon(self.handle) };
        }
    }
}

/// Re-send the tooltip (`NIM_MODIFY`). True only while the shell has the
/// icon. It carries no icon handle, so a check that finds the icon in place
/// creates no `HICON`.
unsafe fn modify_tray_icon(hwnd: HWND) -> bool {
    let nid = notify_data(hwnd);
    // SAFETY: `nid` is fully initialized and outlives the call.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &raw const nid) != 0 }
}

/// The tray glyph: the brand mark in black on a light taskbar, white on a
/// dark one (`SystemUsesLightTheme`, default dark). Both variants are the
/// macOS status-item asset; `CreateIconFromResourceEx` accepts raw PNG
/// buffers (the same PNG-compressed form .ico files carry since Vista).
/// Falls back to the stock application icon rather than showing nothing.
#[expect(
    clippy::cast_possible_truncation,
    reason = "the PNG is embedded at build time and is a few kilobytes"
)]
fn tray_icon() -> TrayIcon {
    const BLACK: &[u8] = include_bytes!("../assets/tray-icon@2x.png");
    const WHITE: &[u8] = include_bytes!("../assets/tray-icon-white@2x.png");
    let png: &[u8] = if taskbar_is_light() { BLACK } else { WHITE };
    // SAFETY: the buffer is a valid embedded PNG; the call copies it.
    let icon = unsafe {
        CreateIconFromResourceEx(
            png.as_ptr(),
            png.len() as u32,
            1, // fIcon (not a cursor)
            0x0003_0000,
            0, // cx/cy 0: use the resource's own size
            0,
            LR_DEFAULTCOLOR,
        )
    };
    if icon.is_null() {
        warn!("tray icon PNG rejected — falling back to the stock icon");
        TrayIcon {
            // SAFETY: loading a stock system icon.
            handle: unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) },
            owned: false,
        }
    } else {
        TrayIcon {
            handle: icon,
            owned: true,
        }
    }
}

/// Whether the taskbar renders light (needs the black glyph). Missing value
/// means the Windows default: dark.
fn taskbar_is_light() -> bool {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>("SystemUsesLightTheme"))
        .is_ok_and(|v| v == 1)
}

/// Show the context menu at the cursor and run the chosen command.
#[expect(
    clippy::cast_sign_loss,
    reason = "TrackPopupMenu returns the command id it was given, never negative"
)]
unsafe fn show_menu(hwnd: HWND) {
    // SAFETY: menu handles are created and destroyed here; the
    // SetForegroundWindow/WM_NULL bracket is the documented TrackPopupMenu
    // dance for tray menus (without it the menu won't dismiss on outside
    // clicks).
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        // Built fresh on every right-click, so `t!` follows a live language
        // switch with no rebuild plumbing.
        AppendMenuW(
            menu,
            MF_STRING,
            ID_SHOW,
            wide(&rust_i18n::t!("app.show_main_window")).as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
        AppendMenuW(
            menu,
            MF_STRING,
            ID_QUIT,
            wide(&rust_i18n::t!("app.quit_openlogi")).as_ptr(),
        );

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&raw mut pt);
        SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            0,
            hwnd,
            std::ptr::null(),
        );
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);

        match cmd as usize {
            ID_SHOW => open_or_focus_gui(),
            ID_QUIT => quit(hwnd),
            _ => {}
        }
    }
}

/// Focus the running GUI's window, or launch the sibling GUI binary when no
/// GUI is running (a second launch would just exit on the `openlogi.lock`
/// singleton, so spawning blindly does nothing visible).
fn open_or_focus_gui() {
    let pids = gui_pids();
    if pids.is_empty() {
        spawn_gui();
        return;
    }
    if !focus_window_of(&pids) {
        // Running but windowless should not happen (the GUI always has its
        // main window); log rather than spawn a doomed duplicate.
        warn!("GUI process is running but no window was found to focus");
    }
}

/// PIDs of this user's running GUI processes: `OpenLogi.exe` (installed /
/// portable layout) or `openlogi-desktop.exe` (cargo target dir).
///
/// Matching by *name* rather than by install directory is deliberate: the
/// GUI is a per-user singleton (`openlogi.lock` lives under the profile), so
/// whichever copy is running — MSI, portable, dev — it is the only one that
/// *can* run, it is the one talking to this agent (the IPC pipe name is
/// machine-global), and a directory-scoped Show would spawn a sibling that
/// immediately loses the singleton and exits, doing nothing visible. The
/// same-user filter keeps other sessions (fast user switching) out of
/// Show/Quit — their windows are invisible to `EnumWindows` and their
/// processes unkillable anyway, but don't even consider them.
fn gui_pids() -> Vec<u32> {
    use sysinfo::{Pid, Process, ProcessesToUpdate, System};
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::All, true);
    let own_user = system
        .process(Pid::from_u32(std::process::id()))
        .and_then(Process::user_id);
    system
        .processes()
        .values()
        .filter(|p| {
            is_gui_process_name(&p.name().to_string_lossy())
                && (own_user.is_none() || p.user_id() == own_user)
        })
        .map(|p| p.pid().as_u32())
        .collect()
}

/// Whether a process image name is one of the GUI binaries.
///
/// `OpenLogi.exe` is matched case-*sensitively*: the CLI is `openlogi.exe`,
/// which `eq_ignore_ascii_case` would accept, and the dev target dir holds
/// both. Windows reports image names with their on-disk case, so this holds.
fn is_gui_process_name(name: &str) -> bool {
    name == "OpenLogi.exe" || name.eq_ignore_ascii_case("openlogi-desktop.exe")
}

/// Bring the first visible top-level window owned by one of `pids` to the
/// foreground, restoring it if minimized. Returns whether one was found.
fn focus_window_of(pids: &[u32]) -> bool {
    struct Search<'a> {
        pids: &'a [u32],
        focused: bool,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> i32 {
        // SAFETY: lparam is the &mut Search passed to EnumWindows below and
        // outlives the enumeration; the win32 queries take a valid hwnd.
        unsafe {
            let search = &mut *(lparam as *mut Search<'_>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, &raw mut pid);
            if search.pids.contains(&pid) && IsWindowVisible(hwnd) != 0 {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
                search.focused = true;
                return 0; // stop enumerating
            }
            1
        }
    }
    let mut search = Search {
        pids,
        focused: false,
    };
    // SAFETY: the callback only dereferences the &mut Search for the duration
    // of this call.
    unsafe {
        EnumWindows(Some(enum_proc), std::ptr::addr_of_mut!(search) as LPARAM);
    }
    search.focused
}

/// Launch the GUI binary sitting next to the agent.
fn spawn_gui() {
    let Ok(exe) = std::env::current_exe() else {
        warn!("could not resolve the agent's own path — cannot launch the GUI");
        return;
    };
    let Some(dir) = exe.parent() else { return };
    // Dev target dir first: it holds both `openlogi.exe` (CLI) and
    // `openlogi-desktop.exe`, and the CLI shares `OpenLogi.exe`'s name on the
    // case-insensitive filesystem — so `dir.join("OpenLogi.exe").exists()`
    // there resolves to the CLI and would launch it. Probing the unambiguous
    // `openlogi-desktop.exe` first avoids that; the installed layout has only
    // `OpenLogi.exe` and falls through to it.
    let gui = ["openlogi-desktop.exe", "OpenLogi.exe"]
        .iter()
        .map(|name| dir.join(name))
        .find(|p| p.exists());
    let Some(gui) = gui else {
        warn!(dir = %dir.display(), "no GUI binary found next to the agent");
        return;
    };
    match std::process::Command::new(&gui).spawn() {
        Ok(_) => info!(path = %gui.display(), "tray — launched the GUI"),
        Err(e) => warn!(error = %e, path = %gui.display(), "tray — could not launch the GUI"),
    }
}

/// Quit the whole app: GUI first (its IPC retry loop would otherwise respawn
/// the agent we are about to exit), then the icon, then the agent. Mirrors
/// the macOS Quit semantics; the GUI holds no unsaved state (config writes
/// are immediate).
fn quit(hwnd: HWND) {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::All, true);
    for pid in gui_pids() {
        if let Some(process) = system.process(Pid::from_u32(pid)) {
            if process.kill() {
                info!(pid, "tray Quit — terminated the GUI");
            } else {
                warn!(pid, "tray Quit — could not terminate the GUI");
            }
        }
    }
    let nid = notify_data(hwnd);
    // SAFETY: removing the icon this thread added; `nid` outlives the call.
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &raw const nid);
    }
    crate::overlay::evict_on_quit();
    info!("tray Quit — requesting graceful agent shutdown");
    let requests = SHUTDOWN_TX.with_borrow(Clone::clone);
    shutdown::request_tray_quit(requests.as_ref(), 0);
}

/// NUL-terminated UTF-16 for win32 W-APIs.
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::{NotifyArea, Readd, add_icon_with, is_gui_process_name};

    /// This process's live (GDI, USER) object counts.
    fn gui_objects() -> (u32, u32) {
        use windows_sys::Win32::System::Threading::{
            GR_GDIOBJECTS, GR_USEROBJECTS, GetCurrentProcess, GetGuiResources,
        };
        // SAFETY: the current-process pseudo handle is always valid and
        // carries the query access `GetGuiResources` needs.
        unsafe {
            let me = GetCurrentProcess();
            (
                GetGuiResources(me, GR_GDIOBJECTS),
                GetGuiResources(me, GR_USEROBJECTS),
            )
        }
    }

    /// Soak the re-add path: every `TaskbarCreated` that finds the icon gone
    /// builds it again. A shell that kept dropping the icon drove ~9 re-adds a
    /// minute; each leaked its `HICON` (one USER object, three GDI bitmaps)
    /// until the agent hit the 10,000-object GDI cap and could no longer draw
    /// its icon or menu.
    ///
    /// Every round must hand the shell the icon decoded from the embedded
    /// PNG: the shared stock fallback is never destroyed, so rounds that fell
    /// back to it would pass with the cleanup removed.
    #[test]
    fn re_adding_the_icon_leaks_no_gui_objects() {
        use windows_sys::Win32::UI::WindowsAndMessaging::{IDI_APPLICATION, LoadIconW};
        const ROUNDS: u32 = 2_000;
        // Objects other test threads may create meanwhile. The leak was
        // ROUNDS USER and 3 × ROUNDS GDI objects, far outside this.
        const SLACK: u32 = 16;
        // SAFETY: loading a stock system icon, as the fallback does.
        let stock = unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) };
        let add = || {
            add_icon_with(std::ptr::null_mut(), |nid| {
                !nid.hIcon.is_null() && nid.hIcon != stock
            })
        };
        // The first icons pull in one-time state: this thread becoming a GUI
        // thread, the decoder, the theme lookup.
        for _ in 0..8 {
            assert!(add());
        }
        let (gdi_before, user_before) = gui_objects();
        for _ in 0..ROUNDS {
            assert!(add());
        }
        let (gdi_after, user_after) = gui_objects();
        assert!(
            gdi_after <= gdi_before + SLACK && user_after <= user_before + SLACK,
            "{ROUNDS} re-adds: GDI {gdi_before} -> {gdi_after}, USER {user_before} -> {user_after}"
        );
    }

    #[test]
    fn the_cli_binary_is_not_the_gui() {
        assert!(is_gui_process_name("OpenLogi.exe"));
        assert!(is_gui_process_name("openlogi-desktop.exe"));
        assert!(!is_gui_process_name("openlogi.exe")); // the CLI
    }

    /// The notification area as a `TaskbarCreated` broadcast finds it.
    struct FakeShell {
        has_icon: bool,
        refuses_add: bool,
        adds: usize,
    }

    impl NotifyArea for FakeShell {
        fn modify(&mut self) -> bool {
            self.has_icon
        }

        fn add(&mut self) -> bool {
            self.adds += 1;
            // Like the real shell, a duplicate add fails.
            let added = !self.has_icon && !self.refuses_add;
            self.has_icon |= added;
            added
        }
    }

    #[test]
    fn taskbar_created_adds_only_a_missing_icon() {
        // (icon still there, shell refuses adds) → (outcome, NIM_ADD calls).
        // The first two rows are #2296: something re-sent TaskbarCreated
        // every 60 s while Explorer kept the icon, and each blind NIM_ADD
        // failed and logged a false "no tray icon".
        let table = [
            (true, false, Readd::StillPresent, 0),
            (true, true, Readd::StillPresent, 0),
            (false, false, Readd::Restored, 1),
            (false, true, Readd::Lost, 1),
        ];
        for (has_icon, refuses_add, outcome, adds) in table {
            let mut shell = FakeShell {
                has_icon,
                refuses_add,
                adds: 0,
            };
            assert_eq!(
                shell.readd(),
                outcome,
                "has_icon={has_icon} refuses_add={refuses_add}"
            );
            assert_eq!(
                shell.adds, adds,
                "has_icon={has_icon} refuses_add={refuses_add}"
            );
        }
    }
}
