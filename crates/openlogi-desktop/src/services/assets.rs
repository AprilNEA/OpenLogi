//! Device asset resolution and cache management.
//!
//! At render time [`AssetResolver::resolve`] probes (in order):
//!
//! 1. The macOS app bundle's `Contents/Resources/assets/` — populated at
//!    packaging time by `openlogi assets sync` and shipped with every
//!    release. Zero network at end-user runtime.
//! 2. The per-user cache at `~/.local/share/openlogi/assets/` —
//!    populated by [`sync::load_registry`] and [`sync::sync_target`] when
//!    they run (debug builds and the bundle-missing safety net).
//!
//! Either tier missing the requested files falls through to the next, and
//! ultimately to the synthetic silhouette. The write side ([`sync`]) always
//! targets the user cache — the bundle is read-only.
//!
//! A resolver reads each asset from disk once and answers from memory after
//! that, because the device list is rebuilt on every agent snapshot and the
//! files behind it only change when a download lands or the cache is cleared.
//! Both of those replace the resolver (see `runtime.rs`), and that is the only
//! invalidation there is.

mod glow;
mod images;
mod local;
mod paths;
pub(crate) mod queries;
pub mod sync;

pub(crate) use self::glow::GlowGeometry;

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use openlogi_assets::http::safe_component_path;
use openlogi_assets::manifest::DepotResource;
use openlogi_assets::{
    BUTTONS_RENDER_FILES, DepotManifest, DeviceEntry, FRONT_RENDER_FILES, Index, METADATA_FILES,
    Metadata,
};
use openlogi_core::device::{DeviceKind, DeviceModelInfo};
use tracing::{debug, warn};
use walkdir::WalkDir;

pub(crate) use self::images::{
    ImageSize, ScaledImage, contain_fit_bounds, refresh_scaled_image_cache,
};
use self::images::{
    clear_scaled_image_cache, find_variant_in_manifest, is_drawable_image, load_manifest,
    read_image_dimensions,
};
pub(crate) use self::paths::user_cache_root;
use self::paths::{bundle_assets_root, load_index};

/// The read-only app bundle (release builds) is a separate tier and isn't
/// counted.
#[must_use]
pub fn cache_size_bytes() -> u64 {
    WalkDir::new(user_cache_root())
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.metadata().map_or(0, |m| m.len()))
        .sum()
}

/// The next sync re-fetches what the connected devices need; on a release build
/// the bundled art keeps serving in the meantime.
pub fn clear_cache() -> std::io::Result<()> {
    clear_scaled_image_cache();
    match std::fs::remove_dir_all(user_cache_root()) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// The old overlay path baked `glow-<hex>.png` (plus any `.tmp` left by an
/// interrupted write) into each depot's user-cache dir. The glow is painted
/// live from the depot's run-mask now, so these are dead bytes.
pub fn cleanup_legacy_glow_pngs() {
    cleanup_glow_pngs_in(&user_cache_root());
}

fn cleanup_glow_pngs_in(root: &Path) {
    for file in WalkDir::new(root)
        .min_depth(2)
        .max_depth(2)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_file())
    {
        let name = file.file_name().to_string_lossy();
        if name.starts_with("glow-") && (name.ends_with(".png") || name.ends_with(".png.tmp")) {
            let _ = std::fs::remove_file(file.path());
        }
    }
}

/// Creates the directory first so there's something to open.
pub fn reveal_cache_in_file_manager() {
    let root = user_cache_root();
    if let Err(e) = std::fs::create_dir_all(&root) {
        warn!(error = %e, path = %root.display(), "could not create cache dir to reveal");
        return;
    }
    open_in_file_manager(&root);
}

/// `opener` dispatches per OS (Finder / Explorer / xdg-open), so this needs no
/// `#[cfg]` split.
fn open_in_file_manager(path: &Path) {
    if let Err(e) = opener::open(path) {
        warn!(error = %e, "could not open cache dir in the file manager");
    }
}

