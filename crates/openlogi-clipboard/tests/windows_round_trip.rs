//! The Windows backend against a real clipboard: the one of a non-interactive
//! window station, so the signed-in user's clipboard (`WinSta0`'s) is never
//! touched. A process that is on such a station already, as a service is, stays
//! there. Entering refuses `WinSta0` outright, and the station's clipboard is
//! emptied before and after each test.
#![cfg(target_os = "windows")]
#![expect(
    clippy::tests_outside_test_module,
    reason = "Cargo integration tests are test-only crates"
)]
#![expect(
    unsafe_code,
    reason = "window stations and desktops are only reachable through FFI"
)]

use std::{
    cell::RefCell,
    io, iter, panic,
    path::PathBuf,
    ptr,
    sync::{Mutex, PoisonError},
    thread,
    time::Duration,
};

use openlogi_clipboard::{
    ClipboardError, ClipboardFiles, ClipboardText, change_count, read_files, read_text,
    replace_files, replace_text,
};
use windows_sys::Win32::Foundation::{GENERIC_ALL, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::CF_UNICODETEXT;
use windows_sys::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, GetProcessWindowStation, GetThreadDesktop,
    GetUserObjectInformationW, HDESK, HWINSTA, SetProcessWindowStation, SetThreadDesktop, UOI_NAME,
};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, HCBT_DESTROYWND, SetWindowsHookExW, UnhookWindowsHookEx, WH_CBT,
};

/// The interactive window station, whose clipboard is the user's.
const INTERACTIVE_STATION: &str = "WinSta0";

/// Held by the test that has moved the process to the other window station.
static STATION: Mutex<()> = Mutex::new(());

/// A non-interactive window station the process is on.
struct PrivateStation {
    /// The user's station to go back to, when the process came from there.
    previous: Option<HWINSTA>,
}

impl PrivateStation {
    /// Moves the process from the user's window station to the logon session's
    /// non-interactive one and the calling thread to a desktop in it, then
    /// empties the station's clipboard. The thread must not have created windows
    /// or hooks.
    fn enter() -> io::Result<Self> {
        let desktop_name = wide(&format!("OpenLogiClipboardTest{}", std::process::id()));
        // SAFETY: plain query of this process's window station.
        let previous = unsafe { GetProcessWindowStation() };
        if !is_interactive(previous)? {
            empty_clipboard()?;
            return Ok(Self { previous: None });
        }
        // SAFETY: a null name asks for the logon session's own station, which a
        // standard user may create (a named one needs more rights); a null
        // security descriptor means the default one.
        let station = unsafe { CreateWindowStationW(ptr::null(), 0, GENERIC_ALL, ptr::null()) };
        if station.is_null() {
            return Err(failed("CreateWindowStationW"));
        }
        if is_interactive(station)? {
            return Err(io::Error::other("refusing the interactive window station"));
        }
        // SAFETY: `station` is the live handle created above.
        if unsafe { SetProcessWindowStation(station) } == 0 {
            return Err(failed("SetProcessWindowStation"));
        }
        let restore = Self {
            previous: Some(previous),
        };
        // SAFETY: `desktop_name` is NUL-terminated UTF-16 that outlives the
        // call; no device, no mode, default security.
        let desktop = unsafe {
            CreateDesktopW(
                desktop_name.as_ptr(),
                ptr::null(),
                ptr::null(),
                0,
                GENERIC_ALL,
                ptr::null(),
            )
        };
        if desktop.is_null() {
            return Err(failed("CreateDesktopW"));
        }
        // SAFETY: `desktop` is live and belongs to the process window station;
        // the caller's thread owns no windows or hooks.
        if unsafe { SetThreadDesktop(desktop) } == 0 {
            return Err(failed("SetThreadDesktop"));
        }
        empty_clipboard()?;
        Ok(restore)
    }
}

impl Drop for PrivateStation {
    fn drop(&mut self) {
        let _ = empty_clipboard();
        if let Some(previous) = self.previous {
            // SAFETY: `previous` is the process's original, still-open station.
            // The other station and the desktop close with the process.
            unsafe { SetProcessWindowStation(previous) };
        }
    }
}

/// The desktop a thread is on. A new thread starts on the process's first one,
/// and its windows would then belong to the user's window station.
struct ThreadDesktop(HDESK);

// SAFETY: a desktop handle is valid on every thread of the process.
unsafe impl Send for ThreadDesktop {}

