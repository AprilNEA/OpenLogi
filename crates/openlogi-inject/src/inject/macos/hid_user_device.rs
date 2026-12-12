//! The `IOHIDUserDevice` behind the virtual keyboard and the virtual
//! gamepad.
//!
//! A device is never scheduled on a dispatch queue, so it needs no
//! activation and no cancel handler: releasing the last reference removes
//! it, as it does for Logi Options+'s gesture keyboard. Without a queue it
//! receives no output or feature reports, which is why no descriptor these
//! devices are created with declares one.
//!
//! Creating one needs the restricted `com.apple.developer.hid.virtual.device`
//! entitlement, which the release agent carries with its provisioning
//! profile (see `xtask/src/commands/macos/bundle/provisioning.rs`).

use std::ffi::CStr;
use std::ptr::NonNull;

use objc2_core_foundation::{
    CFData, CFDictionary, CFIndex, CFNumber, CFRetained, CFString, CFType,
};
use objc2_io_kit::{
    IOHIDUserDevice, kIOHIDProductIDKey, kIOHIDProductKey, kIOHIDReportDescriptorKey,
    kIOHIDVendorIDKey, kIOReturnSuccess,
};

/// Every OpenLogi virtual device's `VendorID` property: Apple's USB vendor
/// ID, which Karabiner-Elements' virtual keyboard reports too. Built-in
/// keyboards on the FIFO transport report vendor and product ID 0, and tools
/// that tell keyboards apart by these IDs, Karabiner-Elements among them,
/// take a device without IDs for the built-in keyboard. Not Logitech's ID,
/// which `openlogi-hid` would open as a HID++ candidate.
pub(crate) const VENDOR_ID: u16 = 0x05ac;

/// Every OpenLogi virtual device's `ProductID` property, "OL" in ASCII. No
/// Apple product in the USB ID database and no macOS driver personality uses
/// it, so each device keeps the generic HID driver for its usage instead of
/// an Apple keyboard driver. The devices differ in their `Product` property
/// and report descriptor, which is what the hook and HID clients read.
pub(crate) const PRODUCT_ID: u16 = 0x4f4c;

/// A created virtual HID device; dropping it removes the device.
pub(crate) struct HidUserDevice(CFRetained<IOHIDUserDevice>);

// SAFETY: `IOHIDUserDevice` is a CoreFoundation object, whose retain and
// release are thread-safe. The device is never scheduled on a run loop or a
// dispatch queue, so it has no thread affinity, and each owner's mutex gives
// one thread at a time access to it.
unsafe impl Send for HidUserDevice {}

impl HidUserDevice {
    /// Create a HID device with `descriptor` as its report descriptor and
    /// `product`, `vendor_id` and `product_id` as its identity. `None` when
    /// the system refuses, as it does for a process without the
    /// `com.apple.developer.hid.virtual.device` entitlement.
    pub(crate) fn create(
        product: &str,
        vendor_id: u16,
        product_id: u16,
        descriptor: &[u8],
    ) -> Option<Self> {
        let properties = properties(product, vendor_id, product_id, descriptor)?;
        // SAFETY: `properties` maps each key to the type its key documents;
        // `None` selects the default allocator and `0` no options.
        let device = unsafe { IOHIDUserDevice::with_properties(None, properties.as_opaque(), 0) }?;
        Some(Self(device))
    }

    /// Deliver one input report, timestamped now. `Err` carries the
    /// `IOReturn` the device rejected it with.
    #[expect(
        clippy::cast_possible_wrap,
        reason = "an input report is a few bytes long, far below CFIndex::MAX"
    )]
    pub(crate) fn handle_report(&self, report: &[u8]) -> Result<(), i32> {
        let length = report.len() as CFIndex;
        // SAFETY: reads the system's monotonic clock and has no preconditions.
        let timestamp = unsafe { mach2::mach_time::mach_absolute_time() };
        // SAFETY: `report` is a live buffer of `length` bytes for the duration
        // of the call, which only reads it (the C parameter is
        // `const uint8_t *`).
        let status = unsafe {
            self.0
                .handle_report_with_time_stamp(timestamp, NonNull::from(report).cast(), length)
        };
        if status == kIOReturnSuccess {
            Ok(())
        } else {
            Err(status)
        }
    }
}

/// The properties a device is created with: its report descriptor as
/// `CFData`, its product name as a `CFString`, and its vendor and product
/// IDs as `CFNumber`s.
pub(super) fn properties(
    product: &str,
    vendor_id: u16,
    product_id: u16,
    descriptor: &[u8],
) -> Option<CFRetained<CFDictionary<CFString, CFType>>> {
    let descriptor_key = key(kIOHIDReportDescriptorKey)?;
    let product_key = key(kIOHIDProductKey)?;
    let vendor_id_key = key(kIOHIDVendorIDKey)?;
    let product_id_key = key(kIOHIDProductIDKey)?;
    let descriptor = CFData::from_bytes(descriptor);
    let product = CFString::from_str(product);
    let vendor_id = CFNumber::new_i32(i32::from(vendor_id));
    let product_id = CFNumber::new_i32(i32::from(product_id));
    Some(CFDictionary::from_slices(
        &[
            &descriptor_key,
            &product_key,
            &vendor_id_key,
            &product_id_key,
        ],
        &[&descriptor, &product, &vendor_id, &product_id],
    ))
}

/// A HID property key as the `CFString` a properties dictionary takes.
fn key(name: &CStr) -> Option<CFRetained<CFString>> {
    name.to_str().ok().map(CFString::from_str)
}
