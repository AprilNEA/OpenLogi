//! Which desktop environment the process runs under.
//!
//! `XDG_CURRENT_DESKTOP` is a colon-separated list (`ubuntu:GNOME`,
//! `GNOME-Classic:GNOME`) and its casing varies by distribution. Every
//! consumer that branches on GNOME — the inject crate's shortcut chords, the
//! GUI's per-app identity, the GNOME Shell extension's state — asks here, so
//! they cannot disagree about what counts as GNOME.

/// The variable desktop sessions advertise themselves in.
const CURRENT_DESKTOP: &str = "XDG_CURRENT_DESKTOP";

/// Whether an `XDG_CURRENT_DESKTOP` value names a GNOME session, matched
/// case-insensitively anywhere in the value (so `gnome-classic` counts).
///
/// This is the pure half of [`is_gnome`], taking the value directly so tests
/// need not touch the process environment, which is shared by every thread.
#[must_use]
pub fn is_gnome_desktop(current_desktop: impl AsRef<str>) -> bool {
    current_desktop.as_ref().to_lowercase().contains("gnome")
}

/// Whether this process runs in a GNOME session, read from the environment.
#[must_use]
pub fn is_gnome() -> bool {
    is_gnome_desktop(std::env::var(CURRENT_DESKTOP).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_gnome_in_any_casing_and_position() {
        for (value, expected) in [
            ("GNOME", true),
            ("ubuntu:GNOME", true),
            ("GNOME-Classic:GNOME", true),
            ("gnome-classic", true),
            ("KDE", false),
            ("X-Cinnamon", false),
            ("", false),
        ] {
            assert_eq!(
                is_gnome_desktop(value),
                expected,
                "{CURRENT_DESKTOP}={value:?}"
            );
        }
    }
}
