use std::collections::{HashMap, VecDeque};
use std::error::Error;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use hidpp::channel::RawHidChannel;
use openlogi_fixture::{HidCassette, ReportSupport, RequestMatch, format_hex};
use tokio::sync::mpsc;

use crate::backend::{BackendError, RawWriter};

use super::barrier::{
    ReplayResponseBarrier, ReplayWriteBarrier, RequestKey, ResponseGates, WriteCompletionGates,
};
use super::slots::ReceiverSlots;
use super::{ReceiverSlot, ReceiverSlotState, ReplayError};

type Responder = Arc<dyn Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync>;

impl RequestKey {
    fn description(&self) -> String {
        match self {
            Self::Exact(bytes) => format!("exact:{}", format_hex(bytes)),
            Self::Hidpp20(bytes) => format!("hidpp20:{}", format_hex(bytes)),
        }
    }
}

struct PendingExchange {
    key: RequestKey,
    response: Option<Vec<u8>>,
    required: bool,
    consumed: bool,
}

struct CassetteRuntime {
    exchanges: Vec<PendingExchange>,
    queues: HashMap<RequestKey, VecDeque<usize>>,
    unmatched: Vec<ReplayMismatch>,
    receiver_slots: ReceiverSlots,
    slot_state_errors: Vec<ReplayError>,
}

pub(super) struct CassetteState {
    runtime: Mutex<CassetteRuntime>,
}

impl CassetteState {
    pub(super) fn new(cassette: HidCassette) -> Result<Arc<Self>, ReplayError> {
        cassette.validate()?;
        let mut queues: HashMap<_, VecDeque<_>> = HashMap::new();
        let exchanges = cassette
            .exchanges
            .into_iter()
            .enumerate()
            .map(|(index, exchange)| {
                let key = RequestKey::from_exchange(exchange.request_match, &exchange.request);
                queues.entry(key.clone()).or_default().push_back(index);
                PendingExchange {
                    key,
                    response: exchange.response,
                    required: exchange.required,
                    consumed: false,
                }
            })
            .collect();
        Ok(Arc::new(Self {
            runtime: Mutex::new(CassetteRuntime {
                exchanges,
                queues,
                unmatched: Vec::new(),
                receiver_slots: ReceiverSlots::default(),
                slot_state_errors: Vec::new(),
            }),
        }))
    }

    pub(super) fn declare_slots(&self, slots: Vec<ReceiverSlot>) -> Result<(), ReplayError> {
        self.runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .receiver_slots
            .declare(slots)
    }

    pub(super) fn set_slot(&self, slot: u8, state: ReceiverSlotState) -> Result<(), ReplayError> {
        self.runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .receiver_slots
            .set(slot, state)
    }

    pub(super) fn slot(&self, slot: u8) -> Result<ReceiverSlotState, ReplayError> {
        self.runtime
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .receiver_slots
            .get(slot)
    }

    pub(super) fn validate_report(&self, report: &[u8]) -> Result<(), ReplayError> {
        let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
        runtime.validate_slot_state(None, report)
    }

    fn respond(&self, actual: &[u8]) -> Result<Option<Vec<u8>>, ReplayError> {
        let normalized = RequestMatch::Hidpp20.request_key(actual);
        let exact = RequestKey::Exact(actual.to_vec());
        let hidpp20 = RequestKey::Hidpp20(normalized.clone());
        let mut runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
        let matched = runtime
            .queues
            .get(&exact)
            .and_then(VecDeque::front)
            .map(|&index| (index, RequestMatch::Exact))
            .or_else(|| {
                runtime
                    .queues
                    .get(&hidpp20)
                    .and_then(VecDeque::front)
                    .map(|&index| (index, RequestMatch::Hidpp20))
            });
        let Some((index, request_match)) = matched else {
            let mismatch = ReplayMismatch {
                actual: format_hex(actual),
                normalized: format_hex(&normalized),
            };
            runtime.unmatched.push(mismatch.clone());
            return Err(ReplayError::UnmatchedRequest {
                actual: mismatch.actual,
                normalized: mismatch.normalized,
            });
        };
        let exchange = &runtime.exchanges[index];
        let mut response = exchange.response.clone();
        if request_match == RequestMatch::Hidpp20
            && let Some(response) = response.as_mut()
        {
            rebind_software_id(response, actual[3] & 0x0f);
        }
        if let Some(response) = &response {
            runtime.validate_slot_state(Some(actual), response)?;
        }
        // Validation and consumption share the slot-state lock. A rejected
        // response remains at the head of its queue for a later valid state.
        runtime
            .queues
            .get_mut(&RequestKey::from_exchange(request_match, actual))
            .and_then(VecDeque::pop_front);
        runtime.exchanges[index].consumed = true;
        Ok(response)
    }

