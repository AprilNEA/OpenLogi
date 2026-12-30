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
//! broadcast finds it gone (an Explorer restart), the glyph tracks the
//! taskbar theme (black on a light taskbar, white on a dark one) at install
//! time, and the popup menu follows the OpenLogi panel's resolved light/dark
//! theme.

#![expect(
    unsafe_code,
    reason = "raw win32: Shell_NotifyIconW + a hidden window's message pump — localized here"
)]
use std::cell::RefCell;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};

use openlogi_core::config::Appearance;
use tracing::{debug, info, warn};
use windows_sys::Win32::Foundation::{HMODULE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::HBRUSH;
use windows_sys::Win32::System::LibraryLoader::{
    GetModuleHandleW, GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CW_USEDEFAULT, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
    DefWindowProcW, DestroyMenu, DispatchMessageW, EnumWindows, GetCursorPos, GetMessageW,
    GetWindowThreadProcessId, HICON, IDI_APPLICATION, IsIconic, IsWindowVisible, LR_DEFAULTCOLOR,
    LoadIconW, MF_SEPARATOR, MF_STRING, MSG, RegisterClassW, RegisterWindowMessageW, SW_RESTORE,
    SetForegroundWindow, ShowWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    TranslateMessage, WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_THEMECHANGED, WNDCLASSW, WS_OVERLAPPED,
};
use windows_sys::core::BOOL;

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
/// Panel appearance preference (`0 = System`, `1 = Light`, `2 = Dark`).
static MENU_APPEARANCE: AtomicU8 = AtomicU8::new(0);

thread_local! {
    /// Where the win32 tray callback hands process termination to the async
    /// lifecycle. The callback and message pump share this one tray thread.
    static SHUTDOWN_TX: RefCell<Option<ShutdownRequestSender>> = const { RefCell::new(None) };
}

/// Update the panel appearance preference used to theme the Win32 tray popup
/// menu (`System` follows Windows' app theme; `Light` / `Dark` force that
/// mode).
pub fn set_appearance(appearance: Appearance) {
    let encoded = match appearance {
        Appearance::System => 0,
        Appearance::Light => 1,
        Appearance::Dark => 2,
    };
    MENU_APPEARANCE.store(encoded, Ordering::Relaxed);
}

fn current_appearance() -> Appearance {
    match MENU_APPEARANCE.load(Ordering::Relaxed) {
        1 => Appearance::Light,
        2 => Appearance::Dark,
        _ => Appearance::System,
    }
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
    apply_menu_theme(std::ptr::null_mut(), menu_is_dark());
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
        apply_menu_theme(hwnd, menu_is_dark());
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
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            apply_menu_theme(hwnd, menu_is_dark());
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
    let mut nid = notify_data(hwnd);
    nid.uFlags |= NIF_MESSAGE | NIF_ICON;
    nid.uCallbackMessage = WM_TRAY;
    // SAFETY: `tray_icon` only reads the embedded PNG; `nid` is fully
    // initialized and outlives the call.
    unsafe {
        nid.hIcon = tray_icon();
        Shell_NotifyIconW(NIM_ADD, &raw const nid) != 0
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
unsafe fn tray_icon() -> HICON {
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
        // SAFETY: loading a stock system icon.
        unsafe { LoadIconW(std::ptr::null_mut(), IDI_APPLICATION) }
    } else {
        icon
    }
}

/// Whether the taskbar renders light (needs the black glyph). Missing value
/// means the Windows default: dark.
fn taskbar_is_light() -> bool {
    personalize_dword("SystemUsesLightTheme") == Some(1)
}

/// Whether Windows apps default to dark mode. Missing value means the Windows
/// default: light (matching GPUI's `UISettings::Foreground` check).
fn apps_use_dark_theme() -> bool {
    personalize_dword("AppsUseLightTheme") == Some(0)
}

/// Read a DWORD from the Windows Personalize registry key.
fn personalize_dword(name: &str) -> Option<u32> {
    use winreg::RegKey;
    use winreg::enums::HKEY_CURRENT_USER;
    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|k| k.get_value::<u32, _>(name))
        .ok()
}

/// Resolve whether the tray popup menu should render dark from the stored
/// preference and the host OS dark-theme query.
fn resolve_menu_dark(appearance: Appearance, system_dark: impl FnOnce() -> bool) -> bool {
    match appearance {
        Appearance::System => system_dark(),
        other => other.resolves_dark(false),
    }
}

/// Whether the tray popup menu should render dark, matching the OpenLogi
/// settings panel's resolved appearance.
fn menu_is_dark() -> bool {
    resolve_menu_dark(current_appearance(), apps_use_dark_theme)
}

type FarProc = unsafe extern "system" fn() -> isize;
type RtlGetNtVersionNumbers = unsafe extern "system" fn(*mut u32, *mut u32, *mut u32);
type RefreshImmersiveColorPolicyState = unsafe extern "system" fn();
type AllowDarkModeForWindow = unsafe extern "system" fn(HWND, BOOL) -> BOOL;
type AllowDarkModeForApp = unsafe extern "system" fn(BOOL) -> BOOL;
type SetPreferredAppMode = unsafe extern "system" fn(i32) -> i32;
type FlushMenuThemes = unsafe extern "system" fn();

const PREFERRED_APP_MODE_FORCE_DARK: i32 = 2;
const PREFERRED_APP_MODE_FORCE_LIGHT: i32 = 3;
const WIN10_1809_BUILD: u32 = 17763;
const WIN10_1903_BUILD: u32 = 18362;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UxThemeApi {
    Unsupported,
    AllowDarkModeForApp,
    SetPreferredAppMode,
}

const fn uxtheme_api_for_version(major: u32, build: u32) -> UxThemeApi {
    if major > 10 || (major == 10 && build >= WIN10_1903_BUILD) {
        UxThemeApi::SetPreferredAppMode
    } else if major == 10 && build >= WIN10_1809_BUILD {
        UxThemeApi::AllowDarkModeForApp
    } else {
        UxThemeApi::Unsupported
    }
}

const fn preferred_app_mode(dark: bool) -> i32 {
    if dark {
        PREFERRED_APP_MODE_FORCE_DARK
    } else {
        PREFERRED_APP_MODE_FORCE_LIGHT
    }
}

enum UxThemeAppMode {
    AllowDark(AllowDarkModeForApp),
    SetPreferred(SetPreferredAppMode),
}

struct UxTheme {
    app_mode: Option<UxThemeAppMode>,
    refresh_immersive_color_policy_state: Option<RefreshImmersiveColorPolicyState>,
    allow_dark_mode_for_window: Option<AllowDarkModeForWindow>,
    flush_menu_themes: Option<FlushMenuThemes>,
}

impl UxTheme {
    fn global() -> Option<&'static Self> {
        static UXTHEME: OnceLock<Option<UxTheme>> = OnceLock::new();
        UXTHEME.get_or_init(Self::load).as_ref()
    }

    fn load() -> Option<Self> {
        let (major, _minor, build) = windows_version()?;
        Self::load_for_version(major, build)
    }

    fn load_for_version(major: u32, build: u32) -> Option<Self> {
        let api = uxtheme_api_for_version(major, build);
        if api == UxThemeApi::Unsupported {
            return None;
        }
        // SAFETY: `LOAD_LIBRARY_SEARCH_SYSTEM32` loads the system
        // `uxtheme.dll` only (preventing application-directory DLL planting);
        // the handle intentionally stays loaded for the process lifetime.
        let module: HMODULE = unsafe {
            LoadLibraryExW(
                wide("uxtheme.dll").as_ptr(),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a live `uxtheme.dll` handle on a Windows build
        // >= 17763 (`api != Unsupported`); each ordinal is transmuted to its
        // matching Win32 system-ABI signature for that build range.
        unsafe {
            let refresh_immersive_color_policy_state = ordinal_proc(module, 104)
                .map(|proc| std::mem::transmute::<FarProc, RefreshImmersiveColorPolicyState>(proc));
            let allow_dark_mode_for_window = ordinal_proc(module, 133)
                .map(|proc| std::mem::transmute::<FarProc, AllowDarkModeForWindow>(proc));
            let app_mode = match (api, ordinal_proc(module, 135)) {
                (UxThemeApi::AllowDarkModeForApp, Some(proc)) => {
                    Some(UxThemeAppMode::AllowDark(std::mem::transmute::<
                        FarProc,
                        AllowDarkModeForApp,
                    >(proc)))
                }
                (UxThemeApi::SetPreferredAppMode, Some(proc)) => {
                    Some(UxThemeAppMode::SetPreferred(std::mem::transmute::<
                        FarProc,
                        SetPreferredAppMode,
                    >(proc)))
                }
                _ => None,
            };
            let flush_menu_themes = ordinal_proc(module, 136)
                .map(|proc| std::mem::transmute::<FarProc, FlushMenuThemes>(proc));
            Some(Self {
                app_mode,
                refresh_immersive_color_policy_state,
                allow_dark_mode_for_window,
                flush_menu_themes,
            })
        }
    }
}

/// Query the real Windows major/minor/build numbers directly from
/// `ntdll!RtlGetNtVersionNumbers`, bypassing version-manifest lies.
fn windows_version() -> Option<(u32, u32, u32)> {
    // SAFETY: `ntdll.dll` is always mapped in every Win32 process;
    // `GetModuleHandleW` does not increment its reference count, and
    // `RtlGetNtVersionNumbers` writes three `u32` values into valid locals.
    unsafe {
        let ntdll = GetModuleHandleW(wide("ntdll.dll").as_ptr());
        if ntdll.is_null() {
            return None;
        }
        let proc = GetProcAddress(ntdll, c"RtlGetNtVersionNumbers".as_ptr().cast::<u8>())?;
        let rtl_get_nt_version_numbers =
            std::mem::transmute::<FarProc, RtlGetNtVersionNumbers>(proc);
        let (mut major, mut minor, mut build) = (0u32, 0u32, 0u32);
        rtl_get_nt_version_numbers(&raw mut major, &raw mut minor, &raw mut build);
        Some((major, minor, build & 0x0FFF_FFFF))
    }
}

/// Resolve an undocumented `uxtheme.dll` export by ordinal.
///
/// # Safety
/// `module` must be a live `uxtheme.dll` handle, and the caller must
/// transmute the returned address only to the ABI-exact function signature
/// belonging to `ordinal` on the verified Windows build.
unsafe fn ordinal_proc(module: HMODULE, ordinal: u16) -> Option<FarProc> {
    // SAFETY: Win32 `GetProcAddress` treats a pointer with a zero high word
    // and the 16-bit ordinal in the low word as an ordinal lookup, never
    // dereferencing it as a string.
    unsafe {
        GetProcAddress(
            module,
            std::ptr::without_provenance::<u8>(usize::from(ordinal)),
        )
    }
}

/// Configure Win32 popup-menu theming for this process and `hwnd`.
///
/// Windows provides no documented `HMENU` dark-mode API, so on Windows 10
/// 1809+ we invoke the `uxtheme.dll` dark-mode entry points dynamically and
/// degrade gracefully to the default system menu when unavailable.
fn apply_menu_theme(hwnd: HWND, dark: bool) {
    let Some(theme) = UxTheme::global() else {
        return;
    };
    // SAFETY: `theme` holds resolved `uxtheme.dll` system-ABI entry points
    // valid for this Windows build; `hwnd` is either null (process-level
    // init before window creation) or the live tray window handle.
    unsafe {
        match theme.app_mode {
            Some(UxThemeAppMode::SetPreferred(set_preferred)) => {
                let _ = set_preferred(preferred_app_mode(dark));
            }
            Some(UxThemeAppMode::AllowDark(allow_dark)) => {
                let _ = allow_dark(i32::from(dark));
            }
            None => {}
        }
        if let Some(refresh) = theme.refresh_immersive_color_policy_state {
            refresh();
        }
        if !hwnd.is_null()
            && let Some(allow_window) = theme.allow_dark_mode_for_window
        {
            let _ = allow_window(hwnd, i32::from(dark));
        }
        if let Some(flush) = theme.flush_menu_themes {
            flush();
        }
    }
}

/// Win32 operations needed to theme and present the tray popup menu. A trait
/// lets tests run `show_menu_with` without spawning a modal OS popup.
trait PopupMenuHost {
    fn apps_use_dark_theme(&self) -> bool;
    fn apply_theme(&mut self, hwnd: HWND, dark: bool);
    fn track_popup_command(&mut self, hwnd: HWND) -> Option<usize>;
}

struct Win32PopupMenu;

impl PopupMenuHost for Win32PopupMenu {
    fn apps_use_dark_theme(&self) -> bool {
        apps_use_dark_theme()
    }

    fn apply_theme(&mut self, hwnd: HWND, dark: bool) {
        apply_menu_theme(hwnd, dark);
    }

    fn track_popup_command(&mut self, hwnd: HWND) -> Option<usize> {
        // SAFETY: menu handles are created and destroyed here, and `hwnd` is the
        // live tray window owned by this message-pump thread; the
        // SetForegroundWindow/WM_NULL bracket is the documented TrackPopupMenu
        // dance for tray menus (without it the menu won't dismiss on outside
        // clicks).
        unsafe {
            let menu = CreatePopupMenu();
            if menu.is_null() {
                return None;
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

            usize::try_from(cmd).ok().filter(|&id| id != 0)
        }
    }
}

/// Apply the current panel/system menu theme to `hwnd` before presenting the
/// tray context menu and return any chosen command id.
fn show_menu_with(hwnd: HWND, host: &mut impl PopupMenuHost) -> Option<usize> {
    let dark = resolve_menu_dark(current_appearance(), || host.apps_use_dark_theme());
    host.apply_theme(hwnd, dark);
    host.track_popup_command(hwnd)
}

/// Show the context menu at the cursor and run the chosen command.
unsafe fn show_menu(hwnd: HWND) {
    match show_menu_with(hwnd, &mut Win32PopupMenu) {
        Some(ID_SHOW) => open_or_focus_gui(),
        Some(ID_QUIT) => quit(hwnd),
        _ => {}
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

/// Terminate every running GUI process of this user. Called before the agent
/// leaves for good — tray Quit, uninstall — because a surviving GUI's IPC
/// retry loop would respawn the agent that is exiting. The GUI holds no
/// unsaved state (config writes are immediate), so a hard kill is fine.
pub(crate) fn quit_gui() {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let mut system = System::new();
    system.refresh_processes(ProcessesToUpdate::All, true);
    for pid in gui_pids() {
        if let Some(process) = system.process(Pid::from_u32(pid)) {
            if process.kill() {
                info!(pid, "terminated the GUI");
            } else {
                warn!(pid, "could not terminate the GUI");
            }
        }
    }
}

/// Quit the whole app: GUI first ([`quit_gui`]), then the icon, then the
/// agent. Mirrors the macOS Quit semantics.
fn quit(hwnd: HWND) {
    quit_gui();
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
    use std::cell::Cell;

    use openlogi_core::config::Appearance;
    use windows_sys::Win32::Foundation::HWND;

    use super::{
        ID_SHOW, NotifyArea, PopupMenuHost, Readd, UxTheme, UxThemeApi, UxThemeAppMode,
        apply_menu_theme, is_gui_process_name, preferred_app_mode, set_appearance, show_menu_with,
        uxtheme_api_for_version, windows_version,
    };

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

    #[test]
    fn uxtheme_api_tier_tracks_windows_build_boundaries() {
        for (major, build, expected) in [
            (6, 7601, UxThemeApi::Unsupported),
            (10, 17134, UxThemeApi::Unsupported),
            (10, 17762, UxThemeApi::Unsupported),
            (10, 17763, UxThemeApi::AllowDarkModeForApp),
            (10, 18361, UxThemeApi::AllowDarkModeForApp),
            (10, 18362, UxThemeApi::SetPreferredAppMode),
            (10, 19045, UxThemeApi::SetPreferredAppMode),
            (10, 22000, UxThemeApi::SetPreferredAppMode),
            (10, 26300, UxThemeApi::SetPreferredAppMode),
            (11, 0, UxThemeApi::SetPreferredAppMode),
        ] {
            assert_eq!(
                uxtheme_api_for_version(major, build),
                expected,
                "major={major} build={build}"
            );
        }
    }

    #[test]
    fn menu_theme_maps_dark_flag_to_force_modes() {
        assert_eq!(preferred_app_mode(true), 2);
        assert_eq!(preferred_app_mode(false), 3);
    }

    #[test]
    fn uxtheme_resolves_dark_menu_entry_points_for_host_windows_tier() {
        let (major, _minor, build) =
            windows_version().expect("RtlGetNtVersionNumbers resolves on Windows");
        let tier = uxtheme_api_for_version(major, build);
        match tier {
            UxThemeApi::Unsupported => {
                assert!(UxTheme::global().is_none());
            }
            UxThemeApi::AllowDarkModeForApp | UxThemeApi::SetPreferredAppMode => {
                let uxtheme =
                    UxTheme::global().expect("uxtheme.dll resolves on Windows 10 1809+ and 11");
                match tier {
                    UxThemeApi::AllowDarkModeForApp => assert!(
                        matches!(uxtheme.app_mode, Some(UxThemeAppMode::AllowDark(_))),
                        "expected ordinal 135 to resolve as AllowDarkModeForApp on {major}.{build}"
                    ),
                    UxThemeApi::SetPreferredAppMode => assert!(
                        matches!(uxtheme.app_mode, Some(UxThemeAppMode::SetPreferred(_))),
                        "expected ordinal 135 to resolve as SetPreferredAppMode on {major}.{build}"
                    ),
                    UxThemeApi::Unsupported => unreachable!(),
                }
                assert!(
                    uxtheme.refresh_immersive_color_policy_state.is_some(),
                    "expected ordinal 104 (RefreshImmersiveColorPolicyState)"
                );
                assert!(
                    uxtheme.allow_dark_mode_for_window.is_some(),
                    "expected ordinal 133 (AllowDarkModeForWindow)"
                );
                assert!(
                    uxtheme.flush_menu_themes.is_some(),
                    "expected ordinal 136 (FlushMenuThemes)"
                );
                apply_menu_theme(std::ptr::null_mut(), true);
                apply_menu_theme(std::ptr::null_mut(), false);
            }
        }
    }

    #[test]
    fn uxtheme_load_for_version_handles_1809_and_pre_1809_boundaries() {
        assert!(
            UxTheme::load_for_version(10, 17762).is_none(),
            "builds before Windows 10 1809 must skip undocumented ordinal lookups"
        );
        let (major, _minor, build) =
            windows_version().expect("RtlGetNtVersionNumbers resolves on Windows");
        if uxtheme_api_for_version(major, build) != UxThemeApi::Unsupported {
            let uxtheme = UxTheme::load_for_version(10, 17763)
                .expect("uxtheme.dll resolves ordinal 135 under Windows 10 1809 tier");
            assert!(
                matches!(uxtheme.app_mode, Some(UxThemeAppMode::AllowDark(_))),
                "build 17763 must map ordinal 135 to AllowDarkModeForApp"
            );
            assert!(uxtheme.refresh_immersive_color_policy_state.is_some());
            assert!(uxtheme.allow_dark_mode_for_window.is_some());
            assert!(uxtheme.flush_menu_themes.is_some());
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum PopupEvent {
        ApplyTheme { hwnd: usize, dark: bool },
        TrackPopup { hwnd: usize },
    }

    struct FakePopupMenuHost {
        system_dark: bool,
        system_queries: Cell<usize>,
        command: Option<usize>,
        events: Vec<PopupEvent>,
    }

    impl PopupMenuHost for FakePopupMenuHost {
        fn apps_use_dark_theme(&self) -> bool {
            self.system_queries.set(self.system_queries.get() + 1);
            self.system_dark
        }

        fn apply_theme(&mut self, hwnd: HWND, dark: bool) {
            self.events.push(PopupEvent::ApplyTheme {
                hwnd: hwnd as usize,
                dark,
            });
        }

        fn track_popup_command(&mut self, hwnd: HWND) -> Option<usize> {
            self.events.push(PopupEvent::TrackPopup {
                hwnd: hwnd as usize,
            });
            self.command
        }
    }

    #[test]
    fn show_menu_applies_resolved_theme_to_window_before_tracking_popup() {
        let hwnd: HWND = std::ptr::without_provenance_mut(0x1234);
        let expected_hwnd = hwnd as usize;

        for (preference, system_dark, expected_dark, expected_queries) in [
            (Appearance::Light, true, false, 0),
            (Appearance::Dark, false, true, 0),
            (Appearance::System, true, true, 1),
            (Appearance::System, false, false, 1),
        ] {
            set_appearance(preference);
            let mut host = FakePopupMenuHost {
                system_dark,
                system_queries: Cell::new(0),
                command: Some(ID_SHOW),
                events: Vec::new(),
            };

            let cmd = show_menu_with(hwnd, &mut host);

            assert_eq!(cmd, Some(ID_SHOW));
            assert_eq!(
                host.events,
                vec![
                    PopupEvent::ApplyTheme {
                        hwnd: expected_hwnd,
                        dark: expected_dark,
                    },
                    PopupEvent::TrackPopup {
                        hwnd: expected_hwnd,
                    },
                ],
                "preference={preference:?} system_dark={system_dark}"
            );
            assert_eq!(
                host.system_queries.get(),
                expected_queries,
                "preference={preference:?}"
            );
        }

        set_appearance(Appearance::System);
    }
}
