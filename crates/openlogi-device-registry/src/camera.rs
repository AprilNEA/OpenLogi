//! Per-model facts about Logitech UVC cameras that the hardware does not report.
//!
//! Camera detection needs no model table: every Logitech webcam is a standard
//! UVC device and is recognized by vendor ID alone. Two facts do need one.
//!
//! **Names.** A camera's name normally comes from the product string in its USB
//! device descriptor. Some older models ship without one (`iProduct = 0`), so
//! each OS invents a placeholder from the raw IDs instead — `USB Camera
//! VID:1133 PID:2077` on macOS, `UVC Camera (046d:081d)` on Linux.
//! [`UNNAMED_CAMERAS`] names those models. List a camera there only when its
//! descriptor carries no product string. A camera that names itself is already
//! reported correctly by the OS.
//!
//! **How pan and tilt move the picture.** UVC reports the pan, tilt and zoom
//! controls the same way whether a motor turns the lens or the firmware moves a
//! crop window over a fixed sensor. Only the crop has nothing to move at
//! minimum zoom, where the window already fills the sensor. See [`PanTilt`].

use crate::LOGITECH_VENDOR_ID;

/// One camera model's USB identity and marketed name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraModel {
    /// USB vendor ID.
    pub vendor_id: u16,
    /// USB product ID.
    pub product_id: u16,
    /// Marketed product name.
    pub name: &'static str,
}

impl CameraModel {
    const fn logitech(product_id: u16, name: &'static str) -> Self {
        Self {
            vendor_id: LOGITECH_VENDOR_ID,
            product_id,
            name,
        }
    }

    fn is(&self, vendor_id: u16, product_id: u16) -> bool {
        (self.vendor_id, self.product_id) == (vendor_id, product_id)
    }
}

/// All UVC cameras OpenLogi names because their firmware does not.
pub const UNNAMED_CAMERAS: &[CameraModel] = &[
    // HD Webcam C510 (720p). Its device descriptor reports `iManufacturer = 0`
    // and `iProduct = 0`; only the serial number string is present.
    CameraModel::logitech(0x081d, "Logitech HD Webcam C510"),
];

/// Finds the model of a camera that reports no product string of its own.
#[must_use]
pub fn find_unnamed_camera(vendor_id: u16, product_id: u16) -> Option<&'static CameraModel> {
    UNNAMED_CAMERAS
        .iter()
        .find(|camera| camera.is(vendor_id, product_id))
}

/// How a camera's pan and tilt controls move its picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanTilt {
    /// They move a crop window over a fixed sensor. At minimum zoom the window
    /// fills the sensor, so a pan or tilt there is stored without moving the
    /// picture, which jumps once zoom goes up.
    Digital,
    /// Not confirmed to be digital: a motorised head (PTZ Pro, Rally) that
    /// moves at every zoom, or a model nobody has checked. Treat pan and tilt
    /// as working at every zoom.
    Unconfirmed,
}

/// Cameras whose pan and tilt are confirmed to move a crop window.
///
/// List a model only after watching it on real hardware: at minimum zoom a
/// pan change must leave the picture still. Guessing a motorised camera into
/// this list would lock pan and tilt it can use, so a model nobody has checked
/// stays out and reads as [`PanTilt::Unconfirmed`].
pub const DIGITAL_PAN_TILT_CAMERAS: &[CameraModel] = &[
    // At minimum zoom the StreamCam accepts pan and tilt and reads them back,
    // but the picture does not move until zoom goes up.
    CameraModel::logitech(0x0893, "Logitech StreamCam"),
];

/// How the camera `vendor_id:product_id` moves its picture for pan and tilt.
#[must_use]
pub fn camera_pan_tilt(vendor_id: u16, product_id: u16) -> PanTilt {
    if DIGITAL_PAN_TILT_CAMERAS
        .iter()
        .any(|camera| camera.is(vendor_id, product_id))
    {
        PanTilt::Digital
    } else {
        PanTilt::Unconfirmed
    }
}

#[cfg(test)]
mod tests {
    use super::{
        CameraModel, DIGITAL_PAN_TILT_CAMERAS, PanTilt, UNNAMED_CAMERAS, camera_pan_tilt,
        find_unnamed_camera,
    };
    use crate::LOGITECH_VENDOR_ID;

    const TABLES: [(&str, &[CameraModel]); 2] = [
        ("UNNAMED_CAMERAS", UNNAMED_CAMERAS),
        ("DIGITAL_PAN_TILT_CAMERAS", DIGITAL_PAN_TILT_CAMERAS),
    ];

    #[test]
    fn camera_identities_are_unique_within_each_table() {
        for (table, cameras) in TABLES {
            for (index, camera) in cameras.iter().enumerate() {
                assert!(
                    !cameras[..index]
                        .iter()
                        .any(|other| other.is(camera.vendor_id, camera.product_id)),
                    "duplicate camera identity {:04x}:{:04x} in {table}",
                    camera.vendor_id,
                    camera.product_id
                );
            }
        }
    }

    #[test]
    fn listed_cameras_carry_a_name() {
        for (table, cameras) in TABLES {
            for camera in cameras {
                assert!(
                    !camera.name.trim().is_empty(),
                    "camera {:04x}:{:04x} in {table} has no name",
                    camera.vendor_id,
                    camera.product_id
                );
            }
        }
    }

    #[test]
    fn product_id_selects_the_c510() {
        let c510 = find_unnamed_camera(LOGITECH_VENDOR_ID, 0x081d).expect("C510 identity");

        assert_eq!(c510.name, "Logitech HD Webcam C510");
    }

    #[test]
    fn lookup_requires_the_complete_identity() {
        // A camera that names itself (the StreamCam) is not in the table.
        assert!(find_unnamed_camera(LOGITECH_VENDOR_ID, 0x0893).is_none());
        // Product IDs are only unique within a vendor.
        assert!(find_unnamed_camera(0x1234, 0x081d).is_none());
    }

    #[test]
    fn only_a_confirmed_camera_pans_digitally() {
        assert_eq!(
            camera_pan_tilt(LOGITECH_VENDOR_ID, 0x0893),
            PanTilt::Digital,
            "the StreamCam"
        );
        // The C510 has no pan or tilt anybody has checked.
        assert_eq!(
            camera_pan_tilt(LOGITECH_VENDOR_ID, 0x081d),
            PanTilt::Unconfirmed
        );
        // Product IDs are only unique within a vendor.
        assert_eq!(camera_pan_tilt(0x1234, 0x0893), PanTilt::Unconfirmed);
    }
}
