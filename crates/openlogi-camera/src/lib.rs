//! Generic discovery of Logitech USB Video Class (UVC) webcams.
//!
//! Mice and keyboards speak Logitech's proprietary HID++ (over a Bolt/Unifying
//! receiver or directly) — see the `openlogi-hid` crate. Webcams don't: every
//! Logitech camera (StreamCam, Brio, C920, C922, C270, C930e, …) is a standard
//! UVC device and enumerates the same way. So detection keys off the USB vendor
//! id (`0x046d`) rather than any per-model quirk — plug in *any* Logitech
//! camera and it's recognised, with no model table to maintain.
//!
//! Two per-model facts are the exception, both kept in
//! [`openlogi_device_registry::camera`]. A camera's name is its USB product
//! string, and a few older models ship without one, so the OS reports a
//! placeholder built from the raw ids; those models are named from the
//! registry. And UVC reports pan and tilt the same way whether a motor or a
//! crop window moves the picture, so [`Camera::pan_tilt`] reads which from the
//! registry too.
//!
//! macOS has the full backend (AVFoundation capture + IOKit UVC controls);
//! Windows matches it with Media Foundation capture and DirectShow controls;
//! Linux uses V4L2 for both, through the kernel's `uvcvideo` driver. Other
//! platforms return an empty list.
//!
//! Resolution and frame rate are negotiated per stream, so a choice shapes only
//! the stream that makes it: see [`StreamMode`]. The Linux, macOS and Windows
//! backends list and honour them; any other platform reports [`StreamModes`]
//! empty and streams at its fixed preset.
//!
//! A camera lists only the modes its USB link has the bandwidth for, so one on
//! a slow port or cable offers less than it can deliver. [`usb_link()`] says when
//! that is the case, on the platforms that can tell (macOS and Windows).

use std::time::Duration;

use openlogi_device_registry::UsbId;
use openlogi_device_registry::camera::{camera_pan_tilt, find_unnamed_camera};

/// Nonempty OS capture identifier. The exact OS text is retained, including
/// case and whitespace, because capture and legacy settings keys use that text.
#[nutype::nutype(
    validate(not_empty),
    derive(
        Clone, Debug, Display, PartialEq, Eq, PartialOrd, Ord, Hash, AsRef, FromStr
    )
)]
pub struct CameraId(String);

mod controls;
pub use controls::{AutoState, AutoToggle, CameraControl, CameraState, ControlError, ControlRange};
pub use openlogi_device_registry::camera::PanTilt;

mod capture_types;
pub use capture_types::{CaptureError, Frame};

mod stream_mode;
pub use stream_mode::{StreamMode, StreamModes, VideoSize};

mod usb_link;
pub use usb_link::{UsbLink, UsbSpeed, usb_link};

// The pure parts of the Windows link and mode logic are compiled for tests on
// every host, so their decisions are checked off Windows too.
#[cfg(any(test, target_os = "windows"))]
mod usb_windows;

#[cfg(any(test, target_os = "windows"))]
mod mf_formats;

#[cfg(target_os = "macos")]
mod macos;

#[cfg(target_os = "macos")]
mod capture_macos;
#[cfg(target_os = "macos")]
pub use capture_macos::{
    CameraStream, camera_access_granted, camera_authorization, capture_frame,
    request_camera_access, start_stream, stream_modes,
};

#[cfg(target_os = "windows")]
mod com_windows;

#[cfg(target_os = "windows")]
mod capture_windows;
#[cfg(target_os = "windows")]
pub use capture_windows::{
    CameraStream, camera_access_granted, camera_authorization, capture_frame,
    request_camera_access, start_stream, stream_modes,
};

#[cfg(target_os = "macos")]
mod uvc_macos;
#[cfg(target_os = "macos")]
pub use uvc_macos::{apply_settings, read_camera_state, set_auto, set_control};

#[cfg(target_os = "windows")]
mod uvc_windows;
#[cfg(target_os = "windows")]
pub use uvc_windows::{apply_settings, read_camera_state, set_auto, set_control};

