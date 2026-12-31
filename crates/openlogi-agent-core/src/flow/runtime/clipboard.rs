//! Clipboard sync: the text copied here goes with the pointer to the peer it
//! crosses to.
//!
//! Once a peer accepts a crossing, this machine announces its clipboard text
//! (FLOW-PROTOCOL.md §Clipboard & files). The peer fetches it at once and puts
//! it on its own clipboard, so the text is there before the keyboard that
//! pastes it. Sync needs `CAPABILITY_CLIPBOARD_TEXT` on both ends, which a
//! machine lists only with `[flow] clipboard` on and a clipboard backend for
//! its OS. Text over [`MAX_TEXT_BYTES`] and text its program keeps private stay
//! here, and no text is ever logged.
//!
//! [`Ledger`] decides what to send and what to keep. One worker runs every
//! clipboard read, fetch and write in the order they were asked for, so text
//! from an earlier crossing cannot land after text from a later one. Answering
//! a peer's fetch never waits behind it. Whatever is copied here after a peer's
//! announce arrived wins over the announced text.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use openlogi_clipboard::{ClipboardError, ClipboardText};
use openlogi_flow::clipboard::{
    Announced, AnnouncedText, MAX_TEXT_BYTES, Served, TextDigest, fetch_text, serve_fetch,
    text_sync_enabled,
};
use openlogi_flow::frame::{Envelope, FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::transport::{FlowConnection, IncomingRpc, TransportError, message_envelope};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use super::link::NOTIFY_TIMEOUT;

mod ledger;
#[cfg(test)]
pub(super) mod test_support;
#[cfg(test)]
mod tests;

use ledger::{Ledger, Ticket};

/// Longest transfer of one text, in either direction.
const TRANSFER_TIMEOUT: Duration = Duration::from_secs(5);
/// Longest use of the OS clipboard. A program that renders its text on demand
/// can hang, and must not hold up every later text.
const ACCESS_TIMEOUT: Duration = Duration::from_secs(3);
/// Offers and fetches waiting for the worker.
const JOB_QUEUE: usize = 8;

/// The clipboard as clipboard sync uses it. Tests use one of their own.
pub(in crate::flow) trait Clipboard: Send + Sync {
    /// The clipboard's text, copied out only within `max_bytes`.
    fn read_text(&self, max_bytes: usize) -> Result<ClipboardText, ClipboardError>;
    /// Put `text` in place of the contents and return the change count with it,
    /// or `None` when they changed since `unchanged_since`. Contents that are
    /// this text already stay.
    fn replace_text(&self, text: &str, unchanged_since: u32)
    -> Result<Option<u32>, ClipboardError>;
    /// A number that differs whenever the contents changed in between. Does not
    /// block.
    fn change_count(&self) -> u32;
}

struct SystemClipboard;

impl Clipboard for SystemClipboard {
    fn read_text(&self, max_bytes: usize) -> Result<ClipboardText, ClipboardError> {
        openlogi_clipboard::read_text(max_bytes)
    }

    fn replace_text(
        &self,
        text: &str,
        unchanged_since: u32,
    ) -> Result<Option<u32>, ClipboardError> {
        openlogi_clipboard::replace_text(text, unchanged_since)
    }

    fn change_count(&self) -> u32 {
        openlogi_clipboard::change_count()
    }
}

/// This machine's clipboard, when its OS has a backend.
pub(super) fn system() -> Option<Arc<dyn Clipboard>> {
    openlogi_clipboard::available().then(|| Arc::new(SystemClipboard) as _)
}

/// Clipboard sync of one Flow generation. Clones share it; the default is off.
#[derive(Clone, Default)]
pub(super) struct ClipboardSync {
    running: Option<Running>,
}

#[derive(Clone)]
struct Running {
    shared: Arc<Shared>,
    jobs: mpsc::Sender<Job>,
}

enum Job {
    /// Announce this clipboard's text to the peer the pointer crosses to.
    Offer(Arc<FlowConnection>),
    /// Fetch the text a peer announced and put it on this clipboard.
    Fetch {
        connection: Arc<FlowConnection>,
        announced: AnnouncedText,
        ticket: Ticket,
    },
}

impl ClipboardSync {
    /// Sync `clipboard`, and the worker that does it.
    pub(super) fn start(clipboard: Arc<dyn Clipboard>) -> (Self, JoinHandle<()>) {
        let shared = Arc::new(Shared {
            clipboard,
            ledger: Mutex::default(),
        });
        let (jobs, queue) = mpsc::channel(JOB_QUEUE);
        let worker = tokio::spawn(work(Arc::clone(&shared), queue));
        let running = Some(Running { shared, jobs });
        (Self { running }, worker)
    }

    /// What this machine lists in its `Hello` for clipboard sync.
    pub(super) const fn capabilities(&self) -> &'static [proto::Capability] {
        if self.running.is_some() {
            &[proto::Capability::ClipboardText]
        } else {
            &[]
        }
    }

    /// Offer this clipboard's text to the peer that just accepted a crossing.
    /// Queues the offer and returns, so the crossing never waits for it.
    pub(super) fn offer(&self, connection: &Arc<FlowConnection>) {
        let Some(running) = &self.running else {
            return;
        };
        if !text_sync_enabled(connection) {
            return;
        }
        if running
            .jobs
            .try_send(Job::Offer(Arc::clone(connection)))
            .is_err()
        {
            debug!("clipboard sync is behind; Flow clipboard text not offered");
        }
    }

    /// Follow a new connection with `peer`. Call it before anything the
    /// connection carries.
    pub(super) fn connection_started(&self, peer: PublicKey) {
        if let Some(running) = &self.running {
            running.shared.ledger().connection_started(peer);
        }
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
        let change = running.shared.clipboard.change_count();
        let ticket =
            running
                .shared
                .ledger()
                .announced(connection.peer_key(), announce.sequence, change);
        let Some(ticket) = ticket else {
            debug!(
                sequence = announce.sequence,
                "stale Flow clipboard announce ignored"
            );
            return;
        };
        match Announced::from_announce(&announce) {
            Announced::Text(announced) => {
                let job = Job::Fetch {
                    connection,
                    announced,
                    ticket,
                };
                if running.jobs.try_send(job).is_err() {
                    debug!("clipboard sync is behind; Flow clipboard text not fetched");
                }
            }
            Announced::TooLarge => debug!("Flow clipboard text over the size limit skipped"),
            Announced::NoText => {}
        }
    }

    /// Answer a `ClipboardFetch` of `peer` from the text offered to it now.
    pub(super) async fn serve(&self, peer: PublicKey, rpc: IncomingRpc) {
        // The transport refuses a fetch while sync is off.
        let Some(running) = &self.running else {
            return;
        };
        let offer = running.shared.ledger().offered_to(peer);
        let served =
            tokio::time::timeout(TRANSFER_TIMEOUT, serve_fetch(rpc, offer.as_deref())).await;
        match served.unwrap_or(Err(TransportError::StreamTimeout)) {
            Ok(Served::Sent { sequence }) => {
                running.shared.ledger().served(peer, sequence);
                debug!(sequence, "Flow clipboard text sent");
            }
            Ok(Served::Refused) => debug!("refused a fetch of Flow clipboard text not offered"),
            Err(error) => debug!(%error, "Flow clipboard text not sent"),
        }
    }
}

