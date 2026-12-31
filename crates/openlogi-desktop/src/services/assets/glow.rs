//! Keyboard inter-key glow, measured on the render it is painted behind.
//!
//! A floating-key keyboard render (e.g. the G513) has many small *enclosed*
//! transparent gaps: its legends and the slits between its keys. Lighting only
//! those holes reads as the keyboard's RGB shining through — and because holes
//! are interior to the silhouette, the colour can never wrap the outline or
//! bleed into the background.
//!
//! A depot's `metadata.json` may carry one baked mask of the holes, but its
//! colour variants are different pictures (the G513's keys move between
//! `front.png` and `front_ext*.png`), so each render is measured itself. The
//! baked mask is drawn when it lines up with that measurement, and stands in for
//! a render that cannot be read. Measuring decodes and flood-fills a full image,
//! so it runs in the background, once per file.

mod cache;
mod paint;
pub(crate) use self::cache::retain_glow_for_view;
pub(crate) use self::paint::release_retired_glow;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use gpui::{App, RenderImage};
use openlogi_assets::METADATA_FILES;
use serde::Deserialize;
use tracing::warn;

/// The same ~1k scale as the pipeline-baked masks, and what keeps the flood
/// fill cheap.
const COMPUTED_MASK_MAX_W: u32 = 1024;
/// Alpha below this counts as see-through, as in the pipeline's `ALPHA_MIN`.
const HOLE_ALPHA: u8 = 128;
/// The holes grow one cell per this many cells of mask width, so their soft edges
/// are lit too: two on a full-size render, about the pipeline's `DILATE_FULL`.
const CELLS_PER_DILATION: u32 = 360;
/// See-through pixels below which a hole is a speck around a logo or the cable,
/// as in the pipeline's `MIN_HOLE_AREA`.
const MIN_HOLE_AREA: u32 = 20;
/// Largest drift, as a fraction of the canvas, between a render and a baked mask
/// that still fits it. The pipeline's own `GEOMETRY_TOLERANCE`.
const GEOMETRY_TOLERANCE: f32 = 0.005;

/// The masks are ~1k px wide; anything far larger is a corrupt or hostile
/// `metadata.json`. The cap also keeps `width * height` well inside `u64`, so
/// the run accumulator can't wrap.
const MAX_MASK_DIM: u32 = 8192;

/// Row-major, runs alternating transparent/opaque starting transparent (so
/// `sum(runs) == width * height`).
#[derive(Deserialize)]
struct GlowMask {
    width: u32,
    height: u32,
    runs: Vec<u32>,
}

#[derive(Deserialize)]
struct MetaGlow {
    #[serde(default)]
    glow: Option<GlowMask>,
}

/// Normalized to the mask's `[0, 1]` extent so it scales to whatever size the
/// device image renders at.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GlowSeg {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// One horizontal run of lit device pixels, one pixel tall, relative to the
/// render's top-left device pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct GlowSpan {
    pub x: f32,
    pub y: f32,
    pub len: f32,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct SoftKey {
    width: u32,
    height: u32,
    color: [u8; 3],
    opacity: u32,
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "value is clamped to 0..=255 before the cast"
)]
fn unit_to_u8(value: f32) -> u8 {
    (value * 255.).round().clamp(0., 255.) as u8
}

/// Three box blurs, a close stand-in for a Gaussian, so edge glow falls off softly.
fn blur(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    let mut cur = src.to_vec();
    for _ in 0..3 {
        cur = box_blur(&cur, w, h, radius);
    }
    cur
}

#[expect(clippy::cast_precision_loss, reason = "blur radius is at most 10")]
fn box_blur(src: &[f32], w: usize, h: usize, radius: usize) -> Vec<f32> {
    let mut tmp = vec![0f32; src.len()];
    let span = (radius * 2 + 1) as f32;
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0.;
            for dx in 0..=radius * 2 {
                let xx = (x + dx).saturating_sub(radius).min(w - 1);
                sum += src[y * w + xx];
            }
            tmp[y * w + x] = sum / span;
        }
    }
    let mut out = vec![0f32; src.len()];
    for y in 0..h {
        for x in 0..w {
            let mut sum = 0.;
            for dy in 0..=radius * 2 {
                let yy = (y + dy).saturating_sub(radius).min(h - 1);
                sum += tmp[yy * w + x];
            }
            out[y * w + x] = sum / span;
        }
    }
    out
}

/// The spans lit at one device-pixel render size.
#[derive(Debug)]
struct Coverage {
    width: f32,
    height: f32,
    spans: Arc<[GlowSpan]>,
}

#[derive(Debug)]
pub(crate) struct GlowGeometry {
    pub aspect: f32,
    pub segments: Vec<GlowSeg>,
    /// Enclosed legend holes of the render, before dilation, row-major.
    legend: Vec<bool>,
    legend_w: u32,
    legend_h: u32,
    /// Owned by the geometry it was built from, so no other render can hit it.
    coverage: Mutex<Option<Coverage>>,
    paint: Mutex<paint::PaintCache>,
    owner: std::sync::OnceLock<cache::Owner>,
}

/// What reading one render's holes came to.
enum Measurement {
    Lit(Box<GlowGeometry>),
    /// The render reads fine and encloses nothing.
    Unlit,
    /// Neither the render nor a baked mask could be read.
    Unreadable,
}

/// Where one render's measurement stands.
enum GlowSlot {
    Building {
        ticket: u64,
    },
    Ready {
        geometry: Arc<GlowGeometry>,
        used: u64,
        /// Whether a view has taken this measurement.
        delivered: bool,
    },
    Unlit,
    Retryable,
}

enum GlowRequest {
    Settled(Option<Arc<GlowGeometry>>),
    InFlight,
    Spawn { ticket: u64 },
}

/// Tickets are never reused, so a worker that outlives a [`Self::clear`] owns
/// no slot.
struct GlowSlots {
    slots: HashMap<PathBuf, GlowSlot>,
    next_ticket: u64,
    clock: u64,
    budget: u64,
    owner: Option<&'static GlowCache>,
}

