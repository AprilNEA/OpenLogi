//! Live dynamic RGB lighting layer painted **behind** a device's `front.png`.
//!
//! Logitech G-series `front.png` renders (G915, G502 Lightspeed, …) punch
//! transparent cutouts (`alpha = 0`) straight through every backlit key legend,
//! the `G` logo, and mouse DPI LED bars. Placing the animated zone color layer
//! behind `img(front.png)` keeps the matte-black chassis and keycaps completely
//! untouched while letting only the real engraved glyphs shine through — just
//! like Logitech G HUB.
//!
//! Parsed zone geometry is cached once per asset render so 60 fps animations
//! (`Breathing`, `ColorCycle`, `ColorWave`, `Ripple`) cost only an `Arc::clone`
//! per frame; `Solid` and off states request no animation frames (0% CPU).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use gpui::{Bounds, Hsla, IntoElement, Rgba, Styled, Window, canvas, fill, point, px, size};
use openlogi_assets::{LightingZoneRect, LightingZoneRole};
use openlogi_core::color::Rgb;
use openlogi_core::config::Lighting;
use openlogi_core::hid::LightingEffect;

use crate::services::assets::ResolvedAsset;

/// Aspect-ratio tolerance between `metadata.json`'s `origin` and the cached
/// PNG dimensions. G915 ships `origin = 3850×1202` against a `3600×1125` PNG
/// (difference ≈ 0.003); rejecting larger mismatches avoids misaligned glows.
const ORIGIN_ASPECT_TOLERANCE: f32 = 0.02;

/// Dark matte charcoal painted behind legend cutouts when lighting is off so
/// unlit keys look realistically powered down rather than glowing bright white.
const UNLIT_LEGEND_RGB: Rgb = Rgb::new(0x3a, 0x3a, 0x40);

/// Default animation cycle length when `Lighting::period_ms` is unset.
const DEFAULT_PERIOD_MS: f32 = 3000.0;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ZoneCacheKey {
    depot: String,
    image_path: PathBuf,
    preview_width: u32,
    preview_height: u32,
    origin: (u32, u32),
    rects: Vec<(u8, [u32; 4])>,
}

impl ZoneCacheKey {
    fn from_asset(asset: &ResolvedAsset, entry: &openlogi_assets::ImageEntry) -> Self {
        let (preview_width, preview_height) = asset.preview_dimensions();
        let rects = entry
            .lighting_zone_rects()
            .into_iter()
            .map(|r| {
                let role = match r.role {
                    LightingZoneRole::Primary => 0_u8,
                    LightingZoneRole::Branding => 1_u8,
                };
                (
                    role,
                    [r.x.to_bits(), r.y.to_bits(), r.w.to_bits(), r.h.to_bits()],
                )
            })
            .collect();
        Self {
            depot: asset.depot.clone(),
            image_path: asset
                .hero_image_path
                .clone()
                .unwrap_or_else(|| asset.image_path.clone()),
            preview_width,
            preview_height,
            origin: (entry.origin.width, entry.origin.height),
            rects,
        }
    }
}

fn zone_cache() -> &'static Mutex<HashMap<ZoneCacheKey, Option<Arc<ZonePreview>>>> {
    static CACHE: OnceLock<Mutex<HashMap<ZoneCacheKey, Option<Arc<ZonePreview>>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Shared monotonic animation epoch so Lighting, Keys, and Buttons views stay
/// in phase.
fn animation_epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

/// Normalized lighting-zone geometry extracted once from a [`ResolvedAsset`].
#[derive(Debug, Clone)]
pub(crate) struct ZonePreview {
    aspect: f32,
    rects: Vec<LightingZoneRect>,
}

