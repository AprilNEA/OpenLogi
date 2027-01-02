//! The channel's pending requests: what is awaiting a reply, and which
//! headers stay reserved for replies nobody waits for any more.
//!
//! [`PendingQueue`] owns the lifecycle of every [`CorrelationKey`] — free, in
//! flight, or stale ([`KeyState`]) — and is the only code that moves a key
//! between those states. A [`PendingRequest`] is one caller's entry in it,
//! parked until its key is free and abandoned on drop. The parent module's
//! read loop hands every incoming report to [`PendingQueue::resolve`], and its
//! module docs say why two requests never share a header.

use std::{
    collections::VecDeque,
    num::NonZeroUsize,
    sync::{Arc, Mutex},
    time::Instant,
};

use futures::{FutureExt, channel::oneshot, select};
use tracing::trace;

use super::{
    AbandonedReply, ChannelError, HidppMessage, RequestOutcome, STALE_REPLY_GRACE,
    message::CorrelationKey, observation::RequestObservation,
};
use crate::sync::lock;

#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct PendingQueue {
    /// Each held key with its state, in the order it entered that state —
    /// the order replies are matched in: a reply answers the oldest in-flight
    /// request that accepts it, or else is discarded against the oldest stale
    /// key that accepts it. A key absent here is free. One present is present
    /// once: entering a state goes through [`PendingQueue::hold`].
    keys: VecDeque<HeldKey>,

    /// Woken whenever a key leaves the in-flight state or its last owed reply
    /// is discarded, so a parked request can re-check whether its key is
    /// free.
    key_waiters: Vec<oneshot::Sender<()>>,
}

struct HeldKey {
    correlation: Correlation,
    state: KeyState,
}

/// A key keeps this from the request that took it for as long as it is held.
struct Correlation {
    key: CorrelationKey,

    /// The request as sent, so a byte-identical re-ask that asks to adopt
    /// the outstanding replies can be recognised.
    request: HidppMessage,

    response_predicate: Box<dyn Fn(&HidppMessage) -> bool + Send>,
}

/// A key the queue does not hold is free. A held key changes state when:
///
/// - in flight, queued → sent: it is about to be written
///   ([`PendingQueue::begin_send`]).
/// - in flight → free: its reply lands with nothing more owed
///   ([`PendingQueue::resolve`]), or the requester gives up before anything
///   was sent ([`PendingQueue::abandon`]).
/// - in flight → stale: the requester gives up — a timeout, a cancellation,
///   a failed write ([`PendingQueue::abandon`]) — or its reply lands while
///   adopted replies are still owed ([`PendingQueue::resolve`]).
/// - stale → in flight: a byte-identical re-ask under
///   [`AbandonedReply::AdoptIdentical`] adopts the owed replies
///   ([`PendingQueue::try_register`]).
/// - stale → free: the last owed reply is discarded
///   ([`PendingQueue::resolve`]), or the grace runs out
///   ([`PendingQueue::try_register`] prunes it).
enum KeyState {
    InFlight(InFlight),
    Stale(Stale),
}

struct InFlight {
    id: u64,

    sender: oneshot::Sender<HidppMessage>,

    /// Whether the request went out yet, and the replies it can be answered
    /// by.
    phase: SendPhase,
}

/// Where an in-flight request is on its way to the device. It is sent at most
/// once: only [`SendPhase::sent`] leads from one phase to the other.
///
/// Whichever reply comes first answers the request; the rest are then owed
/// under a stale key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SendPhase {
    /// Registered, but not sent yet.
    Queued {
        /// How many replies to earlier, abandoned sends of the same request it
        /// took over on registration, under
        /// [`AbandonedReply::AdoptIdentical`]. With none, no report can be its
        /// reply.
        adopted: usize,
    },
    /// Sent, or about to be.
    Sent {
        /// How many replies are owed: its own, and those it adopted.
        owed: NonZeroUsize,
    },
}

/// Replies owed to a request nobody waits for any more.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stale {
    /// One per time the request went out unanswered.
    outstanding: NonZeroUsize,

    expires: Instant,
}

struct Registration {
    id: u64,
    correlation: Correlation,

    abandoned: AbandonedReply,

    sender: oneshot::Sender<HidppMessage>,
}

