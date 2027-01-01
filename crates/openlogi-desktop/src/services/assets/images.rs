use std::collections::{HashMap, VecDeque};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use gpui::{
    App, Bounds, Corners, IntoElement, Pixels, RenderImage, RenderOnce, Styled as _, Window,
    canvas, img, point, px, size,
};
use image::imageops::FilterType;
use openlogi_assets::{DepotManifest, FRONT_RENDER_FILES};
use tracing::warn;

/// Validated physical pixel dimensions; an unknown size is `Option<ImageSize>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct ImageSize {
    width: NonZeroU32,
    height: NonZeroU32,
}

impl ImageSize {
    /// Reject an empty image at the file or layout boundary.
    pub const fn new(width: u32, height: u32) -> Option<Self> {
        match (NonZeroU32::new(width), NonZeroU32::new(height)) {
            (Some(width), Some(height)) => Some(Self { width, height }),
            _ => None,
        }
    }

    pub const fn width(self) -> u32 {
        self.width.get()
    }

    pub const fn height(self) -> u32 {
        self.height.get()
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "raster sizes fit within f32 precision"
    )]
    pub fn aspect(self) -> f32 {
        self.width() as f32 / self.height() as f32
    }

    /// Round physical layout bounds, clamping each axis to a drawable pixel.
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "layout dimensions saturate at u32 bounds and clamp to one pixel"
    )]
    fn from_layout(width: f32, height: f32) -> Self {
        Self {
            width: NonZeroU32::new(width.round() as u32).unwrap_or(NonZeroU32::MIN),
            height: NonZeroU32::new(height.round() as u32).unwrap_or(NonZeroU32::MIN),
        }
    }
}

/// A WebP `VP8X` or `VP8 ` size ends at byte 30, a PNG one at byte 24.
const DIMENSIONS_HEADER_LEN: usize = 30;

/// The catalog ships renders as PNG and as WebP, many of them under a bare UUID
/// name, so the leading bytes pick the format, not the extension. Only those
/// bytes are read — much cheaper than decoding the whole image.
pub(super) fn read_image_dimensions(path: &Path) -> std::io::Result<ImageSize> {
    use std::fs::File;
    use std::io::Read;

    let mut header = Vec::with_capacity(DIMENSIONS_HEADER_LEN);
    File::open(path)?
        .take(DIMENSIONS_HEADER_LEN as u64)
        .read_to_end(&mut header)?;
    png_dimensions(&header)
        .or_else(|| webp_dimensions(&header))
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "no PNG or WebP image size in the file header",
            )
        })
}

/// PNG: the 8-byte signature, then the `IHDR` chunk, which is always first.
/// After its 4-byte length and its tag, the data opens with the width and the
/// height as big-endian `u32`s.
fn png_dimensions(header: &[u8]) -> Option<ImageSize> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];

    let ihdr = header
        .strip_prefix(&SIGNATURE)?
        .get(4..)?
        .strip_prefix(b"IHDR")?;
    let (width, rest) = ihdr.split_first_chunk::<4>()?;
    let height = rest.first_chunk::<4>()?;
    ImageSize::new(u32::from_be_bytes(*width), u32::from_be_bytes(*height))
}

/// WebP (RFC 9649): a `RIFF` container of form `WEBP`. Its first chunk, after
/// a 4-byte tag and a 4-byte length, carries the size:
/// - `VP8X` (extended format): after 4 bytes of flags, the canvas width and
///   height minus one, each 24-bit little-endian.
/// - `VP8 ` (lossy): after the 3-byte frame tag and the key-frame start code,
///   the width and height as 14-bit little-endian values; the top 2 bits of
///   each `u16` are a scale.
/// - `VP8L` (lossless): after the `0x2f` signature, the width and height minus
///   one, packed as the low two 14-bit fields of a little-endian `u32`.
fn webp_dimensions(header: &[u8]) -> Option<ImageSize> {
    const VP8_START_CODE: [u8; 3] = [0x9d, 0x01, 0x2a];
    const VP8L_SIGNATURE: [u8; 1] = [0x2f];

    let form = header
        .strip_prefix(b"RIFF")?
        .get(4..)?
        .strip_prefix(b"WEBP")?;
    let (tag, chunk) = form.split_first_chunk::<4>()?;
    let data = chunk.get(4..)?;
    match tag {
        b"VP8X" => {
            let (width, rest) = data.get(4..)?.split_first_chunk::<3>()?;
            let height = rest.first_chunk::<3>()?;
            ImageSize::new(u24_le(*width) + 1, u24_le(*height) + 1)
        }
        b"VP8 " => {
            let frame = data.get(3..)?.strip_prefix(&VP8_START_CODE)?;
            let (width, rest) = frame.split_first_chunk::<2>()?;
            let height = rest.first_chunk::<2>()?;
            ImageSize::new(u14_le(*width), u14_le(*height))
        }
        b"VP8L" => {
            let bits = data.strip_prefix(&VP8L_SIGNATURE)?.first_chunk::<4>()?;
            let bits = u32::from_le_bytes(*bits);
            ImageSize::new(
                (bits & FOURTEEN_BITS) + 1,
                ((bits >> 14) & FOURTEEN_BITS) + 1,
            )
        }
        _ => None,
    }
}