impl ThreadDesktop {
    fn current() -> Self {
        // SAFETY: takes nothing.
        let thread = unsafe { GetCurrentThreadId() };
        // SAFETY: `thread` is this thread.
        Self(unsafe { GetThreadDesktop(thread) })
    }

    /// Puts the calling thread on it. The thread must have no windows or hooks.
    fn join(self) -> io::Result<()> {
        // SAFETY: the desktop is live for as long as the thread it came from.
        if unsafe { SetThreadDesktop(self.0) } == 0 {
            return Err(failed("SetThreadDesktop"));
        }
        Ok(())
    }
}

fn is_interactive(station: HWINSTA) -> io::Result<bool> {
    Ok(station_name(station)?.eq_ignore_ascii_case(INTERACTIVE_STATION))
}

fn station_name(station: HWINSTA) -> io::Result<String> {
    const NAME_UNITS: usize = 256;
    const NAME_BYTES: u32 = 512;
    let mut name = [0_u16; NAME_UNITS];
    let mut needed = 0_u32;
    // SAFETY: `name` is NAME_BYTES of writable memory that outlives the call,
    // and `needed` is a writable u32.
    let read = unsafe {
        GetUserObjectInformationW(
            station,
            UOI_NAME,
            name.as_mut_ptr().cast(),
            NAME_BYTES,
            &raw mut needed,
        )
    };
    if read == 0 {
        return Err(failed("GetUserObjectInformationW"));
    }
    let len = name
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(NAME_UNITS);
    Ok(String::from_utf16_lossy(&name[..len]))
}

fn empty_clipboard() -> io::Result<()> {
    // SAFETY: a null owner is valid for an immediate open; nothing else is
    // passed.
    if unsafe { OpenClipboard(ptr::null_mut()) } == 0 {
        return Err(failed("OpenClipboard"));
    }
    // SAFETY: this thread holds the clipboard open.
    let emptied = unsafe { EmptyClipboard() } != 0;
    let error = (!emptied).then(|| failed("EmptyClipboard"));
    // SAFETY: closes the clipboard this thread opened above.
    unsafe { CloseClipboard() };
    error.map_or(Ok(()), Err)
}

fn failed(step: &str) -> io::Error {
    let error = io::Error::last_os_error();
    io::Error::new(error.kind(), format!("{step}: {error}"))
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(iter::once(0)).collect()
}

fn on_a_separate_clipboard(test: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let _turn = STATION.lock().unwrap_or_else(PoisonError::into_inner);
    // A fresh thread has no windows or hooks, as SetThreadDesktop requires.
    thread::spawn(|| {
        let _station = PrivateStation::enter()?;
        test();
        Ok(())
    })
    .join()
    .unwrap_or_else(|panic| panic::resume_unwind(panic))
}

fn write_text(text: &str) -> Result<(), ClipboardError> {
    replace_text(text, change_count(), &|| true).map(|_| ())
}

/// Another program that holds the clipboard open until dropped.
struct OtherProgram;

impl OtherProgram {
    fn open() -> io::Result<Self> {
        // SAFETY: a null window is valid for an immediate open.
        if unsafe { OpenClipboard(ptr::null_mut()) } == 0 {
            return Err(failed("OpenClipboard"));
        }
        Ok(Self)
    }
}

impl Drop for OtherProgram {
    fn drop(&mut self) {
        // SAFETY: closes the clipboard this thread opened in `open`.
        unsafe { CloseClipboard() };
    }
}

/// Adds `data` in `format` to the clipboard `_open` holds open.
fn place(_open: &OtherProgram, format: u32, data: &[u16]) -> io::Result<()> {
    // SAFETY: allocates from plain values.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of_val(data)) };
    if memory.is_null() {
        return Err(failed("GlobalAlloc"));
    }
    // SAFETY: `memory` is the live object allocated above.
    let target = unsafe { GlobalLock(memory) }.cast::<u16>();
    if target.is_null() {
        return Err(failed("GlobalLock"));
    }
    // SAFETY: `target` points at as many bytes as `data` has, aligned,
    // locked, and apart from it.
    unsafe { ptr::copy_nonoverlapping(data.as_ptr(), target, data.len()) };
    // SAFETY: balances the GlobalLock above.
    unsafe { GlobalUnlock(memory) };
    // SAFETY: `_open` holds the clipboard open; on success it owns the
    // unlocked `memory`, and a failed test leaks it with the process.
    if unsafe { SetClipboardData(format, memory) }.is_null() {
        return Err(failed("SetClipboardData"));
    }
    Ok(())
}