impl GlowSlots {
    /// Answers from the slot, or hands the caller the ticket to measure under.
    fn request(&mut self, image_path: &Path) -> GlowRequest {
        self.clock += 1;
        if let Some(GlowSlot::Ready {
            geometry,
            used,
            delivered,
        }) = self.slots.get_mut(image_path)
        {
            *used = self.clock;
            *delivered = true;
            let geometry = Arc::clone(geometry);
            self.trim(None);
            return GlowRequest::Settled(Some(geometry));
        }
        self.trim(None);
        match self.slots.get(image_path) {
            Some(GlowSlot::Ready { geometry, .. }) => {
                return GlowRequest::Settled(Some(Arc::clone(geometry)));
            }
            Some(GlowSlot::Unlit) => return GlowRequest::Settled(None),
            Some(GlowSlot::Building { .. }) => return GlowRequest::InFlight,
            Some(GlowSlot::Retryable) | None => {}
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.slots
            .insert(image_path.to_path_buf(), GlowSlot::Building { ticket });
        GlowRequest::Spawn { ticket }
    }

    /// Settles the slot `ticket` still owns; `true` when there is now a glow to
    /// paint.
    fn finish(&mut self, image_path: &Path, ticket: u64, measured: Measurement) -> bool {
        let Some(slot) = self.slots.get_mut(image_path) else {
            return false;
        };
        if !matches!(slot, GlowSlot::Building { ticket: active } if *active == ticket) {
            return false;
        }
        self.clock += 1;
        *slot = match measured {
            Measurement::Lit(geometry) => {
                if let Some(owner) = self.owner {
                    let _ = geometry.owner.set(cache::Owner(owner));
                }
                GlowSlot::Ready {
                    geometry: Arc::from(geometry),
                    used: self.clock,
                    delivered: false,
                }
            }
            Measurement::Unlit => GlowSlot::Unlit,
            Measurement::Unreadable => GlowSlot::Retryable,
        };
        let lit = matches!(slot, GlowSlot::Ready { .. });
        self.trim(Some(image_path));
        lit
    }

    /// Forgets every measurement and disowns the ones still running.
    fn clear(&mut self) {
        for slot in self.slots.values() {
            if let GlowSlot::Ready { geometry, .. } = slot {
                lock(&geometry.paint).invalidate();
            }
        }
        self.slots.clear();
    }
}

type GlowCache = Mutex<GlowSlots>;

static GLOW_GEOMETRY_CACHE: LazyLock<GlowCache> = LazyLock::new(GlowCache::default);

/// Locks `mutex`, whose data every holder leaves consistent.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Makes every render's next request measure the file again.
pub(super) fn clear_glow_geometry_cache() {
    lock(&GLOW_GEOMETRY_CACHE).clear();
}

/// The holes of the render at `image_path`; `None` while they are being
/// measured and when there are none.
pub(crate) fn request_glow_geometry(image_path: &Path, cx: &mut App) -> Option<Arc<GlowGeometry>> {
    request_from(&GLOW_GEOMETRY_CACHE, image_path, cx)
}

/// Measures a cold render on the background executor, then repaints.
fn request_from(
    cache: &'static GlowCache,
    image_path: &Path,
    cx: &mut App,
) -> Option<Arc<GlowGeometry>> {
    let request = {
        let mut slots = lock(cache);
        slots.owner = Some(cache);
        slots.request(image_path)
    };
    let ticket = match request {
        GlowRequest::Settled(geometry) => return geometry,
        GlowRequest::InFlight => return None,
        GlowRequest::Spawn { ticket } => ticket,
    };
    let image_path = image_path.to_path_buf();
    cx.spawn(async move |cx| {
        let lit = cx
            .background_executor()
            .spawn(async move {
                let measured = measure(&image_path);
                lock(cache).finish(&image_path, ticket, measured)
            })
            .await;
        cx.update(|cx| {
            paint::release_retired_glow(cx);
            if lit {
                cx.refresh_windows();
            }
        });
    })
    .detach();
    None
}

/// The aspect ratio of the render the global cache measured at `image_path`.
#[cfg(test)]
pub(crate) fn measured_aspect(image_path: &Path) -> Option<f32> {
    match lock(&GLOW_GEOMETRY_CACHE).slots.get(image_path) {
        Some(GlowSlot::Ready { geometry, .. }) => Some(geometry.aspect),
        _ => None,
    }
}

/// The settled measurement at the given path, without starting any work: its first
/// hole and whether a detail-view glow has been prepared.
#[cfg(test)]
pub(crate) fn glow_snapshot(image_path: &Path) -> Option<(Option<GlowSeg>, bool)> {
    match lock(&GLOW_GEOMETRY_CACHE).slots.get(image_path) {
        Some(GlowSlot::Ready { geometry, .. }) => Some((
            geometry.segments.first().copied(),
            !lock(&geometry.paint).is_empty(),
        )),
        Some(GlowSlot::Unlit) => Some((None, false)),
        _ => None,
    }
}

/// A weak handle for checking whether a window retains a render.
#[cfg(test)]
pub(crate) fn glow_weak(image_path: &Path) -> Option<std::sync::Weak<GlowGeometry>> {
    match lock(&GLOW_GEOMETRY_CACHE).slots.get(image_path) {
        Some(GlowSlot::Ready { geometry, .. }) => Some(Arc::downgrade(geometry)),
        _ => None,
    }
}

/// Trims the process-wide cache as if its budget were the given size.
#[cfg(test)]
pub(crate) fn trim_glow_cache_for_test(budget: u64) {
    let mut slots = lock(&GLOW_GEOMETRY_CACHE);
    let previous = std::mem::replace(&mut slots.budget, budget);
    slots.trim(None);
    slots.budget = previous;
}

/// Prefers the depot's baked mask where it fits the render or the render cannot
/// be read, and the render's own holes otherwise.
fn measure(image_path: &Path) -> Measurement {
    let baked = || image_path.parent().and_then(load_glow_geometry);
    match measure_render(image_path) {
        Some(Measurement::Lit(own)) => {
            Measurement::Lit(match baked().filter(|mask| mask.fits(&own)) {
                // The mask's rounded height makes its own aspect slightly off.
                Some(mask) => {
                    let mut geometry = GlowGeometry::new(own.aspect, mask.segments);
                    geometry.legend = own.legend;
                    geometry.legend_w = own.legend_w;
                    geometry.legend_h = own.legend_h;
                    Box::new(geometry)
                }
                None => own,
            })
        }
        Some(measured) => measured,
        None => baked().map_or(Measurement::Unreadable, |geometry| {
            Measurement::Lit(Box::new(geometry))
        }),
    }
}

fn load_glow_geometry(dir: &Path) -> Option<GlowGeometry> {
    let mask = METADATA_FILES.iter().find_map(|name| {
        let text = std::fs::read_to_string(dir.join(name)).ok()?;
        serde_json::from_str::<MetaGlow>(&text).ok()?.glow
    })?;
    GlowGeometry::from_mask(&mask)
}

/// What one cell of the binned render is.
#[derive(Clone, Copy, PartialEq)]
enum Cell {
    Opaque,
    /// Transparent, not yet known to be [`Self::Outside`] or a [`Self::Hole`].
    SeeThrough,
    /// Transparent and connected to the border.
    Outside,
    Hole,
}

/// A render's alpha channel, binned.
struct Grid {
    w: u32,
    h: u32,
    cells: Vec<Cell>,
    /// Enclosed holes before they grow into the key body. These are the legends.
    legend: Vec<bool>,
    /// Lowest source alpha in each cell, used to tell a see-through legend
    /// from a semi-transparent slit between keys.
    min_alpha: Vec<u8>,
}

impl Grid {
    /// The position of a cell in row-major order.
    fn index(&self, (x, y): (u32, u32)) -> usize {
        (y * self.w + x) as usize
    }

