//! Safe `.openlogi` keypad packages and managed keypad image assets.
//!
//! A package is a ZIP with one `profile.toml` and only the PNG/JPEG files its
//! manifest references. Reading validates the complete package before any config
//! mutation. Import copies images into a content-addressed config-relative
//! directory; activation remains a separate explicit operation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};

use atomic_write_file::AtomicWriteFile;
use image::ImageFormat;
use openlogi_device_registry::keypad::{KEYPADS, KeypadDescriptor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

use crate::app::{AppAliases, AppPlatform, executable_selector};
use crate::binding::{Action, Binding, ButtonId, GridKey, GridSlot};
use crate::config::keypad_profile::{
    ensure_app_defined, ensure_compatible, valid_profile_id, validate_profile,
};
use crate::config::{
    Config, DeviceConfig, KeyImageSource, KeypadProfileError, KeypadProfileMetadata,
    StoredKeypadProfile, is_safe_relative_image_path, resolve_symlinks,
};
use crate::key_image::{ImageInfo, KeyImageError, MAX_IMAGE_BYTES, read_key_image, validate_image};

/// Manifest format identifier.
pub const KEYPAD_PACKAGE_FORMAT: &str = "openlogi-keypad-profile";
/// Current portable manifest version.
pub const KEYPAD_PACKAGE_VERSION: u32 = 1;
/// Managed config-relative directory shared by imports and the native image picker.
pub const KEYPAD_ASSET_DIR: &str = "images/keypad";
/// Largest encoded `.openlogi` file accepted.
pub const MAX_PACKAGE_BYTES: u64 = 128 * 1024 * 1024;
/// Largest total uncompressed entry data accepted, stopping compression bombs.
pub const MAX_PACKAGE_UNCOMPRESSED_BYTES: u64 = 128 * 1024 * 1024;
/// Largest `profile.toml` accepted.
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
/// Largest number of ZIP entries accepted.
pub const MAX_PACKAGE_ENTRIES: usize = 256;

/// The validated contents of `profile.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeypadPackageManifest {
    /// Must be [`KEYPAD_PACKAGE_FORMAT`].
    pub format: String,
    /// Must be [`KEYPAD_PACKAGE_VERSION`].
    pub version: u32,
    /// Compatibility, metadata, app key, pages, bindings, and image mapping.
    pub profile: StoredKeypadProfile,
}

#[derive(Debug, Clone)]
struct PackageImage {
    bytes: Vec<u8>,
    info: ImageInfo,
}

/// A fully validated portable keypad profile.
#[derive(Debug, Clone)]
pub struct KeypadPackage {
    manifest: KeypadPackageManifest,
    images: BTreeMap<PathBuf, PackageImage>,
}

