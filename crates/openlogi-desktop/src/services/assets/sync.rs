//! Background sync against OpenLogi's asset mirrors.
//!
//! Always fetches `index.json` first — even with no devices connected, so
//! the registry is on disk before the first device needs resolving. Then,
//! for each connected device with a [`DeviceModelInfo`], resolves the
//! matching depot from that fresh index and downloads any per-device files
//! we don't already have cached (or whose sha256 differs). Failures bubble
//! up to the caller's retry/backoff; the GUI falls back to whatever's
//! currently on disk and ultimately to the synthetic silhouette.

use std::fs;
use std::path::Path;

use anyhow::{Context as _, Result};
use openlogi_assets::http;
use openlogi_assets::{
    AssetRegistry, AssetSource, BUTTONS_RENDER_FILES, DepotManifest, DeviceEntry, FetchOutcome,
};
use openlogi_core::config::AssetSourcePreference;
use openlogi_core::device::DeviceModelInfo;
use tracing::{debug, info, warn};

/// Debug builds run so devs see registry updates immediately. Release builds
/// run only when the app bundle didn't ship assets, a safety net for malformed
/// bundles or hand-built binaries.
pub fn should_run(has_bundle: bool) -> bool {
    match std::env::var("OPENLOGI_SYNC").ok().as_deref() {
        Some("off" | "false" | "0") => return false,
        Some("on" | "true" | "1") => return true,
        _ => {}
    }
    if cfg!(debug_assertions) {
        return true;
    }
    !has_bundle
}

/// A HID++ entry carries the firmware `codename` so the depot match can fall
/// back to the registry `displayName` for devices whose live PID isn't in the
/// registry (e.g. an MX Master 3S over BTLE on an index without `modelIds`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AssetTarget {
    Hidpp {
        model: DeviceModelInfo,
        /// Firmware codename: tells depots that share a model id apart, and is
        /// the final matching fallback.
        codename: Option<String>,
    },
    Standalone {
        /// Never a physical-device key.
        registry_model_id: String,
    },
}

#[must_use]
pub(crate) fn model_key(target: &AssetTarget) -> String {
    match target {
        AssetTarget::Hidpp { model, codename } => format!(
            "hidpp:{:02x}:{:04x}:{:04x}:{:04x}:{}",
            model.extended_model_id,
            model.model_ids[0],
            model.model_ids[1],
            model.model_ids[2],
            codename.as_deref().unwrap_or_default()
        ),
        AssetTarget::Standalone { registry_model_id } => {
            format!("standalone:model:{registry_model_id}")
        }
    }
}

/// Separate from [`sync_target`] because the registry is the one resource every
/// target shares: probing three mirrors once per device would be the whole cost
/// of the sync paid N times.
pub fn load_registry(source: Option<AssetSource>) -> Result<AssetRegistry> {
    let cache_root = super::paths::user_cache_root();
    fs::create_dir_all(&cache_root)
        .with_context(|| format!("create cache root {}", cache_root.display()))?;
    let registry = AssetRegistry::load_source(source, &cache_root).context("fetch asset index")?;
    // `OPENLOGI_FORCE_DEPOT` names a depot with no device behind it, so it has
    // no target to ride in on. It belongs to whoever loads the registry — and
    // `ext = 0` gets its base PNG.
    if let Ok(forced) = std::env::var(openlogi_core::env::FORCE_DEPOT)
        && let Some(entry) = registry.index().devices.get(&forced).cloned()
        && let Err(e) = sync_depot(registry.client(), &cache_root, &forced, &entry, 0)
    {
        warn!(depot = %forced, error = %e, "forced depot sync failed");
    }
    Ok(registry)
}

