//! Implements basic messaging across HID and HID++ channels.
//!
//! This includes mapping incoming messages to previously sent requests. A
//! reply is matched to the oldest pending request whose predicate accepts it,
//! and every predicate keys on the report's first three bytes — device,
//! feature (or HID++1.0 sub id), function and software id (or register
//! address). Two requests sharing those bytes therefore get replies nothing on
//! the wire can tell apart, and a wireless receiver may answer them out of
//! order (a retransmitted radio packet completes after a later one). The
//! channel never lets that happen: a request whose key is already in flight
//! waits until that request is answered — or, when it timed out or was
//! cancelled unanswered, until its reply lands and is discarded or
//! [`STALE_REPLY_GRACE`] passes without one. That holds even for a request
//! that re-asks the abandoned one byte for byte — the same question does not
//! promise the same answer once a write has gone between them — unless the
//! caller says otherwise with [`AbandonedReply::AdoptIdentical`], which only
//! a query of immutable state may.

use std::{
    any::Any,
    collections::HashMap,
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use futures::{FutureExt, channel::oneshot, select, select_biased};
use openlogi_device_registry::UsbId;
use tracing::trace;

use crate::{
    nibble::U4,
    protocol::{DeviceIndex, v20},
    sync::lock,
};

mod error;
mod message;
mod observation;
mod pending;
mod raw;

#[cfg(test)]
pub(crate) mod mock;
#[cfg(test)]
mod tests;

pub use error::ChannelError;
pub use message::{
    HidppMessage, LONG_REPORT_ID, LONG_REPORT_LENGTH, SHORT_REPORT_ID, SHORT_REPORT_LENGTH,
    is_hidpp_report_id,
};
pub use observation::{ChannelObservation, ChannelObserver, ObservedReport, RequestOutcome};
pub use raw::{HidppReportSupport, RawHidChannel};

use message::CorrelationKey;
use observation::{RequestObservation, emit_report};
use pending::{PendingQueue, PendingRequest, PendingRequestCompletion, Resolution, finish_request};
use raw::supports_short_long_hidpp;

/// Largest *input* report on any node the channel opens. Logitech's
/// very-long HID++ lighting report (`0x12`) is 64 bytes, and the MX Creative
/// Keypad's grid-key and acknowledgement vendor PDUs (`0x13`) are 32.
const MAX_INPUT_REPORT_LENGTH: usize = 64;

/// Must cover the widest report any node carries, not only the 20-byte HID++
/// long message: the read thread cannot re-request a truncated report, so a
/// narrower buffer would hand listeners a frame that never existed.
const MAX_REPORT_LENGTH: usize = MAX_INPUT_REPORT_LENGTH;

/// Largest report [`HidppChannel::write_raw_report`] accepts, report ID
/// included: the MX Creative Keypad's image-write vendor report (`0x14`) is
/// 4095 bytes, the widest output report a HID descriptor on these nodes
/// declares. Outputs are bounded separately from inputs because no device
/// sends a report that wide, so the read buffer stays small.
const MAX_RAW_WRITE_LENGTH: usize = 4095;

/// The default time budget for a [`HidppChannel::send`] request: the report
/// write plus the wait for a matching response.
pub const SEND_RESPONSE_TIMEOUT: Duration = Duration::from_secs(5);

/// How often a read of a fixed answer is asked before it counts as failed. The
/// attempts together take as long as one request at [`SEND_RESPONSE_TIMEOUT`].
const FIXED_READ_ATTEMPTS: u32 = 4;

/// How long one read of a fixed answer waits before it is asked again.
///
/// A Bluetooth link drops single replies, and it loses requests sent while it
/// is still coming back. Waiting out the whole request timeout for one of them
/// delays a session by seconds although the device answers in milliseconds.
const FIXED_READ_ATTEMPT_TIMEOUT: Duration = Duration::from_millis(1250);

/// How long a request to a directly connected device keeps the next one back
/// while its reply is outstanding.
///
/// An MX Keys on Bluetooth answers only one of two requests that arrive
/// together, so sessions that start at the same moment kept costing each other
/// replies. It answers a lone request in about 45 ms. A device that does not
/// answer at all must not hold the others up for long, hence the limit.
const DIRECT_TURN_LIMIT: Duration = Duration::from_millis(200);

/// How long a request abandoned unanswered — timed out, or cancelled by an
/// outer deadline — keeps its reply header reserved. A reply that lands inside
/// this window is discarded; one that never comes frees the header when the
/// window closes. Without the reservation a late reply would answer the next
/// request with the same header, which nothing on the wire can distinguish.
///
/// One second covers the late replies seen in practice: a receiver answering a
/// register read a few hundred milliseconds after a tight probe budget gave up
/// on it. It is deliberately much shorter than [`SEND_RESPONSE_TIMEOUT`]: a
/// device that never answers costs the next same-header request one grace
/// window, not a whole timeout, and a reply later than the grace is as
/// unattributable as it always was.
///
/// The quarantine makes no exception of its own for a request that re-asks
/// the abandoned one byte for byte. The bytes say what was asked, not what
/// the answer is: a DPI read abandoned before its reply, a DPI write
/// acknowledged, and the read re-asked all fit inside one grace window, and
/// the first read's late reply would hand the re-ask the value from before
/// the write. A caller whose query cannot be changed by any write may opt in
/// with [`AbandonedReply::AdoptIdentical`].
pub const STALE_REPLY_GRACE: Duration = Duration::from_secs(1);

/// Policy for a reply still owed to an abandoned request with the same header.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AbandonedReply {
    /// Wait for it to land and be discarded, or for the grace to pass. The
    /// default, and the only safe choice for a query whose answer a write
    /// could have changed since the abandoned ask.
    #[default]
    Quarantine,
    /// Take it as this request's own answer, provided the abandoned request
    /// was byte-identical; the request goes out at once and is answered by
    /// whichever reply comes first, the other being discarded on arrival.
    /// The caller vouches that nothing can have changed the answer between
    /// the two asks — a lookup in a device's feature table, which is fixed
    /// for the life of the connection. A re-ask then costs no grace wait,
    /// which is what keeps a feature walk over a lossy link moving.
    AdoptIdentical,
}

