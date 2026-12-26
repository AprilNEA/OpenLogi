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
pub mod receiver;

/// Logitech's USB/Bluetooth vendor ID.
pub const LOGITECH_VENDOR_ID: u16 = 0x046d;

/// Whether this is the wired G512 X 75 keyboard.
#[must_use]
pub const fn is_g512_x_75(vendor_id: u16, product_id: u16) -> bool {
    vendor_id == LOGITECH_VENDOR_ID && product_id == 0xc35f
}