/// A model the registry doesn't list is not an error — that device renders from
/// the fallback art. A failed baseline file fails the model, but an optional
/// colour variant 404 must not.
pub fn sync_target(registry: &AssetRegistry, target: &AssetTarget) -> Result<()> {
    let cache_root = super::paths::user_cache_root();
    let index = registry.index();
    let resolved = match target {
        AssetTarget::Hidpp { model, codename } => {
            super::resolve_in_index(index, model, codename.as_deref())
                .map(|(depot, entry)| (depot, entry, model.extended_model_id))
        }
        AssetTarget::Standalone { registry_model_id } => index
            .find_by_model_id(registry_model_id)
            .map(|(depot, entry)| (depot, entry, 0)),
    };
    let Some((depot, entry, ext)) = resolved else {
        if let AssetTarget::Standalone { registry_model_id } = target {
            info!(
                registry_model_id,
                "standalone model is not registered — using fallback art"
            );
        } else {
            debug!("sync: no matching depot for this model");
        }
        return Ok(());
    };
    sync_depot(registry.client(), &cache_root, depot, entry, ext)
        .with_context(|| format!("sync depot {depot}"))
}

fn sync_depot(
    client: &http::AssetClient,
    cache_root: &Path,
    depot: &str,
    entry: &DeviceEntry,
    ext: u8,
) -> Result<()> {
    let dir = http::safe_component_path(cache_root, depot, "asset depot")?;
    fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;

    // Manifest is fetched here so the variant lookup below has something to
    // consult.
    let mut fetched = entry.baseline_files();
    for name in &fetched {
        fetch_to_cache(client, &entry.asset_path, &dir, entry, name)?;
    }

    // The buttons render is only present on devices whose manifest points
    // `device_buttons_image` at a distinct side view. Fetch it only when the
    // registry lists it so front-only devices don't 404; failure is non-fatal
    // (the GUI falls back to the hero render).
    if let Some(side) = entry.preferred_file(&BUTTONS_RENDER_FILES) {
        match fetch_to_cache(client, &entry.asset_path, &dir, entry, side) {
            Ok(()) => fetched.push(side),
            Err(e) => warn!(depot, error = %e, "buttons render fetch failed"),
        }
    }

    // Camera depots ship no bare `front*.png`, so the baseline fetch above brings
    // no render for them at all, and `image_metadata` is the only place a depot
    // with handed variants names its metadata file. Failure is non-fatal —
    // `AssetResolver.load_files` falls back to whatever landed.
    let manifest_path = dir.join("manifest.json");
    for resource_key in [
        "device_image",
        "device_buttons_image",
        super::SIDE_VIEW_KEY,
        "device_camera_image",
        "image_metadata",
    ] {
        let Some(variant) = pick_variant_filename(&manifest_path, entry, depot, ext, resource_key)
        else {
            continue;
        };
        if fetched.contains(&variant.as_str()) {
            continue;
        }
        if let Err(e) = fetch_to_cache(client, &entry.asset_path, &dir, entry, &variant) {
            warn!(depot, variant = %variant, error = %e, "variant fetch failed");
        }
    }
    Ok(())
}

/// Everything written to the cache must carry a registry hash, so a tampered
/// host can't plant unverified files.
fn fetch_to_cache(
    client: &http::AssetClient,
    asset_path: &str,
    dir: &Path,
    entry: &DeviceEntry,
    name: &str,
) -> Result<()> {
    if let Some(file_entry) = entry.files.iter().find(|f| f.name == name) {
        match client.fetch_entry_if_stale(asset_path, dir, file_entry)? {
            FetchOutcome::CacheHit => debug!(file = name, "cache hit"),
            FetchOutcome::Fetched { bytes } => info!(file = name, bytes, "downloaded"),
        }
    } else {
        warn!(
            file = name,
            "registry lists no entry — skipping unverified asset"
        );
    }
    Ok(())
}

/// `ext == 0` resolves the base-model entry — needed for depots whose base
/// render isn't a baseline `front*.png`.
///
/// Every model id the depot answers to is tried as the variant base: a manifest
/// is keyed on whichever pid Logi authored it against, which isn't always the
/// index primary.
fn pick_variant_filename(
    manifest_path: &Path,
    entry: &DeviceEntry,
    depot: &str,
    ext: u8,
    resource_key: &str,
) -> Option<String> {
    if !manifest_path.exists() {
        return None;
    }
    let manifest = DepotManifest::load_from(manifest_path)
        .map_err(|e| warn!(error = %e, path = %manifest_path.display(), "manifest unreadable"))
        .ok()?;
    if resource_key == "device_image" {
        return super::images::find_front_in_manifest(&manifest, entry, depot, ext);
    }
    let candidates = super::images::candidate_manifest_bases(entry, depot);
    for base in candidates {
        if let Some(src) = manifest.resource_for_variant(&base, ext, resource_key) {
            return Some(src.to_string());
        }
    }
    None
}