#[cfg(target_os = "linux")]
mod linux;

#[cfg(target_os = "linux")]
mod capture_linux;
#[cfg(target_os = "linux")]
pub use capture_linux::{
    CameraStream, camera_access_granted, camera_authorization, capture_frame,
    request_camera_access, start_stream, stream_modes,
};

#[cfg(target_os = "linux")]
mod uvc_linux;
#[cfg(target_os = "linux")]
pub use uvc_linux::{apply_settings, read_camera_state, set_auto, set_control};

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod capture {
    use std::sync::Arc;
    use std::time::Duration;

    use crate::StreamMode;
    use crate::capture_types::{CaptureError, Frame};

    /// Stub: returns [`CaptureError::Unsupported`] on this platform.
    pub fn capture_frame(
        _unique_id: &crate::CameraId,
        _timeout: Duration,
    ) -> Result<Frame, CaptureError> {
        Err(CaptureError::Unsupported)
    }

    /// Stub live stream (never yields a frame on this platform).
    pub struct CameraStream;

    impl CameraStream {
        #[must_use]
        pub fn take_frame(&self) -> Option<Arc<Frame>> {
            None
        }

        #[must_use]
        pub fn frame_generation(&self) -> u64 {
            0
        }
    }

    /// Stub: returns [`CaptureError::Unsupported`] on this platform.
    pub fn start_stream(
        _unique_id: &crate::CameraId,
        _mode: Option<StreamMode>,
    ) -> Result<CameraStream, CaptureError> {
        Err(CaptureError::Unsupported)
    }

    /// Stub: camera access is never granted on this platform.
    #[must_use]
    pub fn camera_access_granted() -> bool {
        false
    }

    /// Stub: camera permission is always undetermined on this platform.
    #[must_use]
    pub fn camera_authorization() -> crate::CameraAuthorization {
        crate::CameraAuthorization::Undetermined
    }

    /// Stub: no consent prompt exists on this platform.
    pub fn request_camera_access() {}
}
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub use capture::{
    CameraStream, camera_access_granted, camera_authorization, capture_frame,
    request_camera_access, start_stream,
};

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
mod uvc {
    use crate::controls::{AutoToggle, CameraControl, CameraState, ControlError};

    /// Stub: no UVC backend on this platform.
    pub fn read_camera_state(_id: &crate::CameraId) -> Result<CameraState, ControlError> {
        Ok(CameraState::default())
    }

    /// Stub: no UVC backend on this platform.
    pub fn set_control(
        _id: &crate::CameraId,
        _c: CameraControl,
        _value: i32,
    ) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }

    /// Stub: no UVC backend on this platform.
    pub fn set_auto(_id: &crate::CameraId, _t: AutoToggle, _on: bool) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }

    /// Stub: no UVC backend on this platform.
    pub fn apply_settings(
        _id: &crate::CameraId,
        _autos: &[(AutoToggle, bool)],
        _values: &[(CameraControl, i32)],
    ) -> Result<(), ControlError> {
        Err(ControlError::Unsupported)
    }
}
#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
pub use uvc::{apply_settings, read_camera_state, set_auto, set_control};

/// Always empty here, which callers read as "nothing to choose" and hide mode
/// selection. The stream itself runs at the backend's fixed preset, whatever
/// `mode` [`start_stream`] is handed.
///
/// # Errors
/// Never fails on this platform. (Elsewhere: see that platform's `stream_modes`.)
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
pub fn stream_modes(_unique_id: &CameraId) -> Result<StreamModes, CaptureError> {
    Ok(StreamModes::default())
}

/// A V4L2 stream is torn down on its own thread and a UVC camera takes ~600 ms
/// to give its bandwidth back, so reopening sooner makes `start_stream` wait on
/// the driver. A caller that reopens on purpose (a mode change) waits this long
/// on a timer instead of on its UI thread.
#[cfg(target_os = "linux")]
pub const RELEASE_DELAY: Duration = capture_linux::RELEASE_DELAY;