type MessageListener = Arc<dyn Fn(HidppMessage, bool) + Send + Sync + 'static>;

/// The message listener path filters by construction: a report is only
/// delivered once it parses as HID++ and its correlation is settled. Raw
/// listeners see the wire's framing instead, which is how OpenLogi captures a
/// device's vendor PDUs — the MX Creative Keypad's `0x13` grid-key reports —
/// that share a node with the HID++ protocol and never parse as HID++
/// messages. (OpenLogi local addition.)
type RawReportListener = Arc<dyn Fn(&[u8]) + Send + Sync + 'static>;

/// One table row of a directly connected device: its answer, once read. Locked
/// while it is being read, so sessions that ask together share one read.
type TableRow = Arc<futures::lock::Mutex<Option<v20::Message>>>;

/// Removes a HID++ message listener when dropped.
pub struct MessageListenerGuard {
    message_listeners: Weak<Mutex<HashMap<u32, MessageListener>>>,
    hdl: u32,
}

impl Drop for MessageListenerGuard {
    fn drop(&mut self) {
        if let Some(message_listeners) = self.message_listeners.upgrade() {
            lock(&message_listeners).remove(&self.hdl);
        }
    }
}

/// Removes a raw report listener when dropped (OpenLogi local addition).
pub struct RawReportListenerGuard {
    raw_listeners: Weak<Mutex<HashMap<u32, RawReportListener>>>,
    hdl: u32,
}

impl Drop for RawReportListenerGuard {
    fn drop(&mut self) {
        if let Some(raw_listeners) = self.raw_listeners.upgrade() {
            lock(&raw_listeners).remove(&self.hdl);
        }
    }
}

/// A software id a request may carry: `1..=15`.
///
/// Id `0` is the wire's device-notification marker (event decoding treats
/// `software_id == 0` as "not a response"), so a request sent with it would
/// have its response indistinguishable from an event — made unrepresentable
/// here by construction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RequestSwId(U4);

impl RequestSwId {
    /// The id as a request software id, or `None` for the reserved id `0`.
    #[must_use]
    pub fn new(id: U4) -> Option<Self> {
        (id.to_lo() != 0).then_some(Self(id))
    }

    /// The nibble the wire carries.
    #[must_use]
    pub fn get(self) -> U4 {
        self.0
    }
}