/// Adds the `DWORD` `value` to the clipboard in the format named `name`, as the
/// program that placed the text would.
fn mark(name: &str, value: u16) -> io::Result<()> {
    let name = wide(name);
    // SAFETY: `name` is NUL-terminated UTF-16 that outlives the call.
    let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    if format == 0 {
        return Err(failed("RegisterClipboardFormatW"));
    }
    place(&OtherProgram::open()?, format, &[value, 0])
}

#[test]
fn text_round_trips_through_a_private_clipboard() {
    on_a_separate_clipboard(|| {
        assert_eq!(read_text(64).expect("read empty"), ClipboardText::Absent);

        let text = "Flow \u{2713} clipboard \u{1f5b1}";
        write_text(text).expect("write text");
        assert_eq!(
            read_text(64).expect("read text"),
            ClipboardText::Text(text.to_owned())
        );
        assert_eq!(
            read_text(4).expect("read capped text"),
            ClipboardText::TooLarge
        );

        write_text("second").expect("replace text");
        assert_eq!(
            read_text(64).expect("read replaced text"),
            ClipboardText::Text("second".to_owned())
        );
    })
    .expect("enter a non-interactive window station");
}

#[test]
fn copied_files_replace_text_and_keep_their_order() {
    on_a_separate_clipboard(|| {
        write_text("older").expect("write text");
        assert_eq!(read_files().expect("read files"), ClipboardFiles::Absent);

        // Nothing opens them, and one is longer than the 260 units of `MAX_PATH`.
        let paths = [
            PathBuf::from("C:\\b \u{2713} \u{1f5b1}.txt"),
            PathBuf::from(format!("C:\\{}", "a".repeat(300))),
            PathBuf::from("C:\\folder"),
        ];
        let before = change_count();
        let after = replace_files(&paths, before, &|| true)
            .expect("replace with files")
            .expect("the replacement ran");
        assert_ne!(after, before);
        assert_eq!(
            read_files().expect("read files"),
            ClipboardFiles::Files(paths.to_vec())
        );
        assert_eq!(read_text(64).expect("read text"), ClipboardText::Absent);

        let late = replace_files(&paths[..1], before, &|| true).expect("compare");
        assert_eq!(late, None);
        mark("Clipboard Viewer Ignore", 1).expect("mark the files");
        assert_eq!(read_files().expect("read files"), ClipboardFiles::Private);
    })
    .expect("enter a non-interactive window station");
}

#[test]
fn text_its_program_keeps_private_is_not_read() {
    on_a_separate_clipboard(|| {
        for (format, dword) in [
            ("ExcludeClipboardContentFromMonitorProcessing", 1),
            ("Clipboard Viewer Ignore", 1),
            ("CanUploadToCloudClipboard", 0),
        ] {
            // Other text than before: the same text would keep the last mark.
            write_text(format).expect("write text");
            mark(format, dword).expect("mark the text");
            assert_eq!(
                read_text(64).expect("read marked text"),
                ClipboardText::Private,
                "{format} = {dword}"
            );
        }
        // Replacing the text drops the marks, and neither of these is one.
        write_text("unmarked").expect("write text");
        for (format, dword) in [
            ("CanUploadToCloudClipboard", 1),
            ("CanIncludeInClipboardHistory", 0),
        ] {
            write_text(format).expect("write text");
            mark(format, dword).expect("mark the text");
            assert_eq!(
                read_text(64).expect("read text"),
                ClipboardText::Text(format.to_owned()),
                "{format} = {dword}"
            );
        }
    })
    .expect("enter a non-interactive window station");
}

#[test]
fn a_later_copy_is_not_replaced() {
    on_a_separate_clipboard(|| {
        write_text("older").expect("write text");
        let before = change_count();
        read_text(64).expect("read text");
        assert_eq!(change_count(), before, "reading changes nothing");
        let after = replace_text("from a peer", before, &|| true)
            .expect("replace the text")
            .expect("the replacement ran");
        assert_ne!(after, before);

        let late = replace_text("late", before, &|| true).expect("compare");
        assert_eq!(late, None);
        let unwanted = replace_text("unwanted", change_count(), &|| false).expect("compare");
        assert_eq!(unwanted, None);
        assert_eq!(
            read_text(64).expect("read text"),
            ClipboardText::Text("from a peer".to_owned())
        );
    })
    .expect("enter a non-interactive window station");
}