/// Nothing to wait out here: dropping a stream on macOS or Windows releases the
/// camera before the drop returns (a reopen that still meets a busy camera is
/// retried by the caller), and the other platforms list no [`StreamModes`], so
/// nothing reopens a stream on purpose.
#[cfg(not(target_os = "linux"))]
pub const RELEASE_DELAY: Duration = Duration::ZERO;

/// Reported in decimal (`1133`) inside an `AVCaptureDevice` modelID, and in hex
/// (`046d`) most everywhere else.
pub use openlogi_device_registry::LOGITECH_VENDOR_ID as LOGITECH_VID;

/// Only macOS has a consent model with a pending state. Linux decides access
/// by filesystem permission on the device node, so it reports `Granted` or
/// `Denied` but never `Undetermined`; platforms with no backend at all report
/// `Undetermined`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CameraAuthorization {
    /// The process may open cameras.
    Granted,
    /// Also when the system restricts access.
    Denied,
    /// Opening a camera will prompt.
    Undetermined,
}

/// A connected USB Video Class camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Camera {
    /// Human-readable name, e.g. `"Logitech StreamCam"`.
    pub name: String,
    /// OS capture-layer identifier (AVFoundation `uniqueID`, DirectShow device
    /// path). May embed a USB location and so change when the camera is moved to
    /// another port.
    pub unique_id: CameraId,
    /// Port-stable, so preferred for persisted config keys via
    /// [`Self::config_key`].
    pub serial_number: Option<String>,
    /// USB vendor id (`0x046d` for Logitech).
    pub vendor_id: u16,
    /// USB product id (e.g. `0x0893` for the StreamCam).
    pub product_id: u16,
    /// Read from metadata only — no capture, no permission.
    pub max_resolution: Option<VideoSize>,
    /// Highest supported frame rate (fps) across all formats, when known.
    pub max_fps: Option<u32>,
}

impl Camera {
    /// Prefers the USB serial, which is stable across USB ports. Without one, falls
    /// back to a model-scoped key (`camera:vid:pid`) so settings survive a port
    /// change. Two serial-less units of the same model share this key (no stronger
    /// USB identity); the GUI keeps them as separate live cards via the OS capture
    /// id, not via this settings key.
    #[must_use]
    pub fn config_key(&self) -> String {
        if let Some(serial) = self
            .serial_number
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!(
                "camera:{:04x}:{:04x}:serial:{}",
                self.vendor_id,
                self.product_id,
                serial.to_ascii_lowercase()
            )
        } else {
            format!("camera:{:04x}:{:04x}", self.vendor_id, self.product_id)
        }
    }

    /// How this camera's pan and tilt controls move its picture.
    #[must_use]
    pub fn pan_tilt(&self) -> PanTilt {
        camera_pan_tilt(self.usb_id())
    }

    /// The camera's USB vendor and product identity.
    #[must_use]
    pub const fn usb_id(&self) -> UsbId {
        UsbId {
            vendor: self.vendor_id,
            product: self.product_id,
        }
    }

    /// A camera whose firmware reports no USB product string comes with a
    /// placeholder name the OS built from the raw ids.
    fn with_registry_name(mut self) -> Self {
        if let Some(known) = find_unnamed_camera(self.usb_id()) {
            known.name.clone_into(&mut self.name);
        }
        self
    }
}

/// Enumeration and UVC controls can be supported without live capture.
#[must_use]
pub const fn capture_supported() -> bool {
    cfg!(any(
        target_os = "macos",
        target_os = "windows",
        target_os = "linux"
    ))
}