/// One value instead of three cooperating fields (a rotate flag, the current
/// id, an optional lease): the triple admitted states the wire cannot mean —
/// rotation walking over ids other channels hold leases on, or a leased id
/// different from the id actually sent. Constructed whole, those states are
/// unrepresentable.
pub enum SwIdPolicy {
    /// Every request carries the same id.
    Fixed(RequestSwId),
    /// A fixed id held for the channel's lifetime, so concurrent opens of one
    /// HID node never share a correlation id. The `lease` is whatever the
    /// allocator hands out to back it — an entry in a table, an OS file lock —
    /// and is dropped with the policy, which is when the id goes back.
    /// (OpenLogi local addition.)
    Leased {
        /// The leased id every request carries.
        id: RequestSwId,
        /// Owns the lease; dropping it returns the id to the allocator.
        lease: Box<dyn Any + Send + Sync>,
    },
}

impl SwIdPolicy {
    pub(crate) fn request_sw_ids(&self) -> RequestSwIds {
        match self {
            Self::Fixed(id) | Self::Leased { id, .. } => RequestSwIds::only(*id),
        }
    }
}

impl Default for SwIdPolicy {
    /// Fixed id `1`, matching the protocol's conventional default.
    fn default() -> Self {
        Self::Fixed(RequestSwId(U4::from_lo(0x01)))
    }
}

/// A response echoes the software id of its request. A response with a
/// nonzero id outside this set therefore answers a request that another
/// client sent: another application, or another OpenLogi channel to the same
/// HID node. [`crate::feature::EventSource`] uses this set to keep such a
/// response, and to drop every response that this channel may have asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RequestSwIds(u16);

impl RequestSwIds {
    fn only(id: RequestSwId) -> Self {
        Self(1 << id.get().to_lo())
    }

    /// Always `false` for the notification id `0`, which no request carries.
    pub(crate) fn contains(self, id: U4) -> bool {
        self.0 & (1 << id.to_lo()) != 0
    }
}

/// Represents a HID communication channel supporting HID++.
pub struct HidppChannel {
    /// Supported HID++ report widths.
    pub report_support: HidppReportSupport,

    /// The vendor ID of the connected HID device.
    pub vendor_id: u16,

    /// The product ID of the connected HID device.
    pub product_id: u16,

    raw_channel: Arc<dyn RawHidChannel>,

    observer: Option<Arc<dyn ChannelObserver>>,

    /// This must remain after `raw_channel`: fields drop in declaration order,
    /// so the final lease is returned only after channel shutdown has joined
    /// the read thread and released the raw transport.
    sw_id_policy: SwIdPolicy,

    pending_messages: Arc<Mutex<PendingQueue>>,

    /// Held by the request a directly connected device is answering (see
    /// [`DIRECT_TURN_LIMIT`]).
    direct_turns: futures::lock::Mutex<()>,

    /// The table rows read from a directly connected device (see
    /// [`Self::send_v20_table_read`]).
    table_rows: Mutex<HashMap<v20::Message, TableRow>>,

    pending_message_id: AtomicU64,

    message_listeners: Arc<Mutex<HashMap<u32, MessageListener>>>,

    raw_listeners: Arc<Mutex<HashMap<u32, RawReportListener>>>,

    /// A counter, not a random draw: a handle is only ever a key into either
    /// listener table, so counting up is collision-free by construction where
    /// drawing needed a retry loop to be merely unlikely.
    next_listener_hdl: AtomicU32,

    read_thread_close: Option<oneshot::Sender<()>>,

    /// Should be joined after signaling [`Self::read_thread_close`].
    read_thread_hdl: Option<JoinHandle<()>>,
}

impl Drop for HidppChannel {
    fn drop(&mut self) {
        if let Some(read_thread_close) = self.read_thread_close.take() {
            // This only fails if the read thread, which owns the receiving end, is
            // already stopped, so we can ignore the error here.
            let _ = read_thread_close.send(());
        }

        if let Some(read_thread_hdl) = self.read_thread_hdl.take() {
            // Joining is not politeness: together with the subsequent
            // `raw_channel` field drop, it makes the OS handle close before the
            // software-id lease is returned. A caller can therefore drop a
            // channel and reopen the same node without overlapping lifetimes.
            #[expect(
                clippy::unwrap_used,
                reason = "propagate a read-thread panic instead of ignoring a crashed background worker"
            )]
            read_thread_hdl.join().unwrap();
        }
    }
}

impl HidppChannel {
    /// The connected device's USB vendor and product identity.
    #[must_use]
    pub const fn usb_id(&self) -> UsbId {
        UsbId {
            vendor: self.vendor_id,
            product: self.product_id,
        }
    }

