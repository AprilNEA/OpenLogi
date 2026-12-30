//! Hardware identities needed on both sides of dependency boundaries. Protocol
//! encoding, host I/O, and runtime capabilities stay with their owning crates.

#![no_std]
#![deny(missing_docs)]
#![deny(rustdoc::bare_urls)]
#![deny(rustdoc::broken_intra_doc_links)]

pub mod camera;
pub mod g600;
pub mod headset;
pub mod keypad;
pub mod litra;
pub mod receiver;

/// Logitech's USB/Bluetooth vendor ID.
pub const LOGITECH_VENDOR_ID: u16 = 0x046d;