    /// The cells that share an edge with `(x, y)`.
    fn neighbors(&self, (x, y): (u32, u32)) -> impl Iterator<Item = (u32, u32)> + use<> {
        let (w, h) = (self.w, self.h);
        [
            (x.wrapping_sub(1), y),
            (x + 1, y),
            (x, y.wrapping_sub(1)),
            (x, y + 1),
        ]
        .into_iter()
        .filter(move |&(x, y)| x < w && y < h)
    }

    /// Turns the neighbours of `edge` that are `from` into `to`, and returns them.
    fn grow(&mut self, edge: &[(u32, u32)], from: Cell, to: Cell) -> Vec<(u32, u32)> {
        let mut grown = Vec::new();
        for &cell in edge {
            for next in self.neighbors(cell) {
                let index = self.index(next);
                if self.cells[index] == from {
                    self.cells[index] = to;
                    grown.push(next);
                }
            }
        }
        grown
    }

    /// Turns the see-through cells connected to `start` into `to`, and returns
    /// them.
    fn flood(&mut self, mut start: Vec<(u32, u32)>, to: Cell) -> Vec<(u32, u32)> {
        start.retain(|&cell| {
            let index = self.index(cell);
            let open = self.cells[index] == Cell::SeeThrough;
            if open {
                self.cells[index] = to;
            }
            open
        });
        let mut reached = start.clone();
        while !start.is_empty() {
            start = self.grow(&start, Cell::SeeThrough, to);
            reached.extend_from_slice(&start);
        }
        reached
    }

    /// Settles every see-through cell as outside, a hole, or a speck to ignore.
    /// The holes then grow by `radius` cells into the opaque body, never into or
    /// across the outside. `areas` counts the see-through pixels of each cell.
    fn find_holes(&mut self, areas: &[u32], min_area: u32, radius: u32) {
        let (w, h) = (self.w, self.h);
        let border = (0..w)
            .flat_map(|x| [(x, 0), (x, h - 1)])
            .chain((0..h).flat_map(|y| [(0, y), (w - 1, y)]))
            .collect();
        self.flood(border, Cell::Outside);

        let mut edge = Vec::new();
        for start in (0..h).flat_map(|y| (0..w).map(move |x| (x, y))) {
            let hole = self.flood(vec![start], Cell::Hole);
            if hole
                .iter()
                .map(|&cell| areas[self.index(cell)])
                .sum::<u32>()
                >= min_area
            {
                edge.extend(hole);
            } else {
                for cell in hole {
                    let index = self.index(cell);
                    self.cells[index] = Cell::Opaque;
                }
            }
        }
        self.legend = self.cells.iter().map(|cell| *cell == Cell::Hole).collect();
        for _ in 0..radius {
            edge = self.grow(&edge, Cell::Opaque, Cell::Hole);
        }
    }