impl ZonePreview {
    /// Cached normalized lighting-zone rects for `asset`, returning `None` if
    /// the depot carries no usable `zones` or its aspect ratio disagrees with
    /// the rendered PNG.
    #[must_use]
    pub(crate) fn for_asset(asset: &ResolvedAsset) -> Option<Arc<Self>> {
        let entry = asset.metadata.image("device_image")?;
        let key = ZoneCacheKey::from_asset(asset, entry);
        let mut cache = zone_cache().lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(hit) = cache.get(&key) {
            return hit.clone();
        }
        let built = Self::build(asset).map(Arc::new);
        cache.insert(key, built.clone());
        built
    }

    fn build(asset: &ResolvedAsset) -> Option<Self> {
        let entry = asset.metadata.image("device_image")?;
        if entry.origin.width == 0 || entry.origin.height == 0 {
            return None;
        }
        #[expect(
            clippy::cast_precision_loss,
            reason = "depot image dimensions are a few thousand pixels at most"
        )]
        let meta_aspect = entry.origin.width as f32 / entry.origin.height as f32;
        let (preview_w, preview_h) = asset.preview_dimensions();
        if preview_w > 0 && preview_h > 0 {
            #[expect(
                clippy::cast_precision_loss,
                reason = "depot image dimensions are a few thousand pixels at most"
            )]
            let png_aspect = preview_w as f32 / preview_h as f32;
            if (meta_aspect - png_aspect).abs() > ORIGIN_ASPECT_TOLERANCE {
                return None;
            }
        }
        let rects = entry.lighting_zone_rects();
        (!rects.is_empty()).then_some(Self {
            aspect: meta_aspect,
            rects,
        })
    }

    #[must_use]
    pub(crate) fn has_branding_zone(&self) -> bool {
        self.rects
            .iter()
            .any(|r| r.role == LightingZoneRole::Branding)
    }

    #[must_use]
    pub(crate) fn has_primary_zone(&self) -> bool {
        self.rects
            .iter()
            .any(|r| r.role == LightingZoneRole::Primary)
    }
}

/// What the live zone stencil should paint behind `front.png`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ZoneGlowSpec {
    pub(crate) enabled: bool,
    pub(crate) effect: LightingEffect,
    pub(crate) primary: Rgb,
    pub(crate) secondary: Rgb,
    /// Normalized brightness `0.0..=1.0`.
    pub(crate) brightness: f32,
    /// Animation cycle period in milliseconds.
    pub(crate) period_ms: u16,
}

impl ZoneGlowSpec {
    #[must_use]
    pub(crate) fn from_lighting(lighting: &Lighting) -> Self {
        Self {
            enabled: lighting.enabled,
            effect: lighting.effect,
            primary: lighting.color,
            secondary: lighting.secondary_color.unwrap_or(lighting.color),
            brightness: (f32::from(lighting.brightness) / 100.0).clamp(0.0, 1.0),
            period_ms: lighting.period_ms.unwrap_or(3000).max(500),
        }
    }

    #[must_use]
    const fn is_animated(self) -> bool {
        self.enabled && !matches!(self.effect, LightingEffect::Solid) && self.brightness > 0.01
    }
}

