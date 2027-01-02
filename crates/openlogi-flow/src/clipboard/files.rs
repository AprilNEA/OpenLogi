//! Copied files over the capability-gated clipboard family.
//!
//! The holder announces a [`FileList`] under [`FILES_MIME`]
//! ([`FilesOffer::announce`]). A peer fetches the list ([`fetch_list`]) and then
//! every file by its index ([`fetch_file`]), which the holder streams from disk
//! ([`serve_file`]). The peer sends `ClipboardSettled` once it is done with them.
//! This module reads and writes no file itself.
//!
//! Names come from another computer, so a [`RelativePath`] exists only for one
//! that stays inside the receiver's folder and that every OS can create. File
//! names are private: no type here prints them.

use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use buffa::Message as _;
use sanitize_filename::{OptionsForCheck, is_sanitized_with_options};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{ContentDigest, FetchError, Served, bulk_head, receive, send};
use crate::{
    frame::{FrameKind, InboundRole},
    generated as proto,
    negotiation::Capability,
    transport::{FlowConnection, IncomingRpc, TransportError, error_envelope, message_envelope},
};

/// Media type of an encoded `FileList`.
pub const FILES_MIME: &str = "application/x-openlogi-files";
/// Media type of one file's contents.
const FILE_MIME: &str = "application/octet-stream";

/// The most bytes of files that go with one crossing, all together.
pub const MAX_FILES_BYTES: u64 = 100 * 1024 * 1024;
/// The most files and folders that go with one crossing.
pub const MAX_ENTRIES: usize = 1000;
/// The longest encoded list.
const MAX_LIST_BYTES: u64 = 1024 * 1024;

/// Whether both peers listed `CAPABILITY_CLIPBOARD_FILES`.
#[must_use]
pub fn file_sync_enabled(connection: &FlowConnection) -> bool {
    connection
        .negotiated()
        .capabilities
        .contains(&Capability::ClipboardFiles)
}

/// Where a copied file or folder goes below the receiver's folder.
#[derive(Clone, Eq, Hash, PartialEq)]
pub struct RelativePath(String);

impl RelativePath {
    /// The path below `folder`.
    #[must_use]
    pub fn below(&self, folder: &Path) -> PathBuf {
        let mut path = folder.to_owned();
        path.extend(self.0.split('/'));
        path
    }

    /// Whether it is in a folder that was copied with it.
    #[must_use]
    pub fn is_nested(&self) -> bool {
        self.0.contains('/')
    }
}

impl fmt::Debug for RelativePath {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RelativePath(..)")
    }
}

impl TryFrom<String> for RelativePath {
    type Error = InvalidFileList;

    fn try_from(path: String) -> Result<Self, Self::Error> {
        let creatable = |name: &str| {
            let options = OptionsForCheck {
                windows: true,
                truncate: true,
            };
            !name.is_empty() && is_sanitized_with_options(name, options)
        };
        if path.split('/').all(creatable) {
            Ok(Self(path))
        } else {
            Err(InvalidFileList::Name)
        }
    }
}

/// One copied file or folder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Entry {
    /// A folder. It comes before what is in it.
    Folder(RelativePath),
    /// A file.
    File {
        /// Where it goes.
        path: RelativePath,
        /// Its size in bytes.
        size: u64,
        /// When its contents last changed.
        modified: Option<SystemTime>,
    },
}

impl Entry {
    /// Where it goes.
    #[must_use]
    pub const fn path(&self) -> &RelativePath {
        match self {
            Self::Folder(path) | Self::File { path, .. } => path,
        }
    }
}

/// Why a list of copied files cannot be sent or taken.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum InvalidFileList {
    /// It names nothing.
    #[error("the list of copied files is empty")]
    Empty,
    /// It names more than [`MAX_ENTRIES`] files and folders.
    #[error("more than {MAX_ENTRIES} files and folders were copied")]
    TooMany,
    /// The files hold more than [`MAX_FILES_BYTES`].
    #[error("the copied files hold more than {MAX_FILES_BYTES} bytes")]
    TooLarge,
    /// A path leaves its folder, or some OS cannot create it.
    #[error("a copied file has a name that not every computer can create")]
    Name,
    /// Two paths are the same to an OS that ignores case, as when files of one
    /// name are copied from several folders.
    #[error("two copied files have the same name")]
    Duplicate,
    /// The payload is not a `FileList`.
    #[error("the list of copied files does not decode")]
    Malformed,
}

/// The files and folders of one copy, within the limits.
#[derive(Clone, Eq, PartialEq)]
pub struct FileList {
    entries: Vec<Entry>,
    bytes: u64,
}

