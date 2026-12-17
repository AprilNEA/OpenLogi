//! The `async-hid` implementation of [`HidBackend`].
//!
//! Everything platform-specific about talking to the host HID stack is reached
//! through this type. It is the only implementor in the tree today; a scripted
//! one for tests and a WebHID one under wasm are the reasons the trait exists.

use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use async_hid::{
    AsyncHidRead as _, AsyncHidWrite as _, Device, DeviceEvent, DeviceId, DeviceReaderWriter,
    DeviceWriter,
};
use futures_lite::StreamExt as _;
use hidpp::async_trait;
use hidpp::channel::HidppChannel;

use openlogi_device::DeviceIoGate;
use openlogi_device::backend::{
    BackendError, HidBackend, HotplugEvent, HotplugStream, NodeId, NodeInfo, RawIo, RawWriter,
};

use crate::recording::{
    RecordedChannelOpenOutcome, RecordedRawWriterOpenOutcome, RecordingRawIo, RecordingRawWriter,
    RecordingSink,
};

use super::hotplug::LogitechNodes;
use super::{
    device_io_gate, enumerate_devices, is_hidpp_node, node_vendor_ids, open_hidpp_channel,
    open_hidpp_channel_with_observer, watch_nodes,
};

/// One logical top-level collection exposed by an OS HID node.
///
/// On macOS, `async-hid` emits one [`Device`] per usage pair, but every one of
/// those devices carries the same IOKit registry id. Keying the handle cache by
/// [`NodeId`] alone therefore lets the last generic collection overwrite the
/// HID++ collection selected by enumeration. Preserve the usage pair so an
/// open receives the same logical device metadata that was selected.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct HandleKey {
    id: NodeId,
    usage_page: u16,
    usage_id: u16,
}

impl HandleKey {
    fn for_device(device: &Device) -> Self {
        Self {
            id: super::node_id(device),
            usage_page: device.usage_page,
            usage_id: device.usage_id,
        }
    }

    fn for_node(node: &NodeInfo) -> Self {
        Self {
            id: node.id.clone(),
            usage_page: node.usage_page,
            usage_id: node.usage_id,
        }
    }
}

/// The process-wide native backend.
///
/// One instance, not one per caller: it owns the handle cache below, and the
/// `IOHIDManager` underneath must not be rebuilt on every enumeration (issue
/// #99 — see [`super::HID_BACKEND`]). Handed out as an `Arc` so a long-lived
/// holder (the inventory enumerator, a channel pool) can keep it in a field
/// typed against the trait rather than against this implementation.
static NATIVE_BACKEND: LazyLock<Arc<NativeBackend>> =
    LazyLock::new(|| Arc::new(NativeBackend::default()));

/// The native HID backend this build talks to hardware through.
pub(crate) fn native_backend() -> Arc<dyn HidBackend> {
    Arc::clone(&NATIVE_BACKEND) as Arc<dyn HidBackend>
}

/// A recording facade that shares the process-wide native manager and I/O gate.
pub(crate) fn recording_backend(recording: RecordingSink) -> Arc<dyn HidBackend> {
    Arc::new(NativeBackend::with_recording(recording))
}

/// [`HidBackend`] over `async-hid`.
pub(crate) struct NativeBackend {
    /// OS handles from the most recent enumeration, keyed by the node id and
    /// top-level usage pair that enumeration reported them under.
    ///
    /// `async_hid::Device` is an OS handle, not a value: it cannot be rebuilt
    /// from a [`NodeId`], and re-finding one costs another enumeration. Since
    /// the trait only defines opening a node that was just enumerated, keeping
    /// the handles from that enumeration is both cheaper and a truer model
    /// than looking them up again. Held behind an `Arc` so an open can borrow
    /// one without keeping the map locked across its await.
    nodes: Mutex<HashMap<HandleKey, Arc<Device>>>,
    /// Filled by enumerations and arrivals, emptied by the removals the
    /// hotplug stream reads. A removal is read once, so a second subscriber
    /// would miss the ones the first read; the inventory worker is the only
    /// subscriber.
    logitech_nodes: Arc<LogitechNodes<DeviceId>>,
    device_io: DeviceIoGate,
    recording: Option<RecordingSink>,
}

impl Default for NativeBackend {
    fn default() -> Self {
        Self {
            nodes: Mutex::new(HashMap::new()),
            logitech_nodes: Arc::default(),
            device_io: device_io_gate(),
            recording: None,
        }
    }
}

impl NativeBackend {
    fn with_recording(recording: RecordingSink) -> Self {
        Self {
            recording: Some(recording),
            ..Self::default()
        }
    }