#[derive(Debug, PartialEq, Eq)]
enum Wait {
    InFlight,
    /// Until the outstanding replies are discarded, or the given instant at the
    /// latest.
    Stale(Instant),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Resolution {
    /// The ID of the in-flight request the reply was handed to.
    Answered(u64),
    /// A reply still owed to an abandoned request, discarded.
    Discarded,
    Unmatched,
}

impl PendingQueue {
    /// A stale key blocks whatever the new request's bytes are: byte equality
    /// with the abandoned request does not by itself make the outstanding
    /// replies its answer, since a write may have gone between the two asks.
    /// Only a request that asks to ([`AbandonedReply::AdoptIdentical`]) and is
    /// byte-identical registers at once and adopts them.
    fn try_register(
        &mut self,
        registration: Registration,
        now: Instant,
    ) -> Result<(), (Registration, Wait)> {
        self.keys.retain(|held| !held.state.expired(now));
        let key = registration.correlation.key;
        let adopted = match self
            .keys
            .iter()
            .position(|held| held.correlation.key == key)
        {
            None => None,
            Some(pos) => {
                let held = &self.keys[pos];
                let stale = match held.state {
                    KeyState::InFlight(_) => return Err((registration, Wait::InFlight)),
                    KeyState::Stale(stale) => stale,
                };
                if !registration.adopts(&held.correlation) {
                    return Err((registration, Wait::Stale(stale.expires)));
                }
                self.keys.remove(pos);
                Some(stale)
            }
        };
        self.hold(registration.register(adopted));
        Ok(())
    }

    /// Moves the request with `id` from queued to sent, so its own reply is
    /// owed from here on, and returns whether it is to be sent at all. It is
    /// not when it was sent already, nor when a reply it adopted has answered
    /// it since it registered: its own reply would then land with nobody
    /// waiting for it.
    fn begin_send(&mut self, id: u64) -> bool {
        let in_flight = self.keys.iter_mut().find_map(|held| match &mut held.state {
            KeyState::InFlight(in_flight) if in_flight.id == id => Some(in_flight),
            KeyState::InFlight(_) | KeyState::Stale(_) => None,
        });
        let Some(in_flight) = in_flight else {
            return false;
        };
        let Some(sent) = in_flight.phase.sent() else {
            return false;
        };
        in_flight.phase = sent;
        true
    }

    /// The key stays stale for [`STALE_REPLY_GRACE`], so the reply — should it
    /// still come — is discarded rather than handed to the next request with
    /// that key. A request that was never sent and adopted nothing is owed
    /// no reply, and frees its key at once.
    ///
    /// A request whose write failed is abandoned the same way. The transport's
    /// error does not say whether the report left —
    /// [`RawHidChannel::write_report`] promises nothing either way — and a
    /// reply it did provoke would answer the next request with this key.
    /// Replies it adopted are owed regardless. The price is one grace window
    /// for the next same-header request on a channel whose write just failed.
    ///
    /// [`RawHidChannel::write_report`]: super::RawHidChannel::write_report
    fn abandon(&mut self, id: u64, now: Instant) {
        let found = self
            .keys
            .iter()
            .enumerate()
            .find_map(|(pos, held)| match &held.state {
                KeyState::InFlight(in_flight) if in_flight.id == id => {
                    Some((pos, in_flight.abandoned(now)))
                }
                KeyState::InFlight(_) | KeyState::Stale(_) => None,
            });
        let Some((pos, stale)) = found else {
            return;
        };
        // Dropping the old state drops the request's sender: its requester has
        // given up.
        if let (Some(held), Some(stale)) = (self.keys.remove(pos), stale) {
            self.hold(HeldKey {
                state: KeyState::Stale(stale),
                ..held
            });
        }
        self.wake_key_waiters();
    }

    pub(super) fn resolve(&mut self, reply: HidppMessage, now: Instant) -> Resolution {
        let accepts = |held: &HeldKey| (held.correlation.response_predicate)(&reply);
        // Each predicate runs at most once: in-flight keys first, then only
        // the stale ones.
        let Some(pos) = self
            .keys
            .iter()
            .position(|held| held.state.awaits_reply() && accepts(held))
            .or_else(|| {
                self.keys
                    .iter()
                    .position(|held| matches!(held.state, KeyState::Stale(_)) && accepts(held))
            })
        else {
            return Resolution::Unmatched;
        };
        let Some(HeldKey { correlation, state }) = self.keys.remove(pos) else {
            return Resolution::Unmatched;
        };
        let resolution = match state {
            KeyState::InFlight(in_flight) => {
                let id = in_flight.id;
                if let Some(stale) = in_flight.answer(reply, now) {
                    // Answered by one of several replies it was owed: the
                    // others are still coming and must not answer the next
                    // request with this header.
                    self.hold(HeldKey {
                        correlation,
                        state: KeyState::Stale(stale),
                    });
                }
                Resolution::Answered(id)
            }
            KeyState::Stale(stale) => {
                if let Some(rest) = stale.discard_one() {
                    // Still stale: it keeps its place, and nothing was freed
                    // to wake for.
                    self.keys.insert(
                        pos,
                        HeldKey {
                            correlation,
                            state: KeyState::Stale(rest),
                        },
                    );
                    return Resolution::Discarded;
                }
                Resolution::Discarded
            }
        };
        self.wake_key_waiters();
        resolution
    }

