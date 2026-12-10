//! A scripted HID++ transport for tests: it answers requests from a per-device
//! responder instead of talking to hardware.
//!
//! Shared because more than one module needs a device with a feature table of
//! its choosing — `write` drives DPI and lighting against one, `host_switch`
//! needs a keyboard whose host slots it can dictate. Each module keeps its own
//! responder; only the plumbing lives here.

use std::sync::Arc;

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

/// Answers a HID++ request as a particular scripted device would.
#[cfg(test)]
pub(crate) type Responder = fn(&[u8]) -> Option<Vec<u8>>;

/// A HID++ 2.0 error response to `request`: feature index `0xff`, then the
/// addressed feature index, the function/software id, and the error code.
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

/// A HID++ 1.0 error response to `request`: sub id `0x8f`, then the request's
/// sub id and address, and the error code. A HID++ 1.0 device reads HID++
/// 2.0's protocol ping as sub id `0x00`, so this answers that ping too.
#[cfg(test)]
pub(crate) fn register_error(request: &[u8], error: u8) -> Vec<u8> {
    vec![0x10, request[1], 0x8f, request[2], request[3], error, 0x00]
}

/// A HID++ 4.5 device's answer to `request` when it is the protocol ping
/// (root feature `0x00`, function 1), else `None`. The answer echoes the ping's
/// header and its ping-data byte.
#[cfg(test)]
pub(crate) fn ping_reply(request: &[u8]) -> Option<Vec<u8>> {
    (request[2] == 0x00 && request[3] >> 4 == 1)
        .then(|| vec![0x10, request[1], 0x00, request[3], 0x04, 0x05, request[6]])
}

/// A live channel over `raw`.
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

/// Build a route-bound scripted channel for a higher-layer test.
#[cfg(feature = "test-support")]
pub async fn scripted_shared_channel(
    route: DeviceRoute,
    responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> (SharedChannel, ReplayChannelHandle) {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(responder);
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

/// Unpublish every route of `node_id` while its channel stays open, as
/// inventory does for a node whose pass produced no inventory.
#[cfg(feature = "test-support")]
pub fn withdraw_scripted_channel(registry: &ChannelRegistry, node_id: &str) {
    registry.remove_node(&NodeId::from(node_id.to_owned()));
}

/// Publish the already-open `shared` under `node_id` again, as inventory
/// does when a withdrawn node's cached channel probes healthy again.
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

/// Outcome produced when the scripted backend opens a listed node.
///
/// The cases are distinct contracts the enumerator must not conflate: only
/// [`Self::Fails`] is a backend failure the ledger replays a last-good snapshot
/// through.
#[cfg(test)]
pub(crate) enum ScriptedOpen {
    /// The backend cannot open the node at all — unplugged mid-tick, or denied.
    Fails,
    /// The node opens but carries no HID++ collection.
    NotHidpp,
    /// The node opens into a live HID++ channel that does not answer requests.
    UnresponsiveHidpp,
}

/// A [`HidBackend`] over scripted nodes.
///
/// Lets the enumerator, the probe and the write layer be driven end to end with
/// no HID stack under them — including the partial-failure paths (a node that
/// will not open, one that is not HID++ at all) that hardware cannot be asked
/// to reproduce on demand.
#[cfg(test)]
pub(crate) struct ScriptedBackend {
    nodes: Vec<(NodeInfo, ScriptedOpen)>,
}

#[cfg(test)]
impl ScriptedBackend {
    /// A backend presenting `nodes`, in the order given.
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

/// A scripted node's descriptor, identified by `id` and otherwise a plausible
/// Logitech HID++ collection.
#[cfg(test)]
pub(crate) fn scripted_node_info(id: &str) -> NodeInfo {
    NodeInfo {
        id: NodeId::from(id.to_owned()),
        vendor_id: crate::LOGITECH_VENDOR_ID,
        product_id: 0xb35b,
        usage_page: 0xff00,
        usage_id: 0x0002,
        name: format!("scripted node {id}"),
        manufacturer: Some("Logitech".into()),
        serial_number: None,
    }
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
            node: crate::backend::NodeInfo {
                id: NodeId::from(id.to_owned()),
                vendor_id: crate::LOGITECH_VENDOR_ID,
                product_id: 0xb35b,
                usage_page: 0xff00,
                usage_id: 0x0002,
                name: format!("scripted keyboard {id}"),
                manufacturer: Some("Logitech".into()),
                serial_number: None,
            },
            responder: Arc::new(responder),
            opened: std::sync::Mutex::new(Vec::new()),
        })
    }

    /// The route the connections of this node reach.
    #[must_use]
    pub fn route(&self) -> DeviceRoute {
        DeviceRoute::Direct {
            vendor_id: self.node.vendor_id,
            product_id: self.node.product_id,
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