    /// Reads run on a thread this owns, joined on drop — so the underlying OS
    /// handle is closed by the time a dropped channel's `drop` returns. Callers
    /// that reopen the same node right after closing one depend on that.
    pub async fn from_raw_channel(raw: impl RawHidChannel) -> Result<Self, ChannelError> {
        Self::from_raw_channel_inner(raw, None).await
    }

    /// Observation is best enabled at construction so incoming reports cannot
    /// race observer installation.
    pub async fn from_raw_channel_with_observer(
        raw: impl RawHidChannel,
        observer: Arc<dyn ChannelObserver>,
    ) -> Result<Self, ChannelError> {
        Self::from_raw_channel_inner(raw, Some(observer)).await
    }

    async fn from_raw_channel_inner(
        raw: impl RawHidChannel,
        observer: Option<Arc<dyn ChannelObserver>>,
    ) -> Result<Self, ChannelError> {
        let report_support = supports_short_long_hidpp(&raw).await?;

        let raw_channel_rc = Arc::new(raw);
        let pending_messages_rc = Arc::new(Mutex::new(PendingQueue::default()));
        let message_listeners_rc = Arc::new(Mutex::new(HashMap::<u32, MessageListener>::new()));
        let raw_listeners_rc = Arc::new(Mutex::new(HashMap::<u32, RawReportListener>::new()));

        let (close_sender, close_receiver) = oneshot::channel::<()>();

        let read_thread_hdl = thread::spawn({
            let raw_channel = Arc::clone(&raw_channel_rc);
            let pending_messages = Arc::clone(&pending_messages_rc);
            let message_listeners = Arc::clone(&message_listeners_rc);
            let raw_listeners = Arc::clone(&raw_listeners_rc);
            let observer = observer.clone();

            move || {
                futures::executor::block_on(read_loop(
                    &*raw_channel,
                    &pending_messages,
                    &message_listeners,
                    &raw_listeners,
                    observer.as_deref(),
                    close_receiver,
                ));
            }
        });

        Ok(Self {
            report_support,
            vendor_id: raw_channel_rc.vendor_id(),
            product_id: raw_channel_rc.product_id(),
            raw_channel: raw_channel_rc,
            observer,
            sw_id_policy: SwIdPolicy::default(),
            pending_messages: pending_messages_rc,
            direct_turns: futures::lock::Mutex::new(()),
            table_rows: Mutex::default(),
            pending_message_id: AtomicU64::new(1),
            next_listener_hdl: AtomicU32::new(1),
            message_listeners: message_listeners_rc,
            raw_listeners: raw_listeners_rc,
            read_thread_close: Some(close_sender),
            read_thread_hdl: Some(read_thread_hdl),
        })
    }

    /// Whether the underlying HID transport still reports a live connection.
    pub fn is_connected(&self) -> bool {
        self.raw_channel.is_connected()
    }

    /// `&mut self` on purpose: the policy is decided while the channel is
    /// still exclusively owned (right after opening, before it is shared), so
    /// no request can race a policy change. Replacing a [`SwIdPolicy::Leased`]
    /// policy returns its lease before this method returns. The channel's final
    /// lease is returned only after its read thread and raw transport stop.
    pub fn set_sw_id_policy(&mut self, policy: SwIdPolicy) {
        self.sw_id_policy = policy;
    }

    /// The software id held by this channel's policy.
    pub fn get_sw_id(&self) -> U4 {
        match &self.sw_id_policy {
            SwIdPolicy::Fixed(id) | SwIdPolicy::Leased { id, .. } => id.get(),
        }
    }

    /// The value stays correct for as long as the channel is shared: only
    /// [`Self::set_sw_id_policy`] changes the policy, and it needs `&mut self`,
    /// which no holder of an `Arc<HidppChannel>` can get while a feature keeps
    /// its own clone.
    pub(crate) fn request_sw_ids(&self) -> RequestSwIds {
        self.sw_id_policy.request_sw_ids()
    }

    /// Checks whether the channel supports the given HID++ message.
    pub fn supports_msg(&self, msg: &HidppMessage) -> bool {
        match msg {
            HidppMessage::Short(_) => self.report_support.supports_short(),
            HidppMessage::Long(_) => self.report_support.supports_long(),
        }
    }

    /// A device may expose only the long HID++ report (e.g. a
    /// Bluetooth-LE-direct mouse on macOS, where `IOHIDDeviceSetReport` rejects
    /// the short report). It answers with a long report, which still matches the
    /// request by header.
    ///
    /// (OpenLogi local addition — candidate for upstreaming.)
    fn normalize_outgoing(&self, msg: HidppMessage) -> HidppMessage {
        match msg {
            HidppMessage::Short(_) if self.report_support == HidppReportSupport::Long => {
                msg.widened()
            }
            other => other,
        }
    }