/// A manual asset action requested from the Settings → Assets tab, pushed to
/// the main event loop via [`AssetControl`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetCommand {
    /// Bypasses the automatic download policy.
    Refresh,
    /// Delete the per-user cache, then re-fetch.
    ClearCache,
}

/// Global handle the Settings window uses to push [`AssetCommand`]s into the
/// main loop.
pub struct AssetControl(pub tokio::sync::mpsc::UnboundedSender<AssetCommand>);

impl gpui::Global for AssetControl {}

/// An `OPENLOGI_ASSETS` override wins over `preference`.
pub(crate) fn selected_source(preference: AssetSourcePreference) -> Option<AssetSource> {
    let server = std::env::var(openlogi_core::env::ASSETS).ok();
    source_for_sync(preference, server.as_deref())
}

/// Distinct per variant is the only requirement; the env override is not folded
/// in because it cannot change while running.
pub(crate) fn source_segment(preference: AssetSourcePreference) -> &'static str {
    match preference {
        AssetSourcePreference::Automatic => "automatic",
        AssetSourcePreference::OpenLogi => "openlogi",
        AssetSourcePreference::Cloudflare => "cloudflare",
        AssetSourcePreference::Fastly => "fastly",
    }
}

fn source_for_sync(
    preference: AssetSourcePreference,
    override_base: Option<&str>,
) -> Option<AssetSource> {
    if let Some(base) = override_base {
        return Some(AssetSource::Override(base.to_owned()));
    }
    match preference {
        AssetSourcePreference::Automatic => None,
        AssetSourcePreference::OpenLogi => Some(AssetSource::Production),
        AssetSourcePreference::Cloudflare => Some(AssetSource::Pages),
        AssetSourcePreference::Fastly => Some(AssetSource::JsDelivr),
    }
}

#[cfg(test)]
mod tests {
    use super::{AssetTarget, model_key, source_for_sync};
    use openlogi_assets::AssetSource;
    use openlogi_core::config::AssetSourcePreference;