/// The width and height fields of the WebP bitstreams are 14 bits wide.
const FOURTEEN_BITS: u32 = 0x3fff;

fn u24_le([b0, b1, b2]: [u8; 3]) -> u32 {
    u32::from_le_bytes([b0, b1, b2, 0])
}

fn u14_le(bytes: [u8; 2]) -> u32 {
    u32::from(u16::from_le_bytes(bytes)) & FOURTEEN_BITS
}

/// The extension says nothing: the catalog names many renders by bare UUID,
/// most of them PNG or WebP. G HUB ships some colour variants encrypted under
/// the same kind of name (the pink and purple G502 LIGHTSPEED, #2375), and no
/// decoder reads those.
pub(super) fn is_drawable_image(path: &Path) -> bool {
    use std::fs::File;
    use std::io::Read;

    // `RIFF????WEBP`, the longest signature `guess_format` needs.
    let mut header = Vec::with_capacity(16);
    File::open(path)
        .and_then(|file| file.take(16).read_to_end(&mut header))
        .is_ok_and(|_| image::guess_format(&header).is_ok())
}

/// Resolve every resource through the same model and depot candidates.
pub(super) fn find_variant_in_manifest(
    manifest: &DepotManifest,
    entry: &openlogi_assets::DeviceEntry,
    depot: &str,
    ext: u8,
    resource: openlogi_assets::manifest::DepotResource,
) -> Option<String> {
    use openlogi_assets::manifest::DepotResource;

    let candidates = candidate_manifest_bases(entry, depot);
    let lookup = |ext| {
        candidates.iter().find_map(|base| {
            manifest
                .resource_for_variant(base, ext, resource)
                .or_else(|| {
                    (resource == DepotResource::Front)
                        .then(|| manifest.resource_for_variant(base, ext, DepotResource::Camera))
                        .flatten()
                })
        })
    };
    match lookup(ext) {
        None if resource == DepotResource::Front
            && entry.preferred_file(&FRONT_RENDER_FILES).is_none() =>
        {
            lookup(0)
        }
        found => found,
    }
    .map(str::to_string)
}

/// The stripped `_ext\d+` stem serves depots like `pro_keyboard_ext1`.
pub(super) fn candidate_manifest_bases(
    entry: &openlogi_assets::DeviceEntry,
    depot: &str,
) -> Vec<String> {
    let mut candidates = Vec::new();
    for id in entry.model_id_candidates() {
        if !candidates
            .iter()
            .any(|c: &String| c.eq_ignore_ascii_case(id))
        {
            candidates.push(id.to_string());
        }
    }
    if !candidates
        .iter()
        .any(|c: &String| c.eq_ignore_ascii_case(depot))
    {
        candidates.push(depot.to_string());
    }
    if let Some((stem, suffix)) = depot.rsplit_once("_ext")
        && !suffix.is_empty()
        && suffix.chars().all(|c| c.is_ascii_digit())
        && !candidates
            .iter()
            .any(|c: &String| c.eq_ignore_ascii_case(stem))
    {
        candidates.push(stem.to_string());
    }
    // A sibling's variants keep their own base (`g512_ext6` in the G513 depot).
    for base in super::depot_sibling_manifest_bases(&entry.display_name) {
        if !candidates
            .iter()
            .any(|c: &String| c.eq_ignore_ascii_case(base))
        {
            candidates.push(base.to_string());
        }
    }
    candidates
}

/// Read once per [`load_files`](super::AssetResolver::load_files) so the
/// variant lookups above don't re-parse it for each candidate base.
pub(super) fn load_manifest(dir: &Path) -> Option<DepotManifest> {
    let manifest_path = dir.join("manifest.json");
    if !manifest_path.exists() {
        return None;
    }
    DepotManifest::load_from(&manifest_path)
        .map_err(
            |e| warn!(error = ?e, path = %manifest_path.display(), "depot manifest unreadable"),
        )
        .ok()
}

const MAX_SCALED_CACHE_ENTRIES: usize = 128;
const MAX_DECODED_SOURCES: usize = 64;
pub(crate) const MAX_FALLBACK_ENTRIES: usize = 32;

type ScaledImageEntry = (Arc<RenderImage>, ImageSize);
type ScaledKey = (PathBuf, ImageSize);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct FileStamp {
    len: u64,
    modified: Option<SystemTime>,
    content_hash: u64,
}

impl FileStamp {
    /// Returns the raw bytes too, so callers can decode directly from memory
    /// without a second read.
    #[must_use]
    pub fn read_with_bytes(path: &Path) -> Option<(Self, Vec<u8>)> {
        use std::hash::{Hash as _, Hasher as _};
        let meta = std::fs::metadata(path).ok()?;
        let bytes = std::fs::read(path).ok()?;
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytes.hash(&mut hasher);
        let stamp = Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            content_hash: hasher.finish(),
        };
        Some((stamp, bytes))
    }
}