impl KeypadPackage {
    /// Read and validate an entire `.openlogi` ZIP without extracting it.
    pub fn read_from_path(path: &Path) -> Result<Self, KeypadPackageError> {
        let file = File::open(path).map_err(|source| io_error(path, source))?;
        let package_size = file
            .metadata()
            .map_err(|source| io_error(path, source))?
            .len();
        if package_size > MAX_PACKAGE_BYTES {
            return Err(KeypadPackageError::PackageTooLarge {
                size: package_size,
                limit: MAX_PACKAGE_BYTES,
            });
        }
        let mut archive = ZipArchive::new(file)?;
        if archive.len() > MAX_PACKAGE_ENTRIES {
            return Err(KeypadPackageError::TooManyEntries {
                found: archive.len(),
                limit: MAX_PACKAGE_ENTRIES,
            });
        }

        let mut manifest = None;
        let mut images = BTreeMap::new();
        let mut names = BTreeSet::new();
        let mut total_bytes: u64 = 0;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index)?;
            let name = entry.name()?.into_owned();
            validate_package_path(&name)?;
            if !names.insert(name.clone()) {
                return Err(KeypadPackageError::DuplicateEntry(name));
            }
            let is_manifest = name == "profile.toml";
            if !is_manifest && !name.starts_with("images/") {
                return Err(KeypadPackageError::UnexpectedEntry(name));
            }
            let limit = if is_manifest {
                MAX_MANIFEST_BYTES
            } else {
                byte_count(MAX_IMAGE_BYTES)
            };
            if entry.size() > limit {
                return Err(KeypadPackageError::EntryTooLarge {
                    entry: name,
                    size: entry.size(),
                    limit,
                });
            }
            if total_bytes.saturating_add(entry.size()) > MAX_PACKAGE_UNCOMPRESSED_BYTES {
                return Err(KeypadPackageError::PackageTooLarge {
                    size: total_bytes.saturating_add(entry.size()),
                    limit: MAX_PACKAGE_UNCOMPRESSED_BYTES,
                });
            }
            let bytes = read_bounded(&mut entry, &name, limit, &mut total_bytes)?;
            if is_manifest {
                manifest = Some(bytes);
                continue;
            }
            let info =
                validate_image(&bytes).map_err(|source| KeypadPackageError::InvalidImage {
                    entry: name.clone(),
                    source,
                })?;
            validate_image_extension(&name, info.format())?;
            images.insert(PathBuf::from(name), PackageImage { bytes, info });
        }

        let manifest = manifest.ok_or(KeypadPackageError::MissingManifest)?;
        let manifest = String::from_utf8(manifest)
            .map_err(|error| KeypadPackageError::InvalidManifest(error.to_string()))?;
        let manifest: KeypadPackageManifest = toml::from_str(&manifest)?;
        validate_manifest(&manifest, &images)?;
        Ok(Self { manifest, images })
    }

    /// Write this validated profile as a `.openlogi` ZIP. A temporary sibling
    /// is committed only after the complete encoded package passes its budget.
    pub fn write_to_path(&self, path: &Path) -> Result<(), KeypadPackageError> {
        validate_manifest(&self.manifest, &self.images)?;
        validate_package_budget(&self.manifest, &self.images)?;
        let manifest = toml::to_string_pretty(&self.manifest)?;
        let target = resolve_symlinks(path).map_err(|source| io_error(path, source))?;
        let output = AtomicWriteFile::open(&target).map_err(|source| io_error(&target, source))?;
        let mut archive = ZipWriter::new(output);
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        archive.start_file("profile.toml", options)?;
        archive
            .write_all(manifest.as_bytes())
            .map_err(|source| io_error(path, source))?;
        for (path, image) in &self.images {
            let name = path
                .to_str()
                .ok_or_else(|| KeypadPackageError::UnsafePath(path.display().to_string()))?;
            archive.start_file(name, options)?;
            archive
                .write_all(&image.bytes)
                .map_err(|source| io_error(path, source))?;
        }
        let mut output = archive.finish()?;
        let size = output
            .seek(SeekFrom::End(0))
            .map_err(|source| io_error(&target, source))?;
        if size > MAX_PACKAGE_BYTES {
            return Err(KeypadPackageError::PackageTooLarge {
                size,
                limit: MAX_PACKAGE_BYTES,
            });
        }
        output
            .commit()
            .map_err(|source| io_error(&target, source))?;
        Ok(())
    }

    /// The validated manifest, including metadata needed by an import dialog.
    #[must_use]
    pub const fn manifest(&self) -> &KeypadPackageManifest {
        &self.manifest
    }

    fn from_profile(
        mut profile: StoredKeypadProfile,
        keypad: &KeypadDescriptor,
        sources: BTreeMap<PathBuf, (Vec<u8>, ImageInfo)>,
        aliases: &BTreeMap<PathBuf, PathBuf>,
    ) -> Result<Self, KeypadPackageError> {
        validate_profile("export", &profile)?;
        ensure_compatible(&profile, keypad)?;
        validate_registry(&profile)?;
        let mut images = BTreeMap::new();
        let mut packaged = BTreeMap::new();
        for (source_path, (bytes, info)) in sources {
            let package_path = packaged_image_path(&bytes, info)?;
            images
                .entry(package_path.clone())
                .or_insert(PackageImage { bytes, info });
            packaged.insert(source_path, package_path);
        }
        for source in profile.images.values_mut() {
            let KeyImageSource::Custom(source_path) = source else {
                continue;
            };
            let package_path = packaged
                .get(source_path)
                .or_else(|| {
                    let canonical = aliases.get(source_path)?;
                    packaged.get(canonical)
                })
                .ok_or_else(|| {
                    KeypadPackageError::MissingImage(source_path.display().to_string())
                })?;
            *source = KeyImageSource::Custom(package_path.clone());
        }
        let manifest = KeypadPackageManifest {
            format: KEYPAD_PACKAGE_FORMAT.to_string(),
            version: KEYPAD_PACKAGE_VERSION,
            profile,
        };
        validate_manifest(&manifest, &images)?;
        validate_package_budget(&manifest, &images)?;
        Ok(Self { manifest, images })
    }
}

