//! macOS is the pipeline that exists ([`macos::AppBundle`]). The other two get
//! their icons without a build step today: Windows embeds
//! `design/icon/openlogi.ico` into each executable through its build script,
//! and Linux installs `design/icon/openlogi.png` from
//! `packaging/linux/nfpm.yaml`. When either grows one — a per-variant `.ico`, a
//! hicolor tree — it implements [`IconPipeline`] rather than inventing its own
//! vocabulary.

pub(crate) mod macos;

use std::path::Path;

use anyhow::Result;

/// The app persists the user's choice, so the build and the running app have to
/// agree on which icons exist and what each is called. How they are made is the
/// platform's business, not the type's: macOS compiles an Icon Composer
/// document, Windows would want a `.ico`.
pub(crate) use openlogi_core::config::AppIcon;

pub(crate) trait IconPipeline {
    fn compile(&self) -> Result<()>;

    fn install(&self, package: &Path) -> Result<()>;

    /// A picker offering an icon must never point at a file that is not there.
    fn verify(&self, package: &Path) -> Result<()>;
}
