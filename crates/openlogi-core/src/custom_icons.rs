//! The custom Actions Ring icons folder: `<config dir>/icons/`.
//!
//! The user adds an icon either by dropping a `<name>.svg` here or through the
//! settings app's import button, which validates the file and copies it in.
//! Both the agent (to hand the overlay a slot's glyph) and the settings app
//! (to list and preview them) read the folder through [`scan`], so the two
//! cannot disagree about which files are usable. Whether a file is usable is
//! [`CustomIconSvg::validate`]'s decision, not this module's.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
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
    /// Another file in the folder already provides an icon with this name,
    /// differing only in the case of its `.svg` extension.
    #[error("another file already provides the icon \"{0}\"")]
    DuplicateName(CustomIconName),
}

impl IconRejection {
    /// Stable catalog key describing this rejection to the user.
    #[must_use]
    pub const fn translation_key(&self) -> &'static str {
        match self {
            Self::Name(_) => "action_ring.icon_error_name",
            Self::Format(error) => error.translation_key(),
            Self::Io(_) => "action_ring.icon_error_unreadable",
            Self::DuplicateName(_) => "action_ring.icon_error_duplicate",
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
///
/// The extension matches in any case, so on a case-sensitive file system
/// `zoom.svg` and `zoom.SVG` can both claim the name `zoom`. The one spelled
/// `.svg` — the spelling [`import_into`] writes — provides the icon, and
/// every other claimant is reported as [`IconRejection::DuplicateName`]
/// rather than one silently shadowing the other.
#[must_use]
pub fn scan_dir(dir: &Path) -> CustomIconScan {
    let mut scan = CustomIconScan::default();
    let mut paths = svg_files(dir);
    // The canonical spelling first, then by path, so the winner of a name
    // clash does not depend on directory order.
    paths.sort_by_key(|path| (!has_canonical_extension(path), path.clone()));
    for path in paths {
        match load(&path) {
            Ok((name, icon)) => match scan.icons.entry(name) {
                Entry::Occupied(taken) => {
                    let name = taken.key().clone();
                    scan.rejected
                        .push((path, IconRejection::DuplicateName(name)));
                }
                Entry::Vacant(free) => {
                    free.insert(icon);
                }
            },
            Err(rejection) => scan.rejected.push((path, rejection)),
        }
    }
    scan.rejected.sort_by(|(a, _), (b, _)| a.cmp(b));
    scan
}

/// Every file in `dir` whose extension is `svg` in any case.
fn svg_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case(CUSTOM_ICON_EXTENSION))
        })
        .collect()
}

fn has_canonical_extension(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext == CUSTOM_ICON_EXTENSION)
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

/// Read a candidate icon, never holding more than one byte past the limit.
///
/// The file is opened once and read through a cap, so a file that grows or
/// is swapped after a size check cannot pull more into memory. The size the
/// file system reports is only used to name an oversized file's real size.
fn read_bounded(path: &Path) -> Result<Vec<u8>, IconRejection> {
    let (file, metadata) = open_regular(path).map_err(|e| IconRejection::Io(e.to_string()))?;
    let reported = usize::try_from(metadata.len()).ok();
    read_capped(file).map_err(|rejection| match (rejection, reported) {
        (IconRejection::Format(IconFormatError::TooLarge { size }), Some(reported)) => {
            IconFormatError::TooLarge {
                size: size.max(reported),
            }
            .into()
        }
        (rejection, _) => rejection,
    })
}

/// Open `path` only if it is a regular file, without ever waiting on it.
///
/// Opening a named pipe blocks until it has a writer, which would hang the
/// startup scans. The type is checked on the open handle, so swapping the
/// file cannot get around it.
fn open_regular(path: &Path) -> io::Result<(fs::File, fs::Metadata)> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok((file, metadata))
}

