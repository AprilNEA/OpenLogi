//! Windows clipboard text through `CF_UNICODETEXT`, and copied files through
//! `CF_HDROP`.
//!
//! Windows synthesizes `CF_TEXT` and `CF_OEMTEXT` from the Unicode text for
//! readers that want them.
//!
//! A program marks contents it does not want clipboard tools to keep or pass on
//! by placing [further formats][formats] beside them.
//!
//! [formats]: https://learn.microsoft.com/en-us/windows/win32/dataxchg/clipboard-formats#cloud-clipboard-and-clipboard-history-formats
#![expect(
    unsafe_code,
    reason = "the Win32 clipboard is only reachable through FFI"
)]

use std::ffi::OsString;
use std::io;
use std::marker::PhantomData;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::PathBuf;
use std::ptr;
use std::thread;
use std::time::Duration;

use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL, HWND};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows_sys::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT};
use windows_sys::Win32::UI::Shell::DragQueryFileW;
use windows_sys::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, HWND_MESSAGE};
use windows_sys::core::{PCWSTR, w};

use crate::{ClipboardError, ClipboardFiles, ClipboardText};

pub(crate) const AVAILABLE: bool = true;

/// How often opening a clipboard that another program holds is tried, and
/// the pause between tries: holders let go within milliseconds.
const OPEN_ATTEMPTS: u32 = 10;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);

/// Formats whose mere presence keeps the contents private: the one Windows defines,
/// and the older convention among clipboard tools that some password managers
/// follow instead.
const PRIVATE_MARKERS: [PCWSTR; 2] = [
    w!("ExcludeClipboardContentFromMonitorProcessing"),
    w!("Clipboard Viewer Ignore"),
];
/// The format that says, as a `DWORD`, whether the contents may go to the user's
/// other devices.
const MAY_UPLOAD: PCWSTR = w!("CanUploadToCloudClipboard");

pub(crate) fn read_text(max_bytes: usize) -> Result<ClipboardText, ClipboardError> {
    let format = u32::from(CF_UNICODETEXT);
    if !is_available(format) {
        return Ok(ClipboardText::Absent);
    }
    let open = OpenClipboardGuard::open(ptr::null_mut())?;
    if is_private(&open)? {
        return Ok(ClipboardText::Private);
    }
    // Absent when it was emptied between the availability check and the open.
    Ok(
        clipboard_data(&open, format)?.map_or(ClipboardText::Absent, |text| {
            decode_units(text.units(), max_bytes)
        }),
    )
}

pub(crate) fn read_files() -> Result<ClipboardFiles, ClipboardError> {
    let format = u32::from(CF_HDROP);
    if !is_available(format) {
        return Ok(ClipboardFiles::Absent);
    }
    let open = OpenClipboardGuard::open(ptr::null_mut())?;
    if is_private(&open)? {
        return Ok(ClipboardFiles::Private);
    }
    let paths = dropped_paths(&open);
    Ok(if paths.is_empty() {
        ClipboardFiles::Absent
    } else {
        ClipboardFiles::Files(paths)
    })
}

pub(crate) fn change_count() -> u32 {
    // SAFETY: a plain query with no preconditions.
    unsafe { GetClipboardSequenceNumber() }
}

pub(crate) fn replace_text(
    text: &str,
    unchanged_since: u32,
    still_wanted: &dyn Fn() -> bool,
) -> Result<Option<u32>, ClipboardError> {
    replace(
        u32::from(CF_UNICODETEXT),
        &encode_units(text),
        unchanged_since,
        still_wanted,
    )
}

pub(crate) fn replace_files(
    paths: &[PathBuf],
    unchanged_since: u32,
    still_wanted: &dyn Fn() -> bool,
) -> Result<Option<u32>, ClipboardError> {
    replace(
        u32::from(CF_HDROP),
        &encode_drop_files(paths),
        unchanged_since,
        still_wanted,
    )
}