fn validate_package_budget(
    manifest: &KeypadPackageManifest,
    images: &BTreeMap<PathBuf, PackageImage>,
) -> Result<(), KeypadPackageError> {
    let manifest_bytes = byte_count(toml::to_string_pretty(manifest)?.len());
    let image_bytes = images.values().fold(0_u64, |total, image| {
        total.saturating_add(byte_count(image.bytes.len()))
    });
    validate_package_budget_bytes(manifest_bytes, images.len() + 1, image_bytes)
}

fn validate_package_budget_bytes(
    manifest_bytes: u64,
    entry_count: usize,
    image_bytes: u64,
) -> Result<(), KeypadPackageError> {
    if manifest_bytes > MAX_MANIFEST_BYTES {
        return Err(KeypadPackageError::EntryTooLarge {
            entry: "profile.toml".to_string(),
            size: manifest_bytes,
            limit: MAX_MANIFEST_BYTES,
        });
    }
    if entry_count > MAX_PACKAGE_ENTRIES {
        return Err(KeypadPackageError::TooManyEntries {
            found: entry_count,
            limit: MAX_PACKAGE_ENTRIES,
        });
    }
    let total = manifest_bytes.saturating_add(image_bytes);
    if total > MAX_PACKAGE_UNCOMPRESSED_BYTES {
        return Err(KeypadPackageError::PackageTooLarge {
            size: total,
            limit: MAX_PACKAGE_UNCOMPRESSED_BYTES,
        });
    }
    Ok(())
}

