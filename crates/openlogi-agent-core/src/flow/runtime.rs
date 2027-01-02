//! One running Flow generation.
//!
//! [`FlowRuntime::start`] binds the endpoint, starts mDNS, the peer sessions
//! and the pointer thread, and hands every piece of mutable Flow state to one
//! actor task. Nothing else holds Flow state, so there is no lock to wait on:
//! peer tasks and the pointer thread send the actor events, and the actor only
//! queues frames for the peer writers. A change to the connections ends the
//! generation and starts a new one; [`FlowRuntime::reconfigure`] takes every
//! other configuration change.

use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use openlogi_core::config::{FlowConfig, FlowPeer};
use openlogi_flow::discovery::{
    CandidateSource, DEFAULT_PORT, DiscoveryError, ManualCandidateSource, MdnsAdvertiser,
    MdnsCandidateSource, MdnsRecord,
};
use openlogi_flow::frame::Envelope;
use openlogi_flow::generated as proto;
use openlogi_flow::negotiation::PROTOCOL_RANGE;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::session::{
    LinkState, PeerConfig, SessionManager, SessionManagerError, SessionPolicy, TrustedInitialState,
    TrustedStateProvider,
};
use openlogi_flow::transport::{
    FlowEndpoint, IncomingRpc, MachineIdentity, PeerTrust, TransportError,
};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use super::devices::InventoryDevice;
use super::handoff::TransferId;
use super::identity::{self, IdentityLoadError};
use super::pointer::{PointerThread, PointerWaker};
use crate::observable::ObservableState;

mod actor;
mod clipboard;
mod link;
mod sender;
#[cfg(test)]
mod tests;

use actor::{Actor, ActorInputs, ActorPeer};
use clipboard::{Clipboard, ClipboardSync};
pub(crate) use sender::FlowHardware;
use sender::SendReport;

const EVENT_QUEUE: usize = 64;
const FRAME_QUEUE: usize = 16;
/// A crossing that does not fit is stale by the time the actor could act on
/// it.
const CROSSING_QUEUE: usize = 1;

enum Event {
    /// Sent once at start and on every change.
    Link {
        peer: PublicKey,
        state: LinkState,
    },
    /// Sent before anything the connection carries. A connection can replace
    /// another without the link ever being lost.
    Connection {
        peer: PublicKey,
    },
    /// The actor owns the response.
    Request {
        peer: PublicKey,
        rpc: IncomingRpc,
    },
    Notification {
        peer: PublicKey,
        envelope: Envelope,
    },
    Sent {
        transfer_id: TransferId,
        report: SendReport,
    },
}

pub(crate) struct FlowStart {
    pub(crate) config: Arc<FlowConfig>,
    pub(crate) inventory: watch::Receiver<Arc<[InventoryDevice]>>,
    pub(crate) observable: Arc<ObservableState>,
    pub(crate) hardware: FlowHardware,
}

