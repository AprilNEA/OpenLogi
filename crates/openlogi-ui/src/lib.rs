//! Only what both GPUI processes genuinely link belongs here. The overlay is a
//! pure IPC client with no settings UI, and this crate is what keeps that true:
//! it depends on `gpui` but not on `gpui-component`, so nothing the settings
//! app pulls in can reach the overlay through the back door.
//!
//! The agent links it with the default `gpui` feature off: it only reads the
//! embedded glyph bytes ([`action_icons::embedded_icon`]). With the `lucide`
//! feature it also embeds the Lucide catalog a user picks a key's symbol from;
//! the agent and the settings app enable it, the overlay does not.

pub mod action_icons;
#[cfg(feature = "gpui")]
pub mod color;
#[cfg(feature = "lucide")]
pub mod lucide;