    pub(super) fn in_flight_count(&self) -> usize {
        self.keys
            .iter()
            .filter(|held| matches!(held.state, KeyState::InFlight(_)))
            .count()
    }

    #[cfg(test)]
    pub(super) fn stale_count(&self) -> usize {
        self.keys
            .iter()
            .filter(|held| matches!(held.state, KeyState::Stale(_)))
            .count()
    }

    /// Puts `held` at the back: its key has just entered its state. Every
    /// caller has just found the key free or taken it out, so a key is never
    /// held twice.
    fn hold(&mut self, held: HeldKey) {
        debug_assert!(
            self.keys
                .iter()
                .all(|other| other.correlation.key != held.correlation.key),
            "correlation key {:?} is already held",
            held.correlation.key
        );
        self.keys.push_back(held);
    }

    fn wake_key_waiters(&mut self) {
        for waiter in self.key_waiters.drain(..) {
            // A parked request that was cancelled meanwhile has dropped its
            // receiver; nothing to wake.
            let _ = waiter.send(());
        }
    }
}

impl KeyState {
    /// Whether a request is in flight and a reply to it can arrive.
    fn awaits_reply(&self) -> bool {
        matches!(self, Self::InFlight(in_flight) if in_flight.phase.owed().is_some())
    }

    fn expired(&self, now: Instant) -> bool {
        matches!(self, Self::Stale(stale) if stale.expires <= now)
    }
}

impl SendPhase {
    /// The phase once the request is sent, or `None` when it already was.
    fn sent(self) -> Option<Self> {
        match self {
            Self::Queued { adopted } => Some(Self::Sent {
                owed: NonZeroUsize::MIN.saturating_add(adopted),
            }),
            Self::Sent { .. } => None,
        }
    }

    /// How many replies are owed, or `None` when there are none to come.
    fn owed(self) -> Option<NonZeroUsize> {
        match self {
            Self::Queued { adopted } => NonZeroUsize::new(adopted),
            Self::Sent { owed } => Some(owed),
        }
    }
}

impl InFlight {
    /// The stale state an abandoned request leaves its key in, or `None` when
    /// no reply is owed.
    fn abandoned(&self, now: Instant) -> Option<Stale> {
        self.phase
            .owed()
            .map(|outstanding| Stale::owing(outstanding, now))
    }

    /// Returns the stale state the key stays in while more replies are owed.
    fn answer(self, reply: HidppMessage, now: Instant) -> Option<Stale> {
        // The waiter may have given up meanwhile; the reply is consumed
        // either way.
        let _ = self.sender.send(reply);
        self.phase
            .owed()
            .and_then(|owed| Stale::owing(owed, now).discard_one())
    }
}

impl Stale {
    /// The one place a stale key's expiry is decided.
    fn owing(outstanding: NonZeroUsize, now: Instant) -> Self {
        Self {
            outstanding,
            expires: now + STALE_REPLY_GRACE,
        }
    }

    /// `None` when that was the last owed reply.
    fn discard_one(self) -> Option<Self> {
        NonZeroUsize::new(self.outstanding.get() - 1).map(|outstanding| Self {
            outstanding,
            ..self
        })
    }
}

impl Registration {
    fn adopts(&self, held: &Correlation) -> bool {
        self.abandoned == AbandonedReply::AdoptIdentical && held.request == self.correlation.request
    }

