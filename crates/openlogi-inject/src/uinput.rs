//! The device names, and the check that recognizes them, live in
//! [`openlogi_core::uinput`] so the permissions probe can use them without
//! linking evdev.

use std::io;

use evdev::uinput::{VirtualDevice, VirtualDeviceBuilder};
pub use openlogi_core::uinput::{Device, is_own_device};

/// # Errors
///
/// Returns the error from opening `/dev/uinput`.
pub fn builder(device: Device) -> io::Result<VirtualDeviceBuilder<'static>> {
    Ok(VirtualDevice::builder()?.name(device.name()))
}
