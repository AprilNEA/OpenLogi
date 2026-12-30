//! The settings app's GPUI [`AssetSource`].
//!
//! Composes the ring glyphs every frontend shares ([`openlogi_ui::action_icons`])
//! with the two sources only this app draws from: its embedded logo, and
//! gpui-component's bundled lucide set behind `IconName`. The overlay links
//! neither, which is why they live here and not in the shared crate.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};
use openlogi_core::binding::ActionRingIcon;
use openlogi_ui::action_icons::ActionIcons;

/// Asset path [`AppAssets`] resolves to the embedded app logo.
pub const LOGO: &str = "openlogi.png";

/// The 512×512 export of the app icon, embedded into the binary.
///
/// Not the 1024×1024 master: GPUI draws an image by sampling its
/// full-resolution texture bilinearly, without mipmaps, so a source many times
/// larger than the drawn size aliases rather than looking sharper. The largest
/// draw is the 96 pt About logo, 288 px at 3×; 512 px covers that and keeps
/// 0.5 MB out of the binary.
const LOGO_BYTES: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../design/icon/openlogi-512.png"
));

macro_rules! embedded_image {
    ($path:literal) => {
        include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/assets/", $path))
    };
}

/// One prebuilt image offered by the keypad's Choose image popover.
#[derive(Clone, Copy)]
pub struct KeypadPreset {
    /// Numeric label shown beneath the image.
    pub label: &'static str,
    /// Asset-source path used by the popover preview.
    pub path: &'static str,
    /// Embedded PNG bytes materialized into the user's config on selection.
    pub bytes: &'static [u8],
}

/// Original programmatic artwork generated for OpenLogi, in display order; no third-party source images.
pub const KEYPAD_PRESETS: &[KeypadPreset] = &[
    KeypadPreset {
        label: "1",
        path: "keypad-presets/01-record.png",
        bytes: embedded_image!("keypad-presets/01-record.png"),
    },
    KeypadPreset {
        label: "2",
        path: "keypad-presets/02-play.png",
        bytes: embedded_image!("keypad-presets/02-play.png"),
    },
    KeypadPreset {
        label: "3",
        path: "keypad-presets/03-pause.png",
        bytes: embedded_image!("keypad-presets/03-pause.png"),
    },
    KeypadPreset {
        label: "4",
        path: "keypad-presets/04-confirm.png",
        bytes: embedded_image!("keypad-presets/04-confirm.png"),
    },
    KeypadPreset {
        label: "5",
        path: "keypad-presets/05-back.png",
        bytes: embedded_image!("keypad-presets/05-back.png"),
    },
    KeypadPreset {
        label: "6",
        path: "keypad-presets/06-next.png",
        bytes: embedded_image!("keypad-presets/06-next.png"),
    },
    KeypadPreset {
        label: "7",
        path: "keypad-presets/07-favorite.png",
        bytes: embedded_image!("keypad-presets/07-favorite.png"),
    },
    KeypadPreset {
        label: "8",
        path: "keypad-presets/08-like.png",
        bytes: embedded_image!("keypad-presets/08-like.png"),
    },
    KeypadPreset {
        label: "9",
        path: "keypad-presets/09-home.png",
        bytes: embedded_image!("keypad-presets/09-home.png"),
    },
    KeypadPreset {
        label: "10",
        path: "keypad-presets/10-settings.png",
        bytes: embedded_image!("keypad-presets/10-settings.png"),
    },
    KeypadPreset {
        label: "11",
        path: "keypad-presets/11-camera.png",
        bytes: embedded_image!("keypad-presets/11-camera.png"),
    },
    KeypadPreset {
        label: "12",
        path: "keypad-presets/12-music.png",
        bytes: embedded_image!("keypad-presets/12-music.png"),
    },
];