/// Puts `units` on the clipboard as its only data, in `format`.
fn replace(
    format: u32,
    units: &[u16],
    unchanged_since: u32,
    still_wanted: &dyn Fn() -> bool,
) -> Result<Option<u32>, ClipboardError> {
    // Filled before the clipboard is taken, so it is held open only for the
    // swap itself.
    let memory = GlobalMemory::alloc(size_of_val(units))?;
    Locked::new(memory.0)?.units_mut()[..units.len()].copy_from_slice(units);

    let owner = OwnerWindow::create()?;
    let open = OpenClipboardGuard::open(owner.0)?;
    // Only now: opening waits for a program that is just placing a copy.
    if change_count() != unchanged_since {
        return Ok(None);
    }
    let held = clipboard_data(&open, format)?.is_some_and(|held| held.units().starts_with(units));
    if !held {
        if !still_wanted() {
            return Ok(None);
        }
        // SAFETY: this thread holds the clipboard open.
        if unsafe { EmptyClipboard() } == 0 {
            return Err(os_error("empty"));
        }
        // SAFETY: this thread holds the clipboard open and just emptied it, and
        // `memory` is an unlocked moveable object; on success the system owns
        // it.
        if unsafe { SetClipboardData(format, memory.0) }.is_null() {
            return Err(os_error("write"));
        }
        memory.hand_over();
    }
    // Only counts observed under the lock belong to this replacement. A copy
    // after CloseClipboard must never authorize the next remote replacement.
    let after = change_count();
    drop(open);
    drop(owner);
    Ok(Some(after))
}

/// The text of a `CF_UNICODETEXT` buffer: UTF-16 up to the first NUL, which a
/// buffer can lack or follow with slack.
fn decode_units(units: &[u16], max_bytes: usize) -> ClipboardText {
    let len = units
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(units.len());
    // Every UTF-16 unit takes at least one byte of UTF-8, so this bounds the
    // copy before any is made.
    if len > max_bytes {
        return ClipboardText::TooLarge;
    }
    let text = String::from_utf16_lossy(&units[..len]);
    if text.is_empty() {
        ClipboardText::Absent
    } else if text.len() > max_bytes {
        ClipboardText::TooLarge
    } else {
        ClipboardText::Text(text)
    }
}

fn encode_units(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A `DROPFILES` structure and the paths after it: each ends with a NUL, and the
/// list ends with one more.
fn encode_drop_files(paths: &[PathBuf]) -> Vec<u16> {
    /// As the structure's little-endian fields: the offset of the paths in bytes,
    /// an unused drop point and its flag, and that the paths are UTF-16.
    const HEADER: [u16; 10] = [20, 0, 0, 0, 0, 0, 0, 0, 1, 0];
    let mut units = HEADER.to_vec();
    for path in paths {
        units.extend(path.as_os_str().encode_wide());
        units.push(0);
    }
    units.push(0);
    units
}

/// The paths in the `CF_HDROP` of the clipboard `_open` holds open. None when
/// that was emptied before it was opened.
fn dropped_paths(_open: &OpenClipboardGuard) -> Vec<PathBuf> {
    /// Asks for the number of paths.
    const COUNT: u32 = u32::MAX;
    // SAFETY: this thread holds the clipboard open; the handle stays the
    // clipboard's and is not used past this function.
    let list = unsafe { GetClipboardData(u32::from(CF_HDROP)) };
    if list.is_null() {
        return Vec::new();
    }
    // SAFETY: `list` is a live `HDROP`; a null buffer asks for a number only.
    let count = unsafe { DragQueryFileW(list, COUNT, ptr::null_mut(), 0) };
    (0..count)
        .map(|index| {
            // SAFETY: as above; `index` is below the count.
            let len = unsafe { DragQueryFileW(list, index, ptr::null_mut(), 0) };
            // The length leaves out the NUL, the size of the buffer includes it.
            let mut path = vec![0_u16; len as usize + 1];
            // SAFETY: as above; `path` has room for `len + 1` units.
            unsafe { DragQueryFileW(list, index, path.as_mut_ptr(), len + 1) };
            path.pop();
            PathBuf::from(OsString::from_wide(&path))
        })
        .collect()
}

/// The data in `format`, which must be plain memory, of the clipboard `_open`
/// holds open.
fn clipboard_data(
    _open: &OpenClipboardGuard,
    format: u32,
) -> Result<Option<Locked<'_>>, ClipboardError> {
    // SAFETY: this thread holds the clipboard open; the handle stays the
    // clipboard's, and the lock on it cannot outlive `_open`.
    let handle = unsafe { GetClipboardData(format) };
    if handle.is_null() {
        return Ok(None);
    }
    Locked::new(handle).map(Some)
}

