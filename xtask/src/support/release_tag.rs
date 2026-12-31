//! What a release tag says about the release it names, and the version
//! installers compare.
//!
//! release-plz tags a stable release `vX.Y.Z`. The prerelease workflow tags
//! a beta `vX.Y.Z-beta.N` on `master`, without a version bump: `X.Y.Z` is the
//! stable release it leads to, and `N` counts the commits since the stable
//! release before it. Within one stable release's cycle, a later beta has a
//! larger `N`; the count starts again after the next stable release.
//!
//! Every command that reads a release tag parses it here, and
//! [`ReleaseTag::beta`] spells the beta tag `release next-beta` names.

use std::fmt;
use std::str::FromStr;

use anyhow::{Context as _, Result, bail, ensure};
use openlogi_core::update_feed::UpdateChannel;
use semver::Version;

const BETA_PREFIX: &str = "beta.";

pub(crate) const BUILD_VERSION_ENV: &str = "OPENLOGI_BUILD_VERSION";

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct ReleaseTag {
    version: Version,
}

impl ReleaseTag {
    pub(crate) fn from_version(version: &Version) -> Result<Self> {
        Self::parse(&format!("v{version}"))
    }

    /// Git and GitHub lists may include unrelated tags. Keep only release tags,
    /// sorted oldest first with duplicates removed.
    pub(crate) fn list(names: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<Self> {
        let mut tags: Vec<_> = names
            .into_iter()
            .filter_map(|name| Self::parse(name.as_ref()).ok())
            .collect();
        tags.sort_unstable();
        tags.dedup();
        tags
    }

    /// Build metadata and any pre-release identifier but `beta.N` are errors.
    pub(crate) fn parse(tag: &str) -> Result<Self> {
        let Some(version) = tag.strip_prefix('v') else {
            bail!("release tag {tag:?} does not start with `v`");
        };
        let version = Version::parse(version)
            .with_context(|| format!("release tag {tag:?} is not `v` and a semantic version"))?;
        ensure!(
            version.build.is_empty(),
            "release tag {tag:?} carries build metadata; release tags are `vX.Y.Z` or `vX.Y.Z-beta.N`"
        );
        let parsed = Self { version };
        ensure!(
            parsed.version.pre.is_empty() || parsed.beta_number().is_some(),
            "release tag {tag:?} is a pre-release other than `beta.N` with N at least 1"
        );
        Ok(parsed)
    }

    pub(crate) fn beta(release: &Version, number: u64) -> Result<Self> {
        ensure!(
            release.pre.is_empty() && release.build.is_empty(),
            "a beta leads to a stable release, and {release} is not `X.Y.Z`"
        );
        Self::parse(&format!("v{release}-{BETA_PREFIX}{number}"))
    }

    /// `None` also for a tag that is not a release tag.
    pub(crate) fn stable_version(tag: &str) -> Option<Version> {
        Self::parse(tag)
            .ok()
            .filter(|parsed| parsed.channel() == UpdateChannel::Stable)
            .map(|parsed| parsed.version)
    }

    pub(crate) fn channel(&self) -> UpdateChannel {
        if self.version.pre.is_empty() {
            UpdateChannel::Stable
        } else {
            UpdateChannel::Beta
        }
    }

    /// Differs from [`Self::tagged_workspace_version`] for a beta.
    pub(crate) fn version(&self) -> &Version {
        &self.version
    }

    /// `merged_tags` are the tags reachable from the beta. `None` for a stable tag.
    pub(crate) fn beta_base(&self, merged_tags: &[Self]) -> Result<Option<BetaBase>> {
        if self.beta_number().is_none() {
            return Ok(None);
        }
        let tag = merged_tags
            .iter()
            .filter(|merged| merged.channel() == UpdateChannel::Stable)
            .max()
            .with_context(|| {
                format!("no stable release tag is reachable from {self}; a beta follows one")
            })?;
        ensure!(
            tag.version < self.version,
            "{self} does not lead past {tag}, the stable release before it"
        );
        Ok(Some(BetaBase { tag: tag.clone() }))
    }

    /// `merged_tags` are the tags reachable from this one. A stable release skips
    /// betas, so its notes cover every change since the stable release before it; a
    /// beta compares with the release just before it, beta or stable.
    pub(crate) fn notes_base<'a>(&self, merged_tags: &'a [Self]) -> Option<&'a Self> {
        merged_tags
            .iter()
            .filter(|merged| merged.version < self.version)
            .filter(|merged| {
                self.channel() == UpdateChannel::Beta || merged.channel() == UpdateChannel::Stable
            })
            .max()
    }

    /// A stable tag is on release-plz's version bump, so this is the tag's own
    /// version. A beta tags `master` between releases, so it is `base`'s; the
    /// beta's own version is stamped for its build only.
    pub(crate) fn tagged_workspace_version<'a>(
        &'a self,
        base: Option<&'a BetaBase>,
    ) -> &'a Version {
        base.map_or(&self.version, |base| base.tag.version())
    }

    /// `None` when the tagged commit already carries the tag's own version. A
    /// beta's carries the stable release it follows, so its build stamps the beta's
    /// version, and every `CARGO_PKG_VERSION` in it reports the beta.
    pub(crate) fn stamp_version<'a>(&'a self, base: Option<&'a BetaBase>) -> Option<&'a Version> {
        (self.tagged_workspace_version(base) != &self.version).then_some(&self.version)
    }

    /// `N` is at least 1: Sparkle pads a missing field with 0, so `B.0` would equal
    /// `B`.
    fn beta_number(&self) -> Option<u64> {
        let number = self.version.pre.as_str().strip_prefix(BETA_PREFIX)?;
        if number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        number.parse().ok().filter(|number| *number >= 1)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct BetaBase {
    pub(crate) tag: ReleaseTag,
}

impl fmt::Display for ReleaseTag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "v{}", self.version)
    }
}