pub const SIDE_VIEW_KEY: &str = DepotResource::Side.as_str();

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAsset {
    pub depot: String,
    pub display_name: String,
    /// Per-model and human-maintained, so it's the most authoritative kind signal
    /// we have — the UI prefers it over the runtime HID++ classification when a
    /// device matched a known depot. `None` when the registry type was
    /// missing/unmodelled: no asset opinion.
    pub kind: Option<DeviceKind>,
    pub image_path: PathBuf,
    /// Distinct from [`Self::image_path`], which is the side/buttons view the mouse
    /// model aligns hotspots against.
    pub hero_image_path: Option<PathBuf>,
    /// `None` unless this is a keyboard with a baked mask or enclosed see-through
    /// gaps in its render.
    pub glow: Option<Arc<GlowGeometry>>,
    pub metadata: Metadata,
    /// Logi's `core_metadata.json` `origin` field tracks the *bbox of the mouse
    /// silhouette inside* the PNG — the PNG ships with extra transparent padding on
    /// the sides. Without the real PNG size we can't tell where that padding lives,
    /// and hotspot percentages drift off the real buttons.
    pub image_size: Option<ImageSize>,
    /// G-series side render, drawn beside the main one.
    pub side_view: Option<SideView>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SideView {
    pub image_path: PathBuf,
    pub image_size: ImageSize,
}

fn main_view(path: PathBuf, side: Option<&SideView>, front: Option<&PathBuf>) -> PathBuf {
    match (side, front) {
        (Some(_), Some(front)) => front.clone(),
        _ => path,
    }
}

fn resolve_side_view(
    dir: &Path,
    entry: &DeviceEntry,
    depot: &str,
    manifest: Option<&DepotManifest>,
    extended_model_id: u8,
    metadata: &Metadata,
) -> Option<SideView> {
    metadata
        .image(SIDE_VIEW_KEY)
        .filter(|image| !image.assignments.is_empty())?;
    let variant = manifest.and_then(|m| {
        find_variant_in_manifest(m, entry, depot, extended_model_id, DepotResource::Side)
    });
    let (image_path, image_size) = variant
        .into_iter()
        .chain(["side.png".to_string()])
        .filter_map(|n| safe_component_path(dir, &n, "asset file").ok())
        .find_map(|p| read_image_dimensions(&p).ok().map(|dims| (p, dims)))?;
    Some(SideView {
        image_path,
        image_size,
    })
}

/// Everything a resolved asset is a function of, besides the files on disk.
///
/// The depot stands for its index entry, and the index is fixed for the life
/// of a resolver. The two lookups are keyed apart because they read different
/// manifest resources of the same depot.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum AssetKey {
    Variant {
        depot: String,
        extended_model_id: u8,
    },
    Standalone {
        depot: String,
        registry_model_id: String,
    },
    /// A depot OpenLogi ships for a model the index lacks.
    Local { depot: &'static str },
}

pub struct AssetResolver {
    /// Bundle root (if present) comes first so release builds never touch the user
    /// cache; the user cache comes second so what [`sync`] writes is visible to the
    /// next resolver.
    read_roots: Vec<PathBuf>,
    /// Where the depots OpenLogi ships itself are written out and read from
    /// (see [`local`]); `None` serves none.
    local_root: Option<PathBuf>,
    /// Always the per-user dir — the bundle is read-only inside the signed `.app`.
    write_root: PathBuf,
    has_bundle: bool,
    index: Option<Index>,
    resolved: RefCell<HashMap<AssetKey, ResolvedAsset>>,
}

impl AssetResolver {
    /// No bundle and no user cache, so a test's outcome does not depend on what the
    /// machine has downloaded.
    #[cfg(test)]
    pub(crate) fn isolated(root: &Path) -> Self {
        Self {
            read_roots: vec![root.to_path_buf()],
            local_root: None,
            write_root: root.to_path_buf(),
            has_bundle: false,
            index: None,
            resolved: RefCell::default(),
        }
    }

    pub fn new() -> Self {
        let write_root = user_cache_root();
        let bundle = bundle_assets_root();
        let has_bundle = bundle.is_some();
        let mut read_roots = Vec::with_capacity(2);
        if let Some(b) = bundle {
            debug!(path = %b.display(), "bundle assets root detected");
            read_roots.push(b);
        }
        read_roots.push(write_root.clone());
        let index = load_index(&read_roots);
        Self {
            read_roots,
            local_root: Some(local::local_root(&write_root)),
            write_root,
            has_bundle,
            index,
            resolved: RefCell::default(),
        }
    }

    /// Models the window before the asset catalog answers, regardless of what is
    /// cached on disk.
    #[must_use]
    pub(crate) fn empty() -> Self {
        Self {
            read_roots: Vec::new(),
            local_root: None,
            write_root: PathBuf::new(),
            has_bundle: false,
            index: None,
            resolved: RefCell::default(),
        }
    }

    /// The per-user cache root, where [`sync`] writes.
    pub fn cache_root(&self) -> &Path {
        &self.write_root
    }

    /// `true` when the binary is running from a populated app bundle.
    pub fn has_bundle_root(&self) -> bool {
        self.has_bundle
    }

    /// `false` means devices show the silhouette.
    pub fn index_loaded(&self) -> bool {
        self.index.is_some()
    }

    /// Number of device models in the loaded index, or `None` if no index loaded.
    pub fn index_entry_count(&self) -> Option<usize> {
        self.index.as_ref().map(|index| index.devices.len())
    }

    /// The asset for a HID++ model, read from disk the first time this
    /// resolver is asked for it and from memory after that.
    pub fn resolve(
        &self,
        model: &DeviceModelInfo,
        codename: Option<&str>,
    ) -> Option<ResolvedAsset> {
        let index = self.index.as_ref()?;
        let (depot, entry) = resolve_in_index(index, model, codename)?;
        let extended_model_id = model.extended_model_id;
        let mut asset = self.remembered(
            AssetKey::Variant {
                depot: depot.to_owned(),
                extended_model_id,
            },
            || self.load_files(depot, entry, extended_model_id),
        )?;
        // Assets are shared by model variant; the firmware name belongs to
        // this device and must never overwrite another device's cached name.
        if let Some(name) = variant_display_name_override(&asset.display_name, codename) {
            asset.display_name = name;
        }
        Some(asset)
    }

    /// Standalone raw-HID devices do not expose a HID++ `DeviceModelInfo`, so
    /// constructing one just to reuse [`Self::resolve`] would conflate a physical
    /// protocol identity with a model-level asset identity.
    pub fn resolve_registry_model(&self, registry_model_id: &str) -> Option<ResolvedAsset> {
        let index = self.index.as_ref()?;
        let (depot, entry) = index.find_by_model_id(registry_model_id)?;
        self.remembered(
            AssetKey::Standalone {
                depot: depot.to_owned(),
                registry_model_id: registry_model_id.to_owned(),
            },
            || self.load_standalone_files(depot, entry, registry_model_id),
        )
    }

    /// Resolve a device the asset index cannot match — a HID++ 1.0 mouse,
    /// which reports no model info — from the depots OpenLogi ships, by its
    /// device-list model key. `None` when no local depot serves the key or
    /// its files cannot be written out.
    pub fn resolve_local_model(&self, model_key: &str) -> Option<ResolvedAsset> {
        let (local, entry) = local::local_entry(model_key)?;
        let root = self.local_root.as_ref()?;
        self.remembered(AssetKey::Local { depot: local.depot }, || {
            if let Err(error) = local::materialize(root, local) {
                warn!(%error, depot = local.depot, root = %root.display(), "a shipped depot was not written out");
                return None;
            }
            Self::load_files_in(std::slice::from_ref(root), local.depot, &entry, 0)
        })
    }

    /// Only finds are remembered. A miss costs a few `stat` calls, and asking again
    /// is what lets a depot that lands on disk later show up without anyone having
    /// to say so.
    fn remembered(
        &self,
        key: AssetKey,
        load: impl FnOnce() -> Option<ResolvedAsset>,
    ) -> Option<ResolvedAsset> {
        if let Some(asset) = self.resolved.borrow().get(&key) {
            return Some(asset.clone());
        }
        let asset = load()?;
        self.resolved.borrow_mut().insert(key, asset.clone());
        Some(asset)
    }

    /// Everything this reads is named by its arguments, which is what makes
    /// [`AssetKey::Variant`] a complete key.
    fn load_files(
        &self,
        depot: &str,
        entry: &DeviceEntry,
        extended_model_id: u8,
    ) -> Option<ResolvedAsset> {
        Self::load_files_in(&self.read_roots, depot, entry, extended_model_id)
    }

    /// [`Self::load_files`] over `roots`.
    fn load_files_in(
        roots: &[PathBuf],
        depot: &str,
        entry: &DeviceEntry,
        extended_model_id: u8,
    ) -> Option<ResolvedAsset> {
        for root in roots {
            let Ok(dir) = safe_component_path(root, depot, "asset depot") else {
                warn!(
                    depot,
                    "unsafe asset depot component — ignoring registry entry"
                );
                continue;
            };
            // Logi calibrates the assignment markers against the *buttons* image (typically
            // `side_*.png`), so we prefer that resource for the mouse-model render —
            // otherwise hotspot percentages drift off every button.
            //
            // The depot's manifest keys variants on one of its model ids, which isn't
            // always the index primary — the MX Master 3S manifest is keyed on `2b034`
            // while the index lists `2b043` first.
            let manifest = load_manifest(&dir);
            let ext = drawable_variant(&dir, entry, depot, manifest.as_ref(), extended_model_id);

            // Two different situations look the same on disk, and only the registry tells
            // them apart. A depot that *publishes* hotspot metadata but has none in this
            // root is a stale or half-synced cache: skip the root so the next one (or the
            // synthetic fallback) serves the device, rather than a render with no hotspots.
            // A depot that publishes none at all (cameras) legitimately resolves from its
            // render alone.
            let meta = resolve_metadata(&dir, entry, depot, manifest.as_ref(), ext);
            if meta.is_none() && entry.preferred_file(&METADATA_FILES).is_some() {
                continue;
            }

            let buttons_name = manifest.as_ref().and_then(|m| {
                find_variant_in_manifest(m, entry, depot, ext, DepotResource::Buttons)
            });
            let variant_front_name = manifest
                .as_ref()
                .and_then(|m| find_variant_in_manifest(m, entry, depot, ext, DepotResource::Front));
            // Resolved against this same root so it sits beside the buttons image.
            let hero_image_path = variant_front_name
                .clone()
                .into_iter()
                .chain(FRONT_RENDER_FILES.map(str::to_string))
                .filter_map(|n| safe_component_path(&dir, &n, "asset file").ok())
                .find(|p| is_drawable_image(p));
            let image_name = buttons_name
                .clone()
                .or_else(|| variant_front_name.clone())
                .unwrap_or_else(|| "side_core.png".to_string());
            // The chosen file may not have been synced (older bundles shipped front-only),
            // or may be no image at all; fall back through alternatives so a stale cache
            // still gets *something* rather than a synthetic silhouette.
            let mut candidates = vec![image_name.clone()];
            candidates.extend(BUTTONS_RENDER_FILES.map(str::to_string));
            candidates.extend(variant_front_name);
            candidates.extend(FRONT_RENDER_FILES.map(str::to_string));
            let Some(image_path) = candidates
                .iter()
                .filter_map(|n| safe_component_path(&dir, n, "asset file").ok())
                .find(|p| is_drawable_image(p))
            else {
                continue;
            };

            let metadata = if let Some((meta_name, meta_path)) = &meta {
                Metadata::load_from(meta_path).unwrap_or_else(|e| {
                    warn!(depot, root = %root.display(), file = meta_name.as_str(), error = ?e, "device metadata unparseable — rendering image without hotspots");
                    Metadata::default()
                })
            } else {
                debug!(depot, root = %root.display(), "depot ships no hotspot metadata — rendering image without hotspots");
                Metadata::default()
            };
            let side_view =
                resolve_side_view(&dir, entry, depot, manifest.as_ref(), ext, &metadata);
            let image_path = main_view(image_path, side_view.as_ref(), hero_image_path.as_ref());
            let image_size = match read_image_dimensions(&image_path) {
                Ok(dims) => Some(dims),
                Err(e) => {
                    warn!(
                        path = %image_path.display(),
                        error = %e,
                        "could not read image dimensions — falling back to metadata origin"
                    );
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "canvas sizes are a few thousand pixels, and the cast saturates"
                    )]
                    metadata.origin().and_then(|o| {
                        ImageSize::new(o.width.round() as u32, o.height.round() as u32)
                    })
                }
            };
            debug!(
                depot,
                root = %root.display(),
                image = %image_name,
                ext,
                ?image_size,
                "asset hit"
            );
            let kind = DeviceKind::from_registry_type(&entry.kind);
            // Only keyboards paint the inter-key glow, and the runtime
            // fallback decodes the full render — don't pay that for mice.
            let glow = (kind == Some(DeviceKind::Keyboard))
                .then(|| self::glow::resolve_glow_geometry(&dir, &image_path))
                .flatten()
                .map(Arc::new);
            return Some(ResolvedAsset {
                depot: depot.to_string(),
                display_name: entry.display_name.clone(),
                kind,
                image_path,
                hero_image_path,
                glow,
                metadata,
                image_size,
                side_view,
            });
        }
        debug!(depot, "asset cache miss across all roots");
        None
    }

    fn load_standalone_files(
        &self,
        depot: &str,
        entry: &DeviceEntry,
        registry_model_id: &str,
    ) -> Option<ResolvedAsset> {
        for root in &self.read_roots {
            let Ok(dir) = safe_component_path(root, depot, "asset depot") else {
                continue;
            };
            let manifest = load_manifest(&dir);
            let Some(image_name) = manifest
                .as_ref()
                .and_then(|manifest| manifest.resource_for(registry_model_id, DepotResource::Front))
                .or_else(|| entry.preferred_file(&FRONT_RENDER_FILES))
            else {
                continue;
            };
            let Ok(image_path) = safe_component_path(&dir, image_name, "asset file") else {
                continue;
            };
            if !image_path.is_file() {
                continue;
            }
            let Ok(image_size) = read_image_dimensions(&image_path) else {
                continue;
            };
            debug!(
                depot,
                root = %root.display(),
                image = image_name,
                "standalone asset hit"
            );
            return Some(ResolvedAsset {
                depot: depot.to_owned(),
                display_name: entry.display_name.clone(),
                kind: DeviceKind::from_registry_type(&entry.kind),
                image_path: image_path.clone(),
                hero_image_path: Some(image_path),
                glow: None,
                // Standalone-light rendering intentionally consumes only the
                // verified front image; shared metadata remains for HID++
                // button hotspots in `load_files`.
                metadata: Metadata::default(),
                image_size: Some(image_size),
                side_view: None,
            });
        }
        debug!(depot, "standalone asset cache miss across all roots");
        None
    }
}