    /// Enclosed gaps between keys are holes too, but they are not legends.
    /// A thin semi-transparent bar is a slit beside a key, and a large sparse
    /// component is the outline around a key. Both stay in the glow mask, but
    /// they are painted as soft edge bleed instead of full-strength legends.
    /// A fully transparent thin bar, such as a spacebar dash, stays a legend.
    fn drop_gap_shapes(&mut self) {
        let w = self.w as usize;
        let h = self.h as usize;
        if self.legend.len() != w * h || w == 0 || h == 0 {
            return;
        }
        let thin_limit = (self.w / 220).max(4);
        let mut seen = vec![false; w * h];
        let mut stack = Vec::new();
        for start in 0..w * h {
            if seen[start] || !self.legend[start] {
                continue;
            }
            seen[start] = true;
            stack.push(start);
            let mut cells = Vec::new();
            while let Some(index) = stack.pop() {
                cells.push(index);
                let x = index % w;
                let y = index / w;
                let mut neigh = [None; 4];
                if x > 0 {
                    neigh[0] = Some(index - 1);
                }
                if x + 1 < w {
                    neigh[1] = Some(index + 1);
                }
                if y > 0 {
                    neigh[2] = Some(index - w);
                }
                if y + 1 < h {
                    neigh[3] = Some(index + w);
                }
                for next in neigh.into_iter().flatten() {
                    if !seen[next] && self.legend[next] {
                        seen[next] = true;
                        stack.push(next);
                    }
                }
            }
            let mut min_x = w;
            let mut max_x = 0;
            let mut min_y = h;
            let mut max_y = 0;
            let mut alphas = Vec::with_capacity(cells.len());
            for &index in &cells {
                let x = index % w;
                let y = index / w;
                min_x = min_x.min(x);
                max_x = max_x.max(x);
                min_y = min_y.min(y);
                max_y = max_y.max(y);
                alphas.push(self.min_alpha.get(index).copied().unwrap_or(255));
            }
            let bw = max_x - min_x + 1;
            let bh = max_y - min_y + 1;
            let area = cells.len();
            alphas.sort_unstable();
            let median = alphas[alphas.len() / 2];
            let box_area = bw * bh;
            // fill >= 0.75 and aspect >= 4.5, kept in integers.
            let slit = bw.min(bh) <= thin_limit as usize
                && bw.max(bh) * 2 >= bw.min(bh).max(1) * 9
                && area * 4 >= box_area * 3
                && median >= 30;
            // fill <= 0.35
            let ring = area * 100 <= box_area * 35 && bw.max(bh) >= 22 && area >= 80;
            if slit || ring {
                for index in cells {
                    self.legend[index] = false;
                }
            }
        }
    }
}

/// `None` when the file cannot be read as an image.
///
/// A cell is see-through when *any* source pixel in its bin is, so the
/// few-pixel slits between floating keycaps survive the binning.
/// Border-connected transparency (including background reachable through open
/// seams) is "outside" and never glows, which is what keeps the colour inside
/// the silhouette.
///
/// The leading bytes pick the decoder, not the extension: the catalog names
/// many renders by bare UUID, most of them PNG or WebP.
fn measure_render(image_path: &Path) -> Option<Measurement> {
    let decoded = image::ImageReader::open(image_path)
        .and_then(image::ImageReader::with_guessed_format)
        .map_err(image::ImageError::from)
        .and_then(image::ImageReader::decode);
    let img = match decoded {
        Ok(img) => img.into_rgba8(),
        Err(error) => {
            warn!(path = %image_path.display(), %error, "glow: could not decode the render");
            return None;
        }
    };
    let (src_w, src_h) = img.dimensions();
    if src_w == 0 || src_h == 0 || src_w > MAX_MASK_DIM || src_h > MAX_MASK_DIM {
        return None;
    }
    let scale = src_w.div_ceil(COMPUTED_MASK_MAX_W).max(1);
    let (w, h) = (src_w.div_ceil(scale), src_h.div_ceil(scale));

    let mut grid = Grid {
        w,
        h,
        cells: vec![Cell::Opaque; (w as usize) * (h as usize)],
        legend: Vec::new(),
        min_alpha: vec![255; (w as usize) * (h as usize)],
    };
    let mut areas = vec![0; grid.cells.len()];
    for (x, y, pixel) in img.enumerate_pixels() {
        let index = grid.index((x / scale, y / scale));
        grid.min_alpha[index] = grid.min_alpha[index].min(pixel.0[3]);
        if pixel.0[3] < HOLE_ALPHA {
            grid.cells[index] = Cell::SeeThrough;
            areas[index] += 1;
        }
    }
    let radius = w / CELLS_PER_DILATION;
    // A render too small to dilate has no speck to tell from a hole.
    grid.find_holes(&areas, if radius > 0 { MIN_HOLE_AREA } else { 0 }, radius);
    grid.drop_gap_shapes();

    #[expect(
        clippy::cast_precision_loss,
        reason = "image coords are < 8192 px — well within f32 mantissa"
    )]
    let (cell_w, cell_h, aspect) = (
        scale as f32 / src_w as f32,
        scale as f32 / src_h as f32,
        src_w as f32 / src_h as f32,
    );
    let mut segments = Vec::new();
    for y in 0..h {
        let mut x = 0;
        while x < w {
            if grid.cells[grid.index((x, y))] == Cell::Hole {
                let start = x;
                while x < w && grid.cells[grid.index((x, y))] == Cell::Hole {
                    x += 1;
                }
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "mask coords are < 8192 px — well within f32 mantissa"
                )]
                segments.push(GlowSeg {
                    x: start as f32 * cell_w,
                    y: y as f32 * cell_h,
                    w: (x - start) as f32 * cell_w,
                    h: cell_h,
                });
            } else {
                x += 1;
            }
        }
    }
    Some(if segments.is_empty() {
        Measurement::Unlit
    } else {
        let mut geometry = GlowGeometry::new(aspect, segments);
        geometry.legend = grid.legend;
        geometry.legend_w = w;
        geometry.legend_h = h;
        Measurement::Lit(Box::new(geometry))
    })
}

impl GlowGeometry {
    /// Holes not yet drawn at any size.
    fn new(aspect: f32, segments: Vec<GlowSeg>) -> Self {
        Self {
            aspect,
            segments,
            legend: Vec::new(),
            legend_w: 0,
            legend_h: 0,
            coverage: Mutex::new(None),
            paint: Mutex::new(paint::PaintCache::default()),
            owner: std::sync::OnceLock::new(),
        }
    }

