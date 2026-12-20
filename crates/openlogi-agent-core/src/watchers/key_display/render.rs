//! Rasterize action icons and cache custom images as the JPEG tiles a
//! keypad's LCD keys display. Icon rasterization is pure CPU work; the cache
//! owns config-relative file reads and normalization through `openlogi-core`.

use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;

use image::ExtendedColorType;
use image::ImageEncoder as _;
use image::codecs::jpeg::JpegEncoder;
use openlogi_core::binding::ActionRingIcon;
use openlogi_core::config::{KeyImageSource, is_safe_relative_image_path};
use openlogi_core::key_image::{read_key_image, render_key_image};
use openlogi_core::paths;
use openlogi_hid::KeyImageJpeg;
use openlogi_ui::action_icons::{GLYPH_SCALE, embedded_icon};
use resvg::{tiny_skia, usvg};
use thiserror::Error;
use tracing::warn;

/// What one LCD key shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum KeyFace {
    /// Nothing — the key is unbound, so it does nothing and shows nothing.
    Blank,
    /// The glyph of the action the key is bound to.
    Icon(ActionRingIcon),
    /// A config-relative custom image and the icon used if loading fails.
    Custom {
        /// Image path relative to the configuration directory.
        path: PathBuf,
        /// Action glyph to show when the image cannot be loaded.
        fallback: ActionRingIcon,
    },
}

/// Normalized custom tiles by config-relative path and tile size. Failures
/// are cached until the next config reload so a missing file is not retried
/// and logged on every publish; fixing the file or config clears the cache.
#[derive(Default)]
pub struct ImageCache {
    root: Option<PathBuf>,
    files: HashMap<(PathBuf, u16), Result<KeyImageJpeg, String>>,
}

impl ImageCache {
    /// Forget every normalized tile after a config replacement.
    pub fn clear(&mut self) {
        self.files.clear();
    }

    /// Point the cache at a temporary config directory in tests.
    #[cfg(test)]
    pub fn set_root(&mut self, root: PathBuf) {
        self.root = Some(root);
    }

    /// Load a custom source, or return `None` for an action icon or a failure.
    /// The caller falls back to the action icon on `None`.
    pub fn load(&mut self, source: &KeyImageSource, size: u16) -> Option<KeyImageJpeg> {
        let KeyImageSource::Custom(relative) = source else {
            return None;
        };
        if !is_safe_relative_image_path(relative) {
            warn!(path = ?relative, "unsafe key image path — using action icon");
            return None;
        }
        if self.root.is_none() {
            self.root = paths::config_dir().ok();
        }
        let Some(root) = self.root.as_deref() else {
            warn!("config directory is unavailable — using action icon");
            return None;
        };
        let key = (relative.clone(), size);
        if let Some(cached) = self.files.get(&key) {
            return cached.as_ref().ok().cloned();
        }
        let path = root.join(relative);
        let result = read_key_image(&path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                render_key_image(&bytes, size)
                    .map_err(|error| error.to_string())
                    .and_then(|jpeg| {
                        KeyImageJpeg::new(jpeg).ok_or_else(|| {
                            "encoded tile exceeds the image length field".to_string()
                        })
                    })
            });
        if let Err(error) = &result {
            warn!(%error, path = %path.display(), "key image could not be loaded — using action icon");
        }
        let tile = result.as_ref().ok().cloned();
        self.files.insert(key, result);
        tile
    }
}

/// Why a face could not be turned into a tile. Every arm is a defect in the
/// embedded artwork or the encoder, not a device condition.
#[derive(Debug, Error)]
pub enum RenderError {
    /// The icon's asset path names no embedded SVG.
    #[error("no embedded icon at {0}")]
    MissingIcon(&'static str),
    /// The embedded SVG did not parse.
    #[error("icon {path} is not valid SVG: {message}")]
    Svg {
        /// The icon's asset path.
        path: &'static str,
        /// The parser's message.
        message: String,
    },
    /// The tile size cannot be rasterized.
    #[error("cannot rasterize a {0}-pixel tile")]
    TileSize(u16),
    /// The JPEG encoder refused the tile, or produced more than the image
    /// write can declare.
    #[error("cannot encode the tile: {0}")]
    Encode(String),
    /// The blocking image-loading task failed.
    #[error("key image loading task failed: {0}")]
    Load(String),
}

/// Encoder quality for a flat two-tone glyph: high enough that the stroke
/// edges stay clean, while a tile stays near 1–2 KiB, one image packet.
const JPEG_QUALITY: u8 = 90;

/// Render `face` as a `size`-square tile.
pub fn render_tile(face: &KeyFace, size: u16) -> Result<KeyImageJpeg, RenderError> {
    let mut pixmap = tiny_skia::Pixmap::new(u32::from(size), u32::from(size))
        .ok_or(RenderError::TileSize(size))?;
    pixmap.fill(tiny_skia::Color::BLACK);
    match face {
        KeyFace::Blank => {}
        KeyFace::Icon(icon) => draw_icon(&mut pixmap, *icon)?,
        KeyFace::Custom { fallback, .. } => draw_icon(&mut pixmap, *fallback)?,
    }
    encode(&pixmap, size)
}

fn draw_icon(pixmap: &mut tiny_skia::Pixmap, icon: ActionRingIcon) -> Result<(), RenderError> {
    let path = icon.asset_path();
    let svg = embedded_icon(path).ok_or(RenderError::MissingIcon(path))?;
    // The glyphs stroke with `currentColor`, which a renderer outside a
    // styled document resolves to black — invisible on the panel.
    let svg = String::from_utf8_lossy(svg).replace("currentColor", "#ffffff");
    let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).map_err(|error| {
        RenderError::Svg {
            path,
            message: error.to_string(),
        }
    })?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "tile sides are a few hundred pixels, exact in f32"
    )]
    let side = pixmap.width() as f32;
    let glyph = tree.size();
    let scale = side * GLYPH_SCALE / glyph.width().max(glyph.height());
    let offset_x = (side - glyph.width() * scale) / 2.0;
    let offset_y = (side - glyph.height() * scale) / 2.0;
    let transform =
        tiny_skia::Transform::from_scale(scale, scale).post_translate(offset_x, offset_y);
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    Ok(())
}

fn encode(pixmap: &tiny_skia::Pixmap, size: u16) -> Result<KeyImageJpeg, RenderError> {
    // The tile was filled opaque before drawing, so the premultiplied pixels
    // are already the composited colours: drop alpha.
    let rgb: Vec<u8> = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|&[r, g, b, _]| [r, g, b])
        .collect();
    let mut jpeg = Cursor::new(Vec::new());
    JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY)
        .write_image(
            &rgb,
            u32::from(size),
            u32::from(size),
            ExtendedColorType::Rgb8,
        )
        .map_err(|error| RenderError::Encode(error.to_string()))?;
    let bytes = jpeg.into_inner();
    let len = bytes.len();
    KeyImageJpeg::new(bytes)
        .ok_or_else(|| RenderError::Encode(format!("{len} bytes do not fit the image write")))
}

#[cfg(test)]
mod tests;