async fn work(shared: Arc<Shared>, mut jobs: mpsc::Receiver<Job>) {
    while let Some(job) = jobs.recv().await {
        match job {
            Job::Offer(connection) => shared.offer(&connection).await,
            Job::Fetch {
                connection,
                announced,
                ticket,
            } => shared.fetch(&connection, &announced, ticket).await,
        }
    }
}

struct Shared {
    clipboard: Arc<dyn Clipboard>,
    ledger: Mutex<Ledger>,
}

impl Shared {
    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Announce this clipboard's text to the peer on `connection`.
    async fn offer(&self, connection: &FlowConnection) {
        let Some((text, change)) = self.read().await else {
            return;
        };
        let text = match text {
            ClipboardText::Text(text) => text,
            ClipboardText::Private => {
                debug!("private clipboard text not offered to the Flow peer");
                return;
            }
            ClipboardText::TooLarge => {
                debug!("clipboard text over the size limit not offered to the Flow peer");
                return;
            }
            ClipboardText::Absent => return,
        };
        let Some(offer) = self.ledger().offer(connection.peer_key(), text, change) else {
            debug!("the Flow peer already had this clipboard text");
            return;
        };
        let sent = match message_envelope(FrameKind::ClipboardAnnounce, &offer.announce()) {
            Ok(announce) => tokio::time::timeout(NOTIFY_TIMEOUT, connection.notify(announce))
                .await
                .unwrap_or(Err(TransportError::StreamTimeout)),
            Err(error) => Err(error),
        };
        match sent {
            Ok(()) => debug!(
                sequence = offer.sequence(),
                bytes = offer.size_bytes(),
                "Flow clipboard text offered"
            ),
            Err(error) => debug!(%error, "Flow clipboard announce not delivered"),
        }
    }

    /// Put the text the peer on `connection` announced on this clipboard, unless
    /// something newer came in since. Text that is here already is fetched too:
    /// that is how the peer learns that both have it.
    async fn fetch(&self, connection: &FlowConnection, announced: &AnnouncedText, ticket: Ticket) {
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
        let Some(before) = self.ledger().unchanged_since(ticket) else {
            debug!("Flow clipboard text superseded while it was fetched");
            return;
        };
        let digest = TextDigest::of(&text);
        let replaced = self
            .access(move |clipboard| clipboard.replace_text(&text, before))
            .await;
        match replaced {
            Some(Some(after)) => {
                self.ledger()
                    .received(connection.peer_key(), digest, before..=after);
                info!("Flow clipboard text received");
            }
            Some(None) => debug!("something was copied here after the Flow peer's text"),
            None => {}
        }
    }

    /// This clipboard's text, and the change count that belongs to it.
    async fn read(&self) -> Option<(ClipboardText, u32)> {
        self.access(|clipboard| {
            let text = clipboard.read_text(MAX_TEXT_BYTES)?;
            // After the read, which can itself count as a change.
            Ok((text, clipboard.change_count()))
        })
        .await
    }

    /// Use the clipboard on a thread that may block. `None` when that fails or
    /// takes too long; it then ends on its own and its outcome is dropped.
    async fn access<T: Send + 'static>(
        &self,
        access: impl FnOnce(&dyn Clipboard) -> Result<T, ClipboardError> + Send + 'static,
    ) -> Option<T> {
        let clipboard = Arc::clone(&self.clipboard);
        let access = tokio::task::spawn_blocking(move || access(clipboard.as_ref()));
        match tokio::time::timeout(ACCESS_TIMEOUT, access).await {
            Ok(Ok(Ok(outcome))) => Some(outcome),
            Ok(Ok(Err(error))) => {
                warn!(%error, "Flow could not use the clipboard");
                None
            }
            Ok(Err(error)) => {
                warn!(%error, "the Flow clipboard task failed");
                None
            }
            Err(_) => {
                warn!("the clipboard did not answer Flow in time");
                None
            }
        }
    }
}