/// Why package I/O, validation, import, or export failed.
#[derive(Debug, Error)]
pub enum KeypadPackageError {
    /// A filesystem read or write failed.
    #[error("could not access `{path}`: {source}")]
    Io {
        /// File involved in the failure.
        path: PathBuf,
        /// Underlying I/O error.
        #[source]
        source: io::Error,
    },
    /// The container is not a readable ZIP.
    #[error("invalid keypad ZIP package: {0}")]
    Zip(#[from] zip::result::ZipError),
    /// `profile.toml` does not match the manifest schema.
    #[error("invalid keypad profile.toml: {0}")]
    ManifestDecode(#[from] toml::de::Error),
    /// The validated manifest could not be serialized.
    #[error("could not serialize keypad profile.toml: {0}")]
    ManifestEncode(#[from] toml::ser::Error),
    /// A manifest value violates a semantic invariant.
    #[error("invalid keypad manifest: {0}")]
    InvalidManifest(String),
    /// The app profile key would leak a local path or name an undefined alias.
    #[error(
        "application profile key is not portable; define an app alias or use an executable selector before exporting"
    )]
    NonPortableAppKey,
    /// The manifest names another package format.
    #[error("unsupported keypad package format `{0}`")]
    UnsupportedFormat(String),
    /// The manifest version is not supported by this build.
    #[error("unsupported keypad package version {0}")]
    UnsupportedVersion(u32),
    /// No registry keypad owns the manifest's model identifier.
    #[error("unknown keypad model `{0}`")]
    UnknownModel(String),
    /// A stored-profile operation or compatibility check failed.
    #[error(transparent)]
    Profile(#[from] KeypadProfileError),
    /// A ZIP or image path is absolute, traverses, or is not portable.
    #[error("unsafe package path `{0}`")]
    UnsafePath(String),
    /// Two ZIP entries have the same name.
    #[error("duplicate ZIP entry `{0}`")]
    DuplicateEntry(String),
    /// The ZIP contains a file other than the manifest and mapped images.
    #[error("unexpected ZIP entry `{0}`; packages may contain only profile.toml and images")]
    UnexpectedEntry(String),
    /// The required manifest is absent.
    #[error("package has no profile.toml")]
    MissingManifest,
    /// The manifest references an image the ZIP does not contain.
    #[error("manifest image `{0}` is missing from the package")]
    MissingImage(String),
    /// The ZIP contains an image no manifest button references.
    #[error("package image `{0}` is not referenced by the manifest")]
    UnreferencedImage(String),
    /// The ZIP has too many entries.
    #[error("package has {found} entries; limit is {limit}")]
    TooManyEntries {
        /// Actual entry count.
        found: usize,
        /// Entry limit.
        limit: usize,
    },
    /// Encoded or uncompressed data exceeds its budget.
    #[error("package size {size} exceeds limit {limit}")]
    PackageTooLarge {
        /// Actual or declared size.
        size: u64,
        /// Applicable byte limit.
        limit: u64,
    },
    /// One entry exceeds its manifest or image budget.
    #[error("package entry `{entry}` has size {size}; limit is {limit}")]
    EntryTooLarge {
        /// Entry name.
        entry: String,
        /// Actual or declared uncompressed size.
        size: u64,
        /// Entry byte limit.
        limit: u64,
    },
    /// An image fails the shared PNG/JPEG validator.
    #[error("invalid package image `{entry}`: {source}")]
    InvalidImage {
        /// Image entry or config-relative source path.
        entry: String,
        /// Shared validator error.
        #[source]
        source: KeyImageError,
    },
    /// An image filename extension disagrees with its decoded format.
    #[error("image `{entry}` extension does not match decoded {expected} data")]
    ImageExtensionMismatch {
        /// Image entry name.
        entry: String,
        /// Detected format's expected extension family.
        expected: &'static str,
    },
    /// A content-addressed asset already exists with different bytes.
    #[error("managed keypad asset `{path}` already exists with different content")]
    AssetConflict {
        /// Conflicting absolute asset path.
        path: PathBuf,
    },
}

/// Cleanup token for a newly created, not-yet-committed managed image.
///
/// The path is private so cleanup cannot be turned into an arbitrary file
/// deletion API. Dropping this token intentionally leaves the asset in place.
#[derive(Debug)]
pub struct NewKeypadAsset {
    path: PathBuf,
}

/// Validate and materialize one PNG/JPEG below [`KEYPAD_ASSET_DIR`].
///
/// Returns the safe config-relative path for [`Config::set_key_image_source`]
/// and a cleanup token only when this call created a new file. Identical
/// existing content is reused and returns `None` for the token. This does not
/// mutate `Config` or persist `config.toml`.
pub fn materialize_keypad_image(
    config_dir: &Path,
    bytes: &[u8],
) -> Result<(PathBuf, Option<NewKeypadAsset>), KeypadPackageError> {
    let info = validate_image(bytes).map_err(|source| KeypadPackageError::InvalidImage {
        entry: "image picker input".to_string(),
        source,
    })?;
    materialize_validated_image(config_dir, bytes, info)
}

/// Remove a newly written asset after an uncommitted config edit is abandoned.
///
/// Missing files are already clean. Callers must not use this for an asset that
/// another config revision may already reference; leaving an orphan is safer.
#[expect(
    clippy::needless_pass_by_value,
    reason = "consuming the token prevents a second cleanup through the same value"
)]
pub fn cleanup_new_keypad_asset(asset: NewKeypadAsset) -> Result<(), KeypadPackageError> {
    match fs::remove_file(&asset.path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(io_error(&asset.path, source)),
    }
}