impl Default for AssetResolver {
    fn default() -> Self {
        Self::new()
    }
}

/// G HUB ships the pink and purple G502 LIGHTSPEED renders encrypted (#2375),
/// so those fall back to `0`, the base model. Their hotspot metadata is
/// calibrated for those renders, so the base model's renders come with the base
/// model's metadata. A variant whose renders have not landed yet keeps its
/// `ext`.
fn drawable_variant(
    dir: &Path,
    entry: &DeviceEntry,
    depot: &str,
    manifest: Option<&DepotManifest>,
    ext: u8,
) -> u8 {
    let Some(manifest) = manifest.filter(|_| ext != 0) else {
        return ext;
    };
    let renders: Vec<PathBuf> = [
        DepotResource::Front,
        DepotResource::Buttons,
        DepotResource::Side,
    ]
    .into_iter()
    .filter_map(|lookup| find_variant_in_manifest(manifest, entry, depot, ext, lookup))
    .filter_map(|name| safe_component_path(dir, &name, "asset file").ok())
    .filter(|path| path.is_file())
    .collect();
    if renders.is_empty() || renders.iter().any(|path| is_drawable_image(path)) {
        return ext;
    }
    debug!(
        depot,
        ext, "colour variant renders are not images — drawing the base model"
    );
    0
}