struct DecodedSource {
    stamp: FileStamp,
    premul_rgba: image::RgbaImage,
    size: ImageSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WorkTicket {
    epoch: u64,
    id: u64,
}

/// Explicit per-key lifecycle state so in-flight work and ready textures are
/// never tracked through independent maps that could disagree.
#[derive(Clone)]
enum SlotState {
    Building {
        ticket: WorkTicket,
        fallback: Option<ScaledImageEntry>,
        prev_ready: Option<(FileStamp, ScaledImageEntry)>,
        needs_recheck: bool,
    },
    Ready {
        stamp: FileStamp,
        image: ScaledImageEntry,
        needs_recheck: bool,
    },
}

pub(crate) enum RequestStep {
    Ready(ScaledImageEntry),
    InFlight {
        display: Option<ScaledImageEntry>,
    },
    Spawn {
        ticket: WorkTicket,
        display: Option<ScaledImageEntry>,
    },
}

#[derive(Default)]
pub(crate) struct BuildResult {
    pub(crate) image: Option<ScaledImageEntry>,
    pub(crate) recheck: bool,
}

enum CacheTransition {
    BeginRequest {
        key: ScaledKey,
    },
    MarkForRefresh,
    StoreDecodedSource {
        epoch: u64,
        path: PathBuf,
        source: Arc<DecodedSource>,
    },
    FinishBuild {
        key: ScaledKey,
        ticket: WorkTicket,
        built: Option<(FileStamp, ScaledImageEntry)>,
    },
    Clear,
}

enum TransitionOutcome {
    Step(RequestStep),
    Published(bool),
    Refreshed,
    Cleared,
}

#[derive(Default)]
struct ScaledCacheState {
    epoch: u64,
    next_ticket_id: u64,
    sources: HashMap<PathBuf, Arc<DecodedSource>>,
    source_order: VecDeque<PathBuf>,
    slots: HashMap<ScaledKey, SlotState>,
    slot_order: VecDeque<ScaledKey>,
    fallbacks: VecDeque<(PathBuf, ScaledImageEntry)>,
    #[cfg(test)]
    decode_counts: HashMap<PathBuf, usize>,
}

impl ScaledCacheState {
    fn fallback_for(&self, path: &Path) -> Option<ScaledImageEntry> {
        self.fallbacks
            .iter()
            .rev()
            .find(|(p, _)| p == path)
            .map(|(_, entry)| entry.clone())
    }

    fn record_fallback(&mut self, path: PathBuf, entry: ScaledImageEntry) {
        self.fallbacks.retain(|(p, _)| p != &path);
        if self.fallbacks.len() >= MAX_FALLBACK_ENTRIES {
            self.fallbacks.pop_front();
        }
        self.fallbacks.push_back((path, entry));
    }

    fn touch_slot(&mut self, key: &ScaledKey) {
        if self.slot_order.back() == Some(key) {
            return;
        }
        self.slot_order.retain(|k| k != key);
        self.slot_order.push_back(key.clone());
    }

    fn touch_source(&mut self, path: &Path) {
        if self.source_order.back().is_some_and(|p| p == path) {
            return;
        }
        self.source_order.retain(|p| p != path);
        self.source_order.push_back(path.to_path_buf());
    }

    fn insert_slot(&mut self, key: ScaledKey, state: SlotState) {
        if self.slots.contains_key(&key) {
            self.touch_slot(&key);
        } else {
            if self.slots.len() >= MAX_SCALED_CACHE_ENTRIES
                && let Some(oldest) = self.slot_order.pop_front()
            {
                self.slots.remove(&oldest);
            }
            self.slot_order.push_back(key.clone());
        }
        self.slots.insert(key, state);
    }

    /// Single transition owner for all state mutations in [`ScaledCacheState`].
    fn transition(&mut self, op: CacheTransition) -> TransitionOutcome {
        match op {
            CacheTransition::Clear => {
                self.epoch = self.epoch.wrapping_add(1);
                self.sources.clear();
                self.source_order.clear();
                self.slots.clear();
                self.slot_order.clear();
                self.fallbacks.clear();
                TransitionOutcome::Cleared
            }
            CacheTransition::MarkForRefresh => {
                for state in self.slots.values_mut() {
                    match state {
                        SlotState::Ready { needs_recheck, .. }
                        | SlotState::Building { needs_recheck, .. } => *needs_recheck = true,
                    }
                }
                TransitionOutcome::Refreshed
            }
            CacheTransition::BeginRequest { key } => {
                TransitionOutcome::Step(self.begin_request_slot(key))
            }
            CacheTransition::StoreDecodedSource {
                epoch,
                path,
                source,
            } => {
                if epoch != self.epoch {
                    return TransitionOutcome::Published(false);
                }
                if self.sources.contains_key(&path) {
                    self.touch_source(&path);
                } else {
                    if self.sources.len() >= MAX_DECODED_SOURCES
                        && let Some(oldest) = self.source_order.pop_front()
                    {
                        self.sources.remove(&oldest);
                    }
                    self.source_order.push_back(path.clone());
                }
                self.sources.insert(path.clone(), source);
                #[cfg(test)]
                {
                    let count = self.decode_counts.entry(path).or_insert(0);
                    *count = count.saturating_add(1);
                }
                TransitionOutcome::Published(true)
            }
            CacheTransition::FinishBuild { key, ticket, built } => {
                TransitionOutcome::Published(self.finish_slot_build(key, ticket, built))
            }
        }
    }

