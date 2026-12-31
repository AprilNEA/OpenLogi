//! macOS ties an Accessibility or Input-Monitoring grant to the bundle's
//! designated requirement, which for a development certificate pins the leaf
//! cert. Signing the dev bundles with a *different* certificate therefore
//! silently voids every permission the developer granted them — and
//! `security find-identity` returns no guaranteed order, so picking the first
//! line is exactly how that happens on a machine with more than one Apple
//! Development identity.
//!
//! So the choice is remembered, outside `target/`: `cargo clean` wipes the
//! bundle but not the grants. It changes only when the remembered certificate
//! has left the keychain — an annual rotation — and that case is announced
//! rather than left looking like a mystery.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use openlogi_core::paths;
use xshell::{Shell, cmd};

const DEVELOPMENT: &str = "Apple Development:";

pub(super) enum Signing {
    /// Grants survive a rebuild.
    Identity(String),
    /// Ad-hoc signatures are identified by their own hash, so every rebuild is a
    /// new identity and the grants go with it.
    AdHoc,
    Skipped,
}

impl Signing {
    /// `codesign` rewrites the Mach-O in place, and a hardlink would corrupt
    /// Cargo's own artifact behind its back.
    pub(super) const fn rewrites_binaries(&self) -> bool {
        !matches!(self, Self::Skipped)
    }

    /// `targets` lists nested helpers before the app that seals them, since an
    /// outer signature covers what is already inside.
    pub(super) fn run(&self, targets: &[PathBuf]) -> Result<()> {
        let identity = match self {
            Self::Identity(identity) => identity.as_str(),
            Self::AdHoc => "-",
            Self::Skipped => return Ok(()),
        };
        let sh = Shell::new()?;
        for target in targets {
            cmd!(
                sh,
                "codesign --force --sign {identity} --timestamp=none {target}"
            )
            .run()?;
        }
        Ok(())
    }
}

/// `app` is consulted when nothing is remembered yet: an existing bundle is
/// itself a record of the choice, and the one the current grants are tied to,
/// so inheriting it means introducing the state file cannot be the thing that
/// voids them.
pub(super) fn resolve(app: &Path) -> Result<Signing> {
    if std::env::var("OPENLOGI_DEV_CODESIGN").as_deref() == Ok("0") {
        return Ok(Signing::Skipped);
    }
    if let Ok(pinned) = std::env::var("OPENLOGI_DEV_CODESIGN_IDENTITY")
        && !pinned.trim().is_empty()
    {
        return Ok(Signing::Identity(pinned));
    }

    if let Some(identity) = development_identity(app)? {
        Ok(Signing::Identity(identity))
    } else {
        println!(
            "note: no Apple Development identity found — signing the dev bundle ad-hoc.\n      \
             Ad-hoc signatures are identified by their hash, so macOS voids the dev\n      \
             build's Accessibility grant on every rebuild."
        );
        Ok(Signing::AdHoc)
    }
}

/// Both dev bundle paths share the remembered certificate, regardless of the
/// order `security find-identity` returns identities in.
pub(in crate::commands::macos) fn development_identity(app: &Path) -> Result<Option<String>> {
    let available = development_identities()?;
    let Some(first) = available.first() else {
        return Ok(None);
    };

    let remembered = read_remembered()?.or_else(|| signed_with(app));
    if let Some(kept) = remembered.as_ref().filter(|it| available.contains(it)) {
        remember(kept)?;
        return Ok(Some(kept.clone()));
    }

    if let Some(gone) = remembered {
        println!(
            "warning: the dev signing certificate changed.\n\n  \
             was: {gone}\n  now: {first}\n\n\
             macOS ties Accessibility and Input Monitoring grants to the signing\n\
             certificate, so the permissions you gave the dev build no longer apply.\n\
             Clear the stale entries and grant them once more:\n\n  \
             tccutil reset Accessibility {agent}\n  tccutil reset ListenEvent {agent}\n\n\
             Pin a specific certificate with OPENLOGI_DEV_CODESIGN_IDENTITY to stop this.",
            agent = openlogi_core::brand::dev_id(openlogi_core::brand::AGENT_ID),
        );
    } else if available.len() > 1 {
        println!(
            "note: several Apple Development identities are available; using \"{first}\".\n      \
             Set OPENLOGI_DEV_CODESIGN_IDENTITY to choose a different one — switching\n      \
             voids the dev build's Accessibility grant."
        );
    }
    remember(first)?;
    Ok(Some(first.clone()))
}

/// Sorted so that even a first run on a fresh machine is deterministic.
fn development_identities() -> Result<Vec<String>> {
    let sh = Shell::new()?;
    let Ok(output) = cmd!(sh, "security find-identity -v -p codesigning").read() else {
        return Ok(Vec::new());
    };
    let mut identities: Vec<String> = output
        .lines()
        .filter_map(|line| {
            let (_, quoted) = line.split_once('"')?;
            let (identity, _) = quoted.split_once('"')?;
            identity
                .starts_with(DEVELOPMENT)
                .then(|| identity.to_owned())
        })
        .collect();
    identities.sort_unstable();
    Ok(identities)
}

fn signed_with(app: &Path) -> Option<String> {
    let sh = Shell::new().ok()?;
    // `codesign -d` writes its report to stderr, which `read_stderr` collects.
    let report = cmd!(sh, "codesign -dv --verbose=2 {app}")
        .ignore_status()
        .read_stderr()
        .ok()?;
    report
        .lines()
        .filter_map(|line| line.strip_prefix("Authority="))
        .find(|authority| authority.starts_with(DEVELOPMENT))
        .map(str::to_owned)
}

/// Under the dev profile's config directory, which `cargo clean` does not
/// touch.
fn state_path() -> Result<PathBuf> {
    Ok(paths::config_dir_for(super::CHANNEL.into())
        .context("resolving the dev profile's config directory")?
        .join("codesign-identity"))
}

fn read_remembered() -> Result<Option<String>> {
    let path = state_path()?;
    match fs_err::read_to_string(&path) {
        Ok(contents) => Ok(Some(contents.trim().to_owned()).filter(|it| !it.is_empty())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn remember(identity: &str) -> Result<()> {
    let path = state_path()?;
    if let Some(parent) = path.parent() {
        fs_err::create_dir_all(parent)?;
    }
    fs_err::write(&path, identity)?;
    Ok(())
}
