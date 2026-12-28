//! Both frontends draw ring slots, so both need these bytes; nothing else in
//! either app's artwork is shared, which is why this source serves *only*
//! `action-icons/` and reports every other path as absent. A frontend needing
//! more composes this with its own source rather than growing this one —
//! anything added here is added to the overlay too.
//!
//! Embedding via `include_bytes!` means the paths resolve identically inside a
//! packaged `.app` and from a dev build; a filesystem path would not.

#[cfg(feature = "gpui")]
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

use openlogi_core::binding::{CUSTOM_ICON_ASSET_PREFIX, CustomIconSvg};

#[cfg(feature = "gpui")]
use gpui::{AssetSource, Result, SharedString};

/// Vendored [lucide](https://lucide.dev) icons (ISC license). `mouse-left` /
/// `mouse-right` are lucide's `mouse` with one button filled in, and `square-1`
/// … `square-3` are lucide's `square` around the digits of its `heading-1` …
/// `heading-3`.
///
/// `x.svg` duplicates `IconName::Close` on purpose: the overlay does not depend
/// on gpui-component, and its ring cancel target has to match the settings-side
/// preview of the same ring exactly.
#[rustfmt::skip]
const ACTION_ICONS: &[(&str, &[u8])] = &[
    ("action-icons/arrow-left-right.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/arrow-left-right.svg"))),
    ("action-icons/arrow-left.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/arrow-left.svg"))),
    ("action-icons/arrow-right.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/arrow-right.svg"))),
    ("action-icons/ban.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/ban.svg"))),
    ("action-icons/battery-low.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/battery-low.svg"))),
    ("action-icons/bell.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/bell.svg"))),
    ("action-icons/bluetooth.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/bluetooth.svg"))),
    ("action-icons/book-open.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/book-open.svg"))),
    ("action-icons/bolt.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/bolt.svg"))),
    ("action-icons/bug.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/bug.svg"))),
    ("action-icons/calendar.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/calendar.svg"))),
    ("action-icons/camera.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/camera.svg"))),
    ("action-icons/chevron-left.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/chevron-left.svg"))),
    ("action-icons/chevron-right.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/chevron-right.svg"))),
    ("action-icons/chevrons-down.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/chevrons-down.svg"))),
    ("action-icons/chevrons-left.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/chevrons-left.svg"))),
    ("action-icons/chevrons-right.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/chevrons-right.svg"))),
    ("action-icons/chevrons-up.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/chevrons-up.svg"))),
    ("action-icons/circle-arrow-left.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/circle-arrow-left.svg"))),
    ("action-icons/circle-arrow-right.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/circle-arrow-right.svg"))),
    ("action-icons/circle-dot.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/circle-dot.svg"))),
    ("action-icons/clipboard-paste.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/clipboard-paste.svg"))),
    ("action-icons/copy.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/copy.svg"))),
    ("action-icons/dot.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/dot.svg"))),
    ("action-icons/file.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/file.svg"))),
    ("action-icons/folder.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/folder.svg"))),
    ("action-icons/gauge.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/gauge.svg"))),
    ("action-icons/globe.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/globe.svg"))),
    ("action-icons/grid-3x3.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/grid-3x3.svg"))),
    ("action-icons/heart.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/heart.svg"))),
    ("action-icons/keyboard.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/keyboard.svg"))),
    ("action-icons/layers.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/layers.svg"))),
    ("action-icons/layout-grid.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/layout-grid.svg"))),
    ("action-icons/list-checks.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/list-checks.svg"))),
    ("action-icons/lock.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/lock.svg"))),
    ("action-icons/monitor.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/monitor.svg"))),
    ("action-icons/moon.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/moon.svg"))),
    ("action-icons/mouse-left.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/mouse-left.svg"))),
    ("action-icons/mouse-pointer-click.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/mouse-pointer-click.svg"))),
    ("action-icons/mouse-right.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/mouse-right.svg"))),
    ("action-icons/mouse.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/mouse.svg"))),
    ("action-icons/move.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/move.svg"))),
    ("action-icons/palette.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/palette.svg"))),
    ("action-icons/pencil.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/pencil.svg"))),
    ("action-icons/play.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/play.svg"))),
    ("action-icons/redo-2.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/redo-2.svg"))),
    ("action-icons/refresh-cw.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/refresh-cw.svg"))),
    ("action-icons/rotate-ccw.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/rotate-ccw.svg"))),
    ("action-icons/rotate-cw.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/rotate-cw.svg"))),
    ("action-icons/save.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/save.svg"))),
    ("action-icons/scissors.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/scissors.svg"))),
    ("action-icons/scroll-text.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/scroll-text.svg"))),
    ("action-icons/search.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/search.svg"))),
    ("action-icons/settings.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/settings.svg"))),
    ("action-icons/skip-back.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/skip-back.svg"))),
    ("action-icons/skip-forward.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/skip-forward.svg"))),
    ("action-icons/square-1.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/square-1.svg"))),
    ("action-icons/square-2.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/square-2.svg"))),
    ("action-icons/square-3.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/square-3.svg"))),
    ("action-icons/square-arrow-left.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/square-arrow-left.svg"))),
    ("action-icons/square-arrow-right.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/square-arrow-right.svg"))),
    ("action-icons/square-plus.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/square-plus.svg"))),
    ("action-icons/square-terminal.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/square-terminal.svg"))),
    ("action-icons/square-x.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/square-x.svg"))),
    ("action-icons/terminal.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/terminal.svg"))),
    ("action-icons/star.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/star.svg"))),
    ("action-icons/undo-2.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/undo-2.svg"))),
    ("action-icons/unifying.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/unifying.svg"))),
    ("action-icons/usb.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/usb.svg"))),
    ("action-icons/user.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/user.svg"))),
    ("action-icons/volume-1.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/volume-1.svg"))),
    ("action-icons/volume-2.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/volume-2.svg"))),
    ("action-icons/volume-x.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/volume-x.svg"))),
    ("action-icons/x.svg", include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/action-icons/x.svg"))),
];

