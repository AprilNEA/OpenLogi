//! Clipboard sync: the text and the files copied here go with the pointer to the
//! peer it crosses to.
//!
//! Once a peer accepts a crossing, this machine announces its clipboard
//! (FLOW-PROTOCOL.md §Clipboard & files). The peer fetches it at once and puts
//! it on its own clipboard, so text is there before the keyboard that pastes it.
//! Sync needs `CAPABILITY_CLIPBOARD_TEXT` on both ends, and files
//! `CAPABILITY_CLIPBOARD_FILES` too. A machine lists them only with `[flow]
//! clipboard` on and a clipboard backend for its OS. Contents over the protocol's
//! limits and contents their program keeps private stay here. No text and no file
//! name is ever logged.
//!
//! [`Ledger`] decides what to send and what to keep. One worker runs every
//! clipboard read, fetch and write, so contents from an earlier crossing cannot
//! land after those from a later one. Only the newest announce and the newest
//! offer wait for it. Answering a peer's fetch never waits behind it. Whatever is
//! copied here after a peer's announce arrived wins over the announced contents.
//!
//! Files can take minutes, so a newer announce or a copy made here ends their
//! fetch. They can also fail after the last byte was sent, on a full disk or a
//! clipboard that cannot be written. The peer therefore counts text as shared once
//! it was fetched, but files only once this machine reports them as settled.

