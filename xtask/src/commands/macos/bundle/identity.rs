//! The macOS identity a bundle carries: `CFBundleIdentifier` plus the name
//! macOS lists it under.
//!
//! macOS keys TCC grants (Accessibility, Input Monitoring) to a bundle's code
//! identity, and `openlogi_core::paths` keys the config profile to that
//! identifier's suffix. A shipped bundle wearing the dev identity therefore
//! voids every existing permission grant *and* reads a different config
//! directory — which is what releases 0.6.24–0.6.26 did, because the identity
//! was a side effect of which command happened to produce the bundle.
//!
//! So it is never inferred: [`stamp`] writes the chosen [`Channel`]'s identity
//! over every component, and [`verify`] reads it back before anything signs,
//! packages or notarizes the result.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use clap::ValueEnum;
use openlogi_core::brand;
use strum::{Display, VariantArray};

use crate::icon::macos::ICON_NAME;
use crate::support::info_plist::{read_plist_string, stamp_plist_strings};

/// Which identity family a bundle carries.
///
/// `Display` renders the same spelling `--channel` accepts: clap renders the
/// flag's default through it and parses the result back.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum, Display)]
#[strum(serialize_all = "kebab-case")]
pub(crate) enum Channel {
    /// What ships. Users' permission grants and config directory are keyed to it.
    Production,
    /// Local builds. Both the identifier and the name are suffixed, so a local
    /// bundle can never claim a shipped grant and System Settings shows which
    /// of the two installed copies a row belongs to.
    Dev,
}

/// The running process derives its config directory, socket and service label
/// from the identifiers packaging stamps.
impl From<Channel> for openlogi_core::paths::Profile {
    fn from(channel: Channel) -> Self {
        match channel {
            Channel::Production => Self::Production,
            Channel::Dev => Self::Dev,
        }
    }
}

/// `VariantArray` supplies `VARIANTS`, so every pass over the bundle covers a
/// newly added component without anyone remembering to extend a list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Display, VariantArray)]
pub(crate) enum Component {
    #[strum(serialize = "app")]
    App,
    #[strum(serialize = "agent helper")]
    Agent,
    #[strum(serialize = "overlay helper")]
    Overlay,
}

impl Component {
    /// `None` is the app itself.
    fn helper(self) -> Option<brand::Helper> {
        match self {
            Self::App => None,
            Self::Agent => Some(brand::Helper::Agent),
            Self::Overlay => Some(brand::Helper::Overlay),
        }
    }

    /// `None` is the app itself. The spellings are [`brand::Helper`]'s: the GUI and
    /// the agent look the helpers up by the same names at runtime.
    pub(crate) fn nested_bundle_dir(self, channel: Channel) -> Option<String> {
        let helper = self.helper()?;
        Some(match channel {
            Channel::Production => helper.bundle_dir(),
            Channel::Dev => helper.dev_bundle_dir(),
        })
    }

    pub(crate) fn root(self, app: &Path, channel: Channel) -> PathBuf {
        self.nested_bundle_dir(channel)
            .map_or_else(|| app.to_path_buf(), |nested| app.join(nested))
    }

    pub(crate) fn info_plist(self, app: &Path, channel: Channel) -> PathBuf {
        self.root(app, channel).join("Contents/Info.plist")
    }

    pub(crate) fn icon(self, app: &Path, channel: Channel) -> PathBuf {
        self.root(app, channel)
            .join(format!("Contents/Resources/{ICON_NAME}.icns"))
    }

    /// The identity macOS ties existing grants to.
    fn production(self) -> Identity {
        let (bundle_id, name) = match self.helper() {
            None => (brand::APP_ID, brand::APP_NAME),
            Some(helper) => (helper.bundle_id(), helper.display_name()),
        };
        Identity {
            bundle_id: bundle_id.to_owned(),
            name: name.to_owned(),
        }
    }
}

pub(crate) struct Identity {
    /// What TCC and the config profile key off.
    pub(crate) bundle_id: String,
    /// What System Settings lists.
    pub(crate) name: String,
}

impl Channel {
    /// The dev family is the shipped one suffixed on both halves, so the two
    /// families cannot collide.
    pub(crate) fn identity(self, component: Component) -> Identity {
        let production = component.production();
        match self {
            Self::Production => production,
            Self::Dev => Identity {
                bundle_id: brand::dev_id(&production.bundle_id),
                name: brand::dev_name(&production.name),
            },
        }
    }
}

pub(crate) fn identity_entries(identity: &Identity) -> [(&str, &str); 3] {
    [
        ("CFBundleIdentifier", identity.bundle_id.as_str()),
        ("CFBundleName", identity.name.as_str()),
        ("CFBundleDisplayName", identity.name.as_str()),
    ]
}

/// Runs before codesigning, which seals the `Info.plist` it stamps. Callers
/// pass [`Component::VARIANTS`] unless they deliberately assembled a partial
/// bundle — `xtask macos dev-bundle` does when the developer asked it not to
/// embed the helpers.
pub(crate) fn stamp(app: &Path, channel: Channel, components: &[Component]) -> Result<()> {
    println!("==> bundle identity ({channel})");
    for &component in components {
        let identity = channel.identity(component);
        stamp_plist_strings(
            &component.info_plist(app, channel),
            &identity_entries(&identity),
        )?;
        println!(
            "    {component}: {} ({})",
            identity.bundle_id, identity.name
        );
    }
    Ok(())
}

/// This is the gate a distribution artifact passes before it is signed or
/// packaged, so a bundle built for local use can never be shipped by mistake.
pub(crate) fn verify(app: &Path, channel: Channel, components: &[Component]) -> Result<()> {
    for &component in components {
        let expected = channel.identity(component);
        let plist = component.info_plist(app, channel);
        for (key, want) in identity_entries(&expected) {
            let found = read_plist_string(&plist, key)?;
            if found.as_deref() != Some(want) {
                bail!(
                    "{component}: {key} is {found:?}, expected {want:?} on the {channel} channel ({})",
                    plist.display()
                );
            }
        }
    }
    Ok(())
}

/// No surface that lists OpenLogi's processes — System Settings' privacy panes,
/// Login Items — may show a blank icon for one of them.
pub(crate) fn verify_icons(app: &Path, channel: Channel, components: &[Component]) -> Result<()> {
    for &component in components {
        let icon = component.icon(app, channel);
        if !icon.is_file() {
            bail!(
                "{component}: missing the shared app icon at {}",
                icon.display()
            );
        }
        let plist = component.info_plist(app, channel);
        let declared = read_plist_string(&plist, "CFBundleIconFile")?;
        if declared
            .as_deref()
            .map(|file| file.trim_end_matches(".icns"))
            != Some(ICON_NAME)
        {
            bail!(
                "{component}: CFBundleIconFile is {declared:?}, expected {ICON_NAME:?} ({})",
                plist.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
