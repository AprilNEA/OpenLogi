//! Privacy-permission status, and the deep links that take a user to the
//! system UI for fixing it.
//!
//! **Reading a status never prompts.** Prompting belongs to whichever process
//! owns the resource: the agent raises the Accessibility prompt because it owns
//! the event tap, and opens HID itself. A prompt from the wrong process records
//! the grant against the wrong code-signing identity (issue #214), so this
//! crate exposes only the non-prompting half plus [`open_pane`] — which is also
//! why no general-purpose macOS permission crate fits: they assume one app
//! asking for itself.
//!
//! ## macOS
//!
//! Two permissions matter: **Accessibility** (the hook's event tap) and **Input
//! Monitoring** (opening HID devices via `IOHIDManager`). **Bluetooth** is
//! surfaced for completeness — OpenLogi reaches BLE mice through `IOHIDManager`,
//! so it usually reads `PermissionStatus::Unknown`.
//!
//! Accessibility status is not read here: the agent owns the tap, so
//! `openlogi_hook::has_accessibility` is the source of truth.
//!
//! ## Linux
//!
//! Access is device-file permissions rather than consent dialogs: read/write to
//! `/dev/uinput` (the evdev/uinput hook's virtual devices) and to `/dev/hidraw*`
//! (HID++ to the Bolt receiver or a direct connection), and read to the mouse's
//! `/dev/input/event*` node (the hook). All come from the OpenLogi udev rules,
//! which the `udev` module installs on request — the one remedy here that
//! changes the system, and only when the user asks.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
pub mod udev;

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests;

/// Tri-state result of a permission query.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PermissionStatus {
    /// The app may use the capability.
    Granted,
    /// The user denied it (or it's restricted).
    Denied,
    /// Not yet determined, or the platform can't report a definite state.
    Unknown,
}

/// A privacy permission with a platform action (deep-link or install guide).
#[derive(Clone, Copy)]
pub enum Permission {
    /// macOS: Accessibility (event tap for button remapping).
    Accessibility,
    /// macOS: Input Monitoring (HID device access via IOHIDManager).
    #[cfg(target_os = "macos")]
    InputMonitoring,
    /// macOS: CoreBluetooth authorization.
    #[cfg(target_os = "macos")]
    Bluetooth,
    /// macOS: Camera (AVFoundation) authorization for the webcam preview.
    #[cfg(target_os = "macos")]
    Camera,
}

#[cfg(target_os = "macos")]
pub use macos::{bluetooth, camera, input_monitoring, open_pane};

#[cfg(target_os = "linux")]
pub use linux::input_device_access;

/// Linux has no pane to open — the udev-rules guide is shown inline in the
/// Settings window instead.
#[cfg(not(target_os = "macos"))]
pub fn open_pane(_permission: Permission) {}