#[derive(Debug, Error)]
pub(crate) enum FlowRuntimeError {
    #[error("the Flow identity is unavailable")]
    Identity(#[from] IdentityLoadError),
    #[error("the Flow identity task failed")]
    IdentityTask,
    #[error("the Flow endpoint could not start")]
    Transport(#[from] TransportError),
    #[error("the Flow mDNS record is invalid")]
    Discovery(#[from] DiscoveryError),
    #[error("the Flow peer sessions could not start")]
    Session(#[from] SessionManagerError),
    #[error("the Flow pointer thread could not start")]
    Pointer(#[source] std::io::Error),
}

struct WholeState(watch::Receiver<TrustedInitialState>);

impl TrustedStateProvider for WholeState {
    fn initial_state(&self, _peer_key: PublicKey) -> TrustedInitialState {
        self.0.borrow().clone()
    }
}

/// Dropping it instead of calling [`Self::stop`] aborts the tasks without
/// closing the endpoint cleanly.
pub(crate) struct FlowRuntime {
    config: watch::Sender<Arc<FlowConfig>>,
    stop: watch::Sender<bool>,
    actor: JoinHandle<()>,
    tasks: Vec<JoinHandle<()>>,
    sessions: SessionManager,
    endpoint: Arc<FlowEndpoint>,
    waker: PointerWaker,
    advertiser: Option<MdnsAdvertiser>,
    #[cfg(test)]
    crossings: mpsc::Sender<super::edge::EdgeCrossing>,
    #[cfg(test)]
    published_state: watch::Receiver<TrustedInitialState>,
    #[cfg(test)]
    events: mpsc::Sender<Event>,
}

fn spawn_links(
    sessions: &SessionManager,
    writers: Vec<(PublicKey, mpsc::Receiver<Envelope>)>,
    events: &mpsc::Sender<Event>,
    clipboard: &ClipboardSync,
    state: &watch::Receiver<TrustedInitialState>,
    stop: &watch::Receiver<bool>,
) -> Vec<JoinHandle<()>> {
    let mut tasks = Vec::with_capacity(writers.len() * 3);
    for (key, frames) in writers {
        let Some(handle) = sessions.peer(key).cloned() else {
            continue;
        };
        tasks.push(tokio::spawn(link::watch_link(
            handle.clone(),
            events.clone(),
            stop.clone(),
        )));
        tasks.push(tokio::spawn(link::read_peer(
            handle.clone(),
            events.clone(),
            clipboard.clone(),
            stop.clone(),
        )));
        tasks.push(tokio::spawn(link::write_peer(
            handle,
            frames,
            state.clone(),
            stop.clone(),
        )));
    }
    tasks
}

pub(super) struct Binding {
    pub(super) identity: MachineIdentity,
    pub(super) address: SocketAddr,
    /// Tests use manual addresses only.
    pub(super) mdns: bool,
    /// Without the pointer probe, as on Wayland or with no display, the
    /// generation still receives handoffs.
    pub(super) probe: bool,
    /// The clipboard to sync, unless this machine does not.
    pub(super) clipboard: Option<Arc<dyn Clipboard>>,
}

impl FlowRuntime {
    pub(crate) async fn start(start: FlowStart) -> Result<Self, FlowRuntimeError> {
        let identity = tokio::task::spawn_blocking(identity::load)
            .await
            .map_err(|_| FlowRuntimeError::IdentityTask)??;
        let clipboard = start.config.clipboard.then(clipboard::system).flatten();
        Self::start_on(
            start,
            Binding {
                identity,
                address: SocketAddr::from((Ipv6Addr::UNSPECIFIED, DEFAULT_PORT)),
                mdns: true,
                probe: true,
                clipboard,
            },
        )
    }

    pub(super) fn start_on(start: FlowStart, binding: Binding) -> Result<Self, FlowRuntimeError> {
        let FlowStart {
            config,
            inventory,
            observable,
            hardware,
        } = start;
        let Binding {
            identity,
            address,
            mdns,
            probe,
            clipboard,
        } = binding;
        let local_key = identity.public_key();
        let peer_keys: Vec<PublicKey> = config
            .peers()
            .iter()
            .map(|peer| PublicKey::new(*peer.public_key.as_bytes()))
            .collect();
        let clipboard = clipboard.map_or_default(ClipboardSync::new);
        let endpoint = Arc::new(bind(
            address,
            identity,
            PeerTrust::pinned(peer_keys.iter().copied()),
            hello(local_key, clipboard.capabilities()),
        )?);
        let (advertiser, browser) = if mdns {
            (advertise(&endpoint)?, browse())
        } else {
            (None, None)
        };

        let (config_tx, config_rx) = watch::channel(Arc::clone(&config));
        let (stop, stop_rx) = watch::channel(false);
        let (events_tx, events_rx) = mpsc::channel(EVENT_QUEUE);
        let (crossings_tx, crossings_rx) = mpsc::channel(CROSSING_QUEUE);
        let (state_tx, state_rx) = watch::channel(TrustedInitialState::default());
        #[cfg(test)]
        let crossings = crossings_tx.clone();
        // Through the actor, not straight to the observable: the thread of a
        // generation that fails to start can answer after the next one's.
        let (sees_edges_tx, sees_edges) = watch::channel(false);
        let pointer = PointerThread::start(probe, crossings_tx, sees_edges_tx)
            .map_err(FlowRuntimeError::Pointer)?;
        let waker = pointer.waker();

        let mut writers = Vec::with_capacity(peer_keys.len());
        let mut peers = Vec::with_capacity(peer_keys.len());
        for (peer, key) in config.peers().iter().zip(&peer_keys) {
            let (frames_tx, frames_rx) = mpsc::channel(FRAME_QUEUE);
            writers.push((*key, frames_rx));
            peers.push(ActorPeer::new(*key, peer, frames_tx));
        }
        // The actor publishes the initial state before any session can
        // become trusted and read it.
        let mut actor = Actor::new(
            config_rx,
            peers,
            inventory,
            state_tx,
            pointer,
            observable,
            hardware,
            clipboard.clone(),
            ActorInputs {
                events: events_rx,
                events_tx: events_tx.clone(),
                crossings: crossings_rx,
                sees_edges,
                stop: stop_rx.clone(),
            },
        );

        let sessions = SessionManager::start(
            Arc::clone(&endpoint),
            config
                .peers()
                .iter()
                .zip(&peer_keys)
                .map(|(peer, key)| peer_config(peer, *key, browser.as_ref())),
            Arc::new(WholeState(state_rx.clone())),
            SessionPolicy::default(),
        )?;

        actor.attach(&sessions);
        let mut tasks = spawn_links(
            &sessions, writers, &events_tx, &clipboard, &state_rx, &stop_rx,
        );
        tasks.extend(clipboard.spawn_worker());
        info!(peers = peer_keys.len(), "Flow runtime started");
        Ok(Self {
            config: config_tx,
            stop,
            actor: tokio::spawn(actor.run()),
            tasks,
            sessions,
            endpoint,
            waker,
            advertiser,
            #[cfg(test)]
            crossings,
            #[cfg(test)]
            published_state: state_rx,
            #[cfg(test)]
            events: events_tx,
        })
    }

    #[cfg(test)]
    fn local_addr(&self) -> SocketAddr {
        self.endpoint
            .local_addr()
            .expect("a bound endpoint has an address")
    }

    /// `config` must have the connections this generation started with.
    pub(crate) fn reconfigure(&self, config: Arc<FlowConfig>) {
        self.config.send_replace(config);
    }

    pub(crate) fn pointer_waker(&self) -> PointerWaker {
        self.waker.clone()
    }

    pub(crate) async fn stop(self) {
        let _ = self.stop.send(true);
        for task in &self.tasks {
            task.abort();
        }
        if self.actor.await.is_err() {
            warn!("the Flow actor panicked");
        }
        self.sessions.shutdown().await;
        drop(self.advertiser);
        // Every connection is closed, so this is the last reference unless a
        // response task still holds a stream; then the socket closes when it
        // ends.
        if let Some(endpoint) = Arc::into_inner(self.endpoint) {
            endpoint.close().await;
        }
        info!("Flow runtime stopped");
    }
}

/// Zero before the epoch.
fn unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| u64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

/// Addresses are hints; the pinned key decides trust.
fn peer_config(
    peer: &FlowPeer,
    key: PublicKey,
    browser: Option<&Arc<dyn CandidateSource>>,
) -> PeerConfig {
    let mut sources = Vec::<Arc<dyn CandidateSource>>::new();
    if let Some(browser) = browser {
        sources.push(Arc::clone(browser));
    }
    if !peer.addresses.is_empty() {
        sources.push(Arc::new(ManualCandidateSource::new(
            peer.addresses.iter().cloned(),
        )));
    }
    PeerConfig {
        public_key: key,
        sources,
    }
}

/// The IPv6 wildcard binds dual-stack, so a peer reachable only over IPv6
/// connects too; on a host without IPv6 it falls back to the IPv4 wildcard on
/// the same port.
pub(super) fn bind(
    address: SocketAddr,
    identity: MachineIdentity,
    trust: PeerTrust,
    hello: proto::Hello,
) -> Result<FlowEndpoint, TransportError> {
    match FlowEndpoint::bind(address, identity.clone(), trust.clone(), hello.clone()) {
        Err(TransportError::Io(error))
            if address.ip() == Ipv6Addr::UNSPECIFIED
                && error.kind() != io::ErrorKind::AddrInUse =>
        {
            debug!(%error, "Flow cannot listen on IPv6 here; listening on IPv4 only");
            FlowEndpoint::bind(
                SocketAddr::from((Ipv4Addr::UNSPECIFIED, address.port())),
                identity,
                trust,
                hello,
            )
        }
        result => result,
    }
}

pub(super) fn hello(local_key: PublicKey, capabilities: &[proto::Capability]) -> proto::Hello {
    proto::Hello {
        proto_min: PROTOCOL_RANGE.min(),
        proto_max: PROTOCOL_RANGE.max(),
        public_key: local_key.as_bytes().to_vec(),
        machine_name: machine_name(),
        platform: platform().into(),
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        capabilities: capabilities.iter().copied().map(Into::into).collect(),
        ..Default::default()
    }
}

fn advertise(endpoint: &FlowEndpoint) -> Result<Option<MdnsAdvertiser>, FlowRuntimeError> {
    let record = MdnsRecord {
        public_key: endpoint.public_key(),
        protocols: PROTOCOL_RANGE,
    };
    let port = endpoint.local_addr()?.port();
    match MdnsAdvertiser::start(record, port) {
        Ok(advertiser) => Ok(Some(advertiser)),
        Err(error) => {
            warn!(%error, "Flow mDNS advertisement is unavailable; manual addresses still work");
            Ok(None)
        }
    }
}

fn browse() -> Option<Arc<dyn CandidateSource>> {
    match MdnsCandidateSource::browse(PROTOCOL_RANGE) {
        Ok(browser) => Some(Arc::new(browser)),
        Err(error) => {
            warn!(%error, "Flow mDNS browsing is unavailable; only manual addresses work");
            None
        }
    }
}

/// macOS gives the host name a `.local` suffix. Presentation only.
pub(super) fn machine_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    let name = host.strip_suffix(".local").unwrap_or(&host).trim();
    if name.is_empty() {
        "OpenLogi".to_owned()
    } else {
        name.to_owned()
    }
}

pub(super) fn platform() -> proto::Platform {
    if cfg!(target_os = "macos") {
        proto::Platform::Macos
    } else if cfg!(target_os = "windows") {
        proto::Platform::Windows
    } else if cfg!(target_os = "linux") {
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            proto::Platform::LinuxWayland
        } else {
            proto::Platform::LinuxX11
        }
    } else {
        proto::Platform::Other
    }
}