/// Pre-rendered with the agent's keypad renderer from the vendored Lucide icons (ISC; see `openlogi_ui::action_icons`), in [`ActionRingIcon::ALL`] order.
pub const ACTION_STENCILS: &[(&str, &[u8])] = &[
    (
        "action-stencils/pointer.jpg",
        embedded_image!("action-stencils/pointer.jpg"),
    ),
    (
        "action-stencils/mouse.jpg",
        embedded_image!("action-stencils/mouse.jpg"),
    ),
    (
        "action-stencils/copy.jpg",
        embedded_image!("action-stencils/copy.jpg"),
    ),
    (
        "action-stencils/paste.jpg",
        embedded_image!("action-stencils/paste.jpg"),
    ),
    (
        "action-stencils/cut.jpg",
        embedded_image!("action-stencils/cut.jpg"),
    ),
    (
        "action-stencils/search.jpg",
        embedded_image!("action-stencils/search.jpg"),
    ),
    (
        "action-stencils/save.jpg",
        embedded_image!("action-stencils/save.jpg"),
    ),
    (
        "action-stencils/keyboard.jpg",
        embedded_image!("action-stencils/keyboard.jpg"),
    ),
    (
        "action-stencils/applications.jpg",
        embedded_image!("action-stencils/applications.jpg"),
    ),
    (
        "action-stencils/grid.jpg",
        embedded_image!("action-stencils/grid.jpg"),
    ),
    (
        "action-stencils/layers.jpg",
        embedded_image!("action-stencils/layers.jpg"),
    ),
    (
        "action-stencils/monitor.jpg",
        embedded_image!("action-stencils/monitor.jpg"),
    ),
    (
        "action-stencils/lock.jpg",
        embedded_image!("action-stencils/lock.jpg"),
    ),
    (
        "action-stencils/camera.jpg",
        embedded_image!("action-stencils/camera.jpg"),
    ),
    (
        "action-stencils/play.jpg",
        embedded_image!("action-stencils/play.jpg"),
    ),
    (
        "action-stencils/volume.jpg",
        embedded_image!("action-stencils/volume.jpg"),
    ),
    (
        "action-stencils/gauge.jpg",
        embedded_image!("action-stencils/gauge.jpg"),
    ),
    (
        "action-stencils/refresh.jpg",
        embedded_image!("action-stencils/refresh.jpg"),
    ),
    (
        "action-stencils/arrow-up.jpg",
        embedded_image!("action-stencils/arrow-up.jpg"),
    ),
    (
        "action-stencils/arrow-down.jpg",
        embedded_image!("action-stencils/arrow-down.jpg"),
    ),
    (
        "action-stencils/arrow-left.jpg",
        embedded_image!("action-stencils/arrow-left.jpg"),
    ),
    (
        "action-stencils/arrow-right.jpg",
        embedded_image!("action-stencils/arrow-right.jpg"),
    ),
    (
        "action-stencils/undo.jpg",
        embedded_image!("action-stencils/undo.jpg"),
    ),
    (
        "action-stencils/redo.jpg",
        embedded_image!("action-stencils/redo.jpg"),
    ),
    (
        "action-stencils/select-all.jpg",
        embedded_image!("action-stencils/select-all.jpg"),
    ),
    (
        "action-stencils/mouse-back.jpg",
        embedded_image!("action-stencils/mouse-back.jpg"),
    ),
    (
        "action-stencils/mouse-forward.jpg",
        embedded_image!("action-stencils/mouse-forward.jpg"),
    ),
    (
        "action-stencils/new-tab.jpg",
        embedded_image!("action-stencils/new-tab.jpg"),
    ),
    (
        "action-stencils/close-tab.jpg",
        embedded_image!("action-stencils/close-tab.jpg"),
    ),
    (
        "action-stencils/reopen-tab.jpg",
        embedded_image!("action-stencils/reopen-tab.jpg"),
    ),
    (
        "action-stencils/next-tab.jpg",
        embedded_image!("action-stencils/next-tab.jpg"),
    ),
    (
        "action-stencils/previous-tab.jpg",
        embedded_image!("action-stencils/previous-tab.jpg"),
    ),
    (
        "action-stencils/reload.jpg",
        embedded_image!("action-stencils/reload.jpg"),
    ),
    (
        "action-stencils/previous-desktop.jpg",
        embedded_image!("action-stencils/previous-desktop.jpg"),
    ),
    (
        "action-stencils/next-desktop.jpg",
        embedded_image!("action-stencils/next-desktop.jpg"),
    ),
    (
        "action-stencils/previous-track.jpg",
        embedded_image!("action-stencils/previous-track.jpg"),
    ),
    (
        "action-stencils/next-track.jpg",
        embedded_image!("action-stencils/next-track.jpg"),
    ),
    (
        "action-stencils/volume-down.jpg",
        embedded_image!("action-stencils/volume-down.jpg"),
    ),
    (
        "action-stencils/mute.jpg",
        embedded_image!("action-stencils/mute.jpg"),
    ),
    (
        "action-stencils/scroll-left.jpg",
        embedded_image!("action-stencils/scroll-left.jpg"),
    ),
    (
        "action-stencils/scroll-right.jpg",
        embedded_image!("action-stencils/scroll-right.jpg"),
    ),
    (
        "action-stencils/folder.jpg",
        embedded_image!("action-stencils/folder.jpg"),
    ),
    (
        "action-stencils/file.jpg",
        embedded_image!("action-stencils/file.jpg"),
    ),
    (
        "action-stencils/globe.jpg",
        embedded_image!("action-stencils/globe.jpg"),
    ),
    (
        "action-stencils/terminal.jpg",
        embedded_image!("action-stencils/terminal.jpg"),
    ),
    (
        "action-stencils/settings.jpg",
        embedded_image!("action-stencils/settings.jpg"),
    ),
    (
        "action-stencils/star.jpg",
        embedded_image!("action-stencils/star.jpg"),
    ),
    (
        "action-stencils/heart.jpg",
        embedded_image!("action-stencils/heart.jpg"),
    ),
    (
        "action-stencils/calendar.jpg",
        embedded_image!("action-stencils/calendar.jpg"),
    ),
    (
        "action-stencils/bell.jpg",
        embedded_image!("action-stencils/bell.jpg"),
    ),
    (
        "action-stencils/user.jpg",
        embedded_image!("action-stencils/user.jpg"),
    ),
    (
        "action-stencils/palette.jpg",
        embedded_image!("action-stencils/palette.jpg"),
    ),
    (
        "action-stencils/book.jpg",
        embedded_image!("action-stencils/book.jpg"),
    ),
    (
        "action-stencils/ban.jpg",
        embedded_image!("action-stencils/ban.jpg"),
    ),
    (
        "action-stencils/channel1.jpg",
        embedded_image!("action-stencils/channel1.jpg"),
    ),
    (
        "action-stencils/channel2.jpg",
        embedded_image!("action-stencils/channel2.jpg"),
    ),
    (
        "action-stencils/channel3.jpg",
        embedded_image!("action-stencils/channel3.jpg"),
    ),
];