/// Read at most [`MAX_CUSTOM_ICON_BYTES`] + 1 bytes from `reader`; seeing that
/// extra byte proves the source is over the limit.
fn read_capped(reader: impl io::Read) -> Result<Vec<u8>, IconRejection> {
    let cap = u64::try_from(MAX_CUSTOM_ICON_BYTES)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut reader.take(cap), &mut bytes)
        .map_err(|e| IconRejection::Io(e.to_string()))?;
    if bytes.len() > MAX_CUSTOM_ICON_BYTES {
        return Err(IconFormatError::TooLarge { size: bytes.len() }.into());
    }
    Ok(bytes)
}

/// Why [`import_into`] did not add a file to the icons folder.
#[derive(Debug, Error)]
pub enum ImportError {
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

/// Validate `source` and copy it into `dir` (normally [`icons_dir`]), creating
/// `dir` when needed. Returns the name to reference it by.
///
/// The name is the file stem with every disallowed character replaced. A file
/// already holding the same bytes under that name counts as imported, and the
/// name returned is the one the scan lists it under, which may differ in case;
/// one holding different bytes is never overwritten.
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

    // The scan accepts `.svg` in any case, so a clash is any file the scan
    // would read under this name, not just the exact path about to be written.
    // Names compare without case too: on a case-insensitive file system (the
    // macOS default) writing `zoom.svg` would replace an existing `Zoom.svg`.
    let claimants: Vec<PathBuf> = svg_files(dir)
        .into_iter()
        .filter(|path| {
            path.file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.eq_ignore_ascii_case(name.as_str()))
        })
        .collect();
    if !claimants.is_empty() {
        for path in &claimants {
            if read_bounded(path).ok().as_deref() != Some(icon.bytes()) {
                return Err(ImportError::AlreadyExists(name));
            }
        }
        // The icon is already there, perhaps as `Zoom.svg` for an incoming
        // `zoom.svg`: answer with the name the scan lists it under, so a slot
        // given that name resolves.
        return scan_dir(dir)
            .icons
            .into_keys()
            .find(|listed| listed.as_str().eq_ignore_ascii_case(name.as_str()))
            .ok_or(ImportError::AlreadyExists(name));
    }
    let target = dir.join(name.file_name());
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

    /// A reader that yields more bytes than any earlier size check reported:
    /// the cap must hold however much the source turns out to contain.
    #[test]
    fn reads_stop_one_byte_past_the_limit() {
        let endless = io::repeat(b' ');
        assert!(matches!(
            read_capped(endless),
            Err(IconRejection::Format(IconFormatError::TooLarge { size }))
                if size == MAX_CUSTOM_ICON_BYTES + 1
        ));
        let exact = vec![b' '; MAX_CUSTOM_ICON_BYTES];
        assert_eq!(
            read_capped(exact.as_slice()).expect("at the limit").len(),
            MAX_CUSTOM_ICON_BYTES
        );
    }

    #[test]
    fn an_oversized_file_reports_its_real_size() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("big.svg");
        fs::write(&path, vec![b' '; MAX_CUSTOM_ICON_BYTES * 3]).expect("write");
        assert!(matches!(
            read_bounded(&path),
            Err(IconRejection::Format(IconFormatError::TooLarge { size }))
                if size == MAX_CUSTOM_ICON_BYTES * 3
        ));
    }

    /// The scan runs on its own thread, so a blocking open fails the test
    /// instead of hanging it.
    #[cfg(unix)]
    #[test]
    fn a_named_pipe_is_rejected_without_waiting_for_a_writer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pipe = dir.path().join("zoom.svg");
        let made = std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .expect("run mkfifo");
        assert!(made.success(), "mkfifo failed: {made}");
        fs::write(dir.path().join("mute.svg"), GLYPH).expect("write");

        let (done, scanned) = std::sync::mpsc::channel();
        let icons = dir.path().to_path_buf();
        std::thread::spawn(move || done.send(scan_dir(&icons)));
        let scan = scanned
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("the scan must not wait for a writer");

        assert!(scan.get(&name("mute")).is_some(), "other icons still load");
        assert!(matches!(
            scan.rejected.as_slice(),
            [(path, IconRejection::Io(_))] if *path == pipe
        ));
    }

    /// Only a case-sensitive file system can hold both spellings at once.
    fn holds_both_extension_cases(dir: &Path) -> bool {
        fs::write(dir.join("probe.svg"), "a").expect("write");
        fs::write(dir.join("probe.SVG"), "b").expect("write");
        let distinct = fs::read(dir.join("probe.svg")).expect("read") == b"a";
        let _ = fs::remove_file(dir.join("probe.svg"));
        let _ = fs::remove_file(dir.join("probe.SVG"));
        distinct
    }

    #[test]
    fn extension_case_variants_of_one_name_are_reported_not_shadowed() {
        let dir = tempfile::tempdir().expect("tempdir");
        if !holds_both_extension_cases(dir.path()) {
            return;
        }
        fs::write(dir.path().join("zoom.SVG"), OTHER).expect("write");
        fs::write(dir.path().join("zoom.svg"), GLYPH).expect("write");

        let scan = scan_dir(dir.path());
        assert_eq!(
            scan.get(&name("zoom")).map(CustomIconSvg::bytes),
            Some(GLYPH.as_bytes()),
            "the canonical .svg spelling provides the icon"
        );
        assert!(matches!(
            scan.rejected.as_slice(),
            [(path, IconRejection::DuplicateName(clash))]
                if path.ends_with("zoom.SVG") && *clash == name("zoom")
        ));
    }

    #[test]
    fn importing_clashes_with_any_extension_case() {
        let source_dir = tempfile::tempdir().expect("tempdir");
        let icons = tempfile::tempdir().expect("tempdir");
        fs::write(icons.path().join("zoom.SVG"), OTHER).expect("write");
        let source = source_dir.path().join("zoom.svg");
        fs::write(&source, GLYPH).expect("write");

        assert!(matches!(
            import_into(icons.path(), &source),
            Err(ImportError::AlreadyExists(clash)) if clash == name("zoom")
        ));
        assert_eq!(
            fs::read_to_string(icons.path().join("zoom.SVG")).expect("kept"),
            OTHER
        );
        // Same bytes under the other spelling is already imported.
        fs::write(&source, OTHER).expect("write");
        assert_eq!(
            import_into(icons.path(), &source).expect("idempotent"),
            name("zoom")
        );
    }

    #[test]
    fn importing_never_replaces_an_icon_whose_name_differs_only_in_case() {
        let source_dir = tempfile::tempdir().expect("tempdir");
        let icons = tempfile::tempdir().expect("tempdir");
        fs::write(icons.path().join("Zoom.svg"), OTHER).expect("write");
        let source = source_dir.path().join("zoom.svg");
        fs::write(&source, GLYPH).expect("write");

        assert!(matches!(
            import_into(icons.path(), &source),
            Err(ImportError::AlreadyExists(_))
        ));
        assert_eq!(
            fs::read_to_string(icons.path().join("Zoom.svg")).expect("kept"),
            OTHER
        );
    }

    #[test]
    fn reimporting_under_another_name_case_returns_the_listed_name() {
        let source_dir = tempfile::tempdir().expect("tempdir");
        let icons = tempfile::tempdir().expect("tempdir");
        fs::write(icons.path().join("Zoom.svg"), GLYPH).expect("write");
        let source = source_dir.path().join("zoom.svg");
        fs::write(&source, GLYPH).expect("write");

        let imported = import_into(icons.path(), &source).expect("already imported");
        assert_eq!(imported, name("Zoom"));
        let scan = scan_dir(icons.path());
        assert!(scan.get(&imported).is_some(), "the returned name resolves");
        assert_eq!(scan.icons.len(), 1, "no second copy was written");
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