fn remap_profile_images(
    profile: &mut StoredKeypadProfile,
    package: &KeypadPackage,
    mut materialize: impl FnMut(&Path, &PackageImage) -> Result<PathBuf, KeypadPackageError>,
) -> Result<(), KeypadPackageError> {
    let mut stored_by_package_path: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    for source in profile.images.values_mut() {
        let KeyImageSource::Custom(package_path) = source else {
            continue;
        };
        let package_path = package_path.clone();
        if let Some(stored) = stored_by_package_path.get(&package_path) {
            *source = KeyImageSource::Custom(stored.clone());
            continue;
        }
        let image = package
            .images
            .get(&package_path)
            .ok_or_else(|| KeypadPackageError::MissingImage(package_path.display().to_string()))?;
        let stored = materialize(&package_path, image)?;
        *source = KeyImageSource::Custom(stored.clone());
        stored_by_package_path.insert(package_path, stored);
    }
    Ok(())
}

impl Config {
    /// Import a validated package as an inactive copy and materialize its images.
    ///
    /// Active bindings, images, app matching, and page count are not changed.
    /// The returned stable ID is unique within this device's library. If image
    /// I/O or a later config save fails, already written assets may be orphaned;
    /// config persistence remains the caller's transaction boundary.
    ///
    /// shortcut: assets are written before the caller's config save and can be
    /// orphaned on failure; upgrade when import persistence moves into this transaction.
    pub fn import_keypad_package(
        &mut self,
        device_key: &str,
        keypad: &KeypadDescriptor,
        package: &KeypadPackage,
        config_dir: &Path,
    ) -> Result<String, KeypadPackageError> {
        let mut profile = package.manifest.profile.clone();
        validate_profile("import", &profile)?;
        ensure_app_defined(self, "import", &profile)?;
        ensure_compatible(&profile, keypad)?;
        let profile_id = {
            let device =
                self.devices
                    .get(device_key)
                    .ok_or_else(|| KeypadProfileError::DeviceNotFound {
                        device_key: device_key.to_string(),
                    })?;
            unique_profile_id(&device.keypad_profiles, &profile)
        };

        remap_profile_images(&mut profile, package, |_, image| {
            materialize_validated_image(config_dir, &image.bytes, image.info)
                .map(|(stored_path, _cleanup)| stored_path)
        })?;
        validate_profile(&profile_id, &profile)?;
        self.devices
            .get_mut(device_key)
            .ok_or_else(|| KeypadProfileError::DeviceNotFound {
                device_key: device_key.to_string(),
            })?
            .keypad_profiles
            .insert(profile_id.clone(), profile);
        Ok(profile_id)
    }

    /// Export a self-contained effective snapshot of an exact active profile.
    /// `app = None` selects the device default; no foreground alias matching occurs.
    pub fn export_active_keypad_package(
        &self,
        device_key: &str,
        keypad: &KeypadDescriptor,
        app: Option<&str>,
        metadata: KeypadProfileMetadata,
        config_dir: &Path,
    ) -> Result<KeypadPackage, KeypadPackageError> {
        let device =
            self.devices
                .get(device_key)
                .ok_or_else(|| KeypadProfileError::DeviceNotFound {
                    device_key: device_key.to_string(),
                })?;
        let mut bindings = BTreeMap::new();
        let mut images = BTreeMap::new();
        for page in device.keypad_pages.through() {
            for key in GridKey::ALL {
                let button = ButtonId::Grid(GridSlot { page, key });
                bindings.insert(button, active_action(device, app, button)?);
                images.insert(
                    button,
                    self.effective_key_image_source_for_profile(device_key, app, button),
                );
            }
        }
        let app = app
            .map(|app| {
                portable_app_key(&self.apps, app, AppPlatform::CURRENT)
                    .ok_or(KeypadPackageError::NonPortableAppKey)
            })
            .transpose()?;
        let profile = StoredKeypadProfile {
            metadata,
            model: keypad.model.to_string(),
            geometry_version: keypad.geometry_version,
            app,
            pages: device.keypad_pages,
            bindings,
            images,
        };
        package_from_stored(profile, keypad, config_dir)
    }
}

