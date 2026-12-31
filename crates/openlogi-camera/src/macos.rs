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

pub(crate) struct RawCamera {
    pub name: String,
    pub unique_id: crate::CameraId,
    pub model_id: String,
    /// `(0, 0)` if none was reported.
    pub max_width: u32,
    pub max_height: u32,
    /// `0` if none was reported.
    pub max_fps: u32,
}

/// The binding is optional because its header is not audited for nullability.
pub(crate) fn video_media_type() -> Option<&'static AVMediaType> {
    // SAFETY: reads a constant the linked framework exports and never changes.
    unsafe { AVMediaTypeVideo }
}

#[expect(
    deprecated,
    reason = "AVCaptureDeviceDiscoverySession needs the device types listed, and the external camera's is deprecated (ExternalUnknown) or newer than the macOS 13 floor (External)"
)]
fn video_devices() -> Option<Retained<NSArray<AVCaptureDevice>>> {
    let media_type = video_media_type()?;
    // SAFETY: `media_type` is AVFoundation's own video media type.
    Some(unsafe { AVCaptureDevice::devicesWithMediaType(media_type) })
}

pub(crate) fn enumerate() -> Vec<RawCamera> {
    autoreleasepool(|_| {
        video_devices()
            .iter()
            .flat_map(|devices| devices.iter())
            .filter_map(|device| {
                let (max_width, max_height, max_fps) = summarize(&device_formats(&device));
                // The typed `modelID` panics on nil, and this one comes from
                // the camera's driver or a third-party virtual camera.
                // SAFETY: `modelID` takes no arguments and returns an
                // `NSString` or nil.
                let model_id: Option<Retained<NSString>> = unsafe { msg_send![&*device, modelID] };
                Some(RawCamera {
                    // SAFETY: an immutable property of a live device.
                    name: unsafe { device.localizedName() }.to_string(),
                    // SAFETY: as above.
                    unique_id: unsafe { device.uniqueID() }.to_string().parse().ok()?,
                    model_id: model_id?.to_string(),
                    max_width,
                    max_height,
                    max_fps,
                })
            })
            .collect()
    })
}

pub(crate) fn in_use() -> Vec<crate::CameraId> {
    autoreleasepool(|_| {
        video_devices()
            .iter()
            .flat_map(|devices| devices.iter())
            // SAFETY: a property read on a live device.
            .filter(|device| unsafe { device.isInUseByAnotherApplication() })
            // SAFETY: as above.
            .filter_map(|device| unsafe { device.uniqueID() }.to_string().parse().ok())
            .collect()
    })
}

/// `(width, height, max_fps)`, or `(0, 0, 0)` when no formats are reported.
fn summarize(formats: &[DeviceFormat]) -> (u32, u32, u32) {
    let mut best = (0u32, 0u32, 0u32);
    for format in formats {
        let fps = format
            .rates
            .iter()
            .map(|range| round_fps(range.max))
            .max()
            .unwrap_or(0);
        let (w, h) = (format.width, format.height);
        let area = u64::from(w) * u64::from(h);
        let best_area = u64::from(best.0) * u64::from(best.1);
        if area > best_area {
            best.0 = w;
            best.1 = h;
        }
        best.2 = best.2.max(fps);
    }
    best
}

/// An index into the result is an index into the device's `formats` array,
/// which is how `capture_macos` finds the format to activate.
///
/// AVFoundation autoreleases internally: call this inside an
/// [`autoreleasepool`] on a thread that has no run loop of its own.
pub(crate) fn device_formats(device: &AVCaptureDevice) -> Vec<DeviceFormat> {
    // SAFETY: a property read on a live device.
    let formats = unsafe { device.formats() };
    formats.iter().map(|format| read_format(&format)).collect()
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enumeration_reports_the_fastest_rate_independently_of_size() {
        let formats = [
            DeviceFormat {
                width: 1920,
                height: 1080,
                rates: vec![RateRange {
                    min: 15.0,
                    max: 30.0,
                }],
            },
            DeviceFormat {
                width: 1280,
                height: 720,
                rates: vec![RateRange {
                    min: 30.0,
                    max: 60.0,
                }],
            },
        ];
        assert_eq!(summarize(&formats), (1920, 1080, 60));
        assert_eq!(summarize(&[]), (0, 0, 0));
    }
}