/// Depots whose variants are *handed* rather than coloured ship none of the
/// well-known names — the Lift keys its metadata `core_metadata_left.json` /
/// `core_metadata_right.json` — so a name-only lookup skips the depot outright
/// and the GUI falls back to the generic silhouette. Manifest-sourced names are
/// attacker-influenced, so they pass the same component check as every other
/// asset file.
fn resolve_metadata(
    dir: &Path,
    entry: &DeviceEntry,
    depot: &str,
    manifest: Option<&DepotManifest>,
    ext: u8,
) -> Option<(String, PathBuf)> {
    let mut candidates: Vec<String> = manifest
        .and_then(|m| find_variant_in_manifest(m, entry, depot, ext, DepotResource::Metadata))
        .into_iter()
        .collect();
    candidates.extend(METADATA_FILES.map(str::to_string));
    candidates.into_iter().find_map(|name| {
        let path = safe_component_path(dir, &name, "asset file").ok()?;
        path.exists().then_some((name, path))
    })
}

/// The suffix match on the bare bolt PID covers devices like MX Master 4 where
/// Logi's registry prefix doesn't line up with HID++ `extended_model_id`
/// (registry: `"2b042"`, device reports `ext=01 + b042`). Depots that share a
/// PID are told apart by the firmware `codename`.
///
/// The firmware `codename` is the last resort for devices whose live PID is
/// absent from the registry under every transport — e.g. an MX Master 3S over
/// BTLE reports model id `b034`, but an index generated before `modelIds`
/// existed lists only `2b043`.
pub(crate) fn resolve_in_index<'a>(
    index: &'a Index,
    model: &DeviceModelInfo,
    codename: Option<&str>,
) -> Option<(&'a str, &'a DeviceEntry)> {
    if let Ok(forced) = std::env::var(openlogi_core::env::FORCE_DEPOT)
        && let Some((depot, entry)) = index
            .devices
            .iter()
            .find(|(d, _)| *d == &forced)
            .map(|(d, e)| (d.as_str(), e))
    {
        debug!(depot, "OPENLOGI_FORCE_DEPOT override active");
        return Some((depot, entry));
    }
    let strict = strict_candidates(model);
    if let Some((depot, entry)) = strict.iter().find_map(|m| index.find_by_model_id(m)) {
        return Some((depot, entry));
    }
    let suffix = suffix_candidates(model);
    if let Some(hit) = suffix
        .iter()
        .find_map(|m| index.find_by_model_id_suffix(m, codename))
    {
        debug!(depot = hit.0, "asset matched via bolt-pid suffix fallback");
        return Some(hit);
    }

    let name = codename?;
    let hit = index
        .find_by_display_name(name)
        .or_else(|| find_by_model_words(index, name))?;
    debug!(
        depot = hit.0,
        codename = name,
        "asset matched via codename↔displayName fallback"
    );
    Some(hit)
}

