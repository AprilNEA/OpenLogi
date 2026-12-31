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

const ARM64_TRIPLE: &str = "aarch64-apple-darwin";
const X86_64_TRIPLE: &str = "x86_64-apple-darwin";

/// Each architecture ships its own DMG, so each reads its own Sparkle feed: a
/// single feed could only offer one of the two.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum, strum::VariantArray)]
pub(crate) enum MacArch {
    #[value(name = ARM64_TRIPLE)]
    Arm64,
    #[value(name = X86_64_TRIPLE)]
    X86_64,
}

impl MacArch {
    pub(crate) fn triple(self) -> &'static str {
        match self {
            Self::Arm64 => ARM64_TRIPLE,
            Self::X86_64 => X86_64_TRIPLE,
        }
    }

    pub(crate) fn dmg_name(self, tag: &ReleaseTag) -> String {
        format!("OpenLogi-{tag}-macos-{}.dmg", self.as_str())
    }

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

/// An architecture's payload cannot be confused with its sibling by position.
#[derive(Debug)]
pub(crate) struct PerArch<T> {
    pub(crate) arm64: T,
    pub(crate) x86_64: T,
}

impl<T> PerArch<T> {
    pub(crate) fn try_from_fn<E>(mut f: impl FnMut(MacArch) -> Result<T, E>) -> Result<Self, E> {
        Ok(Self {
            arm64: f(MacArch::Arm64)?,
            x86_64: f(MacArch::X86_64)?,
        })
    }

    pub(crate) fn get(&self, arch: MacArch) -> &T {
        match arch {
            MacArch::Arm64 => &self.arm64,
            MacArch::X86_64 => &self.x86_64,
        }
    }
}

impl<T> IntoIterator for PerArch<T> {
    type Item = (MacArch, T);
    type IntoIter = std::array::IntoIter<Self::Item, 2>;

    fn into_iter(self) -> Self::IntoIter {
        [(MacArch::Arm64, self.arm64), (MacArch::X86_64, self.x86_64)].into_iter()
    }
}

/// Root of the update host, distinct from a release or channel URL.
#[derive(Clone, Debug)]
pub(crate) struct UpdateHost(String);

impl From<&str> for UpdateHost {
    fn from(base_url: &str) -> Self {
        Self(base_url.trim_end_matches('/').to_owned())
    }
}

impl std::str::FromStr for UpdateHost {
    type Err = std::convert::Infallible;

    fn from_str(base_url: &str) -> Result<Self, Self::Err> {
        Ok(Self::from(base_url))
    }
}

impl UpdateHost {
    pub(crate) fn appcast_url(&self, arch: MacArch) -> String {
        format!(
            "{}/{}",
            APPCAST_CHANNEL.dir_url(&self.0),
            arch.appcast_file_name()
        )
    }

    pub(crate) fn release_url(&self, tag: &ReleaseTag) -> String {
        format!("{}/{}", self.0, release_dir(tag))
    }

    pub(crate) fn record_url(&self, tag: &ReleaseTag) -> String {
        format!("{}/{RECORD_DIR_NAME}", self.release_url(tag))
    }
}

/// Relative to the root of the update host. Its files never change once
/// uploaded.
pub(crate) fn release_dir(tag: &ReleaseTag) -> String {
    format!("{RELEASES_DIR}/{tag}")
}

/// Relative to the root of the update host.
pub(crate) fn record_dir(tag: &ReleaseTag) -> String {
    format!("{}/{RECORD_DIR_NAME}", release_dir(tag))
}

pub(crate) fn release_page_url(tag: &ReleaseTag) -> String {
    format!("{}/releases/tag/{tag}", openlogi_core::brand::REPO_URL)
}

#[cfg(test)]
mod tests;