/// Backlit RGB color layer placed **behind** `img(front.png)`.
///
/// Only the transparent legend / logo / LED cutouts in `front.png` let this
/// layer show through, leaving the dark brushed chassis and keycaps untouched.
pub(crate) fn zone_backlight_canvas(
    preview: Arc<ZonePreview>,
    spec: ZoneGlowSpec,
) -> impl IntoElement {
    canvas(
        move |_, _, _| (preview, spec),
        move |bounds, (preview, spec), window, _| {
            let phase = if spec.is_animated() {
                window.request_animation_frame();
                let period_s = (f32::from(spec.period_ms) / 1000.0).max(DEFAULT_PERIOD_MS / 6000.0);
                (animation_epoch().elapsed().as_secs_f32() / period_s).fract()
            } else {
                0.0
            };
            paint_backlight(bounds, &preview, spec, phase, window);
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

fn contain_box(bounds: Bounds<gpui::Pixels>, aspect: f32) -> (f32, f32, f32, f32) {
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if bw <= 0.0 || bh <= 0.0 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let (rw, rh) = if bw / bh > aspect {
        (bh * aspect, bh)
    } else {
        (bw, bw / aspect)
    };
    let ox = f32::from(bounds.origin.x) + (bw - rw) / 2.0;
    let oy = f32::from(bounds.origin.y) + (bh - rh) / 2.0;
    (ox, oy, rw, rh)
}

fn paint_backlight(
    bounds: Bounds<gpui::Pixels>,
    preview: &ZonePreview,
    spec: ZoneGlowSpec,
    phase: f32,
    window: &mut Window,
) {
    let (ox, oy, rw, rh) = contain_box(bounds, preview.aspect);
    if rw <= 0.0 || rh <= 0.0 {
        return;
    }

    // Perceptual brightness boost so 50% still looks vibrant like G HUB while
    // 0% / off dims cleanly to unlit matte charcoal legends.
    let active_level = if spec.enabled && spec.brightness > 0.01 {
        0.28 + 0.72 * spec.brightness.sqrt()
    } else {
        0.0
    };

    for rect in &preview.rects {
        // Slightly inset each zone quad so anti-aliased bevel pixels right
        // along the outer edge of the device never catch stray glow.
        let inset_x = rect.w * 0.02;
        let inset_y = rect.h * 0.02;
        let x = ox + (rect.x + inset_x) * rw;
        let y = oy + (rect.y + inset_y) * rh;
        let w = ((rect.w - inset_x * 2.0) * rw).max(2.0);
        let h = ((rect.h - inset_y * 2.0) * rh).max(2.0);
        let cx = rect.x + rect.w / 2.0;
        let cy = rect.y + rect.h / 2.0;

        let color = if active_level <= 0.0 {
            rgb_to_rgba(UNLIT_LEGEND_RGB, 1.0)
        } else {
            let base = match rect.role {
                LightingZoneRole::Primary => spec.primary,
                LightingZoneRole::Branding => spec.secondary,
            };
            dynamic_legend_color(base, spec.effect, cx, cy, phase, active_level, rect.role)
        };

        window.paint_quad(fill(
            Bounds {
                origin: point(px(x), px(y)),
                size: size(px(w), px(h)),
            },
            color,
        ));
    }
}

fn dynamic_legend_color(
    base: Rgb,
    effect: LightingEffect,
    cx: f32,
    cy: f32,
    phase: f32,
    level: f32,
    role: LightingZoneRole,
) -> Hsla {
    let unlit = rgb_to_rgba(UNLIT_LEGEND_RGB, 1.0);
    let lit = match effect {
        LightingEffect::Solid => {
            return blend_hsla(unlit, rgb_to_rgba(base, 1.0), level);
        }
        LightingEffect::Breathing => {
            // Smooth raised-cosine pulse from dim ember to full vibrant color.
            let pulse = 0.5 - 0.5 * (std::f32::consts::TAU * phase).cos();
            let intensity = level * (0.14 + 0.86 * pulse);
            return blend_hsla(unlit, rgb_to_rgba(base, 1.0), intensity);
        }
        LightingEffect::ColorCycle => {
            let offset = match role {
                LightingZoneRole::Branding => 0.04,
                LightingZoneRole::Primary => 0.0,
            };
            Hsla {
                h: (phase + offset).fract(),
                s: 0.96,
                l: 0.56,
                a: 1.0,
            }
        }
        LightingEffect::ColorWave => {
            // Smooth traveling rainbow wave sweeping left-to-right across keys.
            let hue = (cx * 0.92 + cy * 0.14 - phase).rem_euclid(1.0);
            Hsla {
                h: hue,
                s: 0.98,
                l: 0.56,
                a: 1.0,
            }
        }
        LightingEffect::Ripple => {
            // Soft expanding ring radiating outward from the device center.
            let dx = cx - 0.45;
            let dy = (cy - 0.55) * 0.65;
            let dist = (dx * dx + dy * dy).sqrt();
            let crest = ((dist * 1.65 - phase).rem_euclid(1.0) - 0.5).abs() * 2.0;
            let ring = (1.0 - (1.0 - crest).powf(2.2)).clamp(0.0, 1.0);
            let base_hsla = rgb_to_rgba(base, 1.0);
            let ring_color = Hsla {
                h: (base_hsla.h + (1.0 - ring) * 0.08).rem_euclid(1.0),
                s: base_hsla.s.max(0.85),
                l: (base_hsla.l + 0.18 * (1.0 - ring)).clamp(0.35, 0.82),
                a: 1.0,
            };
            let intensity = level * (0.20 + 0.80 * (1.0 - ring));
            return blend_hsla(unlit, ring_color, intensity);
        }
    };
    blend_hsla(unlit, lit, level)
}

fn rgb_to_rgba(rgb: Rgb, alpha: f32) -> Hsla {
    let (r, g, b) = rgb.components();
    Rgba {
        r: f32::from(r) / 255.0,
        g: f32::from(g) / 255.0,
        b: f32::from(b) / 255.0,
        a: alpha,
    }
    .into()
}

/// Linear blend in RGB space so dimming toward unlit charcoal never swings hue.
fn blend_hsla(from: Hsla, to: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let a: Rgba = from.into();
    let b: Rgba = to.into();
    Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_assets::Metadata;
    use openlogi_core::device::DeviceKind;

    fn make_asset(
        depot: &str,
        x: f32,
        png_w: u32,
        png_h: u32,
        hero_w: u32,
        hero_h: u32,
    ) -> ResolvedAsset {
        let json = format!(
            r#"{{
                "images": [{{
                    "key": "device_image",
                    "origin": {{ "width": 1000, "height": 500 }},
                    "zones": [{{
                        "id": "ZONE_PRIMARY",
                        "components": [{{
                            "id": 1,
                            "renderings": [{{
                                "type": "rect",
                                "rect": {{ "x": {x}, "y": 50, "width": 100, "height": 100 }}
                            }}]
                        }}]
                    }}]
                }}]
            }}"#
        );
        let metadata: Metadata = serde_json::from_str(&json).expect("valid metadata json");
        ResolvedAsset {
            depot: depot.to_string(),
            display_name: "Test".to_string(),
            kind: Some(DeviceKind::Keyboard),
            image_path: PathBuf::from("/tmp/buttons.png"),
            hero_image_path: Some(PathBuf::from("/tmp/front.png")),
            glow: None,
            metadata,
            png_width: png_w,
            png_height: png_h,
            hero_png_width: hero_w,
            hero_png_height: hero_h,
            side_view: None,
        }
    }

    #[test]
    fn same_count_changed_rect_invalidates_cache() {
        let a = make_asset("test_rect_invalidation", 100.0, 1000, 500, 1000, 500);
        let b = make_asset("test_rect_invalidation", 400.0, 1000, 500, 1000, 500);

        let pa = ZonePreview::for_asset(&a).expect("first preview");
        let pb = ZonePreview::for_asset(&b).expect("updated preview");
        assert!((pa.rects[0].x - 0.1).abs() < 1e-4);
        assert!((pb.rects[0].x - 0.4).abs() < 1e-4);
    }

    #[test]
    fn preview_uses_hero_dimensions_not_buttons_dimensions() {
        // Buttons render has wrong aspect (1:1), hero render matches origin (2:1).
        let matching_hero = make_asset("test_hero_dims_ok", 100.0, 500, 500, 1000, 500);
        assert!(ZonePreview::for_asset(&matching_hero).is_some());

        // Buttons render matches origin (2:1), hero render does not (1:1).
        let mismatched_hero = make_asset("test_hero_dims_bad", 100.0, 1000, 500, 500, 500);
        assert!(ZonePreview::for_asset(&mismatched_hero).is_none());
    }
}