fn active_action(
    device: &DeviceConfig,
    app: Option<&str>,
    button: ButtonId,
) -> Result<Action, KeypadProfileError> {
    if let Some(app) = app
        && let Some(action) = device
            .per_app_bindings
            .get(app)
            .and_then(|bindings| bindings.get(&button))
    {
        return Ok(action.clone());
    }
    match device.bindings.get(&button) {
        Some(Binding::Single(action)) => Ok(action.clone()),
        Some(_) => Err(KeypadProfileError::UnsupportedBindingShape {
            button: button.config_name().into_owned(),
        }),
        None => Ok(Action::None),
    }
}

fn portable_app_key(apps: &AppAliases, app: &str, platform: AppPlatform) -> Option<String> {
    if apps.is_undefined_reference(app) {
        return None;
    }
    if apps.for_profile_key(app).is_some() {
        return Some(app.to_string());
    }
    if let Some(alias) = apps.claiming(platform, app) {
        return Some(alias.profile_key());
    }
    if let Some(executable) = executable_selector(app) {
        if let Some(alias) = apps.claiming(platform, &executable) {
            return Some(alias.profile_key());
        }
        return Some(executable);
    }
    let path_like = Path::new(app).is_absolute() || app.contains(['\\', '/']);
    (!path_like).then(|| app.to_string())
}
fn package_from_stored(
    profile: StoredKeypadProfile,
    keypad: &KeypadDescriptor,
    config_dir: &Path,
) -> Result<KeypadPackage, KeypadPackageError> {
    let mut sources = BTreeMap::new();
    let mut aliases = BTreeMap::new();
    let mut canonical = BTreeMap::new();
    let mut total_bytes = 0_u64;
    for path in profile
        .images
        .values()
        .filter_map(KeyImageSource::custom_path)
    {
        if sources.contains_key(path) || aliases.contains_key(path) {
            continue;
        }
        let image = read_source_image(config_dir, path)?;
        let digest: [u8; 32] = Sha256::digest(&image.0).into();
        if !count_new_source(
            &mut canonical,
            &mut total_bytes,
            digest,
            path,
            image.0.len(),
        )? {
            aliases.insert(path.to_path_buf(), canonical[&digest].clone());
            continue;
        }
        sources.insert(path.to_path_buf(), image);
    }
    KeypadPackage::from_profile(profile, keypad, sources, &aliases)
}

fn count_new_source(
    canonical: &mut BTreeMap<[u8; 32], PathBuf>,
    total_bytes: &mut u64,
    digest: [u8; 32],
    path: &Path,
    len: usize,
) -> Result<bool, KeypadPackageError> {
    if canonical.contains_key(&digest) {
        return Ok(false);
    }
    *total_bytes = total_bytes.saturating_add(byte_count(len));
    if *total_bytes > MAX_PACKAGE_UNCOMPRESSED_BYTES {
        return Err(KeypadPackageError::PackageTooLarge {
            size: *total_bytes,
            limit: MAX_PACKAGE_UNCOMPRESSED_BYTES,
        });
    }
    canonical.insert(digest, path.to_path_buf());
    Ok(true)
}

/// Read one picker/source image without allocating beyond the shared limit.
pub fn read_keypad_image(path: &Path) -> Result<Vec<u8>, KeypadPackageError> {
    read_key_image(path).map_err(|error| match error {
        KeyImageError::Io { path, source } => KeypadPackageError::Io { path, source },
        KeyImageError::FileTooLarge { path, size, limit } => KeypadPackageError::EntryTooLarge {
            entry: path.display().to_string(),
            size,
            limit,
        },
        other => KeypadPackageError::InvalidImage {
            entry: path.display().to_string(),
            source: other,
        },
    })
}

