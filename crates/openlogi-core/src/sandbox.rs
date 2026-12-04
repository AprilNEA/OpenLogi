//! Whether this process runs inside an application sandbox.
//!
//! Several Linux integrations take a different route from inside a Flatpak:
//! the sandbox has no host `/etc`, no `pkexec`, no `systemctl`, and its
//! `$XDG_*_HOME` point into `~/.var/app/<id>/`, which the host never reads.
//! The check is answered here once so every such integration asks the same
//! question the same way.

use std::path::Path;

/// Whether this process runs inside a Flatpak sandbox.
///
/// `flatpak run` mounts `/.flatpak-info` into every sandbox it creates, and
/// nothing else does, which makes it the documented test.
#[must_use]
pub fn is_flatpak() -> bool {
    Path::new("/.flatpak-info").exists()
}