    #[test]
    fn g512_sync_fetches_metadata_not_in_the_baseline() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};

        let root = tempfile::tempdir().expect("asset root");
        let dir = root.path().join("g513");
        std::fs::create_dir(&dir).unwrap();
        let metadata = br#"{"images":[]}"#;
        let mut entry = openlogi_assets::DeviceEntry {
            model_id: "c33c".into(),
            model_ids: Vec::new(),
            display_name: "G513".into(),
            kind: "keyboard".into(),
            asset_path: "assets/g513/".into(),
            files: Vec::new(),
        };
        for (name, bytes) in [
            ("manifest.json", br#"{"devices":[{"modelId":"g512_ext6","resources":[{"key":"image_metadata","src":"metadata.json"}]}]}"#.as_slice()),
            ("metadata_full.json", br#"{"images":[]}"#.as_slice()),
            ("metadata.json", metadata.as_slice()),
        ] {
            entry.files.push(openlogi_assets::FileEntry {
                name: name.into(),
                sha256: openlogi_assets::http::sha256_hex(bytes),
                bytes: bytes.len() as u64,
            });
            if name != "metadata.json" {
                std::fs::write(dir.join(name), bytes).unwrap();
            }
        }
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while stream.read(&mut byte).unwrap() != 0 {
                request.push(byte[0]);
                if request.ends_with(b"\r\n\r\n") {
                    break;
                }
            }
            if !request.is_empty() {
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    metadata.len()
                )
                .unwrap();
                stream.write_all(metadata).unwrap();
            }
            request
        });
        let client = openlogi_assets::http::AssetClient::new(&format!("http://{address}"));
        super::sync_depot(&client, root.path(), "g513", &entry, 6).unwrap();
        // Release the server even when a regression skips the HTTP request.
        drop(TcpStream::connect(address));
        let request = server.join().unwrap();
        assert!(request.starts_with(b"GET /assets/g513/metadata.json "));
        assert_eq!(std::fs::read(dir.join("metadata.json")).unwrap(), metadata);
    }

    #[test]
    fn g512_photo_and_metadata_are_selected_for_download() {
        let root = tempfile::tempdir().expect("asset root");
        let manifest = root.path().join("manifest.json");
        std::fs::write(
            &manifest,
            r#"{"devices":[{"modelId":"g512_ext6","resources":[{"key":"device_image","src":"front_ext6.png"},{"key":"image_metadata","src":"metadata.json"}]}]}"#,
        )
        .unwrap();
        let entry = openlogi_assets::DeviceEntry {
            model_id: "c33c".into(),
            model_ids: Vec::new(),
            display_name: "G513".into(),
            kind: "keyboard".into(),
            asset_path: "assets/g513/".into(),
            files: Vec::new(),
        };
        for (key, expected) in [
            ("device_image", "front_ext6.png"),
            ("image_metadata", "metadata.json"),
        ] {
            assert_eq!(
                super::pick_variant_filename(&manifest, &entry, "g513", 6, key).as_deref(),
                Some(expected)
            );
            assert_eq!(
                super::pick_variant_filename(&manifest, &entry, "g513", 5, key),
                None
            );
        }
    }

    /// Without it the PRO keyboard's ext 9 downloads no render at all.
    #[test]
    fn a_variant_the_manifest_leaves_out_downloads_the_base_render() {
        let root = tempfile::tempdir().expect("asset root");
        let manifest = root.path().join("manifest.json");
        std::fs::write(
            &manifest,
            r#"{"devices":[
                {"modelId":"pro_keyboard_ext1","resources":[{"key":"device_image","src":"front_mx.png"}]},
                {"modelId":"pro_keyboard_ext6","resources":[{"key":"device_image","src":"front_shroud.png"}]}
            ]}"#,
        )
        .expect("write manifest");
        let entry = openlogi_assets::DeviceEntry {
            model_id: "c339".into(),
            model_ids: Vec::new(),
            display_name: "PRO".into(),
            kind: "keyboard".into(),
            asset_path: "assets/pro_keyboard_ext1/".into(),
            files: Vec::new(),
        };
        let render = |ext| {
            super::pick_variant_filename(
                &manifest,
                &entry,
                "pro_keyboard_ext1",
                ext,
                "device_image",
            )
        };
        assert_eq!(render(9).as_deref(), Some("front_mx.png"));
        assert_eq!(render(6).as_deref(), Some("front_shroud.png"));
    }

    #[test]
    fn automatic_preference_races_the_built_in_sources() {
        assert_eq!(
            source_for_sync(AssetSourcePreference::Automatic, None),
            None
        );
    }

    #[test]
    fn openlogi_preference_uses_the_official_source() {
        assert_eq!(
            source_for_sync(AssetSourcePreference::OpenLogi, None),
            Some(AssetSource::Production)
        );
    }

    #[test]
    fn fastly_preference_uses_the_shard_aware_jsdelivr_source() {
        assert_eq!(
            source_for_sync(AssetSourcePreference::Fastly, None),
            Some(AssetSource::JsDelivr)
        );
    }

    #[test]
    fn environment_override_takes_precedence_over_the_saved_source() {
        assert_eq!(
            source_for_sync(
                AssetSourcePreference::Cloudflare,
                Some("https://assets.example.test")
            ),
            Some(AssetSource::Override(
                "https://assets.example.test".to_owned()
            ))
        );
    }

    #[test]
    fn standalone_target_key_is_model_scoped_not_physical() {
        assert_eq!(
            model_key(&AssetTarget::Standalone {
                registry_model_id: "8c900".into(),
            }),
            "standalone:model:8c900"
        );
    }
}