/// A wired G203 LIGHTSYNC calls itself `G203 LIGHTSYNC Gaming Mouse` where the
/// catalog says `G203 Lightsync`. Several depots can share a `displayName`
/// (`PRO` is a mouse, a keyboard and a headset), so a name more than one depot
/// answers to matches none rather than whichever the map yields first.
fn find_by_model_words<'a>(index: &'a Index, codename: &str) -> Option<(&'a str, &'a DeviceEntry)> {
    let model: Vec<&str> = codename_model_words(codename).collect();
    if model.is_empty() {
        return None;
    }
    let mut hits = index.devices.iter().filter(|(_, entry)| {
        let mut catalog = entry.display_name.split_whitespace();
        model
            .iter()
            .all(|word| catalog.next().is_some_and(|c| c.eq_ignore_ascii_case(word)))
            && catalog.next().is_none()
    });
    let (depot, entry) = hits.next()?;
    hits.next().is_none().then_some((depot.as_str(), entry))
}

/// Words that describe the product class rather than name the model.
const GENERIC_CODENAME_WORDS: [&str; 4] = ["gaming", "mouse", "keyboard", "trackball"];

/// Size/hand qualifiers, not model-generation words such as `3S` or `X`.
const VARIANT_QUALIFIER_SUFFIXES: [&str; 2] = ["l", "left"];