    fn begin_request_slot(&mut self, key: ScaledKey) -> RequestStep {
        if let Some(existing) = self.slots.get(&key).cloned() {
            return match existing {
                SlotState::Ready {
                    stamp,
                    image,
                    needs_recheck,
                } => {
                    if !needs_recheck {
                        self.touch_slot(&key);
                        return RequestStep::Ready(image);
                    }
                    let ticket = self.issue_ticket();
                    self.slots.insert(
                        key,
                        SlotState::Building {
                            ticket,
                            fallback: Some(image.clone()),
                            prev_ready: Some((stamp, image.clone())),
                            needs_recheck: false,
                        },
                    );
                    RequestStep::Spawn {
                        ticket,
                        display: Some(image),
                    }
                }
                SlotState::Building { fallback, .. } => RequestStep::InFlight { display: fallback },
            };
        }
        let fallback = self.fallback_for(&key.0);
        let ticket = self.issue_ticket();
        self.insert_slot(
            key,
            SlotState::Building {
                ticket,
                fallback: fallback.clone(),
                prev_ready: None,
                needs_recheck: false,
            },
        );
        RequestStep::Spawn {
            ticket,
            display: fallback,
        }
    }

    fn finish_slot_build(
        &mut self,
        key: ScaledKey,
        ticket: WorkTicket,
        built: Option<(FileStamp, ScaledImageEntry)>,
    ) -> bool {
        if ticket.epoch != self.epoch {
            return false;
        }
        let Some(SlotState::Building {
            ticket: active,
            needs_recheck,
            ..
        }) = self.slots.get(&key)
        else {
            return false;
        };
        if *active != ticket {
            return false;
        }
        let needs_recheck = *needs_recheck;
        if let Some((stamp, image)) = built {
            self.record_fallback(key.0.clone(), image.clone());
            self.slots.insert(
                key,
                SlotState::Ready {
                    stamp,
                    image,
                    // Publish and wake the renderer even if a download finished
                    // during this build. The next frame rechecks the source.
                    needs_recheck,
                },
            );
            true
        } else {
            self.slots.remove(&key);
            self.slot_order.retain(|k| k != &key);
            needs_recheck
        }
    }