    /// Sends a HID++ message across the channel and waits for a response.
    ///
    /// The whole request — the report write plus the wait for a matching
    /// response — is bounded by [`SEND_RESPONSE_TIMEOUT`].
    pub async fn send(
        &self,
        msg: HidppMessage,
        response_predicate: impl Fn(&HidppMessage) -> bool + Send + 'static,
    ) -> Result<HidppMessage, ChannelError> {
        self.send_with_timeout(msg, response_predicate, SEND_RESPONSE_TIMEOUT)
            .await
    }

    /// `timeout` bounds the whole request — the report write plus the wait for a
    /// matching response. A response that still arrives later reaches message
    /// listeners as an unmatched message.
    ///
    /// A request whose header is already in flight goes out only once that
    /// request is answered or, if it was abandoned unanswered, once its reply is
    /// discarded or [`STALE_REPLY_GRACE`] has passed. The wait counts against
    /// `timeout`. A query of immutable state can adopt that reply instead through
    /// [`Self::send_with`].
    ///
    /// [`SEND_RESPONSE_TIMEOUT`] suits requests to a device that may be asleep.
    /// Requests that should fail faster — e.g. probing a receiver that answers
    /// immediately or not at all — can pass a tighter budget.
    pub async fn send_with_timeout(
        &self,
        msg: HidppMessage,
        response_predicate: impl Fn(&HidppMessage) -> bool + Send + 'static,
        timeout: Duration,
    ) -> Result<HidppMessage, ChannelError> {
        self.send_with(msg, response_predicate, timeout, AbandonedReply::Quarantine)
            .await
    }

    /// Only a query whose answer no write can change should pass
    /// [`AbandonedReply::AdoptIdentical`].
    pub async fn send_with(
        &self,
        msg: HidppMessage,
        response_predicate: impl Fn(&HidppMessage) -> bool + Send + 'static,
        timeout: Duration,
        abandoned: AbandonedReply,
    ) -> Result<HidppMessage, ChannelError> {
        let msg = self.normalize_outgoing(msg);
        if !self.supports_msg(&msg) {
            return Err(ChannelError::MessageTypeNotSupported);
        }

        // Off by default; `OPENLOGI_LOG=hidpp=trace`.
        let CorrelationKey {
            device: dev,
            feature: feat,
            function: func,
        } = msg.header();
        trace!(dev = dev.get(), feat, func, "hidpp request");

        let pending_id = self.pending_message_id.fetch_add(1, Ordering::SeqCst);
        let observation = RequestObservation::new(self.observer.as_deref(), pending_id);

        // The deadline covers the wait for an identical in-flight header and
        // the write as well: `write_report` has no bounded-time contract of its
        // own, so a wedged device could otherwise park `send` forever before
        // the response wait even starts.
        let completion = {
            let mut request = std::pin::pin!(
                async move {
                    let mut pending_request = PendingRequest::register_when_key_free(
                        pending_id,
                        Arc::clone(&self.pending_messages),
                        msg,
                        abandoned,
                        response_predicate,
                    )
                    .await;
                    let turn = match self.turn_to_send(&mut pending_request, dev).await {
                        Turn::Send(turn) => turn,
                        Turn::Answered(reply) => return PendingRequestCompletion::from(reply),
                    };
                    if let Err(error) = self.write_hidpp_report(msg, Some(pending_id)).await {
                        // Dropping the request abandons it as a timeout would;
                        // `PendingQueue::abandon` says why a failed write still
                        // leaves its header reserved.
                        return PendingRequestCompletion::WriteFailed(error);
                    }
                    receive_in_turn(&mut pending_request, turn).await.into()
                }
                .fuse()
            );

            select! {
                completion = request => completion,
                () = futures_timer::Delay::new(timeout).fuse() => PendingRequestCompletion::TimedOut,
            }
        };

        finish_request(completion, observation, dev.get(), feat)
    }