impl FileList {
    /// Takes `entries` when they are within the limits.
    pub fn new(entries: Vec<Entry>) -> Result<Self, InvalidFileList> {
        if entries.is_empty() {
            return Err(InvalidFileList::Empty);
        }
        if entries.len() > MAX_ENTRIES {
            return Err(InvalidFileList::TooMany);
        }
        let bytes = entries
            .iter()
            .try_fold(0_u64, |total, entry| match entry {
                Entry::Folder(_) => Some(total),
                Entry::File { size, .. } => total.checked_add(*size),
            })
            .filter(|bytes| *bytes <= MAX_FILES_BYTES)
            .ok_or(InvalidFileList::TooLarge)?;
        let mut paths = HashSet::new();
        if !entries
            .iter()
            .all(|entry| paths.insert(entry.path().0.to_lowercase()))
        {
            return Err(InvalidFileList::Duplicate);
        }
        Ok(Self { entries, bytes })
    }

    /// In the order the peer numbers them.
    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    /// The size of all files together.
    #[must_use]
    pub const fn size_bytes(&self) -> u64 {
        self.bytes
    }

    fn encode(&self) -> Result<Vec<u8>, InvalidFileList> {
        let files = self.entries.iter().map(wire_entry).collect();
        let list = proto::FileList {
            files,
            ..Default::default()
        };
        list.try_encode_to_vec()
            .ok()
            .filter(|encoded| u64::try_from(encoded.len()).is_ok_and(|len| len <= MAX_LIST_BYTES))
            .ok_or(InvalidFileList::TooMany)
    }

    fn decode(encoded: &[u8]) -> Result<Self, InvalidFileList> {
        let list =
            proto::FileList::decode_from_slice(encoded).map_err(|_| InvalidFileList::Malformed)?;
        let entries = list
            .files
            .into_iter()
            .map(entry)
            .collect::<Result<_, _>>()?;
        Self::new(entries)
    }
}

impl fmt::Debug for FileList {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FileList")
            .field("entries", &self.entries.len())
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

/// A path that ends in `/` is a folder.
fn wire_entry(entry: &Entry) -> proto::FileEntry {
    match entry {
        Entry::Folder(path) => proto::FileEntry {
            relative_path: format!("{}/", path.0),
            ..Default::default()
        },
        Entry::File {
            path,
            size,
            modified,
        } => proto::FileEntry {
            relative_path: path.0.clone(),
            size_bytes: *size,
            modified_at_ms: modified
                .and_then(|time| time.duration_since(SystemTime::UNIX_EPOCH).ok())
                .and_then(|since| u64::try_from(since.as_millis()).ok())
                .unwrap_or(0),
            ..Default::default()
        },
    }
}

fn entry(wire: proto::FileEntry) -> Result<Entry, InvalidFileList> {
    if let Some(folder) = wire.relative_path.strip_suffix('/') {
        return RelativePath::try_from(folder.to_owned()).map(Entry::Folder);
    }
    Ok(Entry::File {
        path: wire.relative_path.try_into()?,
        size: wire.size_bytes,
        modified: (wire.modified_at_ms != 0)
            .then(|| SystemTime::UNIX_EPOCH.checked_add(Duration::from_millis(wire.modified_at_ms)))
            .flatten(),
    })
}

/// One clipboard generation's files, as this machine offers them to a peer.
#[derive(Debug)]
pub struct FilesOffer {
    sequence: u64,
    list: FileList,
    encoded: Vec<u8>,
    digest: ContentDigest,
}

impl FilesOffer {
    /// Wraps the files of clipboard generation `sequence`, which counts as it
    /// does for a [`super::TextOffer`].
    pub fn new(sequence: u64, list: FileList) -> Result<Self, InvalidFileList> {
        let encoded = list.encode()?;
        Ok(Self {
            sequence,
            digest: ContentDigest::of(&encoded),
            list,
            encoded,
        })
    }

    /// The clipboard generation these files belong to.
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// The offered files.
    #[must_use]
    pub const fn list(&self) -> &FileList {
        &self.list
    }

    /// The digest of the list: names, sizes, and times, not contents.
    #[must_use]
    pub const fn digest(&self) -> ContentDigest {
        self.digest
    }

    /// The notification that tells a peer this generation can be fetched.
    #[must_use]
    pub fn announce(&self) -> proto::ClipboardAnnounce {
        super::announce(self.sequence, FILES_MIME, self.encoded.len(), &self.digest)
    }
}

/// An announced list of files, validated for fetching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AnnouncedFiles {
    sequence: u64,
    size: u64,
    digest: Option<ContentDigest>,
}

impl AnnouncedFiles {
    /// The announced clipboard generation.
    #[must_use]
    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    /// Reads the list of files out of `announce`. `None` when it offers none, or
    /// one that is too long.
    #[must_use]
    pub fn from_announce(announce: &proto::ClipboardAnnounce) -> Option<Self> {
        let format = announce
            .formats
            .iter()
            .find(|format| format.mime == FILES_MIME)?;
        let digest = match format.sha256.as_deref() {
            Some(digest) => Some(ContentDigest::from_wire(digest)?),
            None => None,
        };
        (1..=MAX_LIST_BYTES)
            .contains(&format.size_bytes)
            .then_some(Self {
                sequence: announce.sequence,
                size: format.size_bytes,
                digest,
            })
    }
}

