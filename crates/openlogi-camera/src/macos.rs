//! AVFoundation-backed camera enumeration.
//!
//! `+[AVCaptureDevice devicesWithMediaType:AVMediaTypeVideo]` returns every
//! video-capable capture device macOS knows about; for each we read the same
//! `localizedName` / `uniqueID` / `modelID` strings `system_profiler
//! SPCameraDataType` reports, plus the device's supported formats (resolution +
//! frame rate). Vendor parsing + the Logitech filter live in the
//! platform-independent parent module.
//!
//! All of this is metadata — no capture session is opened, so no Camera
//! permission is required.
//!
//! The bindings are `objc2-av-foundation`'s, so every object arrives as a typed
//! `Retained`. The enclosing [`autoreleasepool`] is for what the frameworks
//! autorelease internally: an off-run-loop caller thread has no pool of its own.

#![expect(
    unsafe_code,
    reason = "AVFoundation (AVCaptureDevice) camera-enumeration FFI"
)]

use objc2::msg_send;
use objc2::rc::{Retained, autoreleasepool};
use objc2_av_foundation::{AVCaptureDevice, AVCaptureDeviceFormat, AVMediaType, AVMediaTypeVideo};
use objc2_core_media::CMVideoFormatDescriptionGetDimensions;
use objc2_foundation::{NSArray, NSString};

pub(crate) mod formats;
use formats::{DeviceFormat, RateRange, round_fps};

/// Raw camera metadata as reported by `AVCaptureDevice`, before vendor parsing.
pub(crate) struct RawCamera {
    pub name: String,
    pub unique_id: String,
    pub model_id: String,
    /// Largest supported frame size, `(0, 0)` if none was reported.
    pub max_width: u32,
    pub max_height: u32,
    /// Highest supported frame rate (fps) at any format, `0` if none.
    pub max_fps: u32,
}

/// `AVMediaTypeVideo`. The binding is optional because its header is not
/// audited for nullability.
pub(crate) fn video_media_type() -> Option<&'static AVMediaType> {
    // SAFETY: reads a constant the linked framework exports and never changes.
    unsafe { AVMediaTypeVideo }
}

/// Every video `AVCaptureDevice`.
#[expect(
    deprecated,
    reason = "AVCaptureDeviceDiscoverySession needs the device types listed, and the external camera's is deprecated (ExternalUnknown) or newer than the macOS 13 floor (External)"
)]
fn video_devices() -> Option<Retained<NSArray<AVCaptureDevice>>> {
    let media_type = video_media_type()?;
    // SAFETY: `media_type` is AVFoundation's own video media type.
    Some(unsafe { AVCaptureDevice::devicesWithMediaType(media_type) })
}

/// Enumerate every video `AVCaptureDevice`, as raw metadata. The Logitech
/// filter is applied by the caller in `lib.rs`.
pub(crate) fn enumerate() -> Vec<RawCamera> {
    autoreleasepool(|_| {
        video_devices()
            .iter()
            .flat_map(|devices| devices.iter())
            .filter_map(|device| {
                let (max_width, max_height, max_fps) = best_format(&device);
                // The typed `modelID` panics on nil, and this one comes from
                // the camera's driver or a third-party virtual camera.
                // SAFETY: `modelID` takes no arguments and returns an
                // `NSString` or nil.
                let model_id: Option<Retained<NSString>> = unsafe { msg_send![&*device, modelID] };
                Some(RawCamera {
                    // SAFETY: an immutable property of a live device.
                    name: unsafe { device.localizedName() }.to_string(),
                    // SAFETY: as above.
                    unique_id: unsafe { device.uniqueID() }.to_string(),
                    model_id: model_id?.to_string(),
                    max_width,
                    max_height,
                    max_fps,
                })
            })
            .collect()
    })
}

/// The `uniqueID` of every video `AVCaptureDevice` another process captures
/// from. `isInUseByAnotherApplication` is metadata, like everything
/// [`enumerate`] reads: no capture session, so no Camera permission.
pub(crate) fn in_use() -> Vec<String> {
    autoreleasepool(|_| {
        video_devices()
            .iter()
            .flat_map(|devices| devices.iter())
            // SAFETY: a property read on a live device.
            .filter(|device| unsafe { device.isInUseByAnotherApplication() })
            // SAFETY: as above.
            .map(|device| unsafe { device.uniqueID() }.to_string())
            .collect()
    })
}

/// Largest `(width, height, max_fps)` among the device's supported formats, or
/// `(0, 0, 0)` when none are reported. Reads format metadata only — no capture
/// session, so no Camera permission is needed.
fn best_format(device: &AVCaptureDevice) -> (u32, u32, u32) {
    let mut best = (0u32, 0u32, 0u32);
    for format in device_formats(device) {
        let fps = format
            .rates
            .iter()
            .map(|range| round_fps(range.max))
            .max()
            .unwrap_or(0);
        let (w, h) = (format.width, format.height);
        let area = u64::from(w) * u64::from(h);
        let best_area = u64::from(best.0) * u64::from(best.1);
        if area > best_area || (w == best.0 && h == best.1 && fps > best.2) {
            best = (w, h, fps);
        }
    }
    best
}

/// Every format `device` supports, in the order of its `formats` array: an
/// index into the result is an index into that array, which is how
/// `capture_macos` finds the format to activate. Metadata only — no capture
/// session, so no Camera permission is needed.
///
/// AVFoundation autoreleases internally: call this inside an
/// [`autoreleasepool`] on a thread that has no run loop of its own.
pub(crate) fn device_formats(device: &AVCaptureDevice) -> Vec<DeviceFormat> {
    // SAFETY: a property read on a live device.
    let formats = unsafe { device.formats() };
    formats.iter().map(|format| read_format(&format)).collect()
}

/// One `AVCaptureDeviceFormat` as plain data.
fn read_format(format: &AVCaptureDeviceFormat) -> DeviceFormat {
    // SAFETY: an immutable property of a live format.
    let description = unsafe { format.formatDescription() };
    // SAFETY: the devices are listed by video media type, so their formats
    // describe video, which is what the call requires.
    let dimensions = unsafe { CMVideoFormatDescriptionGetDimensions(&description) };
    // SAFETY: an immutable property of a live format.
    let ranges = unsafe { format.videoSupportedFrameRateRanges() };
    DeviceFormat {
        width: u32::try_from(dimensions.width).unwrap_or(0),
        height: u32::try_from(dimensions.height).unwrap_or(0),
        rates: ranges
            .iter()
            .map(|range| RateRange {
                // SAFETY: an immutable property of a live range.
                min: unsafe { range.minFrameRate() },
                // SAFETY: as above.
                max: unsafe { range.maxFrameRate() },
            })
            .collect(),
    }
}
