//! What was copied here, and the offer of it to a peer.

use openlogi_clipboard::{ClipboardError, ClipboardFiles, ClipboardText};
use openlogi_flow::clipboard::files::{FilesOffer, serve_list};
use openlogi_flow::clipboard::{ContentDigest, MAX_TEXT_BYTES, Served, TextOffer, serve_fetch};
use openlogi_flow::generated as proto;
use openlogi_flow::transport::{IncomingRpc, TransportError};
use thiserror::Error;

use super::Clipboard;
use super::files::{FindError, FoundFiles};

/// Contents that can go to a peer.
pub(super) enum Contents {
    Text(String),
    Files(FoundFiles),
}

/// Why the contents of the clipboard do not go to a peer.
#[derive(Debug, Error)]
pub(super) enum NotOffered {
    #[error("the clipboard holds neither text nor files")]
    Nothing,
    #[error("their program keeps them private")]
    Private,
    #[error("the text is over the size limit")]
    TextTooLarge,
    #[error(transparent)]
    Files(#[from] FindError),
    #[error(transparent)]
    Clipboard(#[from] ClipboardError),
}

impl Contents {
    /// Reads `clipboard`. Files go before text that a program placed beside them,
    /// to a peer that takes files.
    pub(super) fn read(clipboard: &dyn Clipboard, files: bool) -> Result<Self, NotOffered> {
        if files {
            match clipboard.read_files()? {
                ClipboardFiles::Files(paths) => return Ok(Self::Files(FoundFiles::find(&paths)?)),
                ClipboardFiles::Private => return Err(NotOffered::Private),
                ClipboardFiles::Absent => {}
            }
        }
        match clipboard.read_text(MAX_TEXT_BYTES)? {
            ClipboardText::Text(text) => Ok(Self::Text(text)),
            ClipboardText::Private => Err(NotOffered::Private),
            ClipboardText::TooLarge => Err(NotOffered::TextTooLarge),
            ClipboardText::Absent => Err(NotOffered::Nothing),
        }
    }
}

/// [`Contents`] as one clipboard generation.
pub(super) enum Offer {
    Text(TextOffer),
    Files(FilesOffer, FoundFiles),
}

impl Offer {
    /// `None` when it does not fit the protocol's limits.
    pub(super) fn new(sequence: u64, contents: Contents) -> Option<Self> {
        match contents {
            Contents::Text(text) => TextOffer::new(sequence, text).ok().map(Self::Text),
            Contents::Files(files) => FilesOffer::new(sequence, files.list().clone())
                .ok()
                .map(|offer| Self::Files(offer, files)),
        }
    }

    pub(super) const fn sequence(&self) -> u64 {
        match self {
            Self::Text(offer) => offer.sequence(),
            Self::Files(offer, _) => offer.sequence(),
        }
    }

    pub(super) const fn digest(&self) -> ContentDigest {
        match self {
            Self::Text(offer) => offer.digest(),
            Self::Files(offer, _) => offer.digest(),
        }
    }

    pub(super) fn announce(&self) -> proto::ClipboardAnnounce {
        match self {
            Self::Text(offer) => offer.announce(),
            Self::Files(offer, _) => offer.announce(),
        }
    }

    /// Answers a `ClipboardFetch` with the text or the list of files.
    pub(super) async fn serve(
        offer: Option<&Self>,
        rpc: IncomingRpc,
    ) -> Result<Served, TransportError> {
        match offer {
            Some(Self::Files(offer, _)) => serve_list(rpc, Some(offer)).await,
            Some(Self::Text(offer)) => serve_fetch(rpc, Some(offer)).await,
            None => serve_fetch(rpc, None).await,
        }
    }
}