fn read_source_image(
    config_dir: &Path,
    relative: &Path,
) -> Result<(Vec<u8>, ImageInfo), KeypadPackageError> {
    if !is_safe_relative_image_path(relative) {
        return Err(KeypadPackageError::UnsafePath(
            relative.display().to_string(),
        ));
    }
    let path = config_dir.join(relative);
    let bytes = read_keypad_image(&path)?;
    let info = validate_image(&bytes).map_err(|source| KeypadPackageError::InvalidImage {
        entry: relative.display().to_string(),
        source,
    })?;
    Ok((bytes, info))
}

fn validate_manifest(
    manifest: &KeypadPackageManifest,
    images: &BTreeMap<PathBuf, PackageImage>,
) -> Result<(), KeypadPackageError> {
    if manifest.format != KEYPAD_PACKAGE_FORMAT {
        return Err(KeypadPackageError::UnsupportedFormat(
            manifest.format.clone(),
        ));
    }
    if manifest.version != KEYPAD_PACKAGE_VERSION {
        return Err(KeypadPackageError::UnsupportedVersion(manifest.version));
    }
    validate_profile("package", &manifest.profile)?;
    validate_registry(&manifest.profile)?;
    let mut referenced = BTreeSet::new();
    for source in manifest.profile.images.values() {
        let KeyImageSource::Custom(path) = source else {
            continue;
        };
        let name = path
            .to_str()
            .ok_or_else(|| KeypadPackageError::UnsafePath(path.display().to_string()))?;
        validate_package_path(name)?;
        if !name.starts_with("images/") {
            return Err(KeypadPackageError::UnexpectedEntry(name.to_string()));
        }
        if !images.contains_key(path) {
            return Err(KeypadPackageError::MissingImage(name.to_string()));
        }
        referenced.insert(path);
    }
    for path in images.keys() {
        if !referenced.contains(path) {
            return Err(KeypadPackageError::UnreferencedImage(
                path.display().to_string(),
            ));
        }
    }
    Ok(())
}

fn validate_registry(profile: &StoredKeypadProfile) -> Result<(), KeypadPackageError> {
    let descriptor = KEYPADS
        .iter()
        .find(|descriptor| descriptor.model == profile.model)
        .ok_or_else(|| KeypadPackageError::UnknownModel(profile.model.clone()))?;
    ensure_compatible(profile, descriptor)?;
    Ok(())
}

fn validate_package_path(name: &str) -> Result<(), KeypadPackageError> {
    let unsafe_path = name.is_empty()
        || name.starts_with('/')
        || name.bytes().any(|byte| matches!(byte, b'\\' | b':' | 0))
        || name
            .split('/')
            .any(|part| part.is_empty() || matches!(part, "." | ".."))
        || Path::new(name).is_absolute()
        || !Path::new(name)
            .components()
            .all(|component| matches!(component, Component::Normal(_)));
    if unsafe_path {
        return Err(KeypadPackageError::UnsafePath(name.to_string()));
    }
    Ok(())
}

fn validate_image_extension(name: &str, format: ImageFormat) -> Result<(), KeypadPackageError> {
    let extension = Path::new(name)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default();
    let matches = match format {
        ImageFormat::Png => extension.eq_ignore_ascii_case("png"),
        ImageFormat::Jpeg => {
            extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg")
        }
        _ => false,
    };
    if matches {
        Ok(())
    } else {
        Err(KeypadPackageError::ImageExtensionMismatch {
            entry: name.to_string(),
            expected: match format {
                ImageFormat::Png => "PNG",
                ImageFormat::Jpeg => "JPEG",
                _ => "PNG or JPEG",
            },
        })
    }
}