    /// A softly blurred glow image for this colour and drawn device-pixel size.
    ///
    /// Legend holes stay at full strength. The dilated rim around each key is
    /// blurred so the edge bleed is faint and soft instead of a hard outline.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "drawn size is positive and capped at 4096"
    )]
    fn soft_image(
        &self,
        width: f32,
        height: f32,
        color: [u8; 3],
        opacity: f32,
    ) -> Option<Arc<RenderImage>> {
        if !(1.0..=4096.0).contains(&width) || !(1.0..=4096.0).contains(&height) {
            return None;
        }
        let iw = width as u32;
        let ih = height as u32;
        let alpha = self.soft_alpha(iw, ih);
        let mut pixels = image::RgbaImage::new(iw, ih);
        for (i, pixel) in pixels.pixels_mut().enumerate() {
            let a = unit_to_u8(alpha[i] * opacity);
            // RenderImage consumes BGRA.
            pixel.0 = [color[2], color[1], color[0], a];
        }
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(pixels)])))
    }

    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "mask coordinates are image pixels, far below f32 integer precision"
    )]
    fn soft_alpha(&self, width: u32, height: u32) -> Vec<f32> {
        let w = width as usize;
        let h = height as usize;
        let mut mask = vec![0f32; w * h];
        for segment in &self.segments {
            let x0 = (segment.x * width as f32).floor().max(0.) as usize;
            let y0 = (segment.y * height as f32).floor().max(0.) as usize;
            let x1 = ((segment.x + segment.w) * width as f32).ceil() as usize;
            let y1 = ((segment.y + segment.h) * height as f32).ceil() as usize;
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    mask[y * w + x] = 1.;
                }
            }
        }
        let mut legend = vec![0f32; w * h];
        if self.legend_w > 0
            && self.legend_h > 0
            && self.legend.len() == (self.legend_w * self.legend_h) as usize
        {
            // Cover every source legend cell that overlaps this pixel. A
            // nearest sample drops thin strokes once the thumbnail is smaller
            // than the legend grid, which made gallery legends dimmer.
            let lw = self.legend_w;
            let lh = self.legend_h;
            for y in 0..h {
                let sy0 = (y as u32 * lh / height).min(lh - 1);
                let sy1 = (((y as u32 + 1) * lh).div_ceil(height)).clamp(sy0 + 1, lh);
                for x in 0..w {
                    let sx0 = (x as u32 * lw / width).min(lw - 1);
                    let sx1 = (((x as u32 + 1) * lw).div_ceil(width)).clamp(sx0 + 1, lw);
                    let mut hit = false;
                    'cells: for sy in sy0..sy1 {
                        for sx in sx0..sx1 {
                            if self.legend[(sy * lw + sx) as usize] {
                                hit = true;
                                break 'cells;
                            }
                        }
                    }
                    if hit {
                        legend[y * w + x] = 1.;
                    }
                }
            }
        } else {
            legend.clone_from(&mask);
        }
        // Legend holes are the transparent core. The antialiased fringe of a
        // glyph is partly opaque, so it was left out of the legend and then
        // capped as edge bleed. Grow the legend by about one source cell,
        // staying inside the lit mask, so that fringe stays full strength.
        let grow = ((width as f32) / 700.).round().clamp(1., 3.) as usize;
        for _ in 0..grow {
            let src = legend.clone();
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    if src[i] > 0. || mask[i] == 0. {
                        continue;
                    }
                    let near = (x > 0 && src[i - 1] > 0.)
                        || (x + 1 < w && src[i + 1] > 0.)
                        || (y > 0 && src[i - w] > 0.)
                        || (y + 1 < h && src[i + w] > 0.);
                    if near {
                        legend[i] = 1.;
                    }
                }
            }
        }
        let mut edge = vec![0f32; w * h];
        for i in 0..mask.len() {
            if mask[i] > 0. && legend[i] == 0. {
                edge[i] = 1.;
            }
            // Keep legend only where the painted mask actually lights it.
            if legend[i] > 0. && mask[i] == 0. {
                legend[i] = 0.;
            }
        }
        let radius = ((width as f32) / 180.).round().clamp(2., 10.) as usize;
        let blurred = blur(&edge, w, h, radius);
        let mut out = vec![0f32; w * h];
        for i in 0..out.len() {
            let soft_edge = (blurred[i] * 0.85).min(0.32);
            // Legends are painted as quads, which stay as bright as the
            // previous span painting. The image carries only the soft edge.
            out[i] = if legend[i] > 0. { 0. } else { soft_edge };
        }
        out
    }

    /// The lit runs that fall on legends, at the drawn device-pixel size.
    ///
    /// These are pieces of the same runs `lit_spans` paints, so legends keep
    /// exactly the coverage and sharpness of the plain span painting. Runs on
    /// the gaps between keys are left out; those are drawn as soft edge bleed.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "drawn size is positive and capped at 4096"
    )]
    fn legend_spans(&self, width: f32, height: f32) -> Vec<GlowSpan> {
        if !(1.0..=4096.0).contains(&width) || !(1.0..=4096.0).contains(&height) {
            return Vec::new();
        }
        let lit = self.lit_spans(width, height);
        if self.legend_w == 0
            || self.legend_h == 0
            || self.legend.len() != (self.legend_w * self.legend_h) as usize
        {
            return lit.to_vec();
        }
        let legend = self.grown_legend(width as u32, height as u32);
        let w = width as u32 as usize;
        let h = height as u32 as usize;
        let mut spans = Vec::new();
        for span in lit.iter() {
            let y = span.y as usize;
            if y >= h {
                continue;
            }
            let x0 = (span.x as usize).min(w);
            let x1 = ((span.x + span.len) as usize).min(w);
            let mut x = x0;
            while x < x1 {
                if legend[y * w + x] {
                    let start = x;
                    while x < x1 && legend[y * w + x] {
                        x += 1;
                    }
                    spans.push(GlowSpan {
                        x: start as f32,
                        y: span.y,
                        len: (x - start) as f32,
                    });
                } else {
                    x += 1;
                }
            }
        }
        spans
    }

    /// Legend pixels at the drawn size, grown by about one source cell inside
    /// the lit mask so the antialiased fringe of a glyph counts as legend.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "mask coordinates are image pixels, far below f32 integer precision"
    )]
    fn grown_legend(&self, width: u32, height: u32) -> Vec<bool> {
        let w = width as usize;
        let h = height as usize;
        let mut mask = vec![false; w * h];
        for segment in &self.segments {
            let x0 = (segment.x * width as f32).floor().max(0.) as usize;
            let y0 = (segment.y * height as f32).floor().max(0.) as usize;
            let x1 = ((segment.x + segment.w) * width as f32).ceil() as usize;
            let y1 = ((segment.y + segment.h) * height as f32).ceil() as usize;
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    mask[y * w + x] = true;
                }
            }
        }
        let mut legend = self.legend_alpha(width, height);
        let grow = (width as f32 / 700.).round().clamp(1., 3.) as usize;
        for _ in 0..grow {
            let src = legend.clone();
            for y in 0..h {
                for x in 0..w {
                    let i = y * w + x;
                    if src[i] > 0. || !mask[i] {
                        continue;
                    }
                    let near = (x > 0 && src[i - 1] > 0.)
                        || (x + 1 < w && src[i + 1] > 0.)
                        || (y > 0 && src[i - w] > 0.)
                        || (y + 1 < h && src[i + w] > 0.);
                    if near {
                        legend[i] = 1.;
                    }
                }
            }
        }
        legend
            .iter()
            .zip(&mask)
            .map(|(&l, &m)| l > 0. && m)
            .collect()
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "drawn size is positive and capped at 4096"
    )]
    fn legend_alpha(&self, width: u32, height: u32) -> Vec<f32> {
        let w = width as usize;
        let h = height as usize;
        let mut legend = vec![0f32; w * h];
        if self.legend_w == 0
            || self.legend_h == 0
            || self.legend.len() != (self.legend_w * self.legend_h) as usize
        {
            return legend;
        }
        let lw = self.legend_w;
        let lh = self.legend_h;
        for y in 0..h {
            let sy0 = (y as u32 * lh / height).min(lh - 1);
            let sy1 = (((y as u32 + 1) * lh).div_ceil(height)).clamp(sy0 + 1, lh);
            for x in 0..w {
                let sx0 = (x as u32 * lw / width).min(lw - 1);
                let sx1 = (((x as u32 + 1) * lw).div_ceil(width)).clamp(sx0 + 1, lw);
                let mut hit = false;
                'cells: for sy in sy0..sy1 {
                    for sx in sx0..sx1 {
                        if self.legend[(sy * lw + sx) as usize] {
                            hit = true;
                            break 'cells;
                        }
                    }
                }
                if hit {
                    legend[y * w + x] = 1.;
                }
            }
        }
        legend
    }

    /// Left, top, right and bottom edges of the hole grid.
    fn hole_bounds(&self) -> [f32; 4] {
        self.segments
            .iter()
            .fold([1., 1., 0., 0.], |[left, top, right, bottom], seg| {
                [
                    left.min(seg.x),
                    top.min(seg.y),
                    right.max(seg.x + seg.w),
                    bottom.max(seg.y + seg.h),
                ]
            })
    }

    /// Whether these holes line up with the ones measured on `render`.
    fn fits(&self, render: &Self) -> bool {
        (self.aspect / render.aspect - 1.).abs() <= GEOMETRY_TOLERANCE
            && self
                .hole_bounds()
                .iter()
                .zip(render.hole_bounds())
                .all(|(own, other)| (own - other).abs() <= GEOMETRY_TOLERANCE)
    }

    /// The device pixels to light under a render drawn `width` × `height` device
    /// pixels large, remembered until that size changes.
    pub(crate) fn lit_spans(&self, width: f32, height: f32) -> Arc<[GlowSpan]> {
        let mut coverage = lock(&self.coverage);
        if let Some(hit) = coverage.as_ref().filter(|hit| {
            hit.width.to_bits() == width.to_bits() && hit.height.to_bits() == height.to_bits()
        }) {
            return Arc::clone(&hit.spans);
        }
        let spans: Arc<[GlowSpan]> = cover(&self.segments, width, height).into();
        *coverage = Some(Coverage {
            width,
            height,
            spans: Arc::clone(&spans),
        });
        spans
    }

    /// A run that crosses a row boundary is split so every segment stays on one
    /// row.
    #[expect(
        clippy::cast_precision_loss,
        reason = "mask coords are < 8192 px — well within f32 mantissa"
    )]
    fn from_mask(mask: &GlowMask) -> Option<Self> {
        let (w, h) = (mask.width, mask.height);
        if w == 0 || h == 0 || w > MAX_MASK_DIM || h > MAX_MASK_DIM {
            warn!(w, h, "glow: precomputed mask dimensions out of range");
            return None;
        }
        let total = u64::from(w) * u64::from(h);
        if mask.runs.iter().map(|&r| u64::from(r)).sum::<u64>() != total {
            warn!(w, h, "glow: precomputed mask runs don't cover width*height");
            return None;
        }
        let (wf, hf) = (w as f32, h as f32);
        let mut segments = Vec::new();
        let mut idx: u64 = 0;
        let mut on = false;
        for &run in &mask.runs {
            if on && run > 0 {
                let mut start = idx;
                let end = idx + u64::from(run);
                while start < end {
                    let row = start / u64::from(w);
                    let col = start % u64::from(w);
                    let seg_end = end.min((row + 1) * u64::from(w));
                    segments.push(GlowSeg {
                        x: col as f32 / wf,
                        y: row as f32 / hf,
                        w: (seg_end - start) as f32 / wf,
                        h: 1.0 / hf,
                    });
                    start = seg_end;
                }
            }
            idx += u64::from(run);
            on = !on;
        }
        (!segments.is_empty()).then(|| Self::new(wf / hf, segments))
    }
}