/// A product the catalog files under a sibling's depot and `displayName`,
/// told apart only by the model word its firmware reports.
struct DepotSibling {
    catalog_name: &'static str,
    /// The sibling's leading firmware-name word, which is also its display name.
    model: &'static str,
    /// The depot manifest files the sibling's variants under
    /// `{manifest_base}_ext{N}`.
    manifest_base: &'static str,
}

/// The `g513` depot (model id `c33c`) also serves the G512: its manifest
/// lists `g512_ext*` variants beside the `g513_ext*` ones, and a G512's
/// firmware reports `G512 RGB MECHANICAL GAMING KEYBOARD` (#2402).
const DEPOT_SIBLINGS: [DepotSibling; 1] = [DepotSibling {
    catalog_name: "G513",
    model: "G512",
    manifest_base: "g512",
}];

/// Corrects either a sibling product the depot also serves (G512 in the G513
/// depot, #2402) or a variant the catalog names with an extra qualifier (M650
/// vs. M650 L, #1332).
fn variant_display_name_override(catalog_name: &str, codename: Option<&str>) -> Option<String> {
    let codename = codename?;
    depot_sibling_name(catalog_name, codename)
        .map(str::to_owned)
        .or_else(|| qualifier_free_name(catalog_name, codename))
}

fn codename_model_words(codename: &str) -> impl Iterator<Item = &str> {
    codename.split_whitespace().filter(|word| {
        !GENERIC_CODENAME_WORDS.iter().any(|generic| {
            word.chars()
                .flat_map(char::to_lowercase)
                .eq(generic.chars())
        })
    })
}