use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use backon::{ConstantBuilder, Retryable as _};
use openlogi_clipboard::{ClipboardError, ClipboardFiles, ClipboardText};
use openlogi_core::paths;
use openlogi_flow::clipboard::files::{AnnouncedFiles, file_sync_enabled};
use openlogi_flow::clipboard::{
    Announced, AnnouncedText, ContentDigest, Served, fetch_text, text_sync_enabled,
};
use openlogi_flow::frame::{Envelope, FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::transport::{FlowConnection, IncomingRpc, TransportError, message_envelope};
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use super::link::NOTIFY_TIMEOUT;

mod files;
mod ledger;
mod offer;
#[cfg(test)]
pub(super) mod test_support;
#[cfg(test)]
mod tests;

use files::Received;
use ledger::{Ledger, Ticket};
use offer::{Contents, NotOffered, Offer};

/// Longest transfer of one text or one list of files, in either direction.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest use of the OS clipboard, and of the disk to list what was copied, to
/// open or create one file, or to delete a transfer. A program that renders its text on demand can hang,
/// and so can a network drive. Neither must hold up every later crossing.
const ACCESS_TIMEOUT: Duration = Duration::from_secs(3);
/// Between two tries to write to a clipboard that another program uses.
const BUSY_PAUSE: Duration = Duration::from_millis(500);
/// Between two looks whether something was copied here while files arrive.
const COPY_CHECK_PAUSE: Duration = Duration::from_millis(500);
/// Where files from peers go, in the data directory.
const RECEIVED_FOLDER: &str = "flow-files";

pub(in crate::flow) trait Clipboard: Send + Sync {
    fn read_text(&self, max_bytes: usize) -> Result<ClipboardText, ClipboardError>;
    fn read_files(&self) -> Result<ClipboardFiles, ClipboardError>;
    /// Put `text` in place of the contents and sample the change count under
    /// the same clipboard lock, or return `None` when they changed since
    /// `unchanged_since` or `still_wanted` says no. Contents that are this text
    /// already stay. Changes after unlock are outside this write's receipt.
    fn replace_text(
        &self,
        text: &str,
        unchanged_since: u32,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<Option<u32>, ClipboardError>;
    /// [`Self::replace_text`] for the files and folders at `paths`.
    fn replace_files(
        &self,
        paths: &[PathBuf],
        unchanged_since: u32,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<Option<u32>, ClipboardError>;
    /// A number that differs whenever the contents changed in between. Does not
    /// block.
    fn change_count(&self) -> u32;
}

struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn read_text(&self, max_bytes: usize) -> Result<ClipboardText, ClipboardError> {
        openlogi_clipboard::read_text(max_bytes)
    }

    fn read_files(&self) -> Result<ClipboardFiles, ClipboardError> {
        openlogi_clipboard::read_files()
    }

    fn replace_text(
        &self,
        text: &str,
        unchanged_since: u32,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<Option<u32>, ClipboardError> {
        openlogi_clipboard::replace_text(text, unchanged_since, still_wanted)
    }

    fn replace_files(
        &self,
        paths: &[PathBuf],
        unchanged_since: u32,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<Option<u32>, ClipboardError> {
        openlogi_clipboard::replace_files(paths, unchanged_since, still_wanted)
    }

    fn change_count(&self) -> u32 {
        openlogi_clipboard::change_count()
    }
}

/// Clipboard sync of one Flow generation. Clones share it; the default is off.
#[derive(Clone, Default)]
pub(in crate::flow) struct ClipboardSync {
    running: Option<Arc<Shared>>,
}

enum Wanted {
    Text(AnnouncedText),
    Files(AnnouncedFiles),
}

struct Fetch {
    connection: Arc<FlowConnection>,
    wanted: Wanted,
    ticket: Ticket,
}

enum Job {
    Report(Arc<FlowConnection>),
    Fetch(Fetch),
    Offer(Arc<FlowConnection>),
}

/// The worker's next jobs. A newer fetch or offer replaces the waiting one: only
/// what was announced last is written here, and only what was offered last can be
/// fetched.
#[derive(Default)]
struct Waiting {
    /// New connections, which need the report that an earlier one may have lost.
    started: Vec<Arc<FlowConnection>>,
    fetch: Option<Fetch>,
    offer: Option<Arc<FlowConnection>>,
}

impl Waiting {
    /// A fetch goes before an offer. What it brings is newer than what is here,
    /// which the offer would otherwise send back over it.
    fn next(&mut self) -> Option<Job> {
        let report = self.started.pop().map(Job::Report);
        report
            .or_else(|| self.fetch.take().map(Job::Fetch))
            .or_else(|| self.offer.take().map(Job::Offer))
    }
}

/// What became of contents that a peer announced.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
    /// They are on this clipboard.
    Placed,
    /// What was copied here since stays instead.
    CopiedHere,
    /// Something newer was announced, or something failed.
    Dropped,
}

impl ClipboardSync {
    /// Off without a backend for this OS or a home for the files it receives.
    pub(super) fn system() -> Self {
        if !openlogi_clipboard::available() {
            return Self::default();
        }
        match paths::data_dir() {
            Ok(folder) => Self::new(Arc::new(SystemClipboard), &folder.join(RECEIVED_FOLDER)),
            Err(error) => {
                warn!(%error, "Flow clipboard sync is off");
                Self::default()
            }
        }
    }

    pub(super) fn new(clipboard: Arc<dyn Clipboard>, received: &Path) -> Self {
        let running = Some(Arc::new(Shared {
            clipboard,
            received: Received::new(received),
            ledger: Mutex::default(),
            waiting: Mutex::default(),
            added: Notify::new(),
        }));
        Self { running }
    }

    /// Offers and announces wait until then. The worker never ends on its own,
    /// so the caller must abort it.
    pub(super) fn spawn_worker(&self) -> Option<JoinHandle<()>> {
        let shared = self.running.clone()?;
        Some(tokio::spawn(work(shared)))
    }

    pub(super) const fn capabilities(&self) -> &'static [proto::Capability] {
        if self.running.is_some() {
            &[
                proto::Capability::ClipboardText,
                proto::Capability::ClipboardFiles,
            ]
        } else {
            &[]
        }
    }

    /// Only queues the offer, so the crossing never waits for the clipboard.
    pub(super) fn offer(&self, connection: &Arc<FlowConnection>) {
        let Some(running) = &self.running else {
            return;
        };
        if !text_sync_enabled(connection) {
            return;
        }
        running.waiting().offer = Some(Arc::clone(connection));
        running.added.notify_one();
    }

    /// Call it before handling anything the connection carries.
    pub(super) fn connection_started(&self, connection: &Arc<FlowConnection>) {
        if let Some(running) = &self.running {
            running.ledger().connection_started(connection.peer_key());
            running.waiting().started.push(Arc::clone(connection));
            running.added.notify_one();
        }
    }

    /// Take the peer's `ClipboardSettled`.
    pub(super) fn settled(&self, peer: PublicKey, envelope: &Envelope) {
        let Some(running) = &self.running else {
            return;
        };
        let Ok(settled) = envelope.decode::<proto::ClipboardSettled>(InboundRole::Notification)
        else {
            debug!("malformed Flow clipboard report");
            return;
        };
        running.ledger().settled_by(peer, settled.sequence);
    }

    /// Take the peer's `ClipboardAnnounce`. The newest one supersedes every
    /// fetch still pending, whatever it announces.
    /// Never waits: the connection reads only so many messages at once, and a
    /// handoff request must not queue behind the clipboard.
    pub(super) fn announced(&self, connection: Arc<FlowConnection>, envelope: &Envelope) {
        let Some(running) = &self.running else {
            return;
        };
        let Ok(announce) = envelope.decode::<proto::ClipboardAnnounce>(InboundRole::Notification)
        else {
            debug!("malformed Flow clipboard announce");
            return;
        };
        let change = running.clipboard.change_count();
        // Held until the fetch waits. Announces are read in parallel, and the
        // older of two must not replace the newer one there.
        let mut ledger = running.ledger();
        let ticket = ledger.announced(connection.peer_key(), announce.sequence, change);
        let Some(ticket) = ticket else {
            debug!(
                sequence = announce.sequence,
                "stale Flow clipboard announce ignored"
            );
            return;
        };
        let files = file_sync_enabled(&connection)
            .then(|| AnnouncedFiles::from_announce(&announce))
            .flatten();
        let wanted = match (files, Announced::from_announce(&announce)) {
            (Some(files), _) => Some(Wanted::Files(files)),
            (None, Announced::Text(text)) => Some(Wanted::Text(text)),
            (None, Announced::TooLarge) => {
                debug!("Flow clipboard text over the size limit skipped");
                None
            }
            (None, Announced::NoText) => None,
        };
        running.waiting().fetch = wanted.map(|wanted| Fetch {
            connection,
            wanted,
            ticket,
        });
        drop(ledger);
        running.added.notify_one();
    }

    /// Answer a `ClipboardFetch` or a `FileFetch`.
    pub(super) async fn serve(&self, peer: PublicKey, rpc: IncomingRpc) {
        // The transport refuses a fetch while sync is off.
        let Some(running) = &self.running else {
            return;
        };
        let offer = running.ledger().offered_to(peer);
        let offer = offer.as_deref();
        let served = if rpc.request().kind == FrameKind::FileFetch {
            let offered = match offer {
                Some(Offer::Files(offer, files)) => Some((offer, files)),
                _ => None,
            };
            // As long as it takes: each step of it has its own limit.
            files::serve(rpc, offered).await
        } else {
            crate::flow::within(TRANSFER_TIMEOUT, Offer::serve(offer, rpc)).await
        };
        match served {
            Ok(Served::Sent { sequence }) => {
                // The peer reports files itself.
                if matches!(offer, Some(Offer::Text(_))) {
                    running.ledger().settled_by(peer, sequence);
                }
                debug!(sequence, "Flow clipboard contents sent");
            }
            Ok(Served::Refused) => {
                debug!("refused a fetch of Flow clipboard contents not offered");
            }
            Err(error) => debug!(%error, "Flow clipboard contents not sent"),
        }
    }
}

async fn work(shared: Arc<Shared>) {
    loop {
        let next = shared.waiting().next();
        match next {
            Some(Job::Report(connection)) => shared.report(&connection).await,
            Some(Job::Fetch(fetch)) => shared.fetch(fetch).await,
            Some(Job::Offer(connection)) => shared.offer(&connection).await,
            None => shared.added.notified().await,
        }
    }
}

struct Shared {
    clipboard: Arc<dyn Clipboard>,
    received: Received,
    ledger: Mutex<Ledger>,
    waiting: Mutex<Waiting>,
    added: Notify,
}

impl Shared {
    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn waiting(&self) -> MutexGuard<'_, Waiting> {
        self.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn offer(&self, connection: &FlowConnection) {
        let peer = connection.peer_key();
        let (contents, change) = match self.read(file_sync_enabled(connection)).await {
            Ok(read) => read,
            Err(NotOffered::Clipboard(error)) => {
                warn!(%error, "Flow could not read the clipboard");
                return;
            }
            Err(NotOffered::Files(reason)) => {
                info!(%reason, "copied files not offered to the Flow peer");
                return;
            }
            Err(reason) => {
                debug!(%reason, "clipboard contents not offered to the Flow peer");
                return;
            }
        };
        // The ledger forgets this with the process, and Windows can advance the
        // change count of files that came through Flow.
        if let Contents::Files(files) = &contents
            && self.received.came_from(peer, files)
        {
            debug!("the copied files came from the Flow peer");
            return;
        }
        let Some(offer) = self.ledger().offer(peer, contents, change) else {
            debug!("the Flow peer already had these clipboard contents");
            return;
        };
        match notify(
            connection,
            message_envelope(FrameKind::ClipboardAnnounce, &offer.announce()),
        )
        .await
        {
            Ok(()) => debug!(
                sequence = offer.sequence(),
                "Flow clipboard contents offered"
            ),
            Err(error) => debug!(%error, "Flow clipboard announce not delivered"),
        }
    }

    /// Tell the peer which of its files this machine is done with, if any. One
    /// that gets lost goes out again on the next connection.
    async fn report(&self, connection: &FlowConnection) {
        let instance = &connection.peer_hello().endpoint_instance;
        let sequence = self.ledger().to_report(connection.peer_key(), instance);
        let Some(sequence) = sequence else {
            return;
        };
        let settled = proto::ClipboardSettled {
            sequence,
            ..Default::default()
        };
        let envelope = message_envelope(FrameKind::ClipboardSettled, &settled);
        match notify(connection, envelope).await {
            Ok(()) => debug!(sequence, "files from the Flow peer reported as settled"),
            Err(error) => debug!(%error, "Flow clipboard report not delivered"),
        }
    }

    async fn fetch(&self, fetch: Fetch) {
        let Fetch {
            connection,
            wanted,
            ticket,
        } = fetch;
        match wanted {
            Wanted::Text(text) => self.fetch_text(&connection, &text, ticket).await,
            Wanted::Files(files) => {
                let outcome = self.fetch_files(&connection, &files, ticket).await;
                if outcome != Outcome::Dropped {
                    let instance = &connection.peer_hello().endpoint_instance;
                    self.ledger()
                        .settle(connection.peer_key(), instance, files.sequence());
                    self.report(&connection).await;
                }
            }
        }
    }

    /// Text that is here already is fetched too: that is how the peer learns that
    /// both have it.
    async fn fetch_text(
        &self,
        connection: &FlowConnection,
        announced: &AnnouncedText,
        ticket: Ticket,
    ) {
        if self.ledger().unchanged_since(ticket).is_none() {
            return;
        }
        let fetched =
            tokio::time::timeout(TRANSFER_TIMEOUT, fetch_text(connection, announced)).await;
        let text = match fetched {
            Ok(Ok(text)) => text,
            Ok(Err(error)) => {
                debug!(%error, "Flow clipboard text not fetched");
                return;
            }
            Err(_) => {
                debug!("fetching Flow clipboard text timed out");
                return;
            }
        };
        let digest = ContentDigest::of(&text);
        let text: Arc<str> = text.into();
        self.replace(
            connection.peer_key(),
            digest,
            ticket,
            move |clipboard, before, still_wanted| {
                clipboard.replace_text(&text, before, still_wanted)
            },
        )
        .await;
    }

    async fn fetch_files(
        &self,
        connection: &FlowConnection,
        announced: &AnnouncedFiles,
        ticket: Ticket,
    ) -> Outcome {
        let peer = connection.peer_key();
        let received = self.received.clone();
        let folder = match blocking(move || received.folder(peer)).await {
            Ok(folder) => folder,
            Err(error) => {
                warn!(%error, "Flow has no place for copied files");
                return Outcome::Dropped;
            }
        };
        let fetched = self
            .while_wanted(ticket, files::fetch(connection, announced, folder.path()))
            .await
            .and_then(|fetched| {
                fetched.map_err(|error| {
                    info!(%error, "copied files not fetched from the Flow peer");
                    Outcome::Dropped
                })
            });
        let (paths, digest) = match fetched {
            Ok(fetched) => fetched,
            Err(outcome) => {
                debug!(?outcome, "files from the Flow peer not taken");
                if let Err(error) = blocking(move || folder.close()).await {
                    debug!(%error, "an unfinished Flow transfer could not be deleted");
                }
                return outcome;
            }
        };
        // From here on the clipboard can name it, even when this task ends.
        let folder = folder.keep();
        let paths: Arc<[PathBuf]> = paths.into();
        let outcome = self
            .replace(
                peer,
                digest,
                ticket,
                move |clipboard, before, still_wanted| {
                    clipboard.replace_files(&paths, before, still_wanted)
                },
            )
            .await;
        let received = self.received.clone();
        let cleaned = blocking(move || {
            if outcome == Outcome::Placed {
                received.keep(folder)
            } else {
                std::fs::remove_dir_all(folder)
            }
        });
        if let Err(error) = cleaned.await {
            debug!(%error, "older Flow transfers could not be deleted");
        }
        outcome
    }

    /// Run `transfer` until a peer announces something newer, or something is
    /// copied here, which wins over what it brings.
    async fn while_wanted<T>(
        &self,
        ticket: Ticket,
        transfer: impl Future<Output = T>,
    ) -> Result<T, Outcome> {
        let mut transfer = pin!(transfer);
        loop {
            let unchanged = self.ledger().unchanged_since(ticket);
            let before = unchanged.ok_or(Outcome::Dropped)?;
            if self.clipboard.change_count() != before {
                return Err(Outcome::CopiedHere);
            }
            tokio::select! {
                done = &mut transfer => return Ok(done),
                () = self.added.notified() => {}
                () = tokio::time::sleep(COPY_CHECK_PAUSE) => {}
            }
        }
    }

    /// Put what `peer` announced on this clipboard with `replace`, unless
    /// something newer came in since.
    async fn replace(
        &self,
        peer: PublicKey,
        digest: ContentDigest,
        ticket: Ticket,
        replace: impl Fn(&dyn Clipboard, u32, &dyn Fn() -> bool) -> Result<Option<u32>, ClipboardError>
        + Clone
        + Send
        + 'static,
    ) -> Outcome {
        let attempt = || async {
            let Some(before) = self.ledger().unchanged_since(ticket) else {
                return Ok(Err(Outcome::Dropped));
            };
            let replace = replace.clone();
            let after = self
                .access(move |clipboard, still_wanted| replace(clipboard, before, still_wanted))
                .await?;
            Ok(after.map(|after| before..=after).ok_or(Outcome::CopiedHere))
        };
        // The peer counts text as shared once it is fetched and does not announce
        // it again, so giving up here would lose it.
        let replaced = attempt
            .retry(
                ConstantBuilder::new()
                    .with_delay(BUSY_PAUSE)
                    .without_max_times(),
            )
            .sleep(tokio::time::sleep)
            .when(|error| matches!(error, ClipboardError::Busy))
            .await;
        match replaced {
            Ok(Ok(changes)) => {
                self.ledger().received(peer, digest, changes);
                info!("Flow clipboard contents received");
                Outcome::Placed
            }
            Ok(Err(outcome)) => {
                debug!("the Flow peer's clipboard contents were superseded");
                outcome
            }
            Err(error) => {
                warn!(%error, "Flow could not write to the clipboard");
                Outcome::Dropped
            }
        }
    }

    async fn read(&self, files: bool) -> Result<(Contents, u32), NotOffered> {
        self.access(move |clipboard, _| {
            let contents = Contents::read(clipboard, files)?;
            // After the read, which can itself count as a change.
            Ok((contents, clipboard.change_count()))
        })
        .await
    }

    /// Use the clipboard on a thread that may block. Taking too long counts as
    /// busy. Nothing can interrupt the thread, so `access` is also given a check
    /// whether anyone still waits for its outcome: no longer after the timeout,
    /// nor once this sync has stopped.
    async fn access<T, E>(
        &self,
        access: impl FnOnce(&dyn Clipboard, &dyn Fn() -> bool) -> Result<T, E> + Send + 'static,
    ) -> Result<T, E>
    where
        T: Send + 'static,
        E: From<ClipboardError> + Send + 'static,
    {
        let clipboard = Arc::clone(&self.clipboard);
        let (outcome, answer) = oneshot::channel();
        tokio::task::spawn_blocking(move || {
            let result = access(clipboard.as_ref(), &|| !outcome.is_closed());
            let _ = outcome.send(result);
        });
        match tokio::time::timeout(ACCESS_TIMEOUT, answer).await {
            Ok(Ok(result)) => result,
            // Only a panic of the thread drops the sender.
            Ok(Err(error)) => Err(ClipboardError::Os {
                operation: "access",
                source: io::Error::other(error),
            }
            .into()),
            Err(_) => Err(ClipboardError::Busy.into()),
        }
    }
}

async fn notify(
    connection: &FlowConnection,
    envelope: Result<Envelope, TransportError>,
) -> Result<(), TransportError> {
    crate::flow::within(NOTIFY_TIMEOUT, async { connection.notify(envelope?).await }).await
}

async fn blocking<T: Send + 'static>(
    use_disk: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    files::on_disk(async {
        tokio::task::spawn_blocking(use_disk)
            .await
            .map_err(io::Error::other)?
    })
    .await
}
