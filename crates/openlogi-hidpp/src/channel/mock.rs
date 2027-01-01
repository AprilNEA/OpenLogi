use std::{
    collections::VecDeque,
    error::Error,
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;

use super::{HidppChannel, HidppMessage, HidppReportSupport, LONG_REPORT_LENGTH, RawHidChannel};

/// Answers a written report with the reports a device would send back, for
/// a test whose replies depend on what was written rather than on a queue
/// fixed beforehand.
type Responder = Box<dyn FnMut(&[u8]) -> Vec<Vec<u8>> + Send>;

pub(crate) async fn channel_with_reader(raw: MockRawHidChannel) -> HidppChannel {
    HidppChannel::from_raw_channel(raw)
        .await
        .expect("the mock transport speaks HID++")
}

pub(crate) fn feature_call<T, Feature, Call>(
    feature_index: u8,
    function: u8,
    call: impl FnOnce(Feature) -> Call,
    reply: impl FnOnce(crate::protocol::v20::MessageHeader) -> crate::protocol::v20::Message,
) -> (T, Vec<Vec<u8>>)
where
    Feature: crate::feature::CreatableFeature,
    Call: Future<Output = T>,
{
    use crate::nibble::U4;
    use crate::protocol::{
        DeviceIndex,
        v20::{FeatureIndex, MessageHeader},
    };

    futures::executor::block_on(async {
        let feature_index = FeatureIndex::new(feature_index);
        let (raw, handle) = MockRawHidChannel::new();
        let channel = Arc::new(channel_with_reader(raw).await);
        let header = MessageHeader {
            device_index: DeviceIndex::new(3),
            feature_index,
            function_id: U4::new(function).expect("the expected function fits a nibble"),
            software_id: channel.get_sw_id(),
        };
        let mut pending = Box::pin(call(Feature::new(
            channel,
            DeviceIndex::new(3),
            feature_index,
        )));
        assert!(futures::poll!(pending.as_mut()).is_pending());
        let written = handle.written_reports();
        assert_eq!(written.len(), 1, "one feature request was sent");
        assert_eq!(
            &written[0][1..4],
            &[
                header.device_index.get(),
                feature_index.get(),
                header.function_id.to_hi() | header.software_id.to_lo()
            ],
            "the request names the expected device, feature and function"
        );
        handle.send_incoming(reply(header).into()).await;
        (pending.await, written)
    })
}

#[derive(Clone)]
pub(crate) struct MockRawHidHandle {
    incoming_tx: async_channel::Sender<Vec<u8>>,
    written_reports: Arc<Mutex<Vec<Vec<u8>>>>,
    responses_on_write: Arc<Mutex<VecDeque<Vec<u8>>>>,
    park_writes: Arc<AtomicBool>,
    fail_writes: Arc<AtomicBool>,
    responder: Arc<Mutex<Option<Responder>>>,
}

impl MockRawHidHandle {
    pub(crate) fn queue_response(&self, msg: HidppMessage) {
        self.responses_on_write
            .lock()
            .unwrap()
            .push_back(raw_report(msg));
    }

    pub(crate) async fn send_incoming(&self, msg: HidppMessage) {
        self.incoming_tx.send(raw_report(msg)).await.unwrap();
    }

    pub(crate) async fn send_incoming_raw(&self, report: Vec<u8>) {
        self.incoming_tx.send(report).await.unwrap();
    }

    pub(crate) fn written_reports(&self) -> Vec<Vec<u8>> {
        self.written_reports.lock().unwrap().clone()
    }

    pub(crate) fn park_writes(&self) {
        self.park_writes.store(true, Ordering::SeqCst);
    }

    pub(crate) fn release_writes(&self) {
        self.park_writes.store(false, Ordering::SeqCst);
    }

    pub(crate) fn fail_writes(&self) {
        self.fail_writes.store(true, Ordering::SeqCst);
    }

    /// Answers every write the response queue has nothing for with what
    /// `responder` returns for the written report.
    pub(crate) fn respond_with(
        &self,
        responder: impl FnMut(&[u8]) -> Vec<Vec<u8>> + Send + 'static,
    ) {
        *self.responder.lock().unwrap() = Some(Box::new(responder));
    }
}

pub(crate) struct MockRawHidChannel {
    incoming_tx: async_channel::Sender<Vec<u8>>,
    incoming_rx: async_channel::Receiver<Vec<u8>>,
    written_reports: Arc<Mutex<Vec<Vec<u8>>>>,
    responses_on_write: Arc<Mutex<VecDeque<Vec<u8>>>>,
    park_writes: Arc<AtomicBool>,
    fail_writes: Arc<AtomicBool>,
    responder: Arc<Mutex<Option<Responder>>>,
    report_support: HidppReportSupport,
    drop_flag: Option<&'static AtomicBool>,
}

impl MockRawHidChannel {
    pub(crate) fn new() -> (Self, MockRawHidHandle) {
        Self::with_drop_flag(None)
    }

    pub(crate) fn long_only() -> (Self, MockRawHidHandle) {
        Self::with_configuration(None, HidppReportSupport::Long)
    }

    pub(crate) fn short_only() -> (Self, MockRawHidHandle) {
        Self::with_configuration(None, HidppReportSupport::Short)
    }

    pub(super) fn with_drop_flag(
        drop_flag: Option<&'static AtomicBool>,
    ) -> (Self, MockRawHidHandle) {
        Self::with_configuration(drop_flag, HidppReportSupport::ShortAndLong)
    }

    fn with_configuration(
        drop_flag: Option<&'static AtomicBool>,
        report_support: HidppReportSupport,
    ) -> (Self, MockRawHidHandle) {
        let (incoming_tx, incoming_rx) = async_channel::unbounded();
        let written_reports = Arc::new(Mutex::new(Vec::new()));
        let responses_on_write = Arc::new(Mutex::new(VecDeque::new()));
        let park_writes = Arc::new(AtomicBool::new(false));
        let fail_writes = Arc::new(AtomicBool::new(false));
        let responder = Arc::new(Mutex::new(None));

        let handle = MockRawHidHandle {
            incoming_tx: incoming_tx.clone(),
            written_reports: Arc::clone(&written_reports),
            responses_on_write: Arc::clone(&responses_on_write),
            park_writes: Arc::clone(&park_writes),
            fail_writes: Arc::clone(&fail_writes),
            responder: Arc::clone(&responder),
        };

        (
            Self {
                incoming_tx,
                incoming_rx,
                written_reports,
                responses_on_write,
                park_writes,
                fail_writes,
                responder,
                report_support,
                drop_flag,
            },
            handle,
        )
    }
}

impl Drop for MockRawHidChannel {
    fn drop(&mut self) {
        if let Some(drop_flag) = self.drop_flag {
            drop_flag.store(true, Ordering::SeqCst);
        }
    }
}

#[async_trait]
impl RawHidChannel for MockRawHidChannel {
    fn vendor_id(&self) -> u16 {
        0x046d
    }

    fn product_id(&self) -> u16 {
        0xc539
    }

    async fn write_report(&self, src: &[u8]) -> Result<usize, Box<dyn Error + Sync + Send>> {
        self.written_reports.lock().unwrap().push(src.to_vec());
        if self.fail_writes.load(Ordering::SeqCst) {
            return Err(mock_error());
        }
        while self.park_writes.load(Ordering::SeqCst) {
            futures_timer::Delay::new(Duration::from_millis(1)).await;
        }
        let queued = self.responses_on_write.lock().unwrap().pop_front();
        let responses = match queued {
            Some(response) => vec![response],
            None => self
                .responder
                .lock()
                .unwrap()
                .as_mut()
                .map_or_else(Vec::new, |responder| responder(src)),
        };
        for response in responses {
            self.incoming_tx.send(response).await.unwrap();
        }

        Ok(src.len())
    }

    async fn read_report(&self, buf: &mut [u8]) -> Result<usize, Box<dyn Error + Sync + Send>> {
        let report = self.incoming_rx.recv().await.map_err(|_| mock_error())?;
        let len = report.len().min(buf.len());
        buf[..len].copy_from_slice(&report[..len]);
        Ok(len)
    }

    fn supports_short_long_hidpp(&self) -> Option<HidppReportSupport> {
        Some(self.report_support)
    }

    async fn get_report_descriptor(
        &self,
        _buf: &mut [u8],
    ) -> Result<usize, Box<dyn Error + Sync + Send>> {
        unreachable!("mock declares HID++ support")
    }
}

pub(crate) fn raw_report(msg: HidppMessage) -> Vec<u8> {
    let mut buf = [0u8; LONG_REPORT_LENGTH];
    let len = msg.write_raw(&mut buf);
    buf[..len].to_vec()
}

fn mock_error() -> Box<dyn Error + Sync + Send> {
    Box::new(io::Error::new(
        io::ErrorKind::BrokenPipe,
        "mock channel closed",
    ))
}
