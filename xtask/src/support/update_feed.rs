//! `macos package` stamps the Sparkle feed URL into the bundle's `Info.plist`,
//! and `release channels` writes the feed that URL names; both derive it here,
//! so the feed an installed app reads and the file a release uploads cannot
//! drift apart.

use openlogi_core::update_feed::UpdateChannel;

use crate::support::release_tag::ReleaseTag;

/// Every bundle reads the Sparkle feeds in this channel's directory, whatever
/// channel it follows: Sparkle filters a beta item by its `sparkle:channel`,
/// not by feed URL.
pub(crate) const APPCAST_CHANNEL: UpdateChannel = UpdateChannel::Stable;

/// Relative to the root of the update host.
pub(crate) const RELEASES_DIR: &str = "releases";

pub(crate) const RECORD_DIR_NAME: &str = "feed";

pub(crate) const BASE_URL_ENV: &str = "OPENLOGI_UPDATE_BASE_URL";

/// Sparkle's base64 EdDSA public key (`SUPublicEDKey`), as its `generate_keys`
/// prints it. Not a secret.
pub(crate) const SPARKLE_PUBLIC_KEY_ENV: &str = "OPENLOGI_SPARKLE_PUBLIC_ED_KEY";

/// `LSMinimumSystemVersion` of the shipped bundle.
pub(crate) const MACOS_MINIMUM_OS_VERSION: &str = "13.0";

/// Each architecture ships its own DMG, so each reads its own Sparkle feed: a
/// single feed could only offer one of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, strum::VariantArray)]
pub(crate) enum MacArch {
    Arm64,
    X86_64,
}

impl MacArch {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Arm64 => "arm64",
            Self::X86_64 => "x86_64",
        }
    }

    pub(crate) fn host() -> Option<Self> {
        match std::env::consts::ARCH {
            "aarch64" => Some(Self::Arm64),
            "x86_64" => Some(Self::X86_64),
            _ => None,
        }
    }

    pub(crate) fn of_dmg(file_name: &str) -> Option<Self> {
        let (_, arch) = file_name.strip_suffix(".dmg")?.rsplit_once("-macos-")?;
        match arch {
            "arm64" => Some(Self::Arm64),
            "x86_64" => Some(Self::X86_64),
            _ => None,
        }
    }

    pub(crate) fn appcast_file_name(self) -> String {
        format!("appcast-{}.xml", self.as_str())
    }
}

pub(crate) fn appcast_url(base_url: &str, arch: MacArch) -> String {
    format!(
        "{}/{}",
        APPCAST_CHANNEL.dir_url(base_url),
        arch.appcast_file_name()
    )
}

/// Relative to the root of the update host. Its files never change once
/// uploaded.
pub(crate) fn release_dir(tag: &ReleaseTag) -> String {
    format!("{RELEASES_DIR}/{tag}")
}

pub(crate) fn release_url(base_url: &str, tag: &ReleaseTag) -> String {
    format!("{}/{}", base_url.trim_end_matches('/'), release_dir(tag))
}

/// Relative to the root of the update host.
pub(crate) fn record_dir(tag: &ReleaseTag) -> String {
    format!("{}/{RECORD_DIR_NAME}", release_dir(tag))
}

pub(crate) fn record_url(base_url: &str, tag: &ReleaseTag) -> String {
    format!("{}/{RECORD_DIR_NAME}", release_url(base_url, tag))
}

pub(crate) fn release_page_url(tag: &ReleaseTag) -> String {
    format!("https://github.com/AprilNEA/OpenLogi/releases/tag/{tag}")
}

#[cfg(test)]
mod tests;