/// Whether the program that placed the contents asked to keep them off other
/// devices.
fn is_private(open: &OpenClipboardGuard) -> Result<bool, ClipboardError> {
    for marker in PRIVATE_MARKERS {
        if is_available(registered_format(marker)?) {
            return Ok(true);
        }
    }
    let may_upload = registered_format(MAY_UPLOAD)?;
    if !is_available(may_upload) {
        return Ok(false);
    }
    Ok(clipboard_data(open, may_upload)?.is_none_or(|answer| forbids_upload(answer.units())))
}

fn is_available(format: u32) -> bool {
    // SAFETY: takes a format id by value and needs no open clipboard.
    unsafe { IsClipboardFormatAvailable(format) != 0 }
}

/// The id of the format named `name`, a literal from [`w!`].
fn registered_format(name: PCWSTR) -> Result<u32, ClipboardError> {
    // SAFETY: `w!` literals are NUL-terminated and live for the whole program.
    match unsafe { RegisterClipboardFormatW(name) } {
        0 => Err(os_error("format registration")),
        format => Ok(format),
    }
}

/// Whether [`MAY_UPLOAD`]'s data, a little-endian `DWORD`, forbids sending
/// the contents to another device. Data too short to be one is not a permission.
fn forbids_upload(units: &[u16]) -> bool {
    matches!(units, [] | [_] | [0, 0, ..])
}

fn os_error(operation: &'static str) -> ClipboardError {
    ClipboardError::Os {
        operation,
        source: io::Error::last_os_error(),
    }
}

/// The clipboard, held open by this thread until dropped. `!Send`: only the
/// thread that opened it may close it.
struct OpenClipboardGuard(PhantomData<*const ()>);

impl OpenClipboardGuard {
    /// Opens the clipboard for `window`, which owns what is placed on it. Null
    /// is enough to read.
    fn open(window: HWND) -> Result<Self, ClipboardError> {
        for attempt in 1..=OPEN_ATTEMPTS {
            // SAFETY: `window` is null or a live window of this thread.
            if unsafe { OpenClipboard(window) } != 0 {
                return Ok(Self(PhantomData));
            }
            if attempt < OPEN_ATTEMPTS {
                thread::sleep(OPEN_RETRY_DELAY);
            }
        }
        Err(ClipboardError::Busy)
    }
}

impl Drop for OpenClipboardGuard {
    fn drop(&mut self) {
        // SAFETY: the guard exists only while this thread holds the clipboard
        // open.
        unsafe { CloseClipboard() };
    }
}

/// An invisible window of this thread to own what is placed on the clipboard.
/// Without an owner, Windows [refuses data][empty] once the clipboard was
/// emptied. Data already placed outlives the window.
///
/// [empty]: https://learn.microsoft.com/en-us/windows/win32/api/winuser/nf-winuser-emptyclipboard#remarks
struct OwnerWindow(HWND);

impl OwnerWindow {
    fn create() -> Result<Self, ClipboardError> {
        // SAFETY: the class name is a predefined one from `w!`, and a
        // message-only window may leave every other pointer null.
        let window = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null(),
            )
        };
        if window.is_null() {
            return Err(os_error("window creation"));
        }
        Ok(Self(window))
    }
}

impl Drop for OwnerWindow {
    fn drop(&mut self) {
        // SAFETY: this thread created the window and nothing else destroys it.
        unsafe { DestroyWindow(self.0) };
    }
}

struct Locked<'owner> {
    handle: HGLOBAL,
    data: *mut u16,
    units: usize,
    owner: PhantomData<&'owner ()>,
}