/// Both processes draw the ring's cancel target — the overlay for real, the
/// settings app as a preview — and they have to be the same mark, so neither
/// side names the asset itself.
pub const RING_CANCEL_ICON: &str = "action-icons/x.svg";

/// The glyph on the overlay's low-battery notice.
pub const LOW_BATTERY_ICON: &str = "action-icons/battery-low.svg";

/// The glyph on the overlay's lock-key indicator.
pub const LOCK_KEY_ICON: &str = "action-icons/keyboard.svg";

/// The embedded SVG for an `action-icons/…` asset path — the same path
/// `ActionRingIcon::asset_path` names — or `None` for any other path.
#[must_use]
pub fn embedded_icon(path: &str) -> Option<&'static [u8]> {
    ACTION_ICONS
        .iter()
        .find(|(candidate, _)| *candidate == path)
        .map(|(_, bytes)| *bytes)
}

/// Validated user icons this process has been handed, by asset path.
///
/// Neither frontend embeds a user's glyph, so it is registered here the
/// moment the process learns it — the settings app from its folder scan, the
/// overlay from the ring the agent hands it — and [`ActionIcons`] serves it
/// under [`CUSTOM_ICON_ASSET_PREFIX`] like any built-in glyph. Paths are
/// content hashes, so an entry never changes meaning and is never evicted:
/// a ring that reopens with the same icon finds it already here.
static CUSTOM_ICONS: LazyLock<RwLock<HashMap<String, Arc<[u8]>>>> = LazyLock::new(RwLock::default);

/// Make `icon` drawable at [`CustomIconSvg::asset_path`] in this process.
/// Registering the same icon again is a no-op.
pub fn register_custom_icon(icon: &CustomIconSvg) {
    let known = CUSTOM_ICONS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .contains_key(icon.asset_path());
    if !known {
        CUSTOM_ICONS
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(icon.asset_path().to_owned(), icon.shared_bytes());
    }
}

/// The bytes of a registered custom icon, or `None` for any other path.
#[must_use]
pub fn custom_icon(path: &str) -> Option<Arc<[u8]>> {
    if !path.starts_with(CUSTOM_ICON_ASSET_PREFIX) {
        return None;
    }
    CUSTOM_ICONS
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(path)
        .cloned()
}

/// GPUI asset source for the embedded ring glyphs and the registered custom
/// ones, and nothing else.
#[cfg(feature = "gpui")]
pub struct ActionIcons;