/// Every device pixel a segment touches, each lit once: overlapping translucent
/// quads would add up to a brighter one.
fn cover(segments: &[GlowSeg], width: f32, height: f32) -> Vec<GlowSpan> {
    // Keeps an edge that rounding put just past a pixel boundary off the next pixel.
    const SLACK: f32 = 1e-2;
    let range = |start: f32, len: f32, extent: f32| {
        let first = (start * extent + SLACK).floor().max(0.);
        let end = ((start + len) * extent - SLACK).ceil().min(extent);
        (first, end)
    };
    let mut runs: Vec<GlowSpan> = Vec::new();
    for segment in segments {
        let (left, right) = range(segment.x, segment.w, width);
        let (mut y, bottom) = range(segment.y, segment.h, height);
        while right > left && y < bottom {
            runs.push(GlowSpan {
                x: left,
                y,
                len: right - left,
            });
            y += 1.;
        }
    }
    runs.sort_unstable_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
    runs.dedup_by(|next, kept| {
        let joins = next.y <= kept.y && next.x <= kept.x + kept.len;
        if joins {
            kept.len = kept.len.max(next.x + next.len - kept.x);
        }
        joins
    });
    runs
}

#[cfg(test)]
mod tests {
    use image::ImageFormat;

    use super::*;

    #[test]
    fn from_mask_extracts_on_runs_as_normalized_segments() {
        // 4x2 mask, runs alternate off/on starting off: off2, on2, off3, on1.
        // Row-major idx 2..4 ON (row 0, cols 2-3); idx 7 ON (row 1, col 3).
        let mask = GlowMask {
            width: 4,
            height: 2,
            runs: vec![2, 2, 3, 1],
        };
        let geom = GlowGeometry::from_mask(&mask).expect("valid mask");
        assert!((geom.aspect - 2.0).abs() < 1e-6);
        assert_eq!(geom.segments.len(), 2);
        let first = geom.segments[0];
        assert!((first.x - 0.5).abs() < 1e-6); // col 2 / 4
        assert!((first.y - 0.0).abs() < 1e-6); // row 0
        assert!((first.w - 0.5).abs() < 1e-6); // len 2 / 4
        let second = geom.segments[1];
        assert!((second.x - 0.75).abs() < 1e-6); // col 3 / 4
        assert!((second.y - 0.5).abs() < 1e-6); // row 1 / 2
    }

    #[test]
    fn from_mask_splits_a_run_across_rows() {
        // 2x2, runs off1 on3: idx 1 (row 0 col 1) + idx 2..4 (row 1) → 2 segments.
        let mask = GlowMask {
            width: 2,
            height: 2,
            runs: vec![1, 3],
        };
        let geom = GlowGeometry::from_mask(&mask).expect("valid mask");
        assert_eq!(geom.segments.len(), 2);
    }

    #[test]
    fn from_mask_rejects_bad_run_total() {
        let mask = GlowMask {
            width: 4,
            height: 4,
            runs: vec![3, 2], // sums to 5, not 16
        };
        assert!(GlowGeometry::from_mask(&mask).is_none());
    }

