//! Device art OpenLogi ships itself, for models the Logi asset index does
//! not carry (the G700 predates Options+, so no depot of it exists).
//!
//! A local depot has the layout of a synced one — `core_metadata.json`, a
//! front render (`front_core.png`) and, for a G-series mouse, a side render
//! (`side.png`), with markers keyed `<model>_g<slot>_m1` — but no
//! `index.json` entry: [`LOCAL_DEPOTS`] names the model keys it serves. It is
//! looked up only after the index found nothing, so a depot the index gains
//! later wins.
//!
//! The files are compiled into the binary, so every build and every package
//! carries them without a packaging step of its own, and written out to the
//! per-user asset cache ([`materialize`]) for the image loader, which reads
//! renders by path.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use atomic_write_file::AtomicWriteFile;
use openlogi_assets::{DeviceEntry, FileEntry};

/// One locally shipped depot.
pub(super) struct LocalDepot {
    /// The device-list model keys it serves: a HID++ 1.0 mouse has no model
    /// info, so the gallery keys it on its receiver wpid (`wpid1023`).
    pub(super) model_keys: &'static [&'static str],
    /// Its directory under the local root.
    pub(super) depot: &'static str,
    pub(super) display_name: &'static str,
    /// The registry device type, as the asset index spells it.
    pub(super) kind: &'static str,
    /// Its files, by name.
    pub(super) files: &'static [(&'static str, &'static [u8])],
}

macro_rules! depot_file {
    ($depot:literal, $name:literal) => {
        (
            $name,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/local-assets/",
                $depot,
                "/",
                $name
            ))
            .as_slice(),
        )
    };
}

/// The depots OpenLogi ships.
pub(super) const LOCAL_DEPOTS: &[LocalDepot] = &[LocalDepot {
    model_keys: &["wpid1023"],
    depot: "g700",
    display_name: "G700",
    kind: "mouse",
    files: &[
        depot_file!("g700", "core_metadata.json"),
        depot_file!("g700", "front_core.png"),
        depot_file!("g700", "side.png"),
    ],
}];

/// The depot serving `model_key`, and the index entry that describes it.
pub(super) fn local_entry(model_key: &str) -> Option<(&'static LocalDepot, DeviceEntry)> {
    let local = LOCAL_DEPOTS
        .iter()
        .find(|local| local.model_keys.contains(&model_key))?;
    Some((
        local,
        DeviceEntry {
            model_id: model_key.to_owned(),
            model_ids: Vec::new(),
            display_name: local.display_name.to_owned(),
            kind: local.kind.to_owned(),
            asset_path: String::new(),
            // The resolver consults the list to tell a depot that publishes
            // hotspot metadata from one that has none; a local depot always
            // does. Hashes are for downloads, which never happen.
            files: local
                .files
                .iter()
                .map(|(name, bytes)| FileEntry {
                    name: (*name).to_owned(),
                    sha256: String::new(),
                    bytes: bytes.len() as u64,
                })
                .collect(),
        },
    ))
}

/// Where this build writes its local depots under the per-user cache at
/// `cache_root`: a directory of its own version, so a build whose art
/// changed never reads another build's files.
pub(super) fn local_root(cache_root: &Path) -> PathBuf {
    cache_root.join("local").join(env!("CARGO_PKG_VERSION"))
}

/// Write `depot`'s files under `root`, each one whose size on disk differs
/// from the embedded bytes. Each goes through a staging file of its own,
/// synced and renamed into place, so another OpenLogi process reading the
/// shared cache never sees half a render, and a write that fails leaves the
/// file as it was and no staging file behind.
///
/// # Errors
/// The directory or a file cannot be written.
pub(super) fn materialize(root: &Path, depot: &LocalDepot) -> io::Result<()> {
    let dir = root.join(depot.depot);
    std::fs::create_dir_all(&dir)?;
    for (name, bytes) in depot.files {
        let path = dir.join(name);
        let current = std::fs::metadata(&path).map(|meta| meta.len()).ok();
        if current == Some(bytes.len() as u64) {
            continue;
        }
        let mut file = AtomicWriteFile::open(&path)?;
        file.write_all(bytes)?;
        file.commit()?;
    }
    Ok(())
}
