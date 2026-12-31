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
//! clipboard read, fetch and write, so text from an earlier crossing cannot land
//! after text from a later one. Only the newest announce and the newest offer
//! wait for it. Answering a peer's fetch never waits behind it. Whatever is
//! copied here after a peer's announce arrived wins over the announced text.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use backon::{ConstantBuilder, Retryable as _};
use openlogi_clipboard::{ClipboardError, ClipboardText};
use openlogi_flow::clipboard::{
    Announced, AnnouncedText, MAX_TEXT_BYTES, Served, TextDigest, fetch_text, serve_fetch,
    text_sync_enabled,
};
use openlogi_flow::frame::{Envelope, FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::transport::{FlowConnection, IncomingRpc, TransportError, message_envelope};
use tokio::sync::{Notify, oneshot};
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
/// Between two tries to write to a clipboard that another program uses.
const BUSY_PAUSE: Duration = Duration::from_millis(500);

pub(in crate::flow) trait Clipboard: Send + Sync {
    fn read_text(&self, max_bytes: usize) -> Result<ClipboardText, ClipboardError>;
    /// Put `text` in place of the contents and return the change count with it,
    /// or `None` when they changed since `unchanged_since` or `still_wanted`
    /// says no. Contents that are this text already stay.
    fn replace_text(
        &self,
        text: &str,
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

    fn replace_text(
        &self,
        text: &str,
        unchanged_since: u32,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<Option<u32>, ClipboardError> {
        openlogi_clipboard::replace_text(text, unchanged_since, still_wanted)
    }

    fn change_count(&self) -> u32 {
        openlogi_clipboard::change_count()
    }
}

pub(super) fn system() -> Option<Arc<dyn Clipboard>> {
    openlogi_clipboard::available().then(|| Arc::new(SystemClipboard) as _)
}

/// Clipboard sync of one Flow generation. Clones share it; the default is off.
#[derive(Clone, Default)]
pub(super) struct ClipboardSync {
    running: Option<Arc<Shared>>,
}

struct Fetch {
    connection: Arc<FlowConnection>,
    announced: AnnouncedText,
    ticket: Ticket,
}

enum Job {
    Fetch(Fetch),
    Offer(Arc<FlowConnection>),
}

/// The worker's next jobs. A newer one replaces the waiting one of its kind:
/// only the text announced last is written here, and only the text offered last
/// can be fetched.
#[derive(Default)]
struct Waiting {
    fetch: Option<Fetch>,
    offer: Option<Arc<FlowConnection>>,
}

impl Waiting {
    /// A fetch goes first. The text it brings is newer than the one here, which
    /// an offer would otherwise send back over it.
    fn next(&mut self) -> Option<Job> {
        let fetch = self.fetch.take().map(Job::Fetch);
        fetch.or_else(|| self.offer.take().map(Job::Offer))
    }
}

impl ClipboardSync {
    pub(super) fn new(clipboard: Arc<dyn Clipboard>) -> Self {
        let running = Some(Arc::new(Shared {
            clipboard,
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
            &[proto::Capability::ClipboardText]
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
    pub(super) fn connection_started(&self, peer: PublicKey) {
        if let Some(running) = &self.running {
            running.ledger().connection_started(peer);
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
        let fetch = match Announced::from_announce(&announce) {
            Announced::Text(announced) => Some(Fetch {
                connection,
                announced,
                ticket,
            }),
            Announced::TooLarge => {
                debug!("Flow clipboard text over the size limit skipped");
                None
            }
            Announced::NoText => None,
        };
        running.waiting().fetch = fetch;
        drop(ledger);
        running.added.notify_one();
    }

    pub(super) async fn serve(&self, peer: PublicKey, rpc: IncomingRpc) {
        // The transport refuses a fetch while sync is off.
        let Some(running) = &self.running else {
            return;
        };
        let offer = running.ledger().offered_to(peer);
        let served =
            tokio::time::timeout(TRANSFER_TIMEOUT, serve_fetch(rpc, offer.as_deref())).await;
        match served.unwrap_or(Err(TransportError::StreamTimeout)) {
            Ok(Served::Sent { sequence }) => {
                running.ledger().served(peer, sequence);
                debug!(sequence, "Flow clipboard text sent");
            }
            Ok(Served::Refused) => debug!("refused a fetch of Flow clipboard text not offered"),
            Err(error) => debug!(%error, "Flow clipboard text not sent"),
        }
    }
}

async fn work(shared: Arc<Shared>) {
    loop {
        let next = shared.waiting().next();
        match next {
            Some(Job::Fetch(fetch)) => shared.fetch(fetch).await,
            Some(Job::Offer(connection)) => shared.offer(&connection).await,
            None => shared.added.notified().await,
        }
    }
}

struct Shared {
    clipboard: Arc<dyn Clipboard>,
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

    /// Put the announced text on this clipboard, unless something newer came in
    /// since. Text that is here already is fetched too: that is how the peer
    /// learns that both have it.
    async fn fetch(&self, fetch: Fetch) {
        let Fetch {
            connection,
            announced,
            ticket,
        } = fetch;
        if self.ledger().unchanged_since(ticket).is_none() {
            return;
        }
        let fetched =
            tokio::time::timeout(TRANSFER_TIMEOUT, fetch_text(&connection, &announced)).await;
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
        let digest = TextDigest::of(&text);
        let text: Arc<str> = text.into();
        let replace = || async {
            let Some(before) = self.ledger().unchanged_since(ticket) else {
                return Ok(None);
            };
            let text = Arc::clone(&text);
            let after = self
                .access(move |clipboard, still_wanted| {
                    clipboard.replace_text(&text, before, still_wanted)
                })
                .await?;
            Ok(after.map(|after| before..=after))
        };
        // The peer counts this copy as shared once it is fetched and does not
        // announce it again, so giving up here would lose it.
        let replaced = replace
            .retry(
                ConstantBuilder::new()
                    .with_delay(BUSY_PAUSE)
                    .without_max_times(),
            )
            .sleep(tokio::time::sleep)
            .when(|error| matches!(error, ClipboardError::Busy))
            .await;
        match replaced {
            Ok(Some(changes)) => {
                self.ledger()
                    .received(connection.peer_key(), digest, changes);
                info!("Flow clipboard text received");
            }
            Ok(None) => debug!("the Flow peer's clipboard text was superseded"),
            Err(error) => warn!(%error, "Flow could not write to the clipboard"),
        }
    }

    async fn read(&self) -> Option<(ClipboardText, u32)> {
        self.access(|clipboard, _| {
            let text = clipboard.read_text(MAX_TEXT_BYTES)?;
            // After the read, which can itself count as a change.
            Ok((text, clipboard.change_count()))
        })
        .await
        .inspect_err(|error| warn!(%error, "Flow could not read the clipboard"))
        .ok()
    }

    /// Use the clipboard on a thread that may block. Taking too long counts as
    /// busy. Nothing can interrupt the thread, so `access` is also given a check
    /// whether anyone still waits for its outcome: no longer after the timeout,
    /// nor once this sync has stopped.
    async fn access<T: Send + 'static>(
        &self,
        access: impl FnOnce(&dyn Clipboard, &dyn Fn() -> bool) -> Result<T, ClipboardError>
        + Send
        + 'static,
    ) -> Result<T, ClipboardError> {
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
            }),
            Err(_) => Err(ClipboardError::Busy),
        }
    }
}