    const RING: &[&[u8]] = &[
        &[0, 0, 0, 0, 0],
        &[0, 1, 1, 1, 0],
        &[0, 1, 0, 1, 0],
        &[0, 1, 1, 1, 0],
        &[0, 0, 0, 0, 0],
    ];

    /// [`RING`] with its hole filled and another opened one column to the right.
    const SHIFTED_RING: &[&[u8]] = &[
        &[0, 0, 0, 0, 0],
        &[1, 1, 1, 1, 1],
        &[1, 1, 1, 0, 1],
        &[1, 1, 1, 1, 1],
        &[0, 0, 0, 0, 0],
    ];

    /// A baked mask whose one hole is a column left of [`RING`]'s.
    const SHIFTED_MASK: &str = r#"{"glow":{"width":5,"height":5,"runs":[11,1,13]}}"#;

    /// The holes a measurement found.
    fn lit(measured: Measurement) -> GlowGeometry {
        match measured {
            Measurement::Lit(geometry) => *geometry,
            Measurement::Unlit => panic!("the render encloses no hole"),
            Measurement::Unreadable => panic!("the render could not be read"),
        }
    }

    /// The ticket a request that starts a measurement hands out.
    fn spawned(request: &GlowRequest) -> u64 {
        match request {
            GlowRequest::Spawn { ticket } => *ticket,
            GlowRequest::Settled(_) => panic!("the slot was settled"),
            GlowRequest::InFlight => panic!("the slot was building"),
        }
    }

    /// The format is explicit, so `name` needs no extension.
    fn write_render(
        dir: &std::path::Path,
        name: &str,
        format: ImageFormat,
        rows: &[&[u8]],
    ) -> std::path::PathBuf {
        let h = u32::try_from(rows.len()).expect("test image height fits u32");
        let w = u32::try_from(rows[0].len()).expect("test image width fits u32");
        let mut img = image::RgbaImage::new(w, h);
        for (y, row) in rows.iter().enumerate() {
            for (x, &cell) in row.iter().enumerate() {
                let alpha = if cell == 1 { 255 } else { 0 };
                let (x, y) = (
                    u32::try_from(x).expect("test x fits u32"),
                    u32::try_from(y).expect("test y fits u32"),
                );
                img.put_pixel(x, y, image::Rgba([40, 40, 40, alpha]));
            }
        }
        let path = dir.join(name);
        img.save_with_format(&path, format).expect("write render");
        path
    }