/// Serializes UVC device seizes against enumeration within this process.
/// `USBDeviceOpenSeize` briefly detaches the camera's kernel driver, and an
/// enumeration racing that window sees no camera at all — which read as the
/// camera "disappearing" from the device list mid-slider-drag once
/// enumeration moved off the UI thread. Control paths hold this for the
/// seize's lifetime; enumeration takes it for the duration of the scan.
#[cfg(target_os = "macos")]
pub(crate) static USB_QUIESCE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Enumerate every connected **Logitech** UVC camera.
///
/// Non-Logitech cameras (the built-in FaceTime camera, virtual cameras, other
/// vendors' webcams) are filtered out. Returns an empty list on platforms with
/// no capture backend, or when no Logitech camera is attached.
#[must_use]
pub fn enumerate_cameras() -> Vec<Camera> {
    enumerate_all()
        .into_iter()
        .filter(|camera| camera.vendor_id == LOGITECH_VID)
        .map(Camera::with_registry_name)
        .collect()
}

/// Holds [`Camera::unique_id`]s. Metadata only: opens no camera and needs no
/// Camera permission. Empty where the platform cannot tell.
#[must_use]
pub fn cameras_in_use() -> std::collections::HashSet<CameraId> {
    #[cfg(target_os = "macos")]
    {
        macos::in_use().into_iter().collect()
    }
    #[cfg(not(target_os = "macos"))]
    {
        std::collections::HashSet::new()
    }
}

#[cfg(target_os = "macos")]
fn enumerate_all() -> Vec<Camera> {
    // Poisoning is impossible — holders never panic — but recover anyway rather
    // than unwrap.
    let _quiesce = USB_QUIESCE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let serials = uvc_macos::usb_serials_by_location();
    let cameras: Vec<Camera> = macos::enumerate()
        .iter()
        .filter_map(|raw| {
            let mut camera = Camera::from_raw(&raw.name, raw.unique_id.clone(), &raw.model_id)?;
            camera.max_resolution = raw.max_resolution;
            if raw.max_fps > 0 {
                camera.max_fps = Some(raw.max_fps);
            }
            if let Some(location) = uvc_macos::location_hint(&raw.unique_id) {
                camera.serial_number = serials.get(&location).cloned();
            }
            Some(camera)
        })
        .collect();
    uvc_macos::observe_links(&cameras);
    cameras
}

#[cfg(target_os = "windows")]
fn enumerate_all() -> Vec<Camera> {
    let cameras = uvc_windows::enumerate();
    usb_windows::observe_links(&cameras);
    cameras
}