    pub(super) fn completion(&self, written_reports: Vec<Vec<u8>>) -> ReplayCompletion {
        let runtime = self.runtime.lock().unwrap_or_else(PoisonError::into_inner);
        let unconsumed_required = runtime
            .exchanges
            .iter()
            .filter(|exchange| exchange.required && !exchange.consumed)
            .map(|exchange| exchange.key.description())
            .collect();
        let consumed_optional = runtime
            .exchanges
            .iter()
            .filter(|exchange| !exchange.required && exchange.consumed)
            .count();
        let unused_optional = runtime
            .exchanges
            .iter()
            .filter(|exchange| !exchange.required && !exchange.consumed)
            .count();
        ReplayCompletion {
            written_reports,
            unmatched_requests: runtime.unmatched.clone(),
            slot_state_errors: runtime.slot_state_errors.clone(),
            unconsumed_required,
            consumed_optional,
            unused_optional,
            channel_open_count: 0,
        }
    }
}

impl CassetteRuntime {
    fn validate_slot_state(
        &mut self,
        request: Option<&[u8]>,
        report: &[u8],
    ) -> Result<(), ReplayError> {
        self.receiver_slots
            .validate(request, report)
            .inspect_err(|error| {
                self.slot_state_errors.push(error.clone());
            })
    }
}

fn rebind_software_id(response: &mut [u8], software_id: u8) {
    if response[2] == 0xff {
        response[4] = response[4] & 0xf0 | software_id;
    } else {
        response[3] = response[3] & 0xf0 | software_id;
    }
}

/// One outgoing report that did not match a pending cassette exchange.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayMismatch {
    /// Exact outgoing bytes as lowercase hex.
    pub actual: String,
    /// HID++ 2.0 candidate key with only the software-ID nibble cleared.
    pub normalized: String,
}

/// Current cassette consumption and write-capture state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplayCompletion {
    /// Every report written through the channel, in observed order.
    pub written_reports: Vec<Vec<u8>>,
    /// Outgoing reports that matched no pending exchange.
    pub unmatched_requests: Vec<ReplayMismatch>,
    /// Rejected evidence contradicting explicit receiver-slot state.
    ///
    /// These diagnostics remain even after recovery consumes the queued exchange.
    pub slot_state_errors: Vec<ReplayError>,
    /// Required normalized request keys that remain unused.
    pub unconsumed_required: Vec<String>,
    /// Number of optional exchanges that were consumed.
    pub consumed_optional: usize,
    /// Number of optional exchanges that remain unused.
    pub unused_optional: usize,
    /// Number of times a replay backend opened this logical channel.
    ///
    /// Standalone [`ReplayRawHidChannel`] handles report zero because no
    /// backend open occurred.
    pub channel_open_count: usize,
}

impl ReplayCompletion {
    /// Whether no replay contract failed and every required exchange was consumed.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.unmatched_requests.is_empty()
            && self.slot_state_errors.is_empty()
            && self.unconsumed_required.is_empty()
    }

    /// Fail with the remaining required request keys when replay is incomplete.
    pub fn require_complete(&self) -> Result<(), ReplayError> {
        if let Some(error) = self.slot_state_errors.first() {
            return Err(error.clone());
        }
        if let Some(mismatch) = self.unmatched_requests.first() {
            return Err(ReplayError::UnmatchedRequest {
                actual: mismatch.actual.clone(),
                normalized: mismatch.normalized.clone(),
            });
        }
        if self.unconsumed_required.is_empty() {
            Ok(())
        } else {
            Err(ReplayError::UnconsumedExchanges {
                requests: self.unconsumed_required.clone(),
            })
        }
    }
}

