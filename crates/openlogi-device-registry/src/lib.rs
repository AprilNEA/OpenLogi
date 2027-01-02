//! Hardware identities shared across OpenLogi's protocol, device, and host
//! layers.
//!
//! This crate records facts needed on both sides of dependency boundaries:
//! exact USB/HID identities, marketed product families, protocol families,
//! driver families, and asset-registry model IDs. Protocol encoding, host I/O,
//! and runtime capabilities stay with their owning crates.

#![no_std]
#![deny(missing_docs)]
#![deny(rustdoc::bare_urls)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod camera;
pub mod g600;
pub mod headset;
pub mod keypad;
pub mod litra;
pub mod microphone;
pub mod receiver;

/// Logitech's USB/Bluetooth vendor ID.
pub const LOGITECH_VENDOR_ID: u16 = 0x046d;

/// A USB vendor and product identity, with named components at API boundaries.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct UsbId {
    /// USB vendor ID.
    pub vendor: u16,
    /// USB product ID within the vendor's namespace.
    pub product: u16,
}

impl UsbId {
    /// A product in Logitech's USB vendor namespace.
    #[must_use]
    pub const fn logitech(product: u16) -> Self {
        Self {
            vendor: LOGITECH_VENDOR_ID,
            product,
        }
    }
}

/// A HID collection's usage, with its ID scoped to its usage page.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct HidUsage {
    /// HID usage page.
    pub page: u16,
    /// HID usage ID within the page.
    pub id: u16,
}
