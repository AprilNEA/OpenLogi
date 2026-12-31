//! Failure is cosmetic — the app keeps the icon it was signed with — never
//! fatal.

use std::path::PathBuf;

use openlogi_core::config::AppIcon;
use tracing::{debug, warn};

/// `openlogi-core` owns the enum and stays platform-free, so the effects live
/// here as an extension trait.
pub trait AppIconExt {
    /// The default touches nothing, so an icon the user pasted on in Finder
    /// survives; any other choice is re-applied every launch because an update
    /// replaces the bundle.
    fn restore(self);

    /// Apply a choice the user just made. Picking the default clears whatever
    /// the bundle is wearing.
    fn apply(self);

    /// `None` outside a bundle that ships the icon.
    #[must_use]
    fn preview(self) -> Option<PathBuf>;
}

impl AppIconExt for AppIcon {
    fn restore(self) {
        if self.is_default() {
            return;
        }
        self.apply();
    }

    fn apply(self) {
        let outcome = if self.is_default() {
            appicon::reset()
        } else {
            let Some(icns) = bundled_icon(self, "icns") else {
                warn!(icon = %self, "the bundle ships no icon by that name; leaving the icon alone");
                return;
            };
            appicon::set(appicon::Icon::File(&icns))
        };
        match outcome {
            Ok(()) => debug!(icon = %self, "app icon applied"),
            Err(error) => warn!(icon = %self, %error, "could not apply the app icon"),
        }
    }

    fn preview(self) -> Option<PathBuf> {
        bundled_icon(self, "png")
    }
}

fn bundled_icon(icon: AppIcon, ext: &str) -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let path = exe
        .parent()?
        .parent()?
        .join("Resources/Icons")
        .join(format!("{icon}.{ext}"));
    path.is_file().then_some(path)
}