    /// [`Self::send`] for a read whose answer is fixed for the life of the
    /// connection. An unanswered attempt is asked again soon instead of using
    /// up the whole request timeout, and a late reply to an earlier one counts
    /// as the answer.
    pub(crate) async fn send_fixed_read(
        &self,
        msg: HidppMessage,
        response_predicate: impl Fn(&HidppMessage) -> bool + Copy + Send + 'static,
    ) -> Result<HidppMessage, ChannelError> {
        let mut attempt = 1;
        loop {
            let outcome = self
                .send_with(
                    msg,
                    response_predicate,
                    FIXED_READ_ATTEMPT_TIMEOUT,
                    AbandonedReply::AdoptIdentical,
                )
                .await;
            match outcome {
                Err(ChannelError::Timeout) if attempt < FIXED_READ_ATTEMPTS => attempt += 1,
                outcome => return outcome,
            }
        }
    }

    /// Sends a HID++ message without timing out its transport write, then
    /// waits at most `response_timeout` for a matching response.
    ///
    /// This ordering is for an owner that must know the native write has
    /// completed before issuing a later request such as rollback. A native HID
    /// implementation may keep a write alive after its Rust future is dropped,
    /// so timing out and discarding that future cannot guarantee wire order.
    ///
    /// The caller **must drive this future to completion**, even after its own
    /// requester has cancelled or exceeded a deadline. Requester deadlines
    /// belong outside the task that owns this future and should only signal
    /// that owner. A wedged native write cannot honestly be bounded without a
    /// transport-level cancellation or completion guarantee.
    ///
    /// Response matching and pending-request cleanup follow
    /// [`Self::send_with_timeout`].
    pub async fn send_write_through(
        &self,
        msg: HidppMessage,
        response_predicate: impl Fn(&HidppMessage) -> bool + Send + 'static,
        response_timeout: Duration,
    ) -> Result<HidppMessage, ChannelError> {
        self.send_write_through_until(msg, response_predicate, async move {
            futures_timer::Delay::new(response_timeout).await;
        })
        .await
    }

    /// Drains the native write, then waits for a response until `response_deadline`
    /// resolves. That signal returns [`ChannelError::Timeout`] without cancelling
    /// an accepted write. The caller must drive this future to completion.
    pub async fn send_write_through_until(
        &self,
        msg: HidppMessage,
        response_predicate: impl Fn(&HidppMessage) -> bool + Send + 'static,
        response_deadline: impl Future<Output = ()>,
    ) -> Result<HidppMessage, ChannelError> {
        let msg = self.normalize_outgoing(msg);
        if !self.supports_msg(&msg) {
            return Err(ChannelError::MessageTypeNotSupported);
        }

        let CorrelationKey {
            device: dev,
            feature: feat,
            function: func,
        } = msg.header();
        trace!(dev = dev.get(), feat, func, "hidpp request");

        let pending_id = self.pending_message_id.fetch_add(1, Ordering::SeqCst);
        let observation = RequestObservation::new(self.observer.as_deref(), pending_id);
        let mut pending_request = PendingRequest::register_when_key_free(
            pending_id,
            Arc::clone(&self.pending_messages),
            msg,
            AbandonedReply::Quarantine,
            response_predicate,
        )
        .await;

        let completion = match self.turn_to_send(&mut pending_request, dev).await {
            Turn::Answered(reply) => reply.into(),
            Turn::Send(turn) => {
                if let Err(error) = self.write_hidpp_report(msg, Some(pending_id)).await {
                    PendingRequestCompletion::WriteFailed(error)
                } else {
                    let mut response =
                        std::pin::pin!(receive_in_turn(&mut pending_request, turn).fuse());
                    let mut deadline = std::pin::pin!(response_deadline.fuse());
                    select! {
                        response = response => response.into(),
                        () = deadline => PendingRequestCompletion::TimedOut,
                    }
                }
            }
        };
        drop(pending_request);

        finish_request(completion, observation, dev.get(), feat)
    }

    /// Sends a HID++ message across the channel without waiting for a response.
    pub async fn send_and_forget(&self, msg: HidppMessage) -> Result<(), ChannelError> {
        let msg = self.normalize_outgoing(msg);
        if !self.supports_msg(&msg) {
            return Err(ChannelError::MessageTypeNotSupported);
        }

        let _turn = self.direct_turn(msg.header().device).await;
        self.write_hidpp_report(msg, None).await
    }

    /// The entry for the table row that `request` reads, or `None` when the
    /// device is not connected directly.
    pub(crate) fn table_row(&self, request: v20::Message) -> Option<TableRow> {
        (request.header().device_index == DeviceIndex::DIRECT)
            .then(|| Arc::clone(lock(&self.table_rows).entry(request).or_default()))
    }