    #[test]
    fn computed_geometry_finds_only_enclosed_holes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_render(dir.path(), "ring.png", ImageFormat::Png, RING);
        let geom = lit(measure(&path));
        assert_eq!(geom.segments.len(), 1);
        let seg = geom.segments[0];
        assert!((seg.x - 0.4).abs() < 1e-6, "hole at col 2 of 5");
        assert!((seg.y - 0.4).abs() < 1e-6, "hole at row 2 of 5");
        assert!((geom.aspect - 1.0).abs() < 1e-6);
    }

    #[test]
    fn computed_geometry_reads_a_render_named_without_an_extension() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The catalog names renders by bare UUID, e.g. the G316 X's WebP ones.
        // WebP decoding reaches this crate through gpui's `image/webp`.
        for (name, format) in [
            ("45a9d07d-91e8-47d6-92b3-f3827d951246", ImageFormat::Png),
            ("88c7bb4c-5dd5-4a24-b4f4-8141e3ff2972", ImageFormat::WebP),
        ] {
            let path = write_render(dir.path(), name, format, RING);
            let segments = lit(measure(&path)).segments.len();
            assert_eq!(segments, 1, "{format:?} render named {name}");
        }
    }

    #[test]
    fn computed_geometry_skips_a_render_no_decoder_reads() {
        let dir = tempfile::tempdir().expect("tempdir");
        // The head of a G HUB encrypted asset, under a bare UUID name.
        let path = dir.path().join("58ee56b0-5ca6-4e7b-b764-2d1746094b78");
        std::fs::write(&path, b"!\x05! \x82\0\0\0{\"key-id\": \"ad3e4085\"}").expect("write blob");
        assert!(matches!(measure(&path), Measurement::Unreadable));
    }

    #[test]
    fn computed_geometry_ignores_border_connected_transparency() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A C-shape: the notch opens to the border, so nothing is enclosed.
        let path = write_render(
            dir.path(),
            "open.png",
            ImageFormat::Png,
            &[&[1, 1, 1], &[1, 0, 0], &[1, 1, 1]],
        );
        assert!(matches!(measure(&path), Measurement::Unlit));
    }

    #[test]
    fn computed_geometry_skips_fully_opaque_renders() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_render(
            dir.path(),
            "solid.png",
            ImageFormat::Png,
            &[&[1, 1], &[1, 1]],
        );
        assert!(matches!(measure(&path), Measurement::Unlit));
    }

    #[test]
    fn resolve_uses_the_rendered_image_not_a_shifted_depot_mask() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_render(dir.path(), "front.png", ImageFormat::Png, RING);
        std::fs::write(dir.path().join("metadata.json"), SHIFTED_MASK).expect("write mask");
        let hole = lit(measure(&path)).segments[0];
        assert!((hole.x - 0.4).abs() < 1e-6, "hole at {}", hole.x);
    }

    #[test]
    fn a_baked_mask_that_fits_the_render_is_used() {
        let dir = tempfile::tempdir().expect("tempdir");
        // Two holes at the ends of the middle row; the mask joins them up.
        let rows: &[&[u8]] = &[&[1; 5], &[1, 0, 1, 0, 1], &[1; 5]];
        let path = write_render(dir.path(), "front.png", ImageFormat::Png, rows);
        assert_eq!(lit(measure(&path)).segments.len(), 2);
        let bake = |glow: &str| {
            let text = format!(r#"{{"glow":{glow}}}"#);
            std::fs::write(dir.path().join("metadata.json"), text).expect("write mask");
            lit(measure(&path)).segments.len()
        };
        assert_eq!(bake(r#"{"width":5,"height":3,"runs":[6,3,6]}"#), 1);
        assert_eq!(
            bake(r#"{"width":5,"height":6,"runs":[11,3,2,3,11]}"#),
            2,
            "the same hole bounds on another aspect"
        );
    }

    #[test]
    fn dilation_stays_inside_the_silhouette_and_skips_specks() {
        let dir = tempfile::tempdir().expect("tempdir");
        // A body over x 100..620, y 20..80, whose hole is one pixel from its left
        // edge and far from the others, and a one-pixel speck to its right.
        let path = dir.path().join("front.png");
        image::RgbaImage::from_fn(720, 100, |x, y| {
            let body = (100..620).contains(&x) && (20..80).contains(&y);
            let hole = (101..111).contains(&x) && (40..50).contains(&y);
            let speck = (x, y) == (500, 30);
            image::Rgba([40, 40, 40, if body && !hole && !speck { 255 } else { 0 }])
        })
        .save(&path)
        .expect("write render");
        let [left, top, right, bottom] = lit(measure(&path)).hole_bounds();
        assert!((left * 720. - 100.).abs() < 1e-3, "left {left}");
        assert!((right * 720. - 113.).abs() < 1e-3, "right {right}");
        assert!((top * 100. - 38.).abs() < 1e-3, "top {top}");
        assert!((bottom * 100. - 52.).abs() < 1e-3, "bottom {bottom}");
    }

    #[test]
    fn the_baked_mask_stands_in_for_an_unreadable_render() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("front.png");
        std::fs::write(&path, b"not an image").expect("write blob");
        std::fs::write(dir.path().join("metadata.json"), SHIFTED_MASK).expect("write mask");
        let hole = lit(measure(&path)).segments[0];
        assert!((hole.x - 0.2).abs() < 1e-6, "hole at {}", hole.x);
    }

    #[test]
    fn a_render_without_holes_borrows_no_other_glow() {
        let dir = tempfile::tempdir().expect("tempdir");
        write_render(dir.path(), "side.png", ImageFormat::Png, RING);
        let hero = write_render(dir.path(), "front.png", ImageFormat::Png, &[&[1, 1]]);
        std::fs::write(dir.path().join("metadata.json"), SHIFTED_MASK).expect("write mask");
        assert!(matches!(measure(&hero), Measurement::Unlit));
    }

    #[test]
    fn hidpi_legend_uses_device_pixels() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_render(dir.path(), "front.png", ImageFormat::Png, RING);
        let spans = lit(measure(&path)).lit_spans(10., 10.);
        let row = |y| GlowSpan { x: 4., y, len: 2. };
        assert_eq!(*spans, [row(4.), row(5.)], "one source pixel is 2×2 at 2×");
    }

    #[test]
    fn overlapping_holes_light_a_device_pixel_once() {
        let seg = |x| GlowSeg {
            x,
            y: 0.,
            w: 0.3,
            h: 0.1,
        };
        let spans = cover(&[seg(0.4), seg(0.), seg(0.2)], 2., 1.);
        assert_eq!(
            spans,
            [GlowSpan {
                x: 0.,
                y: 0.,
                len: 2.
            }]
        );
    }

    #[test]
    fn repaints_reuse_coverage_until_the_size_changes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_render(dir.path(), "front.png", ImageFormat::Png, RING);
        let geometry = lit(measure(&path));
        let first = geometry.lit_spans(10., 10.);
        assert!(Arc::ptr_eq(&first, &geometry.lit_spans(10., 10.)));
        assert_ne!(*first, *geometry.lit_spans(20., 20.));
        let path = write_render(dir.path(), "other.png", ImageFormat::Png, SHIFTED_RING);
        drop(geometry);
        assert_ne!(*first, *lit(measure(&path)).lit_spans(10., 10.));
    }

    #[test]
    fn a_failed_build_is_retried_and_an_unlit_one_is_not() {
        let mut slots = GlowSlots::default();
        let path = Path::new("front.png");
        let failed = spawned(&slots.request(path));
        assert!(matches!(slots.request(path), GlowRequest::InFlight));
        assert!(!slots.finish(path, failed, Measurement::Unreadable));

        let retried = spawned(&slots.request(path));
        assert_ne!(failed, retried);
        let glow = || Measurement::Lit(Box::new(GlowGeometry::new(1., Vec::new())));
        assert!(!slots.finish(path, failed, glow()), "a stale ticket");
        assert!(matches!(slots.request(path), GlowRequest::InFlight));
        assert!(slots.finish(path, retried, glow()));
        assert!(matches!(slots.request(path), GlowRequest::Settled(Some(_))));

        let unlit = Path::new("solid.png");
        let ticket = spawned(&slots.request(unlit));
        assert!(!slots.finish(unlit, ticket, Measurement::Unlit));
        assert!(matches!(slots.request(unlit), GlowRequest::Settled(None)));
    }

    #[gpui::test]
    fn cold_glow_request_does_not_decode_on_ui_thread(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_render(dir.path(), "front.png", ImageFormat::Png, RING);
        let cache: &'static GlowCache = Box::leak(Box::default());
        assert!(cx.update(|cx| request_from(cache, &path, cx)).is_none());
        assert!(
            matches!(
                lock(cache).slots.get(&path),
                Some(GlowSlot::Building { .. })
            ),
            "the request itself measured the render"
        );
        cx.run_until_parked();
        assert!(cx.update(|cx| request_from(cache, &path, cx)).is_some());
    }

    #[gpui::test]
    fn glow_refresh_remeasures_replaced_render(cx: &mut gpui::TestAppContext) {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = write_render(dir.path(), "front.png", ImageFormat::Png, RING);
        let cache: &'static GlowCache = Box::leak(Box::default());
        let started_before = spawned(&lock(cache).request(&path));
        let old = measure(&path);

        write_render(dir.path(), "front.png", ImageFormat::Png, SHIFTED_RING);
        lock(cache).clear();
        assert!(cx.update(|cx| request_from(cache, &path, cx)).is_none());
        assert!(
            !lock(cache).finish(&path, started_before, old),
            "work started before the clear is stale"
        );
        cx.run_until_parked();
        let hole = |cx: &mut gpui::TestAppContext| {
            cx.update(|cx| request_from(cache, &path, cx))
                .expect("the replaced render is measured")
                .segments[0]
                .x
        };
        assert!((hole(cx) - 0.6).abs() < 1e-6);

        write_render(dir.path(), "front.png", ImageFormat::Png, RING);
        assert!((hole(cx) - 0.6).abs() < 1e-6, "settled until a refresh");
        lock(cache).clear();
        assert!(cx.update(|cx| request_from(cache, &path, cx)).is_none());
        cx.run_until_parked();
        assert!((hole(cx) - 0.4).abs() < 1e-6);
    }
}