    /// Enumerate the host's HID nodes and refresh the handle cache.
    async fn refresh(&self) -> Result<Vec<Arc<Device>>, BackendError> {
        self.device_io.ensure_allowed()?;
        let devices: Vec<Arc<Device>> = enumerate_devices()
            .await?
            .into_iter()
            .map(Arc::new)
            .collect();
        self.device_io.ensure_allowed()?;
        let handles = devices
            .iter()
            .map(|device| (HandleKey::for_device(device), Arc::clone(device)))
            .collect();
        *self.nodes.lock().unwrap_or_else(PoisonError::into_inner) = handles;
        self.logitech_nodes.enumerated(
            devices
                .iter()
                .map(|device| (device.id.clone(), device.vendor_id)),
        );
        Ok(devices)
    }

    /// The cached OS handle for `node`, if it was in the last enumeration.
    fn handle(&self, node: &NodeInfo) -> Result<Arc<Device>, BackendError> {
        self.nodes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&HandleKey::for_node(node))
            .map(Arc::clone)
            .ok_or(BackendError::Disconnected)
    }

    async fn open_native_raw_writer(
        &self,
        node: &NodeInfo,
    ) -> Result<NativeRawWriter, BackendError> {
        self.device_io.ensure_allowed()?;
        let (_reader, writer) = self
            .handle(node)?
            .open()
            .await
            .map_err(super::backend_error)?;
        self.device_io.ensure_allowed()?;
        Ok(NativeRawWriter {
            writer,
            device_io: self.device_io.clone(),
        })
    }

    async fn open_native_raw_io(&self, node: &NodeInfo) -> Result<NativeRawIo, BackendError> {
        self.device_io.ensure_allowed()?;
        let io = self
            .handle(node)?
            .open()
            .await
            .map_err(super::backend_error)?;
        self.device_io.ensure_allowed()?;
        Ok(NativeRawIo {
            io,
            device_io: self.device_io.clone(),
        })
    }
}

#[async_trait]
impl HidBackend for NativeBackend {
    async fn enumerate(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(self
            .refresh()
            .await?
            .iter()
            .map(|device| super::node_info(device))
            .collect())
    }

    async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(self
            .refresh()
            .await?
            .iter()
            .filter(|device| is_hidpp_node(device))
            .map(|device| super::node_info(device))
            .collect())
    }

    async fn open_hidpp(&self, node: &NodeInfo) -> Result<Option<Arc<HidppChannel>>, BackendError> {
        let Some(recording) = &self.recording else {
            self.device_io.ensure_allowed()?;
            let device = self.handle(node)?;
            return open_hidpp_channel(&device, self.device_io.clone()).await;
        };

        let mut capture = recording
            .begin_channel(node.clone())
            .map_err(|error| BackendError::Backend(error.to_string()))?;
        let observer = capture.observer();
        let result = match self.device_io.ensure_allowed() {
            Ok(()) => match self.handle(node) {
                Ok(device) => {
                    open_hidpp_channel_with_observer(&device, self.device_io.clone(), observer)
                        .await
                }
                Err(error) => Err(error),
            },
            Err(suspended) => Err(suspended.into()),
        };
        let outcome = match &result {
            Ok(Some(channel)) => RecordedChannelOpenOutcome::Opened {
                supports_short: channel.supports_short,
                supports_long: channel.supports_long,
            },
            Ok(None) => RecordedChannelOpenOutcome::NotHidpp,
            Err(error) => RecordedChannelOpenOutcome::Failed(error.to_string()),
        };
        capture.complete(outcome);
        result
    }

    async fn open_raw_writer(&self, node: &NodeInfo) -> Result<Box<dyn RawWriter>, BackendError> {
        let Some(recording) = &self.recording else {
            return Ok(Box::new(self.open_native_raw_writer(node).await?));
        };

        let mut capture = recording
            .begin_raw_writer(node.clone())
            .map_err(|error| BackendError::Backend(error.to_string()))?;
        match self.open_native_raw_writer(node).await {
            Ok(writer) => {
                capture.complete(RecordedRawWriterOpenOutcome::Opened);
                Ok(Box::new(RecordingRawWriter::new(Box::new(writer), capture)))
            }
            Err(error) => {
                capture.complete(RecordedRawWriterOpenOutcome::Failed(error.to_string()));
                Err(error)
            }
        }
    }

    async fn open_raw_io(&self, node: &NodeInfo) -> Result<Box<dyn RawIo>, BackendError> {
        let Some(recording) = &self.recording else {
            return Ok(Box::new(self.open_native_raw_io(node).await?));
        };

        // A raw-IO session's write side is exactly a raw-writer session as
        // far as the capture format is concerned; reads are not recorded.
        let mut capture = recording
            .begin_raw_writer(node.clone())
            .map_err(|error| BackendError::Backend(error.to_string()))?;
        match self.open_native_raw_io(node).await {
            Ok(io) => {
                capture.complete(RecordedRawWriterOpenOutcome::Opened);
                Ok(Box::new(RecordingRawIo::new(Box::new(io), capture)))
            }
            Err(error) => {
                capture.complete(RecordedRawWriterOpenOutcome::Failed(error.to_string()));
                Err(error)
            }
        }
    }

    /// Only Logitech nodes raise events (see `docs/DECISIONS.md`).
    ///
    /// The node identity `async-hid` attaches is dropped once that is decided:
    /// every consumer reacts by re-enumerating, so carrying it would only
    /// invite someone to trust it.
    fn watch(&self) -> Result<HotplugStream, BackendError> {
        let nodes = Arc::clone(&self.logitech_nodes);
        let events = watch_nodes()?
            .then(move |event| logitech_event(event, Arc::clone(&nodes)))
            .filter_map(|event| event);
        Ok(Box::new(Box::pin(events)))
    }
}

