#![expect(unsafe_code, reason = "Win32 HID report I/O requires FFI")]

use std::{
    io,
    ptr::{null, null_mut},
};

use async_hid::{DeviceId, DeviceInfo};
use thiserror::Error;
use tracing::debug;
use windows_sys::Win32::{
    Devices::HumanInterfaceDevice::{
        HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData,
        HidD_GetAttributes, HidD_GetInputReport, HidD_GetPreparsedData, HidD_SetFeature,
        HidD_SetOutputReport, HidP_GetCaps, PHIDP_PREPARSED_DATA,
    },
    Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
        WriteFile,
    },
};

#[derive(Clone, Debug)]
pub(crate) struct NativeHidWriter {
    path: Vec<u16>,
}

impl NativeHidWriter {
    pub(crate) fn new(info: &DeviceInfo) -> Option<Self> {
        nul_terminated_path(info).map(|path| Self { path })
    }

    pub(crate) fn write_report(&self, report: &[u8]) -> Result<(), NativeHidError> {
        let mut errors = Vec::new();
        for desired_access in [GENERIC_READ | GENERIC_WRITE, GENERIC_WRITE, 0] {
            let handle = match HidHandle::open(&self.path, desired_access) {
                Ok(handle) => handle,
                Err(e) => {
                    errors.push(format!("open({desired_access:#x}): {e}"));
                    continue;
                }
            };

            let caps = match handle.caps() {
                Ok(caps) => caps,
                Err(e) => {
                    errors.push(format!("caps({desired_access:#x}): {e}"));
                    continue;
                }
            };

            debug!(
                report_id = format_args!("{:#04x}", report.first().copied().unwrap_or_default()),
                report_len = report.len(),
                output_len = caps.OutputReportByteLength,
                feature_len = caps.FeatureReportByteLength,
                desired_access = format_args!("{desired_access:#x}"),
                "trying native Windows HID report write"
            );

            if let Err(e) = try_write_methods(handle.raw(), &caps, report) {
                errors.push(format!("write({desired_access:#x}): {e}"));
                continue;
            }

            return Ok(());
        }

        Err(NativeHidError::AllMethodsFailed(errors))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct NativeHidInputReader {
    path: Vec<u16>,
}

impl NativeHidInputReader {
    pub(crate) fn new(info: &DeviceInfo) -> Option<Self> {
        nul_terminated_path(info).map(|path| Self { path })
    }

    /// Read the current `report_id` input report over the control pipe
    /// (`GET_REPORT(Input)`), for devices whose firmware answers HID++ requests
    /// in that register instead of pushing interrupt-IN reports.
    pub(crate) fn read_input_report(
        &self,
        report_id: u8,
        report_len: usize,
    ) -> Result<Vec<u8>, NativeHidError> {
        let handle = HidHandle::open(&self.path, 0)
            .map_err(|e| NativeHidError::LastOsError("CreateFileW", e))?;
        let mut buffer = vec![0u8; report_len.max(1)];
        buffer[0] = report_id;
        // SAFETY: `handle.raw()` is a live HID handle owned by `handle`;
        // `buffer` is a valid initialized mutable slice whose first byte selects
        // `report_id`, and its pointer + length describe writable bytes for the
        // duration of the call.
        let ok = unsafe {
            HidD_GetInputReport(
                handle.raw(),
                buffer.as_mut_ptr().cast(),
                buffer.len().try_into().unwrap_or(u32::MAX),
            )
        };
        bool_result(ok).map_err(|e| NativeHidError::LastOsError("HidD_GetInputReport", e))?;
        Ok(buffer)
    }
}

/// The input and output report lengths, in bytes and report id included, that
/// one HID collection declares. A zero length means the collection declares no
/// report of that kind.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ReportLengths {
    pub(crate) input: u16,
    pub(crate) output: u16,
}

impl ReportLengths {
    /// Read the lengths `info`'s collection declares, over a handle opened
    /// without read or write access, as enumeration opens it.
    pub(crate) fn query(info: &DeviceInfo) -> Result<Self, NativeHidError> {
        let path = nul_terminated_path(info).ok_or(NativeHidError::NotAPath)?;
        let handle =
            HidHandle::open(&path, 0).map_err(|e| NativeHidError::LastOsError("CreateFileW", e))?;
        let caps = handle.caps()?;
        Ok(Self {
            input: caps.InputReportByteLength,
            output: caps.OutputReportByteLength,
        })
    }
}

/// `info`'s device path as the NUL-terminated UTF-16 string `CreateFileW`
/// takes, or `None` for an id that is not a path.
fn nul_terminated_path(info: &DeviceInfo) -> Option<Vec<u16>> {
    let DeviceId::UncPath(path) = &info.id else {
        return None;
    };
    // `HSTRING` derefs to its UTF-16 code units (`[u16]`, sans terminator);
    // copy them directly instead of round-tripping through a lossy UTF-8
    // `String`, which would corrupt a path with unpaired surrogates.
    let mut path: Vec<u16> = path.to_vec();
    path.push(0);
    Some(path)
}

fn try_write_methods(handle: HANDLE, caps: &HIDP_CAPS, report: &[u8]) -> Result<(), String> {
    let mut errors = Vec::new();

    for len in report_lengths(report.len(), usize::from(caps.OutputReportByteLength)) {
        let buffer = padded_report(report, len);
        match write_file(handle, &buffer) {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(format!("WriteFile(len={len}): {e}")),
        }

        match set_output_report(handle, &buffer) {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(format!("HidD_SetOutputReport(len={len}): {e}")),
        }
    }

    for len in report_lengths(report.len(), usize::from(caps.FeatureReportByteLength)) {
        let buffer = padded_report(report, len);
        match set_feature(handle, &buffer) {
            Ok(()) => return Ok(()),
            Err(e) => errors.push(format!("HidD_SetFeature(len={len}): {e}")),
        }
    }

    Err(errors.join("; "))
}

fn report_lengths(report_len: usize, caps_len: usize) -> impl Iterator<Item = usize> {
    [caps_len, report_len]
        .into_iter()
        .filter(move |len| *len >= report_len && *len > 0)
        .fold(Vec::new(), |mut acc, len| {
            if !acc.contains(&len) {
                acc.push(len);
            }
            acc
        })
        .into_iter()
}

fn padded_report(report: &[u8], len: usize) -> Vec<u8> {
    let mut buffer = vec![0; len];
    buffer[..report.len()].copy_from_slice(report);
    buffer
}

fn write_file(handle: HANDLE, report: &[u8]) -> Result<(), io::Error> {
    let mut written = 0;
    // SAFETY: `handle` is a live HID handle from `HidHandle::open`; `report` is a
    // valid initialized slice, so its pointer + length describe readable bytes;
    // `written` is a valid out-pointer; a null OVERLAPPED requests a synchronous
    // write.
    let ok = unsafe {
        WriteFile(
            handle,
            report.as_ptr(),
            report.len().try_into().unwrap_or(u32::MAX),
            &raw mut written,
            null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if usize::try_from(written).ok() != Some(report.len()) {
        return Err(io::Error::new(
            io::ErrorKind::WriteZero,
            format!("wrote {written} of {} bytes", report.len()),
        ));
    }
    Ok(())
}

fn set_output_report(handle: HANDLE, report: &[u8]) -> Result<(), io::Error> {
    // SAFETY: `handle` is a live HID handle; `report` is a valid initialized
    // slice, so its pointer + length describe readable bytes for the call.
    bool_result(unsafe {
        HidD_SetOutputReport(
            handle,
            report.as_ptr().cast(),
            report.len().try_into().unwrap_or(u32::MAX),
        )
    })
}

fn set_feature(handle: HANDLE, report: &[u8]) -> Result<(), io::Error> {
    // SAFETY: `handle` is a live HID handle; `report` is a valid initialized
    // slice, so its pointer + length describe readable bytes for the call.
    bool_result(unsafe {
        HidD_SetFeature(
            handle,
            report.as_ptr().cast(),
            report.len().try_into().unwrap_or(u32::MAX),
        )
    })
}

fn bool_result(ok: bool) -> Result<(), io::Error> {
    if ok {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

struct HidHandle(HANDLE);

impl HidHandle {
    fn open(path: &[u16], desired_access: u32) -> Result<Self, io::Error> {
        // SAFETY: `path` is a NUL-terminated UTF-16 string (the terminator is
        // pushed in `nul_terminated_path`); the other arguments are valid
        // share/disposition constants and null security/template pointers.
        // Returns INVALID_HANDLE_VALUE on failure, checked below.
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(),
                desired_access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }

    fn caps(&self) -> Result<HIDP_CAPS, NativeHidError> {
        let mut attributes = HIDD_ATTRIBUTES {
            Size: size_of::<HIDD_ATTRIBUTES>().try_into().unwrap_or(u32::MAX),
            VendorID: 0,
            ProductID: 0,
            VersionNumber: 0,
        };
        // SAFETY: `self.0` is a live HID handle; `attributes` is a valid,
        // Size-initialized HIDD_ATTRIBUTES the call fills in.
        if !unsafe { HidD_GetAttributes(self.0, &raw mut attributes) } {
            return Err(NativeHidError::LastOsError(
                "HidD_GetAttributes",
                io::Error::last_os_error(),
            ));
        }

        let mut preparsed: PHIDP_PREPARSED_DATA = 0;
        // SAFETY: `self.0` is a live HID handle; `preparsed` is a valid
        // out-pointer. On success the OS allocates a blob that must be released
        // via HidD_FreePreparsedData — owned by the `PreparsedData` guard below.
        if !unsafe { HidD_GetPreparsedData(self.0, &raw mut preparsed) } {
            return Err(NativeHidError::LastOsError(
                "HidD_GetPreparsedData",
                io::Error::last_os_error(),
            ));
        }

        let _preparsed = PreparsedData(preparsed);
        let mut caps = HIDP_CAPS::default();
        // SAFETY: `preparsed` is the non-null blob just returned, kept alive by
        // `_preparsed`; `caps` is a valid out-parameter the call fills in.
        let status = unsafe { HidP_GetCaps(preparsed, &raw mut caps) };
        if status != HIDP_STATUS_SUCCESS {
            return Err(NativeHidError::HidpStatus("HidP_GetCaps", status));
        }

        Ok(caps)
    }
}

impl Drop for HidHandle {
    fn drop(&mut self) {
        if self.0 != INVALID_HANDLE_VALUE {
            // SAFETY: `self.0` is a live handle from CreateFileW that we own,
            // closed exactly once here at drop.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

struct PreparsedData(PHIDP_PREPARSED_DATA);

impl Drop for PreparsedData {
    fn drop(&mut self) {
        if self.0 != 0 {
            // SAFETY: `self.0` is the non-null preparsed-data blob from
            // HidD_GetPreparsedData that we own, freed exactly once here at drop.
            let _ = unsafe { HidD_FreePreparsedData(self.0) };
        }
    }
}

#[derive(Debug, Error)]
pub(crate) enum NativeHidError {
    #[error("all native Windows HID write methods failed: {}", .0.join("; "))]
    AllMethodsFailed(Vec<String>),
    #[error("the device id is not a Windows device path")]
    NotAPath,
    #[error("{0} returned NTSTATUS {1:#010x}")]
    HidpStatus(&'static str, i32),
    #[error("{0}: {1}")]
    LastOsError(&'static str, io::Error),
}
