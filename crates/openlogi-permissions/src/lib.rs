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
//! Access is device-file permissions rather than consent dialogs: write to
//! `/dev/uinput` (the evdev/uinput hook's virtual devices) and read/write to
//! `/dev/hidraw*` (HID++ to the Bolt receiver or a direct connection). Both
//! come from the OpenLogi udev rules, which the `udev` module installs on
//! request — the one remedy here that changes the system, and only when the
//! user asks.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
pub mod udev;

#[cfg(test)]
#[cfg(target_os = "linux")]
mod tests;

/// Whether this process can observe host-wide camera use for camera-linked
/// light automation. macOS and native Linux with procfs can; a Flatpak
/// sandbox cannot, because its private PID namespace hides other
/// applications' camera clients. Other platforms have no camera-use
/// provider.
#[must_use]
pub fn camera_use_observable() -> bool {
    static OBSERVABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OBSERVABLE.get_or_init(|| {
        #[cfg(target_os = "macos")]
        {
            true
        }
        #[cfg(target_os = "linux")]
        {
            !udev::in_flatpak() && std::path::Path::new("/proc").is_dir()
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            false
        }
    })
}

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

/// No-op: Linux has no pane to open — the udev-rules guide is shown inline in
/// the Settings window instead.
#[cfg(not(target_os = "macos"))]
pub fn open_pane(_permission: Permission) {}
