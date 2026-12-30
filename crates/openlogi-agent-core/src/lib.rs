//! Extracted from `openlogi-desktop` so the always-on agent process can own the
//! input/device path without linking gpui.
//!
//! The IPC wire contract lives in `openlogi-ipc`, and the pure helpers shared
//! with the GUI live in `openlogi-core` — splitting those out of this crate is
//! what keeps the GUI from linking `openlogi-hid`/`hidpp`/`async-hid`.

pub mod action_ring;
pub mod backlight_overlay;
pub mod capture_plan;
mod dpi;
pub mod event_monitor;
pub mod flow;
pub mod hardware;
pub mod lock_keys;
pub mod notices;
pub mod observable;
pub mod orchestrator;
pub mod pointer_speed;
pub mod receiver_access;
pub mod runtime;
#[cfg(test)]
mod test_support;
pub mod watchers;

pub use dpi::{DpiCycleState, DpiCycles};
pub use pointer_speed::PointerSpeeds;