#[test]
fn text_already_there_keeps_its_other_formats() {
    on_a_separate_clipboard(|| {
        write_text("same").expect("write text");
        // Reading reports the mark, so it shows whether the mark is still there.
        mark("Clipboard Viewer Ignore", 1).expect("add a format");
        write_text("same").expect("write the same text");
        assert_eq!(read_text(64).expect("read text"), ClipboardText::Private);
        write_text("same but longer").expect("write other text");
        assert_eq!(
            read_text(64).expect("read text"),
            ClipboardText::Text("same but longer".to_owned())
        );
    })
    .expect("enter a non-interactive window station");
}

/// Opening the clipboard waits for a program that has it open, and that program
/// can be placing what the user just copied.
#[test]
fn a_copy_that_finishes_while_the_replacement_waits_is_kept() {
    on_a_separate_clipboard(|| {
        write_text("older").expect("write text");
        let before = change_count();
        let other = OtherProgram::open().expect("open the clipboard");
        let desktop = ThreadDesktop::current();
        let replacing = thread::spawn(move || {
            desktop.join().expect("join the test's desktop");
            replace_text("from a peer", before, &|| true)
        });
        // Long enough to try, and shorter than the tries go on.
        thread::sleep(Duration::from_millis(40));
        assert!(!replacing.is_finished(), "it waits for the other program");
        place(&other, u32::from(CF_UNICODETEXT), &wide("the user's copy")).expect("place the copy");
        drop(other);

        let replaced = replacing.join().expect("the replacing thread");
        assert_eq!(replaced.expect("compare"), None);
        assert_eq!(
            read_text(64).expect("read text"),
            ClipboardText::Text("the user's copy".to_owned())
        );
    })
    .expect("enter a non-interactive window station");
}

thread_local! {
    static COPY_ON_DESTROY: RefCell<Option<io::Result<u32>>> = const { RefCell::new(None) };
}

/// Runs synchronously inside the replacement's DestroyWindow, after CloseClipboard.
///
/// # Safety
/// Windows must supply the arguments from a `WH_CBT` hook on this thread.
unsafe extern "system" fn copy_on_owner_destroy(
    code: i32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if code.cast_unsigned() == HCBT_DESTROYWND {
        let copied = (|| {
            let open = OtherProgram::open()?;
            place(
                &open,
                u32::from(CF_UNICODETEXT),
                &wide("copied after unlock"),
            )?;
            drop(open);
            Ok(change_count())
        })();
        COPY_ON_DESTROY.with(|result| *result.borrow_mut() = Some(copied));
    }
    // SAFETY: forwards the hook's unchanged arguments; the first parameter is ignored.
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

#[test]
fn the_receipt_does_not_include_a_copy_after_unlock() {
    on_a_separate_clipboard(|| {
        write_text("older").expect("write text");
        // SAFETY: plain query of the calling thread.
        let thread = unsafe { GetCurrentThreadId() };
        // SAFETY: the callback stays valid until the thread-local hook is removed.
        let hook = unsafe {
            SetWindowsHookExW(WH_CBT, Some(copy_on_owner_destroy), ptr::null_mut(), thread)
        };
        assert!(!hook.is_null(), "install the destruction hook");
        let receipt = replace_text("from the peer", change_count(), &|| true);
        // SAFETY: removes the live hook installed on this thread above.
        let removed = unsafe { UnhookWindowsHookEx(hook) };
        assert_ne!(removed, 0, "remove the destruction hook");

        let copied = COPY_ON_DESTROY
            .with(|result| result.borrow_mut().take())
            .expect("the owner window was destroyed")
            .expect("copy after unlock");
        let receipt = receipt.expect("replace text").expect("the replacement ran");
        assert_ne!(receipt, copied, "a user copy is outside the write receipt");
        assert_ne!(receipt, change_count(), "the receipt predates unlock");
        assert_eq!(
            replace_text("queued text", receipt, &|| true).expect("compare"),
            None
        );
        assert_eq!(
            read_text(64).expect("read the user's copy"),
            ClipboardText::Text("copied after unlock".to_owned())
        );
    })
    .expect("enter a non-interactive window station");
}