/// Inspection and connection control for a [`ReplayRawHidChannel`].
#[derive(Clone)]
pub struct ReplayChannelHandle {
    cassette: Option<Arc<CassetteState>>,
    written: Arc<Mutex<Vec<Vec<u8>>>>,
    connected: Arc<AtomicBool>,
    response_gates: Arc<ResponseGates>,
    write_completion_gates: Arc<WriteCompletionGates>,
}

impl ReplayChannelHandle {
    pub(super) fn from_parts(
        cassette: Arc<CassetteState>,
        written: Arc<Mutex<Vec<Vec<u8>>>>,
        connected: Arc<AtomicBool>,
        response_gates: Arc<ResponseGates>,
        write_completion_gates: Arc<WriteCompletionGates>,
    ) -> Self {
        Self {
            cassette: Some(cassette),
            written,
            connected,
            response_gates,
            write_completion_gates,
        }
    }

    /// Hold the next matching response on this channel lifetime. This uses
    /// the same response barrier as [`super::ReplayBackend`], including on
    /// dynamic scripted channels that have no cassette topology.
    #[must_use]
    pub fn hold_next_response(
        &self,
        request_match: RequestMatch,
        request: &[u8],
    ) -> ReplayResponseBarrier {
        self.response_gates.hold(request_match, request)
    }

    /// Hold the completion of the next matching raw write after the transport
    /// accepts its report. This models a native write that keeps running after
    /// a caller drops its Rust future.
    #[must_use]
    pub fn hold_next_write_completion(
        &self,
        request_match: RequestMatch,
        request: &[u8],
    ) -> ReplayWriteBarrier {
        self.write_completion_gates.hold(request_match, request)
    }

    /// Every report written through this logical channel.
    #[must_use]
    pub fn written_reports(&self) -> Vec<Vec<u8>> {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Current strict cassette consumption and diagnostics.
    #[must_use]
    pub fn completion(&self) -> ReplayCompletion {
        self.cassette.as_ref().map_or_else(
            || ReplayCompletion {
                written_reports: self.written_reports(),
                unmatched_requests: Vec::new(),
                slot_state_errors: Vec::new(),
                unconsumed_required: Vec::new(),
                consumed_optional: 0,
                unused_optional: 0,
                channel_open_count: 0,
            },
            |cassette| cassette.completion(self.written_reports()),
        )
    }

    /// Fail unless every required exchange was consumed without a mismatch.
    pub fn require_complete(&self) -> Result<(), ReplayError> {
        self.completion().require_complete()
    }

    /// Change whether this channel lifetime accepts further writes.
    pub fn set_connection(&self, connection: super::ChannelConnection) {
        self.connected.store(
            connection == super::ChannelConnection::Connected,
            Ordering::SeqCst,
        );
    }
}

/// Shared cassette state and transport metadata for one channel lifetime.
pub(super) struct ReplayChannelParts {
    pub(super) vendor_id: u16,
    pub(super) product_id: u16,
    pub(super) report_support: ReportSupport,
    pub(super) cassette: Arc<CassetteState>,
    pub(super) written: Arc<Mutex<Vec<Vec<u8>>>>,
    pub(super) connected: Arc<AtomicBool>,
    pub(super) response_gates: Arc<ResponseGates>,
    pub(super) write_completion_gates: Arc<WriteCompletionGates>,
}

/// A strict cassette-backed implementation of the production raw HID contract.
pub struct ReplayRawHidChannel {
    vendor_id: u16,
    product_id: u16,
    report_support: ReportSupport,
    incoming_tx: mpsc::UnboundedSender<Vec<u8>>,
    incoming_rx: tokio::sync::Mutex<mpsc::UnboundedReceiver<Vec<u8>>>,
    written: Arc<Mutex<Vec<Vec<u8>>>>,
    cassette: Option<Arc<CassetteState>>,
    response_gates: Arc<ResponseGates>,
    write_completion_gates: Arc<WriteCompletionGates>,
    responder: Option<Responder>,
    connected: Arc<AtomicBool>,
    fails: Option<fn(&[u8]) -> bool>,
}

impl ReplayRawHidChannel {
    /// Build one connected raw channel over `cassette`.
    pub fn new(
        cassette: HidCassette,
        vendor_id: u16,
        product_id: u16,
    ) -> Result<(Self, ReplayChannelHandle), ReplayError> {
        let report_support = cassette.report_support;
        let cassette = CassetteState::new(cassette)?;
        let written = Arc::new(Mutex::new(Vec::new()));
        let connected = Arc::new(AtomicBool::new(true));
        let response_gates = Arc::new(ResponseGates::default());
        let write_completion_gates = Arc::new(WriteCompletionGates::default());
        let channel = Self::from_parts(ReplayChannelParts {
            vendor_id,
            product_id,
            report_support,
            cassette: Arc::clone(&cassette),
            written: Arc::clone(&written),
            connected: Arc::clone(&connected),
            response_gates: Arc::clone(&response_gates),
            write_completion_gates: Arc::clone(&write_completion_gates),
        });
        let handle = ReplayChannelHandle::from_parts(
            cassette,
            written,
            connected,
            response_gates,
            write_completion_gates,
        );
        Ok((channel, handle))
    }

