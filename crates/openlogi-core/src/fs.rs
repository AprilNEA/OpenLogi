//! Atomic replacement for files owned by the current user.

use std::fs::{self, File};
use std::io::{self, Write as _};
use std::path::Path;

/// Replace a file atomically after syncing its complete contents.
///
/// The parent directory must exist. `mode` overrides Unix permission bits when
/// supplied; otherwise an existing file keeps its mode. An existing file also
/// keeps its owner when the process may assign one, so a save under `sudo`
/// leaves the user's file theirs. Other platforms ignore `mode`. A symlink at
/// `path` is replaced, not followed. The staging file is removed on error.
pub fn write_atomic(path: &Path, bytes: &[u8], mode: Option<u32>) -> io::Result<()> {
    let directory = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    #[cfg(unix)]
    let directory_handle = File::open(directory)?;

    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if let Some(mode) = mode {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(mode);
    }
    let mut staged =
        tempfile::Builder::new().make_in(directory, |staging| options.open(staging))?;
    #[cfg(unix)]
    keep_attributes(staged.as_file(), path, mode)?;
    #[cfg(not(unix))]
    let _ = mode;

    staged.write_all(bytes)?;
    staged.as_file().sync_all()?;
    // `NamedTempFile::persist` fails on Windows while another process has `path`
    // open. `fs::rename` retries with POSIX semantics, which replace it.
    fs::rename(staged.path(), path)?;
    staged.disable_cleanup(true);
    #[cfg(unix)]
    directory_handle.sync_all()?;
    Ok(())
}

#[cfg(unix)]
fn keep_attributes(staged: &File, path: &Path, mode: Option<u32>) -> io::Result<()> {
    use std::os::unix::fs::{MetadataExt as _, fchown};

    let existing = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() => metadata,
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    match fchown(staged, Some(existing.uid()), Some(existing.gid())) {
        // Only root may give a file away; anyone else owns the replacement.
        Err(error) if error.kind() != io::ErrorKind::PermissionDenied => return Err(error),
        _ => {}
    }
    if mode.is_none() {
        staged.set_permissions(existing.permissions())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_keeps_complete_contents_and_leaves_no_staging_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        write_atomic(&path, b"first", None).unwrap();
        write_atomic(&path, b"replacement", None).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_replacement_leaves_the_target_and_no_staging_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        std::fs::create_dir(&path).unwrap();
        std::fs::write(path.join("kept"), b"kept").unwrap();
        write_atomic(&path, b"replacement", None).expect_err("a directory is not replaced");
        assert_eq!(std::fs::read(path.join("kept")).unwrap(), b"kept");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_file_another_handle_reads_is_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record");
        write_atomic(&path, b"first", None).unwrap();
        let reader = File::open(&path).unwrap();
        write_atomic(&path, b"replacement", None).unwrap();
        drop(reader);
        assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
    }

    #[test]
    #[cfg(unix)]
    fn an_explicit_mode_replaces_existing_permissions() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config");
        std::fs::write(&path, b"old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        write_atomic(&path, b"private", Some(0o600)).unwrap();
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    #[cfg(unix)]
    fn without_a_mode_permissions_are_the_existing_files_or_the_default() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let plain = dir.path().join("plain");
        std::fs::write(&plain, b"").unwrap();
        let path = dir.path().join("record");
        write_atomic(&path, b"new", None).unwrap();
        assert_eq!(mode(&path), mode(&plain), "a new file follows the umask");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        write_atomic(&path, b"replacement", None).unwrap();
        assert_eq!(mode(&path), 0o640);
    }
}