#[cfg(feature = "gpui")]
impl AssetSource for ActionIcons {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = embedded_icon(path) {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        Ok(custom_icon(path).map(|bytes| Cow::Owned(bytes.to_vec())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(ACTION_ICONS
            .iter()
            .filter(|(candidate, _)| candidate.starts_with(path))
            .map(|(candidate, _)| SharedString::from(*candidate))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use openlogi_core::binding::ActionRingIcon;

    use super::*;

    #[test]
    fn the_shared_ring_cancel_icon_is_embedded() {
        // Both processes render this path; a rename that missed the array
        // would blank the overlay's cancel target rather than fail to build.
        assert!(
            embedded_icon(RING_CANCEL_ICON).is_some(),
            "{RING_CANCEL_ICON} is missing"
        );
    }

    #[test]
    fn the_low_battery_notice_icon_is_embedded() {
        let loaded = ActionIcons.load(LOW_BATTERY_ICON);
        assert!(
            matches!(loaded, Ok(Some(_))),
            "{LOW_BATTERY_ICON} is missing"
        );
    }

    #[test]
    fn the_lock_key_indicator_icon_is_embedded() {
        let loaded = ActionIcons.load(LOCK_KEY_ICON);
        assert!(matches!(loaded, Ok(Some(_))), "{LOCK_KEY_ICON} is missing");
    }

    /// The custom-icon format rule is meant to admit exactly what the
    /// built-in gallery already is; a built-in glyph it refused would mean
    /// the rule is stricter than the artwork it was written to match.
    #[test]
    fn every_ring_gallery_icon_meets_the_custom_icon_format() {
        for icon in ActionRingIcon::ALL {
            let bytes = embedded_icon(icon.asset_path()).expect("embedded");
            if let Err(error) = CustomIconSvg::validate(bytes) {
                panic!("{icon:?} ({}) fails the format: {error}", icon.asset_path());
            }
        }
    }

    #[test]
    fn registered_custom_icons_are_served_under_their_prefix() {
        let source = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="7" height="7"/></svg>"#;
        let icon = CustomIconSvg::validate(source).expect("valid glyph");
        assert_eq!(custom_icon(icon.asset_path()), None);
        register_custom_icon(&icon);
        register_custom_icon(&icon);
        assert_eq!(custom_icon(icon.asset_path()).as_deref(), Some(&source[..]));
        // A built-in path never resolves through the custom registry.
        assert_eq!(custom_icon(RING_CANCEL_ICON), None);
    }

    #[cfg(feature = "gpui")]
    #[test]
    fn the_asset_source_serves_registered_custom_icons() {
        let source = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="9" height="9"/></svg>"#;
        let icon = CustomIconSvg::validate(source).expect("valid glyph");
        register_custom_icon(&icon);
        let served = ActionIcons.load(icon.asset_path()).expect("load succeeds");
        assert_eq!(served.as_deref(), Some(&source[..]));
    }

    #[test]
    fn every_ring_gallery_icon_is_embedded() {
        for icon in ActionRingIcon::ALL {
            assert!(
                embedded_icon(icon.asset_path()).is_some(),
                "missing embedded asset for {icon:?}"
            );
        }
    }

    /// A glyph dropped into `action-icons/` but left out of [`ACTION_ICONS`]
    /// resolves to no bytes, which GPUI draws as an empty slot rather than
    /// reporting — the failure has no error path to catch it at runtime. The
    /// button picker's `moon.svg` shipped that way from the day it was added.
    #[test]
    fn every_bundled_glyph_is_embedded() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("action-icons");
        let entries = fs::read_dir(&dir).expect("action-icons/ is readable");
        for entry in entries {
            let name = entry.expect("readable directory entry").file_name();
            let name = name.to_string_lossy();
            if !name.ends_with(".svg") {
                continue;
            }
            let path = format!("action-icons/{name}");
            assert!(
                embedded_icon(&path).is_some(),
                "{path} is on disk but missing from ACTION_ICONS"
            );
        }
    }

    /// A path outside `action-icons/` is absent rather than an error, so a composed
    /// source falls through to the next one.
    #[cfg(feature = "gpui")]
    #[test]
    fn the_asset_source_serves_the_embedded_bytes_and_nothing_else() {
        let served = ActionIcons.load(RING_CANCEL_ICON).expect("load succeeds");
        assert_eq!(served.as_deref(), embedded_icon(RING_CANCEL_ICON));
        assert!(matches!(ActionIcons.load("logo.svg"), Ok(None)));
    }
}
