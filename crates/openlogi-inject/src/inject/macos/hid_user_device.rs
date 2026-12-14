//! The `IOHIDUserDevice` behind the virtual keyboard and the virtual
//! gamepad.
//!
//! A device takes one of two shapes. [`HidUserDevice::create`] makes one
//! that is never scheduled on a dispatch queue: it needs no activation and
//! no cancel handler, and releasing the last reference removes it, as it does
//! for Logi Options+'s gesture keyboard. Without a queue it receives no
//! output or feature reports, so the virtual keyboard's descriptor declares
//! none. [`HidUserDevice::create_with_output`] schedules the device on a
//! queue of its own so the reports a host writes to it reach the owner, which
//! is how a game's rumble reaches the virtual gamepad; that device is
//! activated on creation and cancelled on drop.
//!
//! Creating one needs the restricted `com.apple.developer.hid.virtual.device`
//! entitlement, which the release agent carries with its provisioning
//! profile (see `xtask/src/commands/macos/bundle/provisioning.rs`).

use std::cell::Cell;
use std::ffi::CStr;
use std::ptr::NonNull;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2_core_foundation::{
    CFData, CFDictionary, CFIndex, CFNumber, CFRetained, CFString, CFType,
};
use objc2_io_kit::{
    IOHIDReportType, IOHIDUserDevice, IOHIDUserDeviceOptions, IOReturn, kIOHIDProductIDKey,
    kIOHIDProductKey, kIOHIDReportDescriptorKey, kIOHIDTransportKey, kIOHIDVendorIDKey,
    kIOReturnSuccess, kIOReturnUnsupported,
};

/// The `VendorID` property of OpenLogi's own virtual devices: Apple's USB
/// vendor ID, which Karabiner-Elements' virtual keyboard reports too.
/// Built-in keyboards on the FIFO transport report vendor and product ID 0,
/// and tools that tell keyboards apart by these IDs, Karabiner-Elements
/// among them, take a device without IDs for the built-in keyboard. Not
/// Logitech's ID, which `openlogi-hid` would open as a HID++ candidate.
pub(crate) const VENDOR_ID: u16 = 0x05ac;

/// The `ProductID` property of OpenLogi's own virtual devices, "OL" in
/// ASCII. No Apple product in the USB ID database and no macOS driver
/// personality uses it, so each device keeps the generic HID driver for its
/// usage instead of an Apple keyboard driver. The devices differ in their
/// `Product` property and report descriptor, which is what the hook and HID
/// clients read.
pub(crate) const PRODUCT_ID: u16 = 0x4f4c;

/// Who a device says it is.
pub(crate) struct Identity {
    /// The `Product` property, the name hosts show.
    pub(crate) product: &'static str,
    /// The `VendorID` property.
    pub(crate) vendor_id: u16,
    /// The `ProductID` property.
    pub(crate) product_id: u16,
    /// The `Transport` property, or `None` to leave it out. Hosts that drive
    /// a known controller pick its report format by transport.
    pub(crate) transport: Option<&'static CStr>,
}

/// Where a scheduled device delivers the output reports a host writes to
/// it: the report ID and the report as the host wrote it. Called on the
/// device's own dispatch queue, one report at a time.
pub(crate) type OutputSink = Box<dyn Fn(u32, &[u8]) + Send + 'static>;

/// A created virtual HID device; dropping it removes the device.
pub(crate) struct HidUserDevice {
    device: CFRetained<IOHIDUserDevice>,
    /// The queue the device is scheduled on, or `None` when it is not and
    /// so was never activated and needs no cancelling.
    queue: Option<DispatchRetained<DispatchQueue>>,
}

// SAFETY: `IOHIDUserDevice` is a CoreFoundation object, whose retain and
// release are thread-safe. A scheduled device calls its blocks on its own
// queue and takes input reports from any thread, an unscheduled one has no
// thread affinity at all, and each owner's mutex gives one thread at a time
// access to the value. The queue is a dispatch object, which is thread-safe.
unsafe impl Send for HidUserDevice {}

impl HidUserDevice {
    /// Create a HID device with `descriptor` as its report descriptor,
    /// never scheduled on a queue. `None` when the system refuses, as it
    /// does for a process without the
    /// `com.apple.developer.hid.virtual.device` entitlement.
    pub(crate) fn create(identity: &Identity, descriptor: &[u8]) -> Option<Self> {
        let device = create_device(identity, descriptor, 0)?;
        Some(Self {
            device,
            queue: None,
        })
    }