fn materialize_validated_image(
    config_dir: &Path,
    bytes: &[u8],
    info: ImageInfo,
) -> Result<(PathBuf, Option<NewKeypadAsset>), KeypadPackageError> {
    let relative = PathBuf::from(format!(
        "{KEYPAD_ASSET_DIR}/{}",
        asset_filename(bytes, info)?
    ));
    let absolute = config_dir.join(&relative);
    if absolute.exists() {
        let size = fs::metadata(&absolute)
            .map_err(|source| io_error(&absolute, source))?
            .len();
        if size == byte_count(bytes.len()) {
            let existing = fs::read(&absolute).map_err(|source| io_error(&absolute, source))?;
            if existing == bytes {
                return Ok((relative, None));
            }
        }
        return Err(KeypadPackageError::AssetConflict { path: absolute });
    }
    if let Some(parent) = absolute.parent() {
        fs::create_dir_all(parent).map_err(|source| io_error(parent, source))?;
    }
    let mut output =
        AtomicWriteFile::open(&absolute).map_err(|source| io_error(&absolute, source))?;
    output
        .write_all(bytes)
        .map_err(|source| io_error(&absolute, source))?;
    output
        .commit()
        .map_err(|source| io_error(&absolute, source))?;
    Ok((relative, Some(NewKeypadAsset { path: absolute })))
}

fn packaged_image_path(bytes: &[u8], info: ImageInfo) -> Result<PathBuf, KeypadPackageError> {
    Ok(PathBuf::from(format!(
        "images/{}",
        asset_filename(bytes, info)?
    )))
}

fn asset_filename(bytes: &[u8], info: ImageInfo) -> Result<String, KeypadPackageError> {
    let extension = match info.format() {
        ImageFormat::Png => "png",
        ImageFormat::Jpeg => "jpg",
        _ => {
            return Err(KeypadPackageError::InvalidManifest(
                "validated image was neither PNG nor JPEG".to_string(),
            ));
        }
    };
    Ok(format!("{:x}.{}", Sha256::digest(bytes), extension))
}

fn read_bounded(
    reader: impl Read,
    entry: &str,
    limit: u64,
    total: &mut u64,
) -> Result<Vec<u8>, KeypadPackageError> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(|source| io_error(Path::new(entry), source))?;
    let size = byte_count(bytes.len());
    if size > limit {
        return Err(KeypadPackageError::EntryTooLarge {
            entry: entry.to_string(),
            size,
            limit,
        });
    }
    *total = total.saturating_add(size);
    if *total > MAX_PACKAGE_UNCOMPRESSED_BYTES {
        return Err(KeypadPackageError::PackageTooLarge {
            size: *total,
            limit: MAX_PACKAGE_UNCOMPRESSED_BYTES,
        });
    }
    Ok(bytes)
}

fn unique_profile_id(
    profiles: &BTreeMap<String, StoredKeypadProfile>,
    profile: &StoredKeypadProfile,
) -> String {
    let base = profile_id_base(profile);
    if !profiles.contains_key(&base) {
        return base;
    }
    let mut suffix = 2_u64;
    loop {
        let candidate = format!("{base}-{suffix}");
        if valid_profile_id(&candidate) && !profiles.contains_key(&candidate) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn profile_id_base(profile: &StoredKeypadProfile) -> String {
    let source = format!("{}-{}", profile.model, profile.metadata.name);
    let mut slug = String::new();
    for character in source.chars() {
        if character.is_ascii_alphanumeric() {
            slug.push(character.to_ascii_lowercase());
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
        if slug.len() >= 96 {
            break;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        "keypad-profile".to_string()
    } else {
        slug
    }
}

fn byte_count(length: usize) -> u64 {
    u64::try_from(length).unwrap_or(u64::MAX)
}

fn io_error(path: &Path, source: io::Error) -> KeypadPackageError {
    KeypadPackageError::Io {
        path: path.to_path_buf(),
        source,
    }
}

#[cfg(test)]
mod tests;