    fn issue_ticket(&mut self) -> WorkTicket {
        self.next_ticket_id = self.next_ticket_id.wrapping_add(1);
        WorkTicket {
            epoch: self.epoch,
            id: self.next_ticket_id,
        }
    }
}

#[derive(Default)]
pub(crate) struct ScaledImageCache {
    inner: Mutex<ScaledCacheState>,
    #[cfg(test)]
    stamp_reads: AtomicUsize,
}

impl ScaledImageCache {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            let _ = guard.transition(CacheTransition::Clear);
        }
    }

    /// Mark cached textures so their next request rechecks on-disk [`FileStamp`]
    /// freshness on the background executor after an asset download completes.
    pub fn mark_for_refresh(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            let _ = guard.transition(CacheTransition::MarkForRefresh);
        }
    }

    /// Performs no UI-thread file I/O: freshness checks and decoding run in the
    /// background while any fallback texture is drawn.
    #[must_use]
    pub fn begin_request(&self, path: &Path, bounds: ImageSize) -> RequestStep {
        let key = (path.to_path_buf(), bounds);
        let Ok(mut guard) = self.inner.lock() else {
            return RequestStep::InFlight { display: None };
        };
        match guard.transition(CacheTransition::BeginRequest { key }) {
            TransitionOutcome::Step(step) => step,
            _ => RequestStep::InFlight { display: None },
        }
    }

    /// A download that overtook a failed build still needs a frame to retry.
    /// Cleared epochs and superseded tickets cannot repaint their successors.
    pub fn run_ticket(&self, path: &Path, bounds: ImageSize, ticket: WorkTicket) -> BuildResult {
        let key = (path.to_path_buf(), bounds);
        let built = self.compute_for_epoch(&key, ticket);
        let Ok(mut guard) = self.inner.lock() else {
            return BuildResult::default();
        };
        let result = built.as_ref().map(|(_, entry)| entry.clone());
        match guard.transition(CacheTransition::FinishBuild { key, ticket, built }) {
            TransitionOutcome::Published(true) => BuildResult {
                recheck: result.is_none(),
                image: result,
            },
            _ => BuildResult::default(),
        }
    }

    fn compute_for_epoch(
        &self,
        key: &ScaledKey,
        ticket: WorkTicket,
    ) -> Option<(FileStamp, ScaledImageEntry)> {
        let path = key.0.as_path();
        #[cfg(test)]
        self.stamp_reads.fetch_add(1, Ordering::Relaxed);
        let (stamp, bytes) = FileStamp::read_with_bytes(path)?;
        let (prev_ready, cached_source) = {
            let mut guard = self.inner.lock().ok()?;
            if guard.epoch != ticket.epoch {
                return None;
            }
            let prev = match guard.slots.get(key) {
                Some(SlotState::Building {
                    ticket: active,
                    prev_ready,
                    ..
                }) if *active == ticket => prev_ready.clone(),
                _ => None,
            };
            let src = guard
                .sources
                .get(path)
                .filter(|src| src.stamp == stamp)
                .cloned();
            if src.is_some() {
                guard.touch_source(path);
            }
            (prev, src)
        };

        if let Some((prev_stamp, prev_image)) = prev_ready
            && prev_stamp == stamp
        {
            return Some((stamp, prev_image));
        }

        let source = if let Some(src) = cached_source {
            src
        } else {
            let decoded = Arc::new(decode_premultiplied_source(&bytes, stamp)?);
            let mut guard = self.inner.lock().ok()?;
            if !matches!(
                guard.transition(CacheTransition::StoreDecodedSource {
                    epoch: ticket.epoch,
                    path: path.to_path_buf(),
                    source: Arc::clone(&decoded),
                }),
                TransitionOutcome::Published(true)
            ) {
                return None;
            }
            decoded
        };

        let built = resize_decoded_source(&source, key.1);
        Some((stamp, built))
    }

    /// Synchronous lookup-or-build helper that drives the same [`begin_request`] +
    /// [`run_ticket`] state machine.
    #[cfg(test)]
    #[must_use]
    pub fn get_or_build(&self, path: &Path, bounds: ImageSize) -> Option<ScaledImageEntry> {
        match self.begin_request(path, bounds) {
            RequestStep::Ready(entry) => Some(entry),
            RequestStep::Spawn { ticket, .. } => self.run_ticket(path, bounds, ticket).image,
            RequestStep::InFlight { display } => display,
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn source_read_count(&self) -> usize {
        self.stamp_reads.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    #[must_use]
    pub fn decode_count(&self, path: &Path) -> usize {
        self.inner
            .lock()
            .ok()
            .and_then(|guard| guard.decode_counts.get(path).copied())
            .unwrap_or(0)
    }

    #[cfg(test)]
    #[must_use]
    pub fn fallback_count(&self) -> usize {
        self.inner.lock().map_or(0, |guard| guard.fallbacks.len())
    }

    #[cfg(test)]
    #[must_use]
    pub fn has_fallback_for(&self, path: &Path) -> bool {
        self.inner
            .lock()
            .is_ok_and(|guard| guard.fallback_for(path).is_some())
    }

    #[cfg(test)]
    #[must_use]
    pub fn is_building_with_ticket(
        &self,
        path: &Path,
        bounds: ImageSize,
        ticket: WorkTicket,
    ) -> bool {
        let key = (path.to_path_buf(), bounds);
        self.inner.lock().is_ok_and(|guard| {
            matches!(
                guard.slots.get(&key),
                Some(SlotState::Building {
                    ticket: active,
                    ..
                }) if *active == ticket
            )
        })
    }
}

static SCALED_IMAGE_CACHE: OnceLock<ScaledImageCache> = OnceLock::new();

fn global_scaled_cache() -> &'static ScaledImageCache {
    SCALED_IMAGE_CACHE.get_or_init(ScaledImageCache::new)
}

pub(crate) fn clear_scaled_image_cache() {
    if let Some(cache) = SCALED_IMAGE_CACHE.get() {
        cache.clear();
    }
}

/// Revalidation runs in the background, so drawing [`SlotState::Ready`] hits
/// never touches disk.
pub(crate) fn refresh_scaled_image_cache() {
    if let Some(cache) = SCALED_IMAGE_CACHE.get() {
        cache.mark_for_refresh();
    }
}

/// Shared by [`ScaledImage::fill_stage`] and Home's keyboard `glow_canvas` so a
/// wide RGB keyboard's product render and its inter-key glow always fit the
/// exact same stage rectangle at any card width up to `GALLERY_CARD_MAX_W`.
#[must_use]
pub(crate) fn contain_fit_bounds(bounds: Bounds<Pixels>, aspect: f32) -> Bounds<Pixels> {
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if bw <= 0.0 || bh <= 0.0 || aspect <= 0.0 || !aspect.is_finite() {
        return Bounds::default();
    }
    let (rw, rh) = if bw / bh > aspect {
        (bh * aspect, bh)
    } else {
        (bw, bw / aspect)
    };
    let ox = f32::from(bounds.origin.x) + (bw - rw) * 0.5;
    let oy = f32::from(bounds.origin.y) + (bh - rh) * 0.5;
    Bounds {
        origin: point(px(ox), px(oy)),
        size: size(px(rw), px(rh)),
    }
}

/// Sizes are logical pixels; an `Exact` box is already aspect-fitted.
#[derive(Clone, Copy)]
enum ScaledFit {
    StageContain,
    BoxContain { max_w: f32, max_h: f32 },
    Exact { width: f32, height: f32 },
}

/// Downscales once to the exact physical pixel box
/// (`logical_size * window.scale_factor()`), eliminating single-pass bilinear
/// aliasing when GPUI lacks texture mipmaps.
#[derive(IntoElement)]
pub(crate) struct ScaledImage {
    path: PathBuf,
    fit: ScaledFit,
}

impl ScaledImage {
    /// Fit `path` dynamically to the full runtime bounds of its parent stage
    /// (`size_full`), sharing [`contain_fit_bounds`] with `glow_canvas`.
    #[must_use]
    pub fn fill_stage(path: PathBuf) -> Self {
        Self {
            path,
            fit: ScaledFit::StageContain,
        }
    }

    /// Fit `path` inside `(max_w, max_h)` logical pixels while preserving aspect ratio.
    #[must_use]
    pub fn contain(path: PathBuf, max_w: f32, max_h: f32) -> Self {
        Self {
            path,
            fit: ScaledFit::BoxContain {
                max_w: max_w.max(1.),
                max_h: max_h.max(1.),
            },
        }
    }

    /// Render `path` into an already aspect-fitted logical box `(width, height)`.
    #[must_use]
    pub fn exact(path: PathBuf, width: f32, height: f32) -> Self {
        Self {
            path,
            fit: ScaledFit::Exact {
                width: width.max(1.),
                height: height.max(1.),
            },
        }
    }
}

impl RenderOnce for ScaledImage {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        match self.fit {
            ScaledFit::StageContain => {
                let path = self.path;
                canvas(
                    move |bounds, window, cx| {
                        let bw = f32::from(bounds.size.width);
                        let bh = f32::from(bounds.size.height);
                        if bw <= 0.0 || bh <= 0.0 {
                            return None;
                        }
                        let scale_factor = window.scale_factor().clamp(1.0, 4.0);
                        let bounds = ImageSize::from_layout(bw * scale_factor, bh * scale_factor);
                        request_scaled_render_image(&path, bounds, cx)
                    },
                    move |bounds, cached_entry, window, _| {
                        let Some((render_img, size)) = cached_entry else {
                            return;
                        };
                        let image_bounds = contain_fit_bounds(bounds, size.aspect());
                        let _ = window.paint_image(
                            bounds,
                            image_bounds,
                            Corners::default(),
                            render_img,
                            0,
                            false,
                        );
                    },
                )
                .size_full()
                .into_any_element()
            }
            ScaledFit::BoxContain { max_w, max_h } => {
                let scale_factor = window.scale_factor().clamp(1.0, 4.0);
                let bounds = ImageSize::from_layout(max_w * scale_factor, max_h * scale_factor);
                if let Some((render_img, size)) =
                    request_scaled_render_image(&self.path, bounds, cx)
                {
                    let aspect = size.aspect();
                    let (logical_w, logical_h) = if max_w / max_h > aspect {
                        (max_h * aspect, max_h)
                    } else {
                        (max_w, max_w / aspect)
                    };
                    return img(render_img)
                        .w(px(logical_w))
                        .h(px(logical_h))
                        .into_any_element();
                }
                img(self.path).max_w_full().max_h_full().into_any_element()
            }
            ScaledFit::Exact { width, height } => {
                let scale_factor = window.scale_factor().clamp(1.0, 4.0);
                let bounds = ImageSize::from_layout(width * scale_factor, height * scale_factor);
                if let Some((render_img, _)) = request_scaled_render_image(&self.path, bounds, cx) {
                    return img(render_img)
                        .w(px(width))
                        .h(px(height))
                        .into_any_element();
                }
                img(self.path).w(px(width)).h(px(height)).into_any_element()
            }
        }
    }
}