/// The numeric version installers compare: the bundle's `CFBundleVersion`,
/// which Sparkle orders releases by, and the MSI `ProductVersion`.
///
/// A stable release's build version is its version, `X.Y.Z`. A beta's is
/// `B.N`, where `B` is the stable release before it: `0.8.17-beta.12` after
/// `0.8.16` builds as `0.8.16.12`. That orders after `0.8.16` and before
/// `0.8.17`, so a beta replaces the stable release it follows, and the next
/// stable release replaces the beta.
///
/// Windows Installer ignores the fourth field when it compares versions, so
/// every beta after `B` looks like `B` to it. `OpenLogi.wxs` sets
/// `AllowSameVersionUpgrades` for that reason.
///
/// The order is Sparkle's: field by field, and a version without a fourth
/// field before the same version with one.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct BuildVersion {
    base: [u64; 3],
    beta: Option<u64>,
}

/// Windows Installer's limits on the fields of a `ProductVersion`: major and
/// minor up to 255, build and the fourth field up to 65535.
const MSI_FIELD_LIMITS: [u64; 4] = [255, 255, 65_535, 65_535];

impl BuildVersion {
    /// A beta also needs the stable release it follows and the number of commits
    /// from that release to the beta, which `N` must equal.
    pub(crate) fn of(tag: &ReleaseTag, beta: Option<(&BetaBase, u64)>) -> Result<Self> {
        let build = match (tag.beta_number(), beta) {
            (None, None) => Self {
                base: numeric_fields(tag.version()),
                beta: None,
            },
            (Some(number), Some((base, commits))) => {
                ensure!(
                    number == commits,
                    "{tag} has beta number {number}, but {commits} commits lead from {} to it; a beta's number is that count",
                    base.tag
                );
                Self {
                    base: numeric_fields(base.tag.version()),
                    beta: Some(number),
                }
            }
            (None, Some((base, _))) => {
                bail!(
                    "{tag} is a stable release, so it does not follow {}",
                    base.tag
                )
            }
            (Some(_), None) => {
                bail!("{tag} is a beta; its build version needs the stable release before it")
            }
        };
        build.check_msi_limits()?;
        Ok(build)
    }

    pub(crate) fn ensure_fits(&self, tag: &ReleaseTag) -> Result<()> {
        let tagged = numeric_fields(tag.version());
        match tag.beta_number() {
            None => ensure!(
                *self
                    == Self {
                        base: tagged,
                        beta: None
                    },
                "{tag} is a stable release, so its build version is {}, not {self}",
                Self {
                    base: tagged,
                    beta: None
                }
            ),
            Some(number) => {
                ensure!(
                    self.beta == Some(number),
                    "{tag} is beta {number}, so its build version ends in .{number}, not {self}"
                );
                ensure!(
                    self.base < tagged,
                    "{tag} follows a stable release older than itself, so its build version starts below {}, not {self}",
                    tag.version()
                );
            }
        }
        Ok(())
    }

    fn fields(&self) -> impl Iterator<Item = u64> + '_ {
        self.base.iter().copied().chain(self.beta)
    }

    fn check_msi_limits(&self) -> Result<()> {
        for (field, limit) in self.fields().zip(MSI_FIELD_LIMITS) {
            ensure!(
                field <= limit,
                "build version {self} does not fit an MSI ProductVersion: a field is above {limit}"
            );
        }
        Ok(())
    }
}

fn numeric_fields(version: &Version) -> [u64; 3] {
    [version.major, version.minor, version.patch]
}

impl fmt::Display for BuildVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut fields = self.fields();
        if let Some(first) = fields.next() {
            write!(f, "{first}")?;
        }
        for field in fields {
            write!(f, ".{field}")?;
        }
        Ok(())
    }
}

impl FromStr for BuildVersion {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let fields = text
            .split('.')
            .map(|field| {
                ensure!(
                    !field.is_empty()
                        && field.bytes().all(|byte| byte.is_ascii_digit())
                        && (field == "0" || !field.starts_with('0')),
                    "build version {text:?} has a field that is not a number"
                );
                field
                    .parse()
                    .with_context(|| format!("build version {text:?} has a field out of range"))
            })
            .collect::<Result<Vec<u64>>>()?;
        let build = match fields[..] {
            [major, minor, patch] => Self {
                base: [major, minor, patch],
                beta: None,
            },
            [major, minor, patch, beta] => {
                // Sparkle pads a missing field with 0, so `B.0` would equal `B`.
                ensure!(beta >= 1, "build version {text:?} has a fourth field of 0");
                Self {
                    base: [major, minor, patch],
                    beta: Some(beta),
                }
            }
            _ => bail!("build version {text:?} does not have three or four fields"),
        };
        build.check_msi_limits()?;
        Ok(build)
    }
}

#[cfg(test)]
mod tests;