/// Return the embedded path and device-rendered bytes for one action icon.
#[must_use]
pub fn action_stencil(icon: ActionRingIcon) -> Option<(&'static str, &'static [u8])> {
    let index = ActionRingIcon::ALL
        .iter()
        .position(|candidate| *candidate == icon)?;
    ACTION_STENCILS.get(index).copied()
}

/// GPUI asset source: the app logo, the shared ring glyphs, then
/// gpui-component's bundled icons for everything else.
pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path == LOGO {
            return Ok(Some(Cow::Borrowed(LOGO_BYTES)));
        }
        if let Some(preset) = KEYPAD_PRESETS.iter().find(|preset| preset.path == path) {
            return Ok(Some(Cow::Borrowed(preset.bytes)));
        }
        if let Some((_, bytes)) = ACTION_STENCILS
            .iter()
            .find(|(candidate, _)| *candidate == path)
        {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        if let Some(bytes) = ActionIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        gpui_kit::assets::Assets.list(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_and_stencil_assets_remain_available() {
        assert_eq!(KEYPAD_PRESETS.len(), 12);
        assert_eq!(ACTION_STENCILS.len(), ActionRingIcon::ALL.len());
        for preset in KEYPAD_PRESETS {
            let bytes = AppAssets.load(preset.path).unwrap().unwrap();
            assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{}", preset.path);
            assert_eq!(bytes.as_ref(), preset.bytes);
        }
        for icon in ActionRingIcon::ALL {
            let (path, expected) = action_stencil(icon).unwrap();
            let bytes = AppAssets.load(path).unwrap().unwrap();
            assert!(bytes.starts_with(&[0xff, 0xd8]), "{path}");
            assert_eq!(bytes.as_ref(), expected);
        }
    }

    #[test]
    fn logo_ring_and_kit_assets_remain_available() {
        let logo = AppAssets.load(LOGO).unwrap().unwrap();
        assert!(logo.starts_with(b"\x89PNG\r\n\x1a\n"));

        for path in [
            openlogi_ui::action_icons::RING_CANCEL_ICON,
            "icons/check.svg",
            "icons/chevron-down.svg",
            crate::features::audio::AUDIO_ICON,
        ] {
            let bytes = AppAssets.load(path).unwrap().unwrap();
            assert!(
                std::str::from_utf8(&bytes).unwrap().contains("<svg"),
                "missing SVG content for {path}"
            );
        }
    }
}
