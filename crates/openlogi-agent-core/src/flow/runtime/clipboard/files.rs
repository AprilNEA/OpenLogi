//! Copied files on disk: those copied here, and those that came from a peer.

use std::ffi::OsStr;
use std::fs;
use std::io::{self, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use openlogi_flow::clipboard::files::{
    AnnouncedFiles, Entry, FileList, FileRequest, FilesOffer, InvalidFileList, MAX_ENTRIES,
    RelativePath, fetch_file, fetch_list, refuse, serve_file,
};
use openlogi_flow::clipboard::{ContentDigest, FetchError};
use openlogi_flow::sas::PublicKey;
use openlogi_flow::transport::{FlowConnection, IncomingRpc, TransportError};
use tempfile::TempDir;
use thiserror::Error;
use tokio::fs::File;
use tokio::io::AsyncSeekExt as _;
use tracing::debug;
use walkdir::WalkDir;

use super::{ACCESS_TIMEOUT, blocking};

/// The files and folders copied here.
pub(super) struct FoundFiles {
    list: FileList,
    /// Where each entry of `list` is.
    paths: Vec<PathBuf>,
}

/// Why copied files cannot go to a peer. Names no file: names are private.
#[derive(Debug, Error)]
pub(super) enum FindError {
    #[error(transparent)]
    List(#[from] InvalidFileList),
    #[error("a copied file could not be read: {0}")]
    Read(io::ErrorKind),
}

impl From<walkdir::Error> for FindError {
    fn from(error: walkdir::Error) -> Self {
        Self::Read(
            error
                .io_error()
                .map_or(io::ErrorKind::Other, io::Error::kind),
        )
    }
}

impl FoundFiles {
    /// Lists `copied` and all that is in the folders among it. Leaves out links,
    /// which lead out of what was copied.
    pub(super) fn find(copied: &[PathBuf]) -> Result<Self, FindError> {
        let mut entries = Vec::new();
        let mut paths = Vec::new();
        for root in copied {
            let folder = root.parent().ok_or(InvalidFileList::Name)?;
            for found in WalkDir::new(root)
                .follow_root_links(false)
                .sort_by_file_name()
            {
                let found = found?;
                let kind = found.file_type();
                if !kind.is_dir() && !kind.is_file() {
                    continue;
                }
                // Before the walk ends: what was copied can be a whole disk.
                if entries.len() == MAX_ENTRIES {
                    return Err(InvalidFileList::TooMany.into());
                }
                let path = relative(found.path(), folder)?;
                entries.push(if kind.is_dir() {
                    Entry::Folder(path)
                } else {
                    let metadata = found.metadata()?;
                    Entry::File {
                        path,
                        size: metadata.len(),
                        modified: metadata.modified().ok(),
                    }
                });
                paths.push(found.into_path());
            }
        }
        let list = FileList::new(entries)?;
        Ok(Self { list, paths })
    }

    pub(super) const fn list(&self) -> &FileList {
        &self.list
    }
}

fn relative(path: &Path, folder: &Path) -> Result<RelativePath, InvalidFileList> {
    let names = path
        .strip_prefix(folder)
        .ok()
        .and_then(|path| path.iter().map(OsStr::to_str).collect::<Option<Vec<_>>>())
        .ok_or(InvalidFileList::Name)?;
    names.join("/").try_into()
}

/// Answers a `FileFetch` from `offered`. Returns the generation and the index of
/// the file that was sent, or `None` when it was refused.
pub(super) async fn serve(
    rpc: IncomingRpc,
    offered: Option<(&FilesOffer, &FoundFiles)>,
) -> Result<Option<(u64, usize)>, TransportError> {
    let request = FileRequest::read(&rpc, offered.map(|(offer, _)| offer))?;
    let path = request.zip(offered).and_then(|(request, (_, files))| {
        let path = files.paths.get(request.index)?;
        Some((request, path))
    });
    let Some((request, path)) = path else {
        refuse(rpc).await?;
        return Ok(None);
    };
    let opened = on_disk(async {
        let mut file = File::open(path).await?;
        file.seek(SeekFrom::Start(request.offset)).await?;
        Ok(file)
    });
    let mut file = match opened.await {
        Ok(file) => file,
        Err(error) => {
            debug!(%error, "a file offered to the Flow peer cannot be read anymore");
            refuse(rpc).await?;
            return Ok(None);
        }
    };
    serve_file(rpc, request, &mut file).await?;
    Ok(Some((request.sequence, request.index)))
}

/// Fetches all files of `announced` into `folder`. Returns where the files and
/// folders are that were copied themselves, not those in a copied folder.
///
/// The peer does not offer its copy again once it has sent every file. So each
/// file gets its place here, at its full size, before the first one is fetched: a
/// full disk then fails a transfer that the peer repeats.
pub(super) async fn fetch(
    connection: &FlowConnection,
    announced: &AnnouncedFiles,
    folder: &Path,
) -> Result<(Vec<PathBuf>, ContentDigest), FetchError> {
    let (list, digest) = fetch_list(connection, announced).await?;
    let mut copied = Vec::new();
    for entry in list.entries() {
        let path = entry.path().below(folder);
        let created = match entry {
            Entry::Folder(_) => on_disk(tokio::fs::create_dir(&path)).await,
            Entry::File { size, .. } => {
                on_disk(async { File::create_new(&path).await?.set_len(*size).await }).await
            }
        };
        created.map_err(FetchError::Store)?;
        if !entry.path().is_nested() {
            copied.push(path);
        }
    }
    for (index, entry) in list.entries().iter().enumerate() {
        let Entry::File {
            path,
            size,
            modified,
        } = entry
        else {
            continue;
        };
        let opened = on_disk(File::options().write(true).open(path.below(folder))).await;
        let mut file = opened.map_err(FetchError::Store)?;
        fetch_file(connection, announced, index, *size, &mut file).await?;
        if let Some(modified) = *modified {
            let file = file.into_std().await;
            let set = on_disk(blocking(move || file.set_modified(modified)));
            if let Err(error) = set.await {
                debug!(%error, "a file from the Flow peer keeps no modification time");
            }
        }
    }
    Ok((copied, digest))
}

/// One use of the disk. A network drive can hang, which must hold up neither the
/// peer's other requests nor the next transfer.
async fn on_disk<T>(step: impl Future<Output = io::Result<T>>) -> io::Result<T> {
    tokio::time::timeout(ACCESS_TIMEOUT, step)
        .await
        .unwrap_or_else(|_| Err(io::ErrorKind::TimedOut.into()))
}

/// How many transfers stay on disk: the one on the clipboard, and the one before
/// it, which a program can still be pasting.
const KEPT: usize = 2;

/// Where files from peers are. Each transfer has a folder of its own, named after
/// the peer. Its methods block.
#[derive(Clone)]
pub(super) struct Received {
    root: Arc<Path>,
    /// The newest transfers that were put on the clipboard, oldest first.
    kept: Arc<Mutex<Vec<PathBuf>>>,
}

impl Received {
    pub(super) fn new(root: &Path) -> Self {
        Self {
            root: root.into(),
            kept: Arc::default(),
        }
    }

    /// An empty folder for one transfer from `peer`.
    pub(super) fn folder(&self, peer: PublicKey) -> io::Result<TempDir> {
        fs::create_dir_all(&self.root)?;
        TempDir::with_prefix_in(folder_prefix(peer), &self.root)
    }

    /// Whether `files` are what `peer` sent here.
    pub(super) fn came_from(&self, peer: PublicKey, files: &FoundFiles) -> bool {
        let prefix = folder_prefix(peer);
        files.paths.iter().all(|path| {
            path.strip_prefix(&self.root)
                .ok()
                .and_then(|path| path.iter().next()?.to_str())
                .is_some_and(|folder| folder.starts_with(&prefix))
        })
    }

    /// `folder` is on the clipboard now. Deletes the transfers before the one it
    /// replaced, also those of an earlier run.
    pub(super) fn keep(&self, folder: PathBuf) -> io::Result<()> {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        kept.push(folder);
        let older = kept.len().saturating_sub(KEPT);
        kept.drain(..older);
        for found in fs::read_dir(&self.root)? {
            let path = found?.path();
            if !kept.contains(&path)
                && let Err(error) = fs::remove_dir_all(path)
            {
                // A program still has a file open. The next transfer tries again.
                debug!(%error, "an older Flow transfer could not be deleted");
            }
        }
        Ok(())
    }
}

fn folder_prefix(peer: PublicKey) -> String {
    let [a, b, c, d, ..] = *peer.as_bytes();
    format!("{:08x}-", u32::from_be_bytes([a, b, c, d]))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(found: &FoundFiles) -> Vec<String> {
        let under = |path: &PathBuf| path.file_name().unwrap().to_string_lossy().into_owned();
        found.paths.iter().map(under).collect()
    }

    #[test]
    fn a_folder_is_listed_before_what_is_in_it() {
        let here = tempfile::tempdir().unwrap();
        let folder = here.path().join("folder");
        fs::create_dir_all(folder.join("b/deep")).unwrap();
        fs::write(folder.join("a"), "1").unwrap();
        fs::write(folder.join("b/deep/c"), "22").unwrap();
        let single = here.path().join("single");
        fs::write(&single, "333").unwrap();

        let found = FoundFiles::find(&[single, folder]).unwrap();
        assert_eq!(names(&found), ["single", "folder", "a", "b", "deep", "c"]);
        assert_eq!(found.list().size_bytes(), 6);
        let nested = found
            .list()
            .entries()
            .iter()
            .map(|entry| entry.path().is_nested());
        assert_eq!(
            nested.collect::<Vec<_>>(),
            [false, false, true, true, true, true]
        );
    }

    /// Without this, a link in a copied folder could bring any file along.
    #[cfg(unix)]
    #[test]
    fn links_are_left_out() {
        let here = tempfile::tempdir().unwrap();
        let folder = here.path().join("folder");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("inside"), "1").unwrap();
        fs::write(here.path().join("outside"), "1").unwrap();
        std::os::unix::fs::symlink(here.path().join("outside"), folder.join("link")).unwrap();
        std::os::unix::fs::symlink(here.path(), folder.join("up")).unwrap();
        let link = here.path().join("link to folder");
        std::os::unix::fs::symlink(&folder, &link).unwrap();

        let found = FoundFiles::find(&[folder, link.clone()]).unwrap();
        assert_eq!(names(&found), ["folder", "inside"]);
        assert!(FoundFiles::find(&[link]).is_err(), "nothing is left");
    }

    #[test]
    fn a_copy_that_cannot_go_as_a_whole_does_not_go() {
        let here = tempfile::tempdir().unwrap();
        let [one, two] = ["one", "two"].map(|folder| here.path().join(folder));
        for folder in [&one, &two] {
            fs::create_dir(folder).unwrap();
            fs::write(folder.join("same"), "1").unwrap();
        }
        let refused = |copied: &[PathBuf]| FoundFiles::find(copied).err().unwrap();
        assert!(matches!(
            refused(&[one.join("same"), two.join("same")]),
            FindError::List(InvalidFileList::Duplicate)
        ));
        assert!(matches!(
            refused(&[one.join("same"), one.join("gone")]),
            FindError::Read(io::ErrorKind::NotFound)
        ));
        for index in 0..MAX_ENTRIES {
            fs::write(two.join(index.to_string()), "").unwrap();
        }
        assert!(matches!(
            refused(&[two]),
            FindError::List(InvalidFileList::TooMany)
        ));
    }
}