    /// Create a HID device with `descriptor` as its report descriptor that
    /// hands every output report a host writes to it to `on_output`. `None`
    /// when the system refuses, as [`create`](Self::create) does.
    ///
    /// The kernel device appears only once the report block is in place, so
    /// no host's first write is lost.
    pub(crate) fn create_with_output(
        identity: &Identity,
        descriptor: &[u8],
        on_output: OutputSink,
    ) -> Option<Self> {
        let device = create_device(
            identity,
            descriptor,
            IOHIDUserDeviceOptions::CreateOnActivate.0,
        )?;
        let queue = DispatchQueue::new("org.openlogi.inject.hid-user-device", None);
        let set_report = RcBlock::new(
            move |kind: IOHIDReportType,
                  id: u32,
                  report: NonNull<u8>,
                  length: CFIndex|
                  -> IOReturn {
                if kind != IOHIDReportType::Output {
                    return kIOReturnUnsupported.cast_signed();
                }
                let Ok(length) = usize::try_from(length) else {
                    return kIOReturnUnsupported.cast_signed();
                };
                // SAFETY: the device hands the block a buffer of `length`
                // bytes that stays valid for the duration of the call.
                let report = unsafe { std::slice::from_raw_parts(report.as_ptr(), length) };
                on_output(id, report);
                kIOReturnSuccess
            },
        );
        // The device keeps its last reference until cancelling has finished,
        // as its documentation requires: the cancel handler owns it.
        let retired = Cell::new(Some(device.clone()));
        let cancelled = RcBlock::new(move || drop(retired.take()));
        // SAFETY: both blocks are valid for the call and the device copies
        // them; the queue is serial and outlives the device's use of it,
        // since the device retains it. Registering happens before
        // activation, and the queue is set exactly once, as required.
        unsafe {
            device.register_set_report_block(RcBlock::as_ptr(&set_report));
            device.set_dispatch_queue(&queue);
            device.set_cancel_handler(RcBlock::as_ptr(&cancelled));
        }
        device.activate();
        Some(Self {
            device,
            queue: Some(queue),
        })
    }

    /// Deliver one input report, timestamped now. `Err` carries the
    /// `IOReturn` the device rejected it with.
    #[expect(
        clippy::cast_possible_wrap,
        reason = "an input report is at most a few dozen bytes long, far below CFIndex::MAX"
    )]
    pub(crate) fn handle_report(&self, report: &[u8]) -> Result<(), i32> {
        let length = report.len() as CFIndex;
        // SAFETY: reads the system's monotonic clock and has no preconditions.
        let timestamp = unsafe { mach2::mach_time::mach_absolute_time() };
        // SAFETY: `report` is a live buffer of `length` bytes for the duration
        // of the call, which only reads it (the C parameter is
        // `const uint8_t *`).
        let status = unsafe {
            self.device.handle_report_with_time_stamp(
                timestamp,
                NonNull::from(report).cast(),
                length,
            )
        };
        if status == kIOReturnSuccess {
            Ok(())
        } else {
            Err(status)
        }
    }
}

impl Drop for HidUserDevice {
    fn drop(&mut self) {
        if self.queue.is_some() {
            // The cancel handler then releases the device's last reference.
            self.device.cancel();
        }
    }
}

/// Create the kernel-side device, unscheduled, with `options`.
fn create_device(
    identity: &Identity,
    descriptor: &[u8],
    options: u32,
) -> Option<CFRetained<IOHIDUserDevice>> {
    let properties = properties(identity, descriptor)?;
    // SAFETY: `properties` maps each key to the type its key documents;
    // `None` selects the default allocator.
    unsafe { IOHIDUserDevice::with_properties(None, properties.as_opaque(), options) }
}

/// The properties a device is created with: its report descriptor as
/// `CFData`, its product name and transport as `CFString`s, and its vendor
/// and product IDs as `CFNumber`s.
pub(super) fn properties(
    identity: &Identity,
    descriptor: &[u8],
) -> Option<CFRetained<CFDictionary<CFString, CFType>>> {
    let descriptor_key = key(kIOHIDReportDescriptorKey)?;
    let product_key = key(kIOHIDProductKey)?;
    let vendor_id_key = key(kIOHIDVendorIDKey)?;
    let product_id_key = key(kIOHIDProductIDKey)?;
    let descriptor = CFData::from_bytes(descriptor);
    let product = CFString::from_str(identity.product);
    let vendor_id = CFNumber::new_i32(i32::from(identity.vendor_id));
    let product_id = CFNumber::new_i32(i32::from(identity.product_id));
    let mut keys = vec![descriptor_key, product_key, vendor_id_key, product_id_key];
    let mut values: Vec<CFRetained<CFType>> = vec![
        descriptor.into(),
        product.into(),
        vendor_id.into(),
        product_id.into(),
    ];
    if let Some(transport) = identity.transport {
        keys.push(key(kIOHIDTransportKey)?);
        values.push(key(transport)?.into());
    }
    let keys: Vec<&CFString> = keys.iter().map(|key| &**key).collect();
    let values: Vec<&CFType> = values.iter().map(|value| &**value).collect();
    Some(CFDictionary::from_slices(&keys, &values))
}

/// A HID property key or value as a `CFString`.
fn key(name: &CStr) -> Option<CFRetained<CFString>> {
    name.to_str().ok().map(CFString::from_str)
}
