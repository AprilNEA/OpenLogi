//! `openlogi gnome-extension`: report and enable the GNOME Shell companion
//! extension that per-app profiles need on GNOME Wayland.
//!
//! The decision lives in [`openlogi_hook`]; this only prints it.

use anyhow::{Context, Result};
use clap::Subcommand;
use openlogi_hook::{BrokenReason, GNOME_EXTENSION_UUID, GnomeExtensionState};

#[derive(Debug, Subcommand)]
pub enum GnomeExtensionCmd {
    /// Show whether the extension is installed, enabled, and loaded.
    Status,
    /// Enable the extension for the current user (a log out and back in may be needed).
    Enable,
}

impl GnomeExtensionCmd {
    /// Run the subcommand. The calls are short blocking `gsettings` and D-Bus
    /// round trips, so no async runtime is involved.
    pub fn run(self) -> Result<()> {
        match self {
            Self::Status => {
                let state = openlogi_hook::gnome_extension_state()
                    .context("could not read the GNOME Shell extension state")?;
                println!("{}", describe(state));
            }
            Self::Enable => {
                let state = openlogi_hook::enable_gnome_extension()
                    .context("could not enable the GNOME Shell extension")?;
                println!("{}", describe(state));
            }
        }
        Ok(())
    }
}

/// One sentence per state, including what the user does next.
fn describe(state: GnomeExtensionState) -> String {
    match state {
        GnomeExtensionState::NotGnome => {
            "Not a GNOME Shell session; the extension is not needed here.".to_owned()
        }
        GnomeExtensionState::NotInstalled => format!(
            "The extension ({GNOME_EXTENSION_UUID}) is not installed. Install the OpenLogi \
             package, or copy it from crates/openlogi-hook/gnome-shell-extension/."
        ),
        GnomeExtensionState::Disabled => {
            "Installed but not enabled. Run `openlogi gnome-extension enable`.".to_owned()
        }
        GnomeExtensionState::UserExtensionsDisabled => {
            "GNOME is set to load no user extensions, so nothing OpenLogi enables will load. \
             Turn user extensions back on (Extensions app, or `gsettings set org.gnome.shell \
             disable-user-extensions false`), then run `openlogi gnome-extension status`."
                .to_owned()
        }
        GnomeExtensionState::Broken(BrokenReason::Error) => format!(
            "GNOME Shell tried to load the extension and it failed. Logging out will not fix \
             this; see `journalctl -b /usr/bin/gnome-shell` or `gnome-extensions info \
             {GNOME_EXTENSION_UUID}`."
        ),
        GnomeExtensionState::Broken(BrokenReason::OutOfDate) => {
            "The extension does not support this GNOME Shell version. Logging out will not fix \
             this; update OpenLogi."
                .to_owned()
        }
        GnomeExtensionState::EnabledNotLoaded => {
            "Enabled, but GNOME Shell has not loaded it yet. Log out and back in; Wayland \
             cannot load a new extension into a running shell."
                .to_owned()
        }
        GnomeExtensionState::Active => {
            "Active: per-app profiles can follow the focused window.".to_owned()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_state_tells_the_user_what_to_do_next() {
        let disabled = describe(GnomeExtensionState::Disabled);
        assert!(disabled.contains("openlogi gnome-extension enable"));
        let pending = describe(GnomeExtensionState::EnabledNotLoaded);
        assert!(pending.contains("Log out"));
        let missing = describe(GnomeExtensionState::NotInstalled);
        assert!(missing.contains(GNOME_EXTENSION_UUID));
    }

    #[test]
    fn states_a_relogin_cannot_fix_do_not_ask_for_one() {
        for state in [
            GnomeExtensionState::Broken(BrokenReason::Error),
            GnomeExtensionState::Broken(BrokenReason::OutOfDate),
            GnomeExtensionState::UserExtensionsDisabled,
        ] {
            let text = describe(state);
            assert!(!text.contains("Log out and back in"), "{state:?}: {text}");
        }
        assert!(
            describe(GnomeExtensionState::UserExtensionsDisabled)
                .contains("disable-user-extensions")
        );
    }
}