    fn register(self, adopted: Option<Stale>) -> HeldKey {
        HeldKey {
            correlation: self.correlation,
            state: KeyState::InFlight(InFlight {
                id: self.id,
                sender: self.sender,
                phase: SendPhase::Queued {
                    adopted: adopted.map_or(0, |stale| stale.outstanding.get()),
                },
            }),
        }
    }
}

/// Dropping this value unregisters the request, including when an outer async
/// deadline cancels [`HidppChannel::send_with_timeout`] during its write.
///
/// [`HidppChannel::send_with_timeout`]: super::HidppChannel::send_with_timeout
pub(super) struct PendingRequest {
    id: u64,
    pending_messages: Arc<Mutex<PendingQueue>>,
    receiver: oneshot::Receiver<HidppMessage>,
}

impl PendingRequest {
    /// The check and the registration happen under one lock, so two parked
    /// requests woken together cannot both slip in.
    pub(super) async fn register_when_key_free(
        id: u64,
        pending_messages: Arc<Mutex<PendingQueue>>,
        request: HidppMessage,
        abandoned: AbandonedReply,
        response_predicate: impl Fn(&HidppMessage) -> bool + Send + 'static,
    ) -> Self {
        let (sender, receiver) = oneshot::channel();
        let key = request.header();
        let mut registration = Registration {
            id,
            correlation: Correlation {
                key,
                request,
                response_predicate: Box::new(response_predicate),
            },
            abandoned,
            sender,
        };
        loop {
            let now = Instant::now();
            let (parked, stale_until) = {
                let mut queue = lock(&pending_messages);
                let stale_until = match queue.try_register(registration, now) {
                    Ok(()) => break,
                    Err((returned, Wait::InFlight)) => {
                        registration = returned;
                        None
                    }
                    Err((returned, Wait::Stale(expires))) => {
                        registration = returned;
                        Some(expires)
                    }
                };
                let (wake, parked) = oneshot::channel();
                queue.key_waiters.push(wake);
                (parked, stale_until)
            };
            let CorrelationKey {
                device: dev,
                feature: feat,
                function: func,
            } = key;
            match stale_until {
                None => {
                    trace!(
                        dev = dev.get(),
                        feat, func, "hidpp request parked — same header in flight"
                    );
                    // A dropped waker only means the queue changed; re-check
                    // either way.
                    let _ = parked.await;
                }
                Some(expires) => {
                    trace!(
                        dev = dev.get(),
                        feat,
                        func,
                        "hidpp request parked — replies with its header are still outstanding"
                    );
                    let mut parked = parked.fuse();
                    let mut grace =
                        futures_timer::Delay::new(expires.saturating_duration_since(now)).fuse();
                    select! {
                        _ = parked => {}
                        () = grace => {}
                    }
                }
            }
        }
        Self {
            id,
            pending_messages,
            receiver,
        }
    }

    /// Marks the request as sent. The caller writes it right after, unless
    /// this returns `false`: it was sent or answered already then, and must not
    /// go out.
    pub(super) fn begin_send(&self) -> bool {
        lock(&self.pending_messages).begin_send(self.id)
    }

    pub(super) async fn receive(&mut self) -> Option<HidppMessage> {
        (&mut self.receiver).await.ok()
    }
}

impl Drop for PendingRequest {
    fn drop(&mut self) {
        lock(&self.pending_messages).abandon(self.id, Instant::now());
    }
}

pub(super) enum PendingRequestCompletion {
    Response(HidppMessage),
    WriteFailed(ChannelError),
    NoResponse,
    TimedOut,
}

impl From<Option<HidppMessage>> for PendingRequestCompletion {
    /// What [`PendingRequest::receive`] resolved to.
    fn from(reply: Option<HidppMessage>) -> Self {
        reply.map_or(Self::NoResponse, Self::Response)
    }
}

pub(super) fn finish_request(
    completion: PendingRequestCompletion,
    mut observation: RequestObservation<'_>,
    dev: u8,
    feat: u8,
) -> Result<HidppMessage, ChannelError> {
    match completion {
        PendingRequestCompletion::Response(response) => {
            observation.complete(RequestOutcome::Succeeded);
            trace!(dev, feat, "hidpp response");
            Ok(response)
        }
        PendingRequestCompletion::WriteFailed(error) => {
            observation.complete(RequestOutcome::WriteFailed);
            trace!(dev, feat, error = ?error, "hidpp no response");
            Err(error)
        }
        PendingRequestCompletion::NoResponse => {
            observation.complete(RequestOutcome::NoResponse);
            trace!(dev, feat, error = ?ChannelError::NoResponse, "hidpp no response");
            Err(ChannelError::NoResponse)
        }
        PendingRequestCompletion::TimedOut => {
            observation.complete(RequestOutcome::TimedOut);
            trace!(dev, feat, error = ?ChannelError::Timeout, "hidpp no response");
            Err(ChannelError::Timeout)
        }
    }
}
