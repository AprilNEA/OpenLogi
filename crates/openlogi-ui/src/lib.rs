//! Only what both GPUI processes genuinely link belongs here. The overlay is a
//! pure IPC client with no settings UI, and this crate is what keeps that true:
//! it depends on `gpui` but not on `gpui-component`, so nothing the settings
//! app pulls in can reach the overlay through the back door.
//!
//! The agent links it with the default `gpui` feature off: it only reads the
//! embedded glyph bytes ([`action_icons::embedded_icon`]).

pub mod action_icons;
#[cfg(feature = "gpui")]
pub mod color;