/// On a cache miss, returns the most recent cached [`RenderImage`] for `path`
/// (if any) so interactive window resizing stays smooth and non-blocking.
fn request_scaled_render_image(
    path: &Path,
    bounds: ImageSize,
    cx: &mut App,
) -> Option<ScaledImageEntry> {
    let cache = global_scaled_cache();
    match cache.begin_request(path, bounds) {
        RequestStep::Ready(hit) => Some(hit),
        RequestStep::InFlight { display } => display,
        RequestStep::Spawn { ticket, display } => {
            let bg_path = path.to_path_buf();
            cx.spawn(async move |cx| {
                let published = cx
                    .background_executor()
                    .spawn(
                        async move { global_scaled_cache().run_ticket(&bg_path, bounds, ticket) },
                    )
                    .await;
                if published.image.is_some() || published.recheck {
                    cx.update(App::refresh_windows);
                }
            })
            .detach();
            display
        }
    }
}

#[cfg(test)]
#[must_use]
pub(crate) fn scaled_render_image(path: &Path, bounds: ImageSize) -> Option<ScaledImageEntry> {
    global_scaled_cache().get_or_build(path, bounds)
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "premultiplied RGBA channel math is bounded within 0..=255"
)]
fn decode_premultiplied_source(bytes: &[u8], stamp: FileStamp) -> Option<DecodedSource> {
    let mut premul_rgba = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .decode()
        .ok()?
        .into_rgba8();
    let (src_w, src_h) = premul_rgba.dimensions();
    let size = ImageSize::new(src_w, src_h)?;

    // Premultiply RGB by alpha once at decode time so transparent (0,0,0,0)
    // exterior pixels never bleed dark fringes into light silhouette edges
    // during subsequent Lanczos-3 resizes.
    for p in premul_rgba.pixels_mut() {
        let a = u16::from(p[3]);
        if a == 255 {
            continue;
        }
        if a == 0 {
            p[0] = 0;
            p[1] = 0;
            p[2] = 0;
        } else {
            p[0] = ((u16::from(p[0]) * a + 127) / 255) as u8;
            p[1] = ((u16::from(p[1]) * a + 127) / 255) as u8;
            p[2] = ((u16::from(p[2]) * a + 127) / 255) as u8;
        }
    }

    Some(DecodedSource {
        stamp,
        premul_rgba,
        size,
    })
}

