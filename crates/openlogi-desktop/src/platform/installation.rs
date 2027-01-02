//! Read-only installation ownership of the running GUI, not its download history.
//!
//! Detection runs once off the UI thread. A package receipt must identify this
//! executable (or its enclosing app), not merely another installed OpenLogi.
//! Unmarked copies stay unknown; an app bundle is not proof of a DMG download.

#[cfg(any(target_os = "macos", target_os = "windows", test))]
use std::path::Path;

use gpui::{App, Global};

#[cfg(any(target_os = "linux", test))]
mod linux;
#[cfg(any(target_os = "macos", all(test, unix)))]
mod macos;
#[cfg(any(target_os = "windows", test))]
mod windows;

/// Evidence-backed ownership of the currently running copy.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "each host constructs only its own installation sources"
    )
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstallationSource {
    /// A Homebrew receipt and Caskroom back-link identify this app bundle.
    Homebrew(HomebrewCask),
    /// The package database owns this executable as part of `openlogi`.
    LinuxPackage(LinuxPackage),
    /// The resolved executable lives in the Nix store.
    Nix,
    /// The per-user MSI registration points to this executable.
    WindowsMsi,
    /// This copy carries the portable ZIP's explicit distribution marker.
    WindowsPortable,
    /// No matching Homebrew ownership; origin is unknown.
    MacAppBundle,
    /// No supported ownership evidence, unavailable metadata, or conflicting receipts.
    Unknown,
}

/// The supported Homebrew casks, independent of their recorded version.
#[cfg_attr(
    all(not(target_os = "macos"), not(test)),
    expect(
        dead_code,
        reason = "Homebrew variants are constructed on macOS or in tests"
    )
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HomebrewCask {
    /// Distributed by the official Homebrew cask repository.
    Official,
    /// Newest stable release, distributed by `aprilnea/tap`.
    Latest,
    /// Newest release of the beta channel, distributed by `aprilnea/tap`.
    Beta,
}

impl HomebrewCask {
    /// The token Homebrew installs this cask under.
    pub fn token(self) -> &'static str {
        match self {
            Self::Official => "openlogi",
            Self::Latest => "openlogi@latest",
            Self::Beta => "openlogi@beta",
        }
    }
}

/// Linux package database that owns the running executable.
#[cfg_attr(
    all(not(target_os = "linux"), not(test)),
    expect(
        dead_code,
        reason = "Linux package variants are constructed on Linux or in tests"
    )
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxPackage {
    /// Debian-family package registered with dpkg.
    Deb,
    /// RPM package registered with rpm.
    Rpm,
    /// Arch package registered with pacman.
    Arch,
}

/// Pending is distinct from an inconclusive result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installation {
    /// The one-time background probe has not completed yet.
    Detecting,
    /// The probe completed, possibly without conclusive ownership evidence.
    Detected(InstallationSource),
}

impl Global for Installation {}

impl Installation {
    /// Until the startup probe has found the source, any copy may be a
    /// portable one.
    pub(crate) fn installs_updates(self) -> bool {
        !matches!(
            self,
            Self::Detecting | Self::Detected(InstallationSource::WindowsPortable)
        )
    }
}

impl InstallationSource {
    /// Does no network I/O or installation writes.
    pub fn detect() -> Self {
        let Ok(executable) = std::env::current_exe().and_then(std::fs::canonicalize) else {
            return Self::Unknown;
        };
        #[cfg(target_os = "linux")]
        return linux::detect(&executable);
        #[cfg(target_os = "macos")]
        return macos::detect(&executable);
        #[cfg(target_os = "windows")]
        return windows::detect(&executable);
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = executable;
            Self::Unknown
        }
    }
}

/// Publish the installation state and start its one-time, off-main-thread probe.
pub fn install(cx: &mut App) {
    cx.set_global(Installation::Detecting);
    cx.spawn(async move |cx| {
        let source = cx
            .background_executor()
            .spawn(async { InstallationSource::detect() })
            .await;
        tracing::info!(?source, "detected installation source");
        cx.update(|cx| cx.set_global(Installation::Detected(source)));
    })
    .detach();
}

#[cfg(any(target_os = "macos", target_os = "windows", test))]
fn same_path(left: &Path, right: &Path) -> bool {
    match (left.canonicalize(), right.canonicalize()) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A found update must not download before the probe has ruled out a
    /// portable copy.
    #[test]
    fn a_copy_installs_updates_once_the_probe_rules_out_a_portable_one() {
        assert!(!Installation::Detecting.installs_updates());
        assert!(!Installation::Detected(InstallationSource::WindowsPortable).installs_updates());
        for source in [InstallationSource::WindowsMsi, InstallationSource::Unknown] {
            assert!(Installation::Detected(source).installs_updates());
        }
    }
}