#[cfg(target_os = "linux")]
fn enumerate_all() -> Vec<Camera> {
    linux::cameras()
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn enumerate_all() -> Vec<Camera> {
    Vec::new()
}

#[cfg(any(test, target_os = "macos"))]
impl Camera {
    /// `None` when `model_id` carries no USB vendor/product id — i.e. it isn't a
    /// real USB camera (the macOS FaceTime camera's modelID is just `"FaceTime HD
    /// Camera"`), so it can't be attributed to a vendor.
    fn from_raw(name: &str, unique_id: CameraId, model_id: &str) -> Option<Self> {
        let usb = parse_vid_pid(model_id)?;
        Some(Self {
            name: name.to_string(),
            unique_id,
            serial_number: None,
            vendor_id: usb.vendor,
            product_id: usb.product,
            max_resolution: None,
            max_fps: None,
        })
    }
}

/// `model_id` is an `AVCaptureDevice` modelID such as `"UVC Camera
/// VendorID_1133 ProductID_2195"`. Both ids are **decimal** in that string
/// (1133 == 0x046d, 2195 == 0x0893).
#[cfg(any(test, target_os = "macos"))]
fn parse_vid_pid(model_id: &str) -> Option<UsbId> {
    Some(UsbId {
        vendor: parse_marker(model_id, "VendorID_")?,
        product: parse_marker(model_id, "ProductID_")?,
    })
}

#[cfg(any(test, target_os = "macos"))]
fn parse_marker(haystack: &str, marker: &str) -> Option<u16> {
    let rest = haystack.split(marker).nth(1)?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_id_rejects_empty_and_preserves_exact_os_text() {
        assert!(
            "".parse::<CameraId>().is_err(),
            "empty capture IDs are invalid"
        );
        let raw = " USB#VID_046D\\Camera ";
        let id: CameraId = raw.parse().unwrap();
        assert_eq!(id.as_ref(), raw);
        assert_eq!(id.to_string(), raw);
    }

    #[test]
    fn parses_logitech_streamcam_model_id() {
        assert_eq!(
            parse_vid_pid("UVC Camera VendorID_1133 ProductID_2195"),
            Some(UsbId::logitech(0x0893))
        );
    }

    #[test]
    fn rejects_model_id_without_usb_ids() {
        assert_eq!(parse_vid_pid("FaceTime HD Camera"), None);
        assert_eq!(parse_vid_pid("VendorID_1133 only"), None);
    }

    #[test]
    fn from_raw_keeps_usb_cameras_and_drops_the_rest() {
        assert_eq!(
            Camera::from_raw(
                "Logitech StreamCam",
                "0x1123000046d0893".parse().unwrap(),
                "UVC Camera VendorID_1133 ProductID_2195",
            ),
            Some(Camera {
                name: "Logitech StreamCam".to_string(),
                unique_id: "0x1123000046d0893".parse().unwrap(),
                serial_number: None,
                vendor_id: LOGITECH_VID,
                product_id: 0x0893,
                max_resolution: None,
                max_fps: None,
            })
        );
        assert_eq!(
            Camera::from_raw(
                "FaceTime HD Camera",
                "uuid".parse().unwrap(),
                "FaceTime HD Camera"
            ),
            None
        );
    }

    #[test]
    fn camera_without_a_product_string_takes_its_registry_name() {
        // What macOS reports for a C510, whose descriptor has no product string.
        let c510 = Camera::from_raw(
            "USB Camera VID:1133 PID:2077",
            "0x2141000046d081d".parse().unwrap(),
            "UVC Camera VendorID_1133 ProductID_2077",
        )
        .expect("USB camera")
        .with_registry_name();
        assert_eq!(c510.name, "Logitech HD Webcam C510");
        assert_eq!(c510.product_id, 0x081d);
        // Naming must not disturb the ids the preview and settings key on.
        assert_eq!(c510.unique_id.as_ref(), "0x2141000046d081d");
        assert_eq!(c510.config_key(), "camera:046d:081d");
    }

    #[test]
    fn camera_that_names_itself_keeps_the_os_name() {
        let streamcam = Camera::from_raw(
            "Logitech StreamCam",
            "0x1123000046d0893".parse().unwrap(),
            "UVC Camera VendorID_1133 ProductID_2195",
        )
        .expect("USB camera")
        .with_registry_name();
        assert_eq!(streamcam.name, "Logitech StreamCam");
    }

    #[test]
    fn config_key_prefers_usb_serial_over_capture_id() {
        let with_serial = Camera {
            name: "Logitech StreamCam".into(),
            unique_id: "0x1123000046d0893".parse().unwrap(),
            serial_number: Some("ABC123".into()),
            vendor_id: LOGITECH_VID,
            product_id: 0x0893,
            max_resolution: None,
            max_fps: None,
        };
        assert_eq!(with_serial.config_key(), "camera:046d:0893:serial:abc123");
        // Same physical camera on another USB port → same config key.
        let moved = Camera {
            unique_id: "0x14110000046d0893".parse().unwrap(),
            ..with_serial.clone()
        };
        assert_eq!(moved.config_key(), with_serial.config_key());

        let no_serial = Camera {
            serial_number: None,
            unique_id: "0x1123000046d0893".parse().unwrap(),
            ..with_serial.clone()
        };
        assert_eq!(no_serial.config_key(), "camera:046d:0893");
        let moved_no_serial = Camera {
            unique_id: "0x14110000046d0893".parse().unwrap(),
            ..no_serial
        };
        assert_eq!(moved_no_serial.config_key(), "camera:046d:0893");
    }
}