fn depot_siblings(catalog_name: &str) -> impl Iterator<Item = &'static DepotSibling> {
    let catalog_name = catalog_name.trim();
    DEPOT_SIBLINGS
        .iter()
        .filter(move |sibling| catalog_name.eq_ignore_ascii_case(sibling.catalog_name))
}

fn depot_sibling_name(catalog_name: &str, codename: &str) -> Option<&'static str> {
    let model = codename_model_words(codename).next()?;
    depot_siblings(catalog_name)
        .find(|sibling| model.eq_ignore_ascii_case(sibling.model))
        .map(|sibling| sibling.model)
}

fn depot_sibling_manifest_bases(catalog_name: &str) -> impl Iterator<Item = &'static str> {
    depot_siblings(catalog_name).map(|sibling| sibling.manifest_base)
}

fn qualifier_free_name(catalog_name: &str, codename: &str) -> Option<String> {
    let mut catalog_words = catalog_name.split_whitespace();
    let mut matched_words = 0;
    for word in codename_model_words(codename) {
        if !catalog_words.next()?.eq_ignore_ascii_case(word) {
            return None;
        }
        matched_words += 1;
    }

    let mut qualifiers = catalog_words.peekable();
    if matched_words == 0
        || qualifiers.peek().is_none()
        || !qualifiers.all(|word| {
            VARIANT_QUALIFIER_SUFFIXES
                .iter()
                .any(|qualifier| word.eq_ignore_ascii_case(qualifier))
        })
    {
        return None;
    }

    let mut name = String::with_capacity(catalog_name.len());
    for word in catalog_name.split_whitespace().take(matched_words) {
        if !name.is_empty() {
            name.push(' ');
        }
        name.push_str(word);
    }
    Some(name)
}

fn strict_candidates(model: &DeviceModelInfo) -> Vec<String> {
    model
        .model_ids
        .iter()
        .filter(|id| **id != 0)
        .map(|id| format!("{:x}{:04x}", model.extended_model_id, id))
        .collect()
}

fn suffix_candidates(model: &DeviceModelInfo) -> Vec<String> {
    model
        .model_ids
        .iter()
        .filter(|id| **id != 0)
        .map(|id| format!("{id:04x}"))
        .collect()
}

#[cfg(test)]
mod tests;