impl Locked<'_> {
    fn new(handle: HGLOBAL) -> Result<Self, ClipboardError> {
        // SAFETY: `handle` is a live global memory object, from
        // GetClipboardData under an open clipboard or from GlobalAlloc.
        let data = unsafe { GlobalLock(handle) }.cast::<u16>();
        if data.is_null() {
            return Err(os_error("lock"));
        }
        // SAFETY: as above; a locked object's size does not change.
        let units = unsafe { GlobalSize(handle) } / size_of::<u16>();
        Ok(Self {
            handle,
            data,
            units,
            owner: PhantomData,
        })
    }

    fn units(&self) -> &[u16] {
        // SAFETY: GlobalLock returned the start of the object's GlobalSize
        // bytes, which are initialized, stay valid and in place while it is
        // locked, and are 8-byte aligned.
        unsafe { std::slice::from_raw_parts(self.data, self.units) }
    }

    fn units_mut(&mut self) -> &mut [u16] {
        // SAFETY: as in `units`; `&mut self` makes this the only view.
        unsafe { std::slice::from_raw_parts_mut(self.data, self.units) }
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: balances the GlobalLock in `new` on the same live object.
        unsafe { GlobalUnlock(self.handle) };
    }
}

/// A moveable global memory object this process still owns; freed on drop.
struct GlobalMemory(HGLOBAL);

impl GlobalMemory {
    fn alloc(bytes: usize) -> Result<Self, ClipboardError> {
        // SAFETY: allocates from plain values.
        let handle = unsafe { GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes) };
        if handle.is_null() {
            Err(os_error("allocation"))
        } else {
            Ok(Self(handle))
        }
    }

    /// The clipboard took the object and frees it from now on.
    fn hand_over(self) {
        std::mem::forget(self);
    }
}

impl Drop for GlobalMemory {
    fn drop(&mut self) {
        // SAFETY: the object is live, unlocked, and still this process's to
        // free.
        unsafe { GlobalFree(self.0) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    #[test]
    fn text_ends_at_the_first_nul_and_ignores_slack() {
        let mut buffer = units("copied");
        buffer.extend([0, u16::from(b'x'), 0]);
        assert_eq!(
            decode_units(&buffer, 64),
            ClipboardText::Text("copied".to_owned())
        );
        assert_eq!(
            decode_units(&units("no terminator"), 64),
            ClipboardText::Text("no terminator".to_owned())
        );
    }

    #[test]
    fn empty_text_is_absent() {
        assert_eq!(decode_units(&[], 64), ClipboardText::Absent);
        assert_eq!(decode_units(&[0, 0], 64), ClipboardText::Absent);
    }

    #[test]
    fn the_byte_limit_counts_utf8() {
        assert_eq!(
            decode_units(&units("abc"), 3),
            ClipboardText::Text("abc".to_owned())
        );
        assert_eq!(decode_units(&units("abcd"), 3), ClipboardText::TooLarge);
        // Two UTF-16 units, four UTF-8 bytes.
        assert_eq!(
            decode_units(&units("\u{e9}\u{e9}"), 3),
            ClipboardText::TooLarge
        );
    }

    #[test]
    fn only_a_nonzero_dword_lets_the_text_leave() {
        assert!(forbids_upload(&[0, 0]));
        assert!(!forbids_upload(&[1, 0]));
        // The high half counts too, and a global object can have slack.
        assert!(!forbids_upload(&[0, 1]));
        assert!(forbids_upload(&[0, 0, 7, 7]));
        assert!(forbids_upload(&[1]));
        assert!(forbids_upload(&[]));
    }

    #[test]
    fn an_unpaired_surrogate_reads_as_a_replacement_character() {
        assert_eq!(
            decode_units(&[u16::from(b'a'), 0xd800, u16::from(b'b')], 64),
            ClipboardText::Text("a\u{fffd}b".to_owned())
        );
    }

    #[test]
    fn a_drop_list_is_laid_out_as_windows_defines_it() {
        let paths = ["a", "bc"].map(PathBuf::from);
        let [a, b, c] = b"abc".map(u16::from);
        assert_eq!(
            encode_drop_files(&paths),
            [
                20, 0, 0, 0, 0, 0, 0, 0, 1, 0, // DROPFILES
                a, 0, b, c, 0, 0
            ]
        );
        assert_eq!(size_of::<windows_sys::Win32::UI::Shell::DROPFILES>(), 20);
    }

    #[test]
    fn written_text_is_nul_terminated_and_reads_back() {
        let text = "Flow \u{2713} \u{1f5b1}";
        let buffer = encode_units(text);
        assert_eq!(buffer.last(), Some(&0));
        assert_eq!(
            decode_units(&buffer, 64),
            ClipboardText::Text(text.to_owned())
        );
    }
}