/// Fetches an announced list and checks it against the announce and the limits.
pub async fn fetch_list(
    connection: &FlowConnection,
    announced: &AnnouncedFiles,
) -> Result<(FileList, ContentDigest), FetchError> {
    let request = message_envelope(
        FrameKind::ClipboardFetch,
        &proto::ClipboardFetch {
            sequence: announced.sequence,
            mime: FILES_MIME.to_owned(),
            ..Default::default()
        },
    )?;
    let head = bulk_head(announced.sequence, FILES_MIME, announced.size);
    let mut encoded = Vec::new();
    let digest = receive(connection, request, &head, &mut encoded).await?;
    if announced.digest.is_some_and(|expected| expected != digest) {
        return Err(FetchError::Invalid("file list digest mismatch"));
    }
    Ok((FileList::decode(&encoded)?, digest))
}

/// Fetches the contents of entry `index`, a file of `size` bytes, into `sink`.
pub async fn fetch_file(
    connection: &FlowConnection,
    announced: &AnnouncedFiles,
    index: usize,
    size: u64,
    sink: &mut (impl AsyncWrite + Unpin),
) -> Result<(), FetchError> {
    let file_index =
        u32::try_from(index).map_err(|_| FetchError::Invalid("file index out of range"))?;
    let request = message_envelope(
        FrameKind::FileFetch,
        &proto::FileFetch {
            sequence: announced.sequence,
            file_index,
            ..Default::default()
        },
    )?;
    let head = bulk_head(announced.sequence, FILE_MIME, size);
    receive(connection, request, &head, sink).await.map(drop)
}

/// Answers a `ClipboardFetch` for the list from `offer`.
pub async fn serve_list(
    rpc: IncomingRpc,
    offer: Option<&FilesOffer>,
) -> Result<Served, TransportError> {
    let fetch = decode_request::<proto::ClipboardFetch>(&rpc, FrameKind::ClipboardFetch)?;
    let rest = offer
        .filter(|offer| offer.sequence == fetch.sequence && fetch.mime == FILES_MIME)
        .zip(usize::try_from(fetch.offset).ok())
        .and_then(|(offer, start)| Some((offer, offer.encoded.get(start..)?)));
    let Some((offer, mut rest)) = rest else {
        return refuse(rpc).await;
    };
    let total = super::wire_size(offer.encoded.len());
    send(
        rpc,
        &bulk_head(offer.sequence, FILES_MIME, total),
        &mut rest,
    )
    .await?;
    Ok(Served::Sent {
        sequence: offer.sequence,
    })
}

/// A peer's request for the contents of one offered file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FileRequest {
    /// The clipboard generation the peer fetches from.
    pub sequence: u64,
    /// The index of a file in [`FileList::entries`].
    pub index: usize,
    /// Where in the file to start.
    pub offset: u64,
    size: u64,
}

impl FileRequest {
    /// Reads the request in `rpc`. `None` when `offer` has no such file, or none
    /// that long.
    pub fn read(
        rpc: &IncomingRpc,
        offer: Option<&FilesOffer>,
    ) -> Result<Option<Self>, TransportError> {
        let fetch = decode_request::<proto::FileFetch>(rpc, FrameKind::FileFetch)?;
        let index = usize::try_from(fetch.file_index).ok();
        let file = offer
            .filter(|offer| offer.sequence == fetch.sequence)
            .zip(index)
            .and_then(|(offer, index)| Some((index, offer.list.entries.get(index)?)));
        Ok(match file {
            Some((index, Entry::File { size, .. })) if fetch.offset <= *size => Some(Self {
                sequence: fetch.sequence,
                index,
                offset: fetch.offset,
                size: *size,
            }),
            _ => None,
        })
    }
}

/// Streams `source`, which must be at the request's offset, as the answer to it.
/// One that ends early fails the peer's fetch.
pub async fn serve_file(
    rpc: IncomingRpc,
    request: FileRequest,
    source: &mut (impl AsyncRead + Unpin),
) -> Result<(), TransportError> {
    send(
        rpc,
        &bulk_head(request.sequence, FILE_MIME, request.size),
        source,
    )
    .await
}

/// Answers a fetch of something that is not offered, or no longer.
pub async fn refuse(rpc: IncomingRpc) -> Result<Served, TransportError> {
    rpc.respond(error_envelope(
        proto::ErrorCode::Invalid,
        "clipboard generation or representation is not offered",
    )?)
    .await?;
    Ok(Served::Refused)
}

fn decode_request<M: buffa::Message>(
    rpc: &IncomingRpc,
    expected: FrameKind,
) -> Result<M, TransportError> {
    let kind = rpc.request().kind;
    if kind != expected {
        return Err(TransportError::InvalidRequestKind(kind));
    }
    rpc.request()
        .decode(InboundRole::Request)
        .map_err(|_| TransportError::InvalidPayload(kind))
}

#[cfg(test)]
mod tests;