#[expect(
    clippy::cast_precision_loss,
    reason = "bounded image dimensions fit within f32 precision"
)]
fn resize_decoded_source(source: &DecodedSource, bounds: ImageSize) -> ScaledImageEntry {
    let src_w = source.size.width();
    let src_h = source.size.height();

    let scale = (bounds.width() as f32 / src_w as f32)
        .min(bounds.height() as f32 / src_h as f32)
        .min(1.0);
    let size = ImageSize::from_layout(src_w as f32 * scale, src_h as f32 * scale);
    let dst_w = size.width();
    let dst_h = size.height();

    let mut resized = if dst_w == src_w && dst_h == src_h {
        source.premul_rgba.clone()
    } else {
        image::imageops::resize(&source.premul_rgba, dst_w, dst_h, FilterType::Lanczos3)
    };

    for p in resized.pixels_mut() {
        let a = u16::from(p[3]);
        if a > 0 && a < 255 {
            p[0] = ((u16::from(p[0]) * 255 + a / 2) / a).min(255) as u8;
            p[1] = ((u16::from(p[1]) * 255 + a / 2) / a).min(255) as u8;
            p[2] = ((u16::from(p[2]) * 255 + a / 2) / a).min(255) as u8;
        }
    }

    // Sharpening larger renders (e.g. Keys view) keeps fine key sub-legends
    // (F1..F12) crisp; interior-only, so it does not ring silhouette borders.
    if dst_w >= 200 && dst_h >= 120 {
        sharpen_opaque_interior(&mut resized);
    }

    // GPUI's RenderImage expects BGRA byte order.
    for p in resized.pixels_mut() {
        p.0.swap(0, 2);
    }

    let render_img = Arc::new(RenderImage::new(vec![image::Frame::new(resized)]));
    (render_img, size)
}

/// Uses a two-row sliding buffer instead of cloning the whole RGBA image.
fn sharpen_opaque_interior(img: &mut image::RgbaImage) {
    let (w, h) = img.dimensions();
    if w < 3 || h < 3 {
        return;
    }
    let w = w as usize;
    let h = h as usize;
    let row_bytes = w * 4;
    let raw: &mut [u8] = img.as_mut();
    let mut prev_row = raw[..row_bytes].to_vec();
    let mut curr_row = raw[row_bytes..row_bytes * 2].to_vec();

    for y in 1..(h - 1) {
        let row_start = y * row_bytes;
        let next_start = row_start + row_bytes;
        let (before_next, after_row) = raw.split_at_mut(next_start);
        let out_row = &mut before_next[row_start..];
        let next_row = &after_row[..row_bytes];

        for x in 1..(w - 1) {
            let idx = x * 4;
            if curr_row[idx + 3] < 245
                || prev_row[idx + 3] < 245
                || next_row[idx + 3] < 245
                || curr_row[idx - 1] < 245
                || curr_row[idx + 7] < 245
            {
                continue;
            }
            for ch in 0..3 {
                let c = i32::from(curr_row[idx + ch]);
                let avg = (i32::from(prev_row[idx + ch])
                    + i32::from(next_row[idx + ch])
                    + i32::from(curr_row[idx - 4 + ch])
                    + i32::from(curr_row[idx + 4 + ch]))
                    / 4;
                let diff = c - avg;
                // Mild micro-contrast boost (0.35x) only for subtle legend transitions.
                if diff.abs() <= 48 {
                    out_row[idx + ch] = u8::try_from((c + (diff * 35) / 100).clamp(0, 255))
                        .unwrap_or(curr_row[idx + ch]);
                }
            }
        }

        std::mem::swap(&mut prev_row, &mut curr_row);
        curr_row.copy_from_slice(next_row);
    }
}

#[cfg(test)]
mod rendering_tests {
    use super::ImageSize;

