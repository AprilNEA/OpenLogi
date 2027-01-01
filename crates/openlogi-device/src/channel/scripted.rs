//! A scripted HID++ transport for tests: it answers requests from a per-device
//! responder instead of talking to hardware.
//!
//! Shared because more than one module needs a device with a feature table of
//! its choosing — `write` drives DPI and lighting against one, `host_switch`
//! needs a keyboard whose host slots it can dictate. Each module keeps its own
//! responder; only the plumbing lives here, plus the one device two modules
//! drive: the `scripted_mouse` whose `0x1b04` table capture arming and the
//! diagnostics both reconcile.

use std::sync::Arc;

#[cfg(test)]
use openlogi_core::device::UnitId;

use hidpp::channel::{HidppChannel, RawHidChannel};

#[cfg(any(test, feature = "test-support"))]
use crate::backend::NodeId;
#[cfg(test)]
use crate::backend::{BackendError, HidBackend, HotplugStream, NodeInfo, RawWriter};
#[cfg(feature = "test-support")]
use crate::replay::ReplayChannelHandle;
#[cfg(test)]
pub(crate) use crate::replay::ReplayChannelHandle as ScriptedRawHidHandle;
pub(crate) use crate::replay::ReplayRawHidChannel as ScriptedRawHidChannel;
#[cfg(feature = "test-support")]
use crate::{ChannelRegistry, DeviceRoute, SharedChannel};

#[cfg(test)]
pub(crate) type Responder = fn(&[u8]) -> Option<Vec<u8>>;

/// A long reply that preserves the request's device, feature, and software ID.
#[cfg(test)]
pub(crate) fn long_reply(request: &[u8], payload: [u8; 16]) -> Vec<u8> {
    crate::replay::test_support::long(request[1], request[2], request[3], payload)
}

/// A short reply that preserves the request's device, feature, and software ID.
#[cfg(test)]
pub(crate) fn short_reply(request: &[u8], payload: [u8; 3]) -> Vec<u8> {
    crate::replay::test_support::short(request[1], request[2], request[3], payload)
}

/// A single-feature device's root lookup entry.
#[cfg(test)]
pub(crate) struct ScriptedFeature {
    pub(crate) id: u16,
    pub(crate) index: u8,
    pub(crate) version: u8,
}

/// Handle framing and root requests before dispatching a feature's own functions.
#[cfg(test)]
pub(crate) fn feature_reply(
    request: &[u8],
    feature: Option<ScriptedFeature>,
    respond: impl FnOnce() -> Option<Vec<u8>>,
) -> Option<Vec<u8>> {
    if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
        return None;
    }
    if request[2] != 0 {
        return respond();
    }
    let mut payload = [0; 16];
    match request[3] >> 4 {
        1 => payload[0] = 4,
        0 => {
            let id = u16::from_be_bytes([request[4], request[5]]);
            if let Some(feature) = feature.filter(|feature| feature.id == id) {
                payload[..3].copy_from_slice(&[feature.index, 0, feature.version]);
            }
        }
        _ => return None,
    }
    Some(long_reply(request, payload))
}

/// Feature index `0xff`, then the addressed feature index, the
/// function/software id, and the error code.
#[cfg(test)]
pub(crate) fn feature_error(request: &[u8], error: u8) -> Vec<u8> {
    let mut response = vec![0u8; 7];
    response[0] = 0x10;
    response[1] = request[1];
    response[2] = 0xff;
    response[3] = request[2];
    response[4] = request[3];
    response[5] = error;
    response
}

/// Sub id `0x8f`, then the request's sub id and address, and the error code. A
/// HID++ 1.0 device reads HID++ 2.0's protocol ping as sub id `0x00`, so this
/// answers that ping too.
#[cfg(test)]
pub(crate) fn register_error(request: &[u8], error: u8) -> Vec<u8> {
    vec![0x10, request[1], 0x8f, request[2], request[3], error, 0x00]
}

/// The protocol ping is root feature `0x00`, function 1. The answer echoes the
/// ping's header and its ping-data byte.
#[cfg(test)]
pub(crate) fn ping_reply(request: &[u8]) -> Option<Vec<u8>> {
    (request[2] == 0x00 && request[3] >> 4 == 1)
        .then(|| vec![0x10, request[1], 0x00, request[3], 0x04, 0x05, request[6]])
}

