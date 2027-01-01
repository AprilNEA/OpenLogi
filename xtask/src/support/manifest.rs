use std::path::Path;

use anyhow::{Context as _, Result};
use serde::Deserialize;

/// Read from disk rather than baked in with `env!("CARGO_PKG_VERSION")`: the
/// release-plz workflow builds this binary on `master` and runs it against a
/// checked-out release branch, where the version is the bumped one.
#[derive(Deserialize)]
pub(crate) struct WorkspacePackage {
    pub(crate) version: semver::Version,
    /// The `msrv` CI job pins `RUSTUP_TOOLCHAIN` to it.
    #[serde(rename = "rust-version")]
    pub(crate) rust_version: String,
}

#[derive(Deserialize)]
struct Manifest {
    workspace: Workspace,
}

#[derive(Deserialize)]
struct Workspace {
    package: WorkspacePackage,
}

pub(crate) fn workspace_package(root: &Path) -> Result<WorkspacePackage> {
    let path = root.join("Cargo.toml");
    let text = fs_err::read_to_string(&path)?;
    parse_workspace_package(&text).with_context(|| format!("parsing {}", path.display()))
}

pub(crate) fn parse_workspace_package(text: &str) -> Result<WorkspacePackage> {
    let manifest: Manifest = toml::from_str(text).context("parsing workspace manifest")?;
    Ok(manifest.workspace.package)
}