    #[test]
    fn extensionless_webp_loads_through_the_scaled_cache() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("logitech-variant-uuid");
        image::RgbaImage::from_pixel(8, 16, image::Rgba([20, 40, 60, 255]))
            .save_with_format(&path, image::ImageFormat::WebP)
            .unwrap();
        let cache = super::ScaledImageCache::new();
        let (loaded, size) = cache
            .get_or_build(&path, ImageSize::new(2, 4).unwrap())
            .unwrap();
        assert_eq!(Some(size), ImageSize::new(2, 4));
        assert_eq!(loaded.size(0).width.0, 2);
        assert_eq!(loaded.size(0).height.0, 4);
        assert_eq!(&loaded.as_bytes(0).unwrap()[..4], &[60, 40, 20, 255]);
    }

    #[test]
    fn sharpen_opaque_interior_matches_reference_stencil_bit_for_bit() {
        // Asymmetric channels, sharp interior edges, subtle legend transitions,
        // and translucent border pixels so both skip and boost paths execute.
        let mut actual = image::RgbaImage::from_fn(24, 18, |x, y| {
            let r = u8::try_from((x * 11 + y * 5) % 256).unwrap_or(0);
            let g = u8::try_from((x * 3 + y * 13) % 256).unwrap_or(0);
            let b = u8::try_from((x * 7 + y * 17) % 256).unwrap_or(0);
            let a = if x == 4 && y == 5 { 200 } else { 255 };
            image::Rgba([r, g, b, a])
        });
        let src = actual.clone();
        let mut expected = src.clone();
        for y in 1..17 {
            for x in 1..23 {
                let center_px = src.get_pixel(x, y);
                let top_px = src.get_pixel(x, y - 1);
                let bottom_px = src.get_pixel(x, y + 1);
                let left_px = src.get_pixel(x - 1, y);
                let right_px = src.get_pixel(x + 1, y);
                if center_px[3] < 245
                    || top_px[3] < 245
                    || bottom_px[3] < 245
                    || left_px[3] < 245
                    || right_px[3] < 245
                {
                    continue;
                }
                let out = expected.get_pixel_mut(x, y);
                for ch in 0..3 {
                    let center = i32::from(center_px[ch]);
                    let avg = (i32::from(top_px[ch])
                        + i32::from(bottom_px[ch])
                        + i32::from(left_px[ch])
                        + i32::from(right_px[ch]))
                        / 4;
                    let diff = center - avg;
                    if diff.abs() <= 48 {
                        out[ch] = u8::try_from((center + (diff * 35) / 100).clamp(0, 255))
                            .unwrap_or(center_px[ch]);
                    }
                }
            }
        }

        super::sharpen_opaque_interior(&mut actual);
        assert_eq!(actual.as_raw(), expected.as_raw());
    }

    #[test]
    fn decoded_source_cache_evicts_lru_instead_of_clearing_all() {
        let dir = tempfile::tempdir().unwrap();
        let cache = super::ScaledImageCache::new();
        let total = super::MAX_DECODED_SOURCES + 2;
        let mut paths = Vec::with_capacity(total);
        for idx in 0..total {
            let p = dir.path().join(format!("src_{idx}.png"));
            let c = u8::try_from(idx % 250).unwrap_or(0);
            image::RgbaImage::from_pixel(16, 16, image::Rgba([c, 80, 160, 255]))
                .save(&p)
                .unwrap();
            paths.push(p);
        }

        for p in &paths[..super::MAX_DECODED_SOURCES] {
            let _ = cache
                .get_or_build(p, ImageSize::new(8, 8).unwrap())
                .unwrap();
        }
        // Touch path 0 by resizing it to another dimension so path 1 becomes LRU.
        let _ = cache
            .get_or_build(&paths[0], ImageSize::new(12, 12).unwrap())
            .unwrap();
        assert_eq!(cache.decode_count(&paths[0]), 1);

        let _ = cache
            .get_or_build(
                &paths[super::MAX_DECODED_SOURCES],
                ImageSize::new(8, 8).unwrap(),
            )
            .unwrap();
        let _ = cache
            .get_or_build(
                &paths[super::MAX_DECODED_SOURCES + 1],
                ImageSize::new(8, 8).unwrap(),
            )
            .unwrap();

        let _ = cache
            .get_or_build(&paths[0], ImageSize::new(10, 10).unwrap())
            .unwrap();
        assert_eq!(
            cache.decode_count(&paths[0]),
            1,
            "recently used source must survive LRU eviction"
        );
        let _ = cache
            .get_or_build(
                &paths[super::MAX_DECODED_SOURCES - 1],
                ImageSize::new(10, 10).unwrap(),
            )
            .unwrap();
        assert_eq!(
            cache.decode_count(&paths[super::MAX_DECODED_SOURCES - 1]),
            1,
            "recent sources must not be wiped when capacity is exceeded"
        );
        let _ = cache
            .get_or_build(&paths[1], ImageSize::new(10, 10).unwrap())
            .unwrap();
        assert_eq!(
            cache.decode_count(&paths[1]),
            2,
            "the least-recently-used source should have been evicted"
        );
    }
}