#[expect(
    clippy::expect_used,
    reason = "the test-only scripted transport declares HID++ support and cannot recover usefully"
)]
pub(crate) async fn scripted_channel(raw: impl RawHidChannel) -> Arc<HidppChannel> {
    Arc::new(
        HidppChannel::from_raw_channel(raw)
            .await
            .expect("the scripted transport speaks HID++"),
    )
}

#[cfg(test)]
pub(crate) fn bolt_inventory(
    unit_id: UnitId,
    online: bool,
) -> openlogi_core::device::DeviceInventory {
    use openlogi_core::device::{
        DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports, PairedDevice, ReceiverInfo,
    };
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Bolt".into(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("test".into()),
        },
        paired: vec![PairedDevice {
            slot: 1,
            codename: None,
            wpid: None,
            kind: DeviceKind::Mouse,
            online,
            battery: None,
            capabilities: None,
            settings_revision: 0,
            hidpp10: false,
            model_info: Some(DeviceModelInfo {
                entity_count: 1,
                serial_number: None,
                unit_id,
                transports: DeviceTransports::default(),
                model_ids: [0; 3],
                extended_model_id: 0,
            }),
        }],
    }
}

/// Build a route-bound scripted channel for a higher-layer test.
#[cfg(feature = "test-support")]
pub async fn scripted_shared_channel(
    route: DeviceRoute,
    responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> (SharedChannel, ReplayChannelHandle) {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(responder);
    let raw = if matches!(route, DeviceRoute::Bolt { .. }) {
        raw.presenting_as(0xc548)
    } else {
        raw
    };
    let channel = scripted_channel(raw).await;
    (SharedChannel::new(channel, route), handle)
}

/// Publish a route-bound scripted channel as the registry's current owner.
#[cfg(feature = "test-support")]
pub async fn publish_scripted_channel(
    registry: &ChannelRegistry,
    node_id: &str,
    route: DeviceRoute,
    responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> (SharedChannel, ReplayChannelHandle) {
    let (shared, handle) = scripted_shared_channel(route.clone(), responder).await;
    registry.replace_node(
        NodeId::from(node_id.to_owned()),
        [route],
        Arc::clone(shared.channel()),
    );
    (shared, handle)
}

/// [`publish_scripted_channel`], with a sender of the reports the device
/// sends unasked, such as feature events.
#[cfg(feature = "test-support")]
pub async fn publish_scripted_channel_with_reports(
    registry: &ChannelRegistry,
    node_id: &str,
    route: DeviceRoute,
    responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> (
    SharedChannel,
    ReplayChannelHandle,
    tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
) {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(responder);
    let reports = raw.incoming_sender();
    let shared = SharedChannel::new(scripted_channel(raw).await, route);
    republish_scripted_channel(registry, node_id, &shared);
    (shared, handle, reports)
}

/// Inventory does this for a node whose pass produced no inventory.
#[cfg(feature = "test-support")]
pub fn withdraw_scripted_channel(registry: &ChannelRegistry, node_id: &str) {
    registry.remove_node(&NodeId::from(node_id.to_owned()));
}

/// Inventory does this when a withdrawn node's cached channel probes healthy
/// again.
#[cfg(feature = "test-support")]
pub fn republish_scripted_channel(
    registry: &ChannelRegistry,
    node_id: &str,
    shared: &SharedChannel,
) {
    registry.replace_node(
        NodeId::from(node_id.to_owned()),
        [shared.route().clone()],
        Arc::clone(shared.channel()),
    );
}

/// `reporting` is the volatile byte a dead process may have left behind.
#[cfg(test)]
#[derive(Clone, Copy)]
pub(crate) struct ScriptedControl {
    pub(crate) cid: u16,
    pub(crate) task_id: u16,
    pub(crate) flags: u16,
    pub(crate) reporting: u8,
}

/// `0x1b04` is at feature index `0x22`.
#[cfg(test)]
pub(crate) fn scripted_mouse(
    controls: Vec<ScriptedControl>,
    reject: Option<u16>,
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| {
        let mut response = vec![0u8; 20];
        response[0] = 0x11;
        response[1..4].copy_from_slice(&request[1..4]);
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) => response[4] = 0x22,
            (0x22, 0) => response[4] = u8::try_from(controls.len()).expect("small table"),
            (0x22, 1) => {
                let row = controls[usize::from(request[4])];
                response[4..6].copy_from_slice(&row.cid.to_be_bytes());
                response[6..8].copy_from_slice(&row.task_id.to_be_bytes());
                let [additional, primary] = row.flags.to_be_bytes();
                response[8] = primary;
                response[12] = additional;
            }
            (0x22, 2) => {
                let cid = u16::from_be_bytes([request[4], request[5]]);
                let row = controls
                    .iter()
                    .find(|row| row.cid == cid)
                    .expect("reporting is only read for exposed controls");
                response[4..6].copy_from_slice(&request[4..6]);
                response[6] = row.reporting;
            }
            (0x22, 3) => {
                let cid = u16::from_be_bytes([request[4], request[5]]);
                if reject == Some(cid) {
                    return Some(feature_error(request, 0x08));
                }
                return Some(request.to_vec());
            }
            _ => return None,
        }
        Some(response)
    }
}

#[cfg(test)]
pub(crate) fn is_reporting_read_for(request: &[u8], cid: u16) -> bool {
    request.len() >= 6
        && request[2] == 0x22
        && request[3] >> 4 == 2
        && u16::from_be_bytes([request[4], request[5]]) == cid
}

/// `(cid, reporting byte)` pairs.
#[cfg(test)]
pub(crate) fn reporting_writes(handle: &crate::replay::ReplayChannelHandle) -> Vec<(u16, u8)> {
    handle
        .written_reports()
        .into_iter()
        .filter(|request| request[2] == 0x22 && request[3] >> 4 == 3)
        .map(|request| (u16::from_be_bytes([request[4], request[5]]), request[6]))
        .collect()
}

/// The cases are distinct contracts the enumerator must not conflate: only
/// [`Self::Fails`] is a backend failure the ledger replays a last-good snapshot
/// through.
#[cfg(test)]
pub(crate) enum ScriptedOpen {
    /// Unplugged mid-tick, or denied.
    Fails,
    NotHidpp,
    UnresponsiveHidpp,
    /// A failed open after a simulated connection handshake.
    Slow(std::time::Duration),
    /// A connected channel with caller-defined device behavior.
    Channel(fn() -> ScriptedRawHidChannel),
}

/// Reaches the partial-failure paths (a node that will not open, one that is
/// not HID++ at all) that hardware cannot be asked to reproduce on demand.
#[cfg(test)]
pub(crate) struct ScriptedBackend {
    nodes: Vec<(NodeInfo, ScriptedOpen)>,
}

#[cfg(test)]
impl ScriptedBackend {
    pub(crate) fn new(nodes: Vec<(NodeInfo, ScriptedOpen)>) -> Arc<Self> {
        Arc::new(Self { nodes })
    }

    fn open_outcome(&self, id: &NodeId) -> Option<&ScriptedOpen> {
        self.nodes
            .iter()
            .find_map(|(info, node)| (info.id == *id).then_some(node))
    }
}

#[cfg(test)]
#[hidpp::async_trait]
impl HidBackend for ScriptedBackend {
    async fn enumerate(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(self.nodes.iter().map(|(info, _)| info.clone()).collect())
    }

    async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, BackendError> {
        self.enumerate().await
    }

    async fn open_hidpp(&self, node: &NodeInfo) -> Result<Option<Arc<HidppChannel>>, BackendError> {
        match self.open_outcome(&node.id) {
            None | Some(ScriptedOpen::Fails) => Err(BackendError::Disconnected),
            Some(ScriptedOpen::NotHidpp) => Ok(None),
            Some(ScriptedOpen::UnresponsiveHidpp) => {
                let (raw, _) = ScriptedRawHidChannel::with_responder(|_| None);
                Ok(Some(scripted_channel(raw).await))
            }
            Some(ScriptedOpen::Slow(delay)) => {
                tokio::time::sleep(*delay).await;
                Err(BackendError::Disconnected)
            }
            Some(ScriptedOpen::Channel(open)) => Ok(Some(scripted_channel(open()).await)),
        }
    }

    async fn open_raw_writer(&self, _node: &NodeInfo) -> Result<Box<dyn RawWriter>, BackendError> {
        Err(BackendError::Backend(
            "scripted backend has no raw writer".into(),
        ))
    }

    fn watch(&self) -> Result<HotplugStream, BackendError> {
        Ok(Box::new(futures_lite::stream::empty()))
    }
}

#[cfg(test)]
pub(crate) fn scripted_node_info(id: &str) -> NodeInfo {
    crate::replay::test_support::node_info(
        NodeId::from(id.to_owned()),
        0xb35b,
        &format!("scripted node {id}"),
    )
}

/// One connection that [`ScriptedKeyboardBackend`] opened: what the device
/// received, and a sender of the reports it sends unasked.
#[cfg(feature = "test-support")]
pub struct OpenedScriptedChannel {
    /// The writes and the controls of the connection.
    pub handle: ReplayChannelHandle,
    /// Sends a report to the host, as a feature event.
    pub reports: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
}

/// A scripted device's answer to a request, shared by every connection of a backend.
#[cfg(feature = "test-support")]
type SharedResponder = Arc<dyn Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync>;

/// A [`crate::backend::HidBackend`] with one direct HID++ node, which opens a
/// new scripted connection each time the enumerator asks for one, so a test
/// drives the inventory enumerator through a retire and a reopen.
#[cfg(feature = "test-support")]
pub struct ScriptedKeyboardBackend {
    node: crate::backend::NodeInfo,
    responder: SharedResponder,
    opened: std::sync::Mutex<Vec<Arc<OpenedScriptedChannel>>>,
}

#[cfg(feature = "test-support")]
impl ScriptedKeyboardBackend {
    /// A backend whose node `id` answers every connection with `responder`.
    pub fn new(
        id: &str,
        responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            node: crate::replay::test_support::node_info(
                NodeId::from(id.to_owned()),
                0xb35b,
                &format!("scripted keyboard {id}"),
            ),
            responder: Arc::new(responder),
            opened: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// The route the connections of this node reach.
    #[must_use]
    pub fn route(&self) -> DeviceRoute {
        DeviceRoute::Direct {
            vendor_id: self.node.usb.vendor,
            product_id: self.node.usb.product,
        }
    }

    /// The connections opened so far, oldest first.
    #[must_use]
    pub fn opened(&self) -> Vec<Arc<OpenedScriptedChannel>> {
        self.opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[cfg(feature = "test-support")]
#[hidpp::async_trait]
impl crate::backend::HidBackend for ScriptedKeyboardBackend {
    async fn enumerate(
        &self,
    ) -> Result<Vec<crate::backend::NodeInfo>, crate::backend::BackendError> {
        Ok(vec![self.node.clone()])
    }

    async fn enumerate_hidpp(
        &self,
    ) -> Result<Vec<crate::backend::NodeInfo>, crate::backend::BackendError> {
        self.enumerate().await
    }

    async fn open_hidpp(
        &self,
        _node: &crate::backend::NodeInfo,
    ) -> Result<Option<Arc<HidppChannel>>, crate::backend::BackendError> {
        let responder = Arc::clone(&self.responder);
        let (raw, handle) =
            ScriptedRawHidChannel::with_dynamic_responder(move |request| responder(request));
        let reports = raw.incoming_sender();
        self.opened
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(Arc::new(OpenedScriptedChannel { handle, reports }));
        Ok(Some(scripted_channel(raw).await))
    }

    async fn open_raw_writer(
        &self,
        _node: &crate::backend::NodeInfo,
    ) -> Result<Box<dyn crate::backend::RawWriter>, crate::backend::BackendError> {
        Err(crate::backend::BackendError::Backend(
            "scripted backend has no raw writer".into(),
        ))
    }

    fn watch(&self) -> Result<crate::backend::HotplugStream, crate::backend::BackendError> {
        Ok(Box::new(futures_lite::stream::empty()))
    }
}