/// `event` as a [`HotplugEvent`] when it concerns a Logitech node.
async fn logitech_event(
    event: DeviceEvent,
    nodes: Arc<LogitechNodes<DeviceId>>,
) -> Option<HotplugEvent> {
    match event {
        DeviceEvent::Connected(id) => {
            let vendor_ids = node_vendor_ids(&id).await;
            nodes
                .arrived(id, vendor_ids)
                .then_some(HotplugEvent::Connected)
        }
        DeviceEvent::Disconnected(id) => nodes.departed(&id).then_some(HotplugEvent::Disconnected),
    }
}

/// [`RawWriter`] over an `async-hid` output-report writer.
struct NativeRawWriter {
    writer: DeviceWriter,
    device_io: DeviceIoGate,
}

#[async_trait]
impl RawWriter for NativeRawWriter {
    async fn write_output_report(&mut self, report: &[u8]) -> Result<(), BackendError> {
        self.device_io.ensure_allowed()?;
        self.writer
            .write_output_report(report)
            .await
            .map_err(super::backend_error)
    }
}

/// [`RawIo`] over an `async-hid` reader/writer pair.
struct NativeRawIo {
    io: DeviceReaderWriter,
    device_io: DeviceIoGate,
}

#[async_trait]
impl RawWriter for NativeRawIo {
    async fn write_output_report(&mut self, report: &[u8]) -> Result<(), BackendError> {
        self.device_io.ensure_allowed()?;
        self.io
            .write_output_report(report)
            .await
            .map_err(super::backend_error)
    }
}

#[async_trait]
impl RawIo for NativeRawIo {
    async fn read_input_report(&mut self, buf: &mut [u8]) -> Result<usize, BackendError> {
        self.device_io.ensure_allowed()?;
        self.io
            .read_input_report(buf)
            .await
            .map_err(super::backend_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recording::{NativeRecorder, RecordedChannelOpenOutcome};
    use openlogi_device::device_io_channel;

    #[test]
    fn node_handle_keys_preserve_collections_on_the_same_os_node() {
        let os_node = NodeId::from("RegistryEntryId(42)".to_owned());
        let primary_mouse = NodeInfo {
            id: os_node.clone(),
            vendor_id: 0x1234,
            product_id: 0x5678,
            usage_page: 0x0001,
            usage_id: 0x0002,
            name: "Test Mouse".to_owned(),
            manufacturer: Some("Test Vendor".to_owned()),
            serial_number: None,
        };
        let hidpp = NodeInfo {
            id: os_node,
            vendor_id: 0x1234,
            product_id: 0x5678,
            usage_page: 0xff43,
            usage_id: 0x0202,
            name: "Test Mouse".to_owned(),
            manufacturer: Some("Test Vendor".to_owned()),
            serial_number: None,
        };

        let hidpp_key = HandleKey::for_node(&hidpp);
        let handles = HashMap::from([
            (HandleKey::for_node(&primary_mouse), "primary mouse"),
            (hidpp_key.clone(), "hidpp"),
        ]);

        assert_eq!(handles.len(), 2);
        assert_eq!(handles.get(&hidpp_key), Some(&"hidpp"));
    }

    #[tokio::test]
    async fn recording_backend_retains_suspended_channel_open_failure() {
        let recorder = NativeRecorder::new(8).unwrap();
        let (signal, device_io) = device_io_channel();
        assert!(signal.suspend());
        let suspended = device_io
            .ensure_allowed()
            .expect_err("a suspended gate refuses device I/O")
            .to_string();
        let backend = NativeBackend {
            device_io,
            recording: Some(recorder.sink()),
            ..NativeBackend::default()
        };
        let node = NodeInfo {
            id: NodeId::from("suspended-test-node".to_owned()),
            vendor_id: 0x046d,
            product_id: 0xc548,
            usage_page: 0xff00,
            usage_id: 0x0002,
            name: "Suspended Receiver".to_owned(),
            manufacturer: Some("Logitech".to_owned()),
            serial_number: None,
        };

        let Err(error) = backend.open_hidpp(&node).await else {
            panic!("suspended channel open unexpectedly succeeded");
        };
        assert_eq!(error.to_string(), suspended);
        drop(backend);

        let recording = recorder.finish().unwrap();
        assert_eq!(recording.channels.len(), 1);
        assert!(matches!(
            &recording.channels[0].open_outcome,
            RecordedChannelOpenOutcome::Failed(message) if message == &suspended
        ));
        assert!(recording.channels[0].closed_at.is_some());
    }
}
