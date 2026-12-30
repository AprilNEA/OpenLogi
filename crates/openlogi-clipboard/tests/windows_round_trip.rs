//! The Windows backend against a real clipboard: the one of the logon
//! session's non-interactive window station, so the signed-in user's clipboard
//! (`WinSta0`'s) is never touched. Entering refuses `WinSta0` outright, and
//! the station's clipboard is emptied before and after the test.
//!
//! Ignored by default because it changes the process window station, which
//! some sessions refuse. Run it with
//! `cargo test -p openlogi-clipboard --test windows_round_trip -- --ignored`.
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
    io, iter, panic, ptr,
    sync::{Mutex, PoisonError},
    thread,
};

use openlogi_clipboard::{ClipboardText, change_count, read_text, write_text};
use windows_sys::Win32::Foundation::GENERIC_ALL;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::StationsAndDesktops::{
    CreateDesktopW, CreateWindowStationW, GetProcessWindowStation, GetUserObjectInformationW,
    HWINSTA, SetProcessWindowStation, SetThreadDesktop, UOI_NAME,
};

/// The interactive window station, whose clipboard is the user's.
const INTERACTIVE_STATION: &str = "WinSta0";

/// Held by the test that has moved the process to the other window station.
static STATION: Mutex<()> = Mutex::new(());

/// The process's window station while a non-interactive one replaces it.
struct PrivateStation {
    previous: HWINSTA,
}

impl PrivateStation {
    /// Moves the process to the logon session's non-interactive window station
    /// and the calling thread to a desktop in it, then empties that station's
    /// clipboard. The thread must not have created windows or hooks.
    fn enter() -> io::Result<Self> {
        let desktop_name = wide(&format!("OpenLogiClipboardTest{}", std::process::id()));
        // SAFETY: plain query of this process's window station.
        let previous = unsafe { GetProcessWindowStation() };
        // SAFETY: a null name asks for the logon session's own station, which a
        // standard user may create (a named one needs more rights); a null
        // security descriptor means the default one.
        let station = unsafe { CreateWindowStationW(ptr::null(), 0, GENERIC_ALL, ptr::null()) };
        if station.is_null() {
            return Err(failed("CreateWindowStationW"));
        }
        if station_name(station)?.eq_ignore_ascii_case(INTERACTIVE_STATION) {
            return Err(io::Error::other("refusing the interactive window station"));
        }
        // SAFETY: `station` is the live handle created above.
        if unsafe { SetProcessWindowStation(station) } == 0 {
            return Err(failed("SetProcessWindowStation"));
        }
        let restore = Self { previous };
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
        // SAFETY: `previous` is the process's original, still-open station.
        // The other station and the desktop close with the process.
        unsafe { SetProcessWindowStation(self.previous) };
    }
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

/// Runs `test` against the other station's empty clipboard.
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

/// Adds `dword` to the clipboard in the format named `name`, as the program
/// that placed the text would.
fn mark(name: &str, dword: u32) -> io::Result<()> {
    let name = wide(name);
    // SAFETY: `name` is NUL-terminated UTF-16 that outlives the call.
    let format = unsafe { RegisterClipboardFormatW(name.as_ptr()) };
    if format == 0 {
        return Err(failed("RegisterClipboardFormatW"));
    }
    // SAFETY: allocates from plain values.
    let memory = unsafe { GlobalAlloc(GMEM_MOVEABLE, size_of::<u32>()) };
    if memory.is_null() {
        return Err(failed("GlobalAlloc"));
    }
    // SAFETY: `memory` is the live object allocated above.
    let data = unsafe { GlobalLock(memory) }.cast::<u32>();
    if data.is_null() {
        return Err(failed("GlobalLock"));
    }
    // SAFETY: `data` points at the object's four bytes, aligned and locked.
    unsafe { data.write(dword) };
    // SAFETY: balances the GlobalLock above.
    unsafe { GlobalUnlock(memory) };
    // SAFETY: a null owner is valid for an immediate open.
    if unsafe { OpenClipboard(ptr::null_mut()) } == 0 {
        return Err(failed("OpenClipboard"));
    }
    // SAFETY: this thread holds the clipboard open; on success it owns the
    // unlocked `memory`, and a failed test leaks it with the process.
    let placed = !unsafe { SetClipboardData(format, memory) }.is_null();
    let error = (!placed).then(|| failed("SetClipboardData"));
    // SAFETY: closes the clipboard this thread opened above.
    unsafe { CloseClipboard() };
    error.map_or(Ok(()), Err)
}

#[test]
#[ignore = "changes the process window station; run explicitly"]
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
#[ignore = "changes the process window station; run explicitly"]
fn text_its_program_keeps_private_is_not_read() {
    on_a_separate_clipboard(|| {
        for (format, dword) in [
            ("ExcludeClipboardContentFromMonitorProcessing", 1),
            ("Clipboard Viewer Ignore", 1),
            ("CanUploadToCloudClipboard", 0),
        ] {
            write_text("hunter2").expect("write text");
            mark(format, dword).expect("mark the text");
            assert_eq!(
                read_text(64).expect("read marked text"),
                ClipboardText::Private,
                "{format} = {dword}"
            );
        }
        // Replacing the text drops the marks, and neither of these is one.
        for (format, dword) in [
            ("CanUploadToCloudClipboard", 1),
            ("CanIncludeInClipboardHistory", 0),
        ] {
            write_text("copied").expect("write text");
            mark(format, dword).expect("mark the text");
            assert_eq!(
                read_text(64).expect("read text"),
                ClipboardText::Text("copied".to_owned()),
                "{format} = {dword}"
            );
        }
    })
    .expect("enter a non-interactive window station");
}

#[test]
#[ignore = "changes the process window station; run explicitly"]
fn the_change_count_moves_with_writes_and_not_with_reads() {
    on_a_separate_clipboard(|| {
        write_text("first").expect("write text");
        let written = change_count();
        read_text(64).expect("read text");
        assert_eq!(change_count(), written);
        write_text("first").expect("write the same text");
        assert_ne!(change_count(), written);
    })
    .expect("enter a non-interactive window station");
}