    pub(super) fn from_parts(parts: ReplayChannelParts) -> Self {
        let ReplayChannelParts {
            vendor_id,
            product_id,
            report_support,
            cassette,
            written,
            connected,
            response_gates,
            write_completion_gates,
        } = parts;
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        Self {
            vendor_id,
            product_id,
            report_support,
            incoming_tx,
            incoming_rx: tokio::sync::Mutex::new(incoming_rx),
            written,
            cassette: Some(cassette),
            response_gates,
            write_completion_gates,
            responder: None,
            connected,
            fails: None,
        }
    }

    pub(crate) fn incoming_sender(&self) -> mpsc::UnboundedSender<Vec<u8>> {
        self.incoming_tx.clone()
    }

    #[cfg(test)]
    pub(crate) fn with_responder(
        responder: fn(&[u8]) -> Option<Vec<u8>>,
    ) -> (Self, ReplayChannelHandle) {
        Self::build_scripted(responder, None)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn with_dynamic_responder(
        responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> (Self, ReplayChannelHandle) {
        Self::build_scripted(responder, None)
    }

    #[cfg(test)]
    pub(crate) fn with_failing_writes(
        responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
        fails: fn(&[u8]) -> bool,
    ) -> (Self, ReplayChannelHandle) {
        Self::build_scripted(responder, Some(fails))
    }

    /// Present a scripted receiver's product id to HID++ receiver detection.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn presenting_as(mut self, product_id: u16) -> Self {
        self.product_id = product_id;
        self
    }

    #[cfg(any(test, feature = "test-support"))]
    fn build_scripted(
        responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
        fails: Option<fn(&[u8]) -> bool>,
    ) -> (Self, ReplayChannelHandle) {
        let (incoming_tx, incoming_rx) = mpsc::unbounded_channel();
        let written = Arc::new(Mutex::new(Vec::new()));
        let connected = Arc::new(AtomicBool::new(true));
        let response_gates = Arc::new(ResponseGates::default());
        let write_completion_gates = Arc::new(WriteCompletionGates::default());
        (
            Self {
                vendor_id: 0x046d,
                product_id: 0xb35b,
                report_support: ReportSupport::ShortAndLong,
                incoming_tx,
                incoming_rx: tokio::sync::Mutex::new(incoming_rx),
                written: Arc::clone(&written),
                cassette: None,
                response_gates: Arc::clone(&response_gates),
                write_completion_gates: Arc::clone(&write_completion_gates),
                responder: Some(Arc::new(responder)),
                connected: Arc::clone(&connected),
                fails,
            },
            ReplayChannelHandle {
                cassette: None,
                written,
                connected,
                response_gates,
                write_completion_gates,
            },
        )
    }
}

#[hidpp::async_trait]
impl RawHidChannel for ReplayRawHidChannel {
    fn vendor_id(&self) -> u16 {
        self.vendor_id
    }

