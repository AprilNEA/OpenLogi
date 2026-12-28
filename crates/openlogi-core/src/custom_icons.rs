//! The custom Actions Ring icons folder: `<config dir>/icons/`.
//!
//! The user adds an icon either by dropping a `<name>.svg` here or through the
//! settings app's import button, which validates the file and copies it in.
//! Both the agent (to hand the overlay a slot's glyph) and the settings app
//! (to list and preview them) read the folder through [`scan`], so the two
//! cannot disagree about which files are usable. Whether a file is usable is
//! [`CustomIconSvg::validate`]'s decision, not this module's.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use atomic_write_file::AtomicWriteFile;
use thiserror::Error;

use crate::binding::{
    CUSTOM_ICON_EXTENSION, CustomIconName, CustomIconNameError, CustomIconSvg, IconFormatError,
    MAX_CUSTOM_ICON_BYTES,
};
use crate::paths::{self, PathsError};

/// Name of the icons folder inside the config directory.
pub const ICONS_DIR_NAME: &str = "icons";

/// The folder custom Actions Ring icons are read from and imported into.
///
/// # Errors
/// Returns [`PathsError`] when the config directory cannot be resolved.
pub fn icons_dir() -> Result<PathBuf, PathsError> {
    Ok(paths::config_dir()?.join(ICONS_DIR_NAME))
}

/// Why a file in the icons folder was skipped.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum IconRejection {
    /// The file stem is not a valid [`CustomIconName`].
    #[error("{0}")]
    Name(#[from] CustomIconNameError),
    /// The file is not an acceptable icon.
    #[error("{0}")]
    Format(#[from] IconFormatError),
    /// The file could not be read.
    #[error("could not read the file: {0}")]
    Io(String),
}

impl IconRejection {
    /// Stable catalog key describing this rejection to the user.
    #[must_use]
    pub const fn translation_key(&self) -> &'static str {
        match self {
            Self::Name(_) => "action_ring.icon_error_name",
            Self::Format(error) => error.translation_key(),
            Self::Io(_) => "action_ring.icon_error_unreadable",
        }
    }
}

/// The usable icons in the folder, and every `.svg` file that was skipped.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CustomIconScan {
    /// Valid icons by name.
    pub icons: BTreeMap<CustomIconName, CustomIconSvg>,
    /// `.svg` files that failed validation, with the reason.
    pub rejected: Vec<(PathBuf, IconRejection)>,
}

impl CustomIconScan {
    /// The validated icon called `name`, if the folder had a usable one.
    #[must_use]
    pub fn get(&self, name: &CustomIconName) -> Option<&CustomIconSvg> {
        self.icons.get(name)
    }
}

/// Scan the user's icons folder. A folder that does not exist yet is empty.
///
/// # Errors
/// Returns [`PathsError`] when the config directory cannot be resolved.
pub fn scan() -> Result<CustomIconScan, PathsError> {
    Ok(scan_dir(&icons_dir()?))
}

/// Scan `dir` for custom icons. Files without an `.svg` extension are ignored;
/// every `.svg` file is either listed or reported in
/// [`CustomIconScan::rejected`]. An unreadable or missing folder yields an
/// empty scan.
#[must_use]
pub fn scan_dir(dir: &Path) -> CustomIconScan {
    let mut scan = CustomIconScan::default();
    let Ok(entries) = fs::read_dir(dir) else {
        return scan;
    };
    let mut paths: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(CUSTOM_ICON_EXTENSION))
        })
        .collect();
    paths.sort();
    for path in paths {
        match load(&path) {
            Ok((name, icon)) => {
                scan.icons.insert(name, icon);
            }
            Err(rejection) => scan.rejected.push((path, rejection)),
        }
    }
    scan
}

fn load(path: &Path) -> Result<(CustomIconName, CustomIconSvg), IconRejection> {
    let stem = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or(CustomIconNameError::InvalidCharacter)?;
    let name = CustomIconName::new(stem)?;
    let bytes = read_bounded(path)?;
    Ok((name, CustomIconSvg::validate(&bytes)?))
}

/// Read a candidate icon, refusing to pull an oversized file into memory.
fn read_bounded(path: &Path) -> Result<Vec<u8>, IconRejection> {
    let metadata = fs::metadata(path).map_err(|e| IconRejection::Io(e.to_string()))?;
    let size = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
    if size > MAX_CUSTOM_ICON_BYTES {
        return Err(IconFormatError::TooLarge { size }.into());
    }
    fs::read(path).map_err(|e| IconRejection::Io(e.to_string()))
}