    /// Waits until no other request to a directly connected device is waiting
    /// for its reply, for [`DIRECT_TURN_LIMIT`] per request ahead at most.
    /// Requests through a receiver do not take turns.
    async fn direct_turn(&self, device_index: DeviceIndex) -> Option<DirectTurn<'_>> {
        if device_index == DeviceIndex::DIRECT {
            Some(self.direct_turns.lock().await)
        } else {
            None
        }
    }

    /// Waits for the turn of the registered `request` and counts it as sent.
    ///
    /// A request that adopted replies can be answered by one of them while it
    /// waits. It is then not sent: its own reply would land with nobody waiting
    /// for it, and could answer the next request with the same header.
    async fn turn_to_send(
        &self,
        request: &mut PendingRequest,
        device_index: DeviceIndex,
    ) -> Turn<'_> {
        let turn = {
            let mut reply = std::pin::pin!(request.receive().fuse());
            let mut turn = std::pin::pin!(self.direct_turn(device_index).fuse());
            select_biased! {
                reply = reply => return Turn::Answered(reply),
                turn = turn => turn,
            }
        };
        if request.begin_send() {
            Turn::Send(turn)
        } else {
            Turn::Answered(request.receive().await)
        }
    }

    async fn write_hidpp_report(
        &self,
        msg: HidppMessage,
        request_id: Option<u64>,
    ) -> Result<(), ChannelError> {
        let mut buf = [0u8; LONG_REPORT_LENGTH];
        let len = msg.write_raw(&mut buf);
        emit_report(self.observer.as_deref(), &buf[..len], |report| {
            ChannelObservation::OutgoingReport { request_id, report }
        });
        self.raw_channel
            .write_report(&buf[..len])
            .await
            .map(|_| ())
            .map_err(ChannelError::Implementation)
    }

    /// Reports must contain `1..=4095` bytes, including their report ID. This is
    /// intended for report widths that [`HidppMessage`] cannot represent: the
    /// 64-byte `0x12` lighting frame, and the keypad's 4095-byte `0x14` image
    /// write. The operation is bounded by [`SEND_RESPONSE_TIMEOUT`] and returns
    /// the exact byte count reported by the transport.
    pub async fn write_raw_report(&self, report: &[u8]) -> Result<usize, ChannelError> {
        self.write_raw_report_with_timeout(report, SEND_RESPONSE_TIMEOUT)
            .await
    }

    async fn write_raw_report_with_timeout(
        &self,
        report: &[u8],
        timeout: Duration,
    ) -> Result<usize, ChannelError> {
        if !(1..=MAX_RAW_WRITE_LENGTH).contains(&report.len()) {
            return Err(ChannelError::InvalidRawReportLength(report.len()));
        }

        emit_report(self.observer.as_deref(), report, |report| {
            ChannelObservation::OutgoingReport {
                request_id: None,
                report,
            }
        });
        let mut write = std::pin::pin!(self.raw_channel.write_report(report).fuse());
        select! {
            result = write => result.map_err(ChannelError::Implementation),
            () = futures_timer::Delay::new(timeout).fuse() => Err(ChannelError::Timeout),
        }
    }

    /// Registers a listener for every incoming message and returns its handle.
    pub fn add_msg_listener(
        &self,
        listener: impl Fn(HidppMessage, bool) + Send + Sync + 'static,
    ) -> u32 {
        let hdl = self.next_listener_hdl.fetch_add(1, Ordering::Relaxed);
        lock(&self.message_listeners).insert(hdl, Arc::new(listener));
        hdl
    }

    /// The listener is removed when the returned guard is dropped.
    pub fn add_msg_listener_guarded(
        &self,
        listener: impl Fn(HidppMessage, bool) + Send + Sync + 'static,
    ) -> MessageListenerGuard {
        let hdl = self.add_msg_listener(listener);
        MessageListenerGuard {
            message_listeners: Arc::downgrade(&self.message_listeners),
            hdl,
        }
    }

    /// Registers a listener for every raw report, whatever its protocol, and
    /// returns its handle.
    pub fn add_raw_report_listener(&self, listener: impl Fn(&[u8]) + Send + Sync + 'static) -> u32 {
        let hdl = self.next_listener_hdl.fetch_add(1, Ordering::Relaxed);
        lock(&self.raw_listeners).insert(hdl, Arc::new(listener));
        hdl
    }

    /// The listener is removed when the returned guard is dropped.
    pub fn add_raw_report_listener_guarded(
        &self,
        listener: impl Fn(&[u8]) + Send + Sync + 'static,
    ) -> RawReportListenerGuard {
        let hdl = self.add_raw_report_listener(listener);
        RawReportListenerGuard {
            raw_listeners: Arc::downgrade(&self.raw_listeners),
            hdl,
        }
    }
}