    fn product_id(&self) -> u16 {
        self.product_id
    }

    async fn write_report(&self, src: &[u8]) -> Result<usize, Box<dyn Error + Send + Sync>> {
        let write_completion = self.write_completion_gates.take(src);
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(src.to_vec());
        if !self.connected.load(Ordering::SeqCst) {
            return Err(disconnected_error());
        }
        if self.fails.is_some_and(|fails| fails(src)) {
            return Err(disconnected_error());
        }
        let response = if let Some(cassette) = &self.cassette {
            cassette.respond(src)?
        } else {
            self.responder.as_ref().and_then(|responder| responder(src))
        };
        if let Some(gate) = self.response_gates.take(src) {
            gate.request_written(self.incoming_tx.clone(), response);
        } else if let Some(response) = response {
            self.incoming_tx
                .send(response)
                .map_err(|_| disconnected_error())?;
        }
        if let Some(gate) = write_completion {
            gate.accept();
            gate.wait_for_release().await;
        }
        Ok(src.len())
    }

    async fn read_report(&self, buf: &mut [u8]) -> Result<usize, Box<dyn Error + Send + Sync>> {
        let Some(report) = self.incoming_rx.lock().await.recv().await else {
            return Err(disconnected_error());
        };
        let len = report.len().min(buf.len());
        buf[..len].copy_from_slice(&report[..len]);
        Ok(len)
    }

    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }

    fn supports_short_long_hidpp(&self) -> Option<(bool, bool)> {
        Some((
            self.report_support.supports_short_reports(),
            self.report_support.supports_long_reports(),
        ))
    }

    async fn get_report_descriptor(
        &self,
        _buf: &mut [u8],
    ) -> Result<usize, Box<dyn Error + Send + Sync>> {
        unreachable!("replay channel declares HID++ report support")
    }
}

fn disconnected_error() -> Box<dyn Error + Send + Sync> {
    Box::new(io::Error::new(
        io::ErrorKind::BrokenPipe,
        "replay HID channel is disconnected",
    ))
}

/// A raw output-report sink that records every successful write.
pub struct ReplayRawWriter {
    written: Arc<Mutex<Vec<Vec<u8>>>>,
    connected: Arc<AtomicBool>,
}

impl ReplayRawWriter {
    /// Build one connected recording writer and its inspection handle.
    #[must_use]
    pub fn new() -> (Self, ReplayRawWriterHandle) {
        let written = Arc::new(Mutex::new(Vec::new()));
        let connected = Arc::new(AtomicBool::new(true));
        (
            Self {
                written: Arc::clone(&written),
                connected: Arc::clone(&connected),
            },
            ReplayRawWriterHandle { written, connected },
        )
    }

    pub(super) fn from_parts(
        written: Arc<Mutex<Vec<Vec<u8>>>>,
        connected: Arc<AtomicBool>,
    ) -> Self {
        Self { written, connected }
    }
}

#[hidpp::async_trait]
impl RawWriter for ReplayRawWriter {
    async fn write_output_report(&mut self, report: &[u8]) -> Result<(), BackendError> {
        if !self.connected.load(Ordering::SeqCst) {
            return Err(BackendError::Disconnected);
        }
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(report.to_vec());
        Ok(())
    }
}

/// Inspection and connection control for a [`ReplayRawWriter`].
#[derive(Clone)]
pub struct ReplayRawWriterHandle {
    written: Arc<Mutex<Vec<Vec<u8>>>>,
    connected: Arc<AtomicBool>,
}

impl ReplayRawWriterHandle {
    pub(super) fn from_parts(
        written: Arc<Mutex<Vec<Vec<u8>>>>,
        connected: Arc<AtomicBool>,
    ) -> Self {
        Self { written, connected }
    }

    /// Every output report accepted by this writer.
    #[must_use]
    pub fn written_reports(&self) -> Vec<Vec<u8>> {
        self.written
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Change whether the writer accepts further reports.
    pub fn set_connection(&self, connection: super::ChannelConnection) {
        self.connected.store(
            connection == super::ChannelConnection::Connected,
            Ordering::SeqCst,
        );
    }
}