/// Why [`import`] did not add a file to the icons folder.
#[derive(Debug, Error)]
pub enum ImportError {
    /// The config directory could not be resolved.
    #[error(transparent)]
    Paths(#[from] PathsError),
    /// No valid icon name can be derived from the file's name.
    #[error("no valid icon name can be derived from {0}")]
    InvalidName(PathBuf),
    /// The source file failed validation or could not be read.
    #[error(transparent)]
    Rejected(#[from] IconRejection),
    /// A different icon with the same name is already in the folder.
    #[error("an icon named \"{0}\" already exists")]
    AlreadyExists(CustomIconName),
    /// The validated file could not be written into the folder.
    #[error("could not save the icon: {0}")]
    Io(#[from] io::Error),
}

/// Validate `source` and copy it into the user's icons folder, named after
/// its file stem. Returns the name to reference it by.
///
/// # Errors
/// See [`import_into`].
pub fn import(source: &Path) -> Result<CustomIconName, ImportError> {
    import_into(&icons_dir()?, source)
}

/// Validate `source` and copy it into `dir`, creating `dir` when needed.
///
/// The name is the file stem with every disallowed character replaced. A file
/// already holding the same bytes under that name counts as imported; one
/// holding different bytes is never overwritten.
///
/// # Errors
/// [`ImportError::InvalidName`] when no name can be derived,
/// [`ImportError::Rejected`] when the file is unreadable or fails validation,
/// [`ImportError::AlreadyExists`] on a name clash, and [`ImportError::Io`]
/// when writing fails.
pub fn import_into(dir: &Path, source: &Path) -> Result<CustomIconName, ImportError> {
    let name = source
        .file_stem()
        .and_then(|stem| stem.to_str())
        .and_then(CustomIconName::sanitized)
        .ok_or_else(|| ImportError::InvalidName(source.to_path_buf()))?;
    let bytes = read_bounded(source)?;
    let icon = CustomIconSvg::validate(&bytes).map_err(IconRejection::from)?;

    let target = dir.join(name.file_name());
    match fs::read(&target) {
        Ok(existing) if existing == icon.bytes() => return Ok(name),
        Ok(_) => return Err(ImportError::AlreadyExists(name)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    fs::create_dir_all(dir)?;
    let mut file = AtomicWriteFile::open(&target)?;
    io::Write::write_all(&mut file, icon.bytes())?;
    file.commit()?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GLYPH: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor"><path d="M4 4h16"/></svg>"#;
    const OTHER: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor"><path d="M4 8h16"/></svg>"#;
    const COLOURED: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M4 4h16" fill="#f00"/></svg>"##;

    fn name(raw: &str) -> CustomIconName {
        CustomIconName::new(raw).expect("valid name")
    }

    #[test]
    fn a_missing_folder_scans_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            scan_dir(&dir.path().join("icons")),
            CustomIconScan::default()
        );
    }

    #[test]
    fn scanning_lists_valid_icons_and_reports_the_rest() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(dir.path().join("zoom.svg"), GLYPH).expect("write");
        fs::write(dir.path().join("UPPER.SVG"), GLYPH).expect("write");
        fs::write(dir.path().join("red.svg"), COLOURED).expect("write");
        fs::write(dir.path().join("bad name.svg"), GLYPH).expect("write");
        fs::write(dir.path().join("notes.txt"), "ignored").expect("write");

        let scan = scan_dir(dir.path());
        assert_eq!(
            scan.icons.keys().cloned().collect::<Vec<_>>(),
            vec![name("UPPER"), name("zoom")]
        );
        assert_eq!(scan.rejected.len(), 2, "{:?}", scan.rejected);
        assert!(scan.rejected.iter().any(|(path, why)| {
            path.ends_with("red.svg")
                && matches!(
                    why,
                    IconRejection::Format(IconFormatError::NotMonochrome { .. })
                )
        }));
        assert!(scan.rejected.iter().any(|(path, why)| {
            path.ends_with("bad name.svg") && matches!(why, IconRejection::Name(_))
        }));
    }

    #[test]
    fn oversized_files_are_rejected_without_reading_them() {
        let dir = tempfile::tempdir().expect("tempdir");
        let big = vec![b' '; MAX_CUSTOM_ICON_BYTES + 1];
        fs::write(dir.path().join("big.svg"), big).expect("write");
        let scan = scan_dir(dir.path());
        assert!(matches!(
            scan.rejected.as_slice(),
            [(_, IconRejection::Format(IconFormatError::TooLarge { .. }))]
        ));
    }

    #[test]
    fn importing_validates_names_and_copies_the_file() {
        let source_dir = tempfile::tempdir().expect("tempdir");
        let icons = tempfile::tempdir().expect("tempdir");
        let target = icons.path().join("nested");
        let source = source_dir.path().join("Zoom Mute.svg");
        fs::write(&source, GLYPH).expect("write");

        let imported = import_into(&target, &source).expect("import");
        assert_eq!(imported, name("Zoom-Mute"));
        assert_eq!(
            fs::read_to_string(target.join("Zoom-Mute.svg")).expect("copied"),
            GLYPH
        );
        assert!(scan_dir(&target).get(&imported).is_some());

        // Re-importing the same bytes is a no-op, not a clash.
        assert_eq!(import_into(&target, &source).expect("idempotent"), imported);
    }

    #[test]
    fn importing_never_overwrites_a_different_icon() {
        let source_dir = tempfile::tempdir().expect("tempdir");
        let icons = tempfile::tempdir().expect("tempdir");
        fs::write(icons.path().join("zoom.svg"), OTHER).expect("write");
        let source = source_dir.path().join("zoom.svg");
        fs::write(&source, GLYPH).expect("write");

        assert!(matches!(
            import_into(icons.path(), &source),
            Err(ImportError::AlreadyExists(clash)) if clash == name("zoom")
        ));
        assert_eq!(
            fs::read_to_string(icons.path().join("zoom.svg")).expect("kept"),
            OTHER
        );
    }

    #[test]
    fn importing_an_invalid_file_writes_nothing() {
        let source_dir = tempfile::tempdir().expect("tempdir");
        let icons = tempfile::tempdir().expect("tempdir");
        let source = source_dir.path().join("red.svg");
        fs::write(&source, COLOURED).expect("write");

        assert!(matches!(
            import_into(icons.path(), &source),
            Err(ImportError::Rejected(IconRejection::Format(
                IconFormatError::NotMonochrome { .. }
            )))
        ));
        assert!(!icons.path().join("red.svg").exists());

        let unnamed = source_dir.path().join("....svg");
        fs::write(&unnamed, GLYPH).expect("write");
        assert!(matches!(
            import_into(icons.path(), &unnamed),
            Err(ImportError::InvalidName(_))
        ));
    }
}