/// The exclusive turn of one request to a directly connected device.
type DirectTurn<'a> = futures::lock::MutexGuard<'a, ()>;

/// What comes next for a registered request, from
/// [`HidppChannel::turn_to_send`].
enum Turn<'a> {
    /// It is written now, holding the turn if its device takes them.
    Send(Option<DirectTurn<'a>>),
    /// A reply it adopted already answered it.
    Answered(Option<HidppMessage>),
}

/// Waits for the reply to `request`, giving up `turn` once it lands or after
/// [`DIRECT_TURN_LIMIT`], whichever is first.
async fn receive_in_turn(
    request: &mut PendingRequest,
    turn: Option<DirectTurn<'_>>,
) -> Option<HidppMessage> {
    let mut reply = std::pin::pin!(request.receive().fuse());
    if let Some(turn) = turn {
        select! {
            reply = reply => return reply,
            () = futures_timer::Delay::new(DIRECT_TURN_LIMIT).fuse() => drop(turn),
        }
    }
    reply.await
}

/// `read_report` is always raced against `close` so a transport that parks
/// forever on a dead device still lets the channel shut down — see
/// [`RawHidChannel::read_report`].
async fn read_loop(
    raw_channel: &dyn RawHidChannel,
    pending_messages: &Mutex<PendingQueue>,
    message_listeners: &Mutex<HashMap<u32, MessageListener>>,
    raw_listeners: &Mutex<HashMap<u32, RawReportListener>>,
    observer: Option<&dyn ChannelObserver>,
    mut close: oneshot::Receiver<()>,
) {
    let mut buf = [0u8; MAX_REPORT_LENGTH];

    loop {
        let res = select! {
            _ = close => break,
            res = raw_channel.read_report(&mut buf).fuse() => res,
        };

        let len = match res {
            Ok(len) => len,
            Err(error) => {
                // A silently erroring handle is indistinguishable from a deaf
                // one without this line.
                trace!(?error, "read_report error");
                continue;
            }
        };

        // Raw listeners get the report as the wire framed it, before any parse
        // or correlation decision — their whole purpose is to capture protocols
        // this channel deliberately skips past.
        let listeners: Vec<_> = lock(raw_listeners).values().cloned().collect();
        for listener in listeners {
            listener(&buf[..len]);
        }

        let Some(msg) = HidppMessage::read_raw(&buf[..len]) else {
            // Only a HID++ report ID can be malformed here: any other ID
            // belongs to a protocol sharing this node — Logitech DJ on a
            // Unifying receiver — and is foreign traffic, not broken HID++.
            let foreign = buf[..len]
                .first()
                .is_some_and(|id| !is_hidpp_report_id(*id));
            emit_report(observer, &buf[..len], |report| {
                if foreign {
                    ChannelObservation::ForeignIncomingReport { report }
                } else {
                    ChannelObservation::MalformedIncomingReport { report }
                }
            });
            trace!(
                len,
                foreign,
                payload = format_args!("{:02x?}", &buf[..len.min(16)]),
                "report not HID++ — dropped"
            );
            continue;
        };

        let (resolution, pending_count) = {
            let mut queue = lock(pending_messages);
            let pending_count = queue.in_flight_count();
            (queue.resolve(msg, Instant::now()), pending_count)
        };
        let matched_id = match resolution {
            Resolution::Answered(id) => Some(id),
            Resolution::Discarded | Resolution::Unmatched => None,
        };
        let stale = resolution == Resolution::Discarded;

        emit_report(observer, &buf[..len], |report| {
            ChannelObservation::IncomingReport {
                request_id: matched_id,
                report,
            }
        });

        trace!(
            len,
            matched = matched_id.is_some(),
            stale,
            pending_count,
            payload = format_args!("{:02x?}", &buf[..len.min(16)]),
            "raw report received"
        );

        // Collected before dispatch so a listener may add or remove listeners
        // without deadlocking on the lock it is being called under.
        let listeners: Vec<_> = lock(message_listeners).values().cloned().collect();
        for listener in listeners {
            listener(msg, matched_id.is_some());
        }
    }
}
