//! The Flow actor: the one owner of a generation's mutable state.

use std::sync::Arc;
use std::time::Duration;

use openlogi_core::config::{FlowConfig, FlowPeer, FlowPeerName, FlowPublicKey};
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::frame::{Envelope, FrameKind, InboundRole};
use openlogi_flow::generated as proto;
use openlogi_flow::sas::PublicKey;
use openlogi_flow::session::{LinkState, PeerSessionHandle, SessionManager, TrustedInitialState};
use openlogi_flow::transport::{
    FlowConnection, IncomingRpc, TransportError, error_envelope, message_envelope,
};
use openlogi_ipc::{FlowLinkState, FlowPeerStatus};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tracing::{debug, info, warn};

use super::clipboard::ClipboardSync;
use super::link::NOTIFY_TIMEOUT;
use super::sender::{self, FlowHardware, KeyboardHold, Negotiation, SendReport, Sent};
use super::{Event, unix_millis};
use crate::flow::devices::{InventoryDevice, OutgoingDevice, Presence};
use crate::flow::edge::{ArmedSides, EdgeCrossing};
use crate::flow::follow_up::{AttemptOutcome, FollowUp, Validity};
use crate::flow::handoff::{
    ArmDecision, CancelOutcome, CompletedTransfer, IncomingLedger, TransferId, entry_point,
};
use crate::flow::pointer::{PointerSettings, PointerThread};
use crate::observable::ObservableState;
use crate::watchers::retry::wait_for_deadline;

pub(super) struct ActorPeer {
    key: PublicKey,
    name: FlowPeerName,
    public_key: FlowPublicKey,
    link: LinkState,
    frames: mpsc::Sender<Envelope>,
    /// Set by [`Actor::attach`] once the sessions run.
    handle: Option<PeerSessionHandle>,
}

impl ActorPeer {
    pub(super) fn new(key: PublicKey, peer: &FlowPeer, frames: mpsc::Sender<Envelope>) -> Self {
        Self {
            key,
            name: peer.name.clone(),
            public_key: peer.public_key,
            link: LinkState::Lost,
            frames,
            handle: None,
        }
    }

    fn connection(&self) -> Option<Arc<FlowConnection>> {
        self.handle
            .as_ref()
            .filter(|_| self.link == LinkState::Connected)
            .and_then(PeerSessionHandle::connection)
    }
}

const SENDER_GRACE: Duration = Duration::from_secs(3);

pub(super) struct ActorInputs {
    pub(super) events: mpsc::Receiver<Event>,
    pub(super) events_tx: mpsc::Sender<Event>,
    pub(super) crossings: mpsc::Receiver<EdgeCrossing>,
    pub(super) sees_edges: watch::Receiver<bool>,
    pub(super) stop: watch::Receiver<bool>,
}

struct Outgoing {
    peer: PublicKey,
    transfer_id: TransferId,
    /// Taken when the peer's result arrives.
    result: Option<oneshot::Sender<proto::HandoffResult>>,
    recalled: watch::Sender<bool>,
    task: JoinHandle<()>,
    _departures: JoinSet<bool>,
}

pub(super) struct Actor {
    config: Arc<FlowConfig>,
    configs: watch::Receiver<Arc<FlowConfig>>,
    peers: Vec<ActorPeer>,
    inventory: watch::Receiver<Arc<[InventoryDevice]>>,
    presence: Presence,
    ledger: IncomingLedger,
    arrivals: JoinSet<Option<PhysicalDeviceKey>>,
    state: watch::Sender<TrustedInitialState>,
    revision: u64,
    pointer: PointerThread,
    observable: Arc<ObservableState>,
    hardware: FlowHardware,
    clipboard: ClipboardSync,
    outgoing: Option<Outgoing>,
    /// Ends when the leader leaves the peer or the link is lost. An empty
    /// plan still covers a keyboard whose request has not reached us yet.
    follow_up: Option<FollowUp>,
    events: mpsc::Receiver<Event>,
    events_tx: mpsc::Sender<Event>,
    crossings: mpsc::Receiver<EdgeCrossing>,
    /// False once the pointer thread has gone, which it does at once when
    /// this session has no pointer probe (Wayland, or no display). Incoming
    /// handoffs still work; only outgoing ones need a crossing.
    crossings_open: bool,
    sees_edges: watch::Receiver<bool>,
    stop: watch::Receiver<bool>,
}

impl Actor {
    #[expect(
        clippy::too_many_arguments,
        reason = "built once, from the generation's parts"
    )]
    pub(super) fn new(
        mut configs: watch::Receiver<Arc<FlowConfig>>,
        peers: Vec<ActorPeer>,
        mut inventory: watch::Receiver<Arc<[InventoryDevice]>>,
        state: watch::Sender<TrustedInitialState>,
        pointer: PointerThread,
        observable: Arc<ObservableState>,
        hardware: FlowHardware,
        clipboard: ClipboardSync,
        inputs: ActorInputs,
    ) -> Self {
        let ActorInputs {
            events,
            events_tx,
            crossings,
            sees_edges,
            stop,
        } = inputs;
        let config = Arc::clone(&configs.borrow_and_update());
        let presence = Presence::new(Arc::clone(&config), &inventory.borrow_and_update());
        let mut actor = Self {
            config,
            configs,
            peers,
            inventory,
            presence,
            ledger: IncomingLedger::default(),
            arrivals: JoinSet::new(),
            state,
            revision: initial_revision(),
            pointer,
            observable,
            hardware,
            clipboard,
            outgoing: None,
            follow_up: None,
            events,
            events_tx,
            crossings,
            crossings_open: true,
            sees_edges,
            stop,
        };
        actor.publish_state();
        actor.publish_status();
        actor
    }

    pub(super) fn attach(&mut self, sessions: &SessionManager) {
        for peer in &mut self.peers {
            peer.handle = sessions.peer(peer.key).cloned();
        }
        self.arm_pointer();
    }

    pub(super) async fn run(mut self) {
        loop {
            self.follow_up();
            let deadline = self.ledger.deadline();
            if deadline.is_none() && !self.arrivals.is_empty() {
                // No device is expected: stop listening for link changes.
                self.arrivals = JoinSet::new();
            }
            tokio::select! {
                biased;
                _ = self.stop.changed() => break,
                event = self.events.recv() => match event {
                    Some(event) => self.handle(event),
                    None => break,
                },
                // A device on its way here was accepted under the old
                // configuration and has to be found in it. No crossing starts
                // before it arrived either, so nothing waits for the new one.
                changed = self.configs.changed(), if !self.ledger.awaits_pointer() => {
                    if changed.is_err() {
                        break;
                    }
                    self.config_changed();
                }
                changed = self.inventory.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    self.inventory_changed();
                }
                () = wait_for_deadline(deadline) => self.expire(),
                // No longer polled once the pointer thread is gone.
                Ok(()) = self.sees_edges.changed() => {
                    self.observable.set_flow_pointer(*self.sees_edges.borrow_and_update());
                }
                proof = self.arrivals.join_next(), if !self.arrivals.is_empty() => {
                    if let Some(Ok(Some(device))) = proof {
                        self.presence.local_arrived(&device);
                        self.devices_changed();
                    }
                }
                crossing = self.crossings.recv(), if self.crossings_open => {
                    if let Some(crossing) = crossing {
                        self.crossed(&crossing);
                    } else {
                        info!("Flow has no pointer in this session; outgoing handoffs are off");
                        self.crossings_open = false;
                    }
                }
            }
        }
        if let Some(outgoing) = self.outgoing.take() {
            // The sender sees the stop signal and returns without waiting for
            // a result.
            let mut task = outgoing.task;
            if tokio::time::timeout(SENDER_GRACE, &mut task).await.is_err() {
                warn!("the Flow sender did not stop in time");
                task.abort();
            }
        }
        let pointer = self.pointer;
        if tokio::task::spawn_blocking(move || pointer.stop())
            .await
            .is_err()
        {
            warn!("the Flow pointer thread could not be stopped");
        }
    }

    fn handle(&mut self, event: Event) {
        match event {
            Event::Link { peer, state } => self.link_changed(peer, state),
            Event::Connection { peer } => self.presence.connection_started(peer),
            Event::Request { peer, rpc } => self.request(peer, rpc),
            Event::Notification { peer, envelope } => self.notification(peer, &envelope),
            Event::Sent { transfer_id, sent } => self.sent(transfer_id, &sent),
        }
    }

    fn link_changed(&mut self, key: PublicKey, state: LinkState) {
        let Some(peer) = self.peers.iter_mut().find(|peer| peer.key == key) else {
            return;
        };
        if peer.link != state {
            info!(peer = %peer.name, ?state, "Flow peer link changed");
            peer.link = state;
            if state == LinkState::Lost {
                // A device that connects here meanwhile is used here. It must
                // not leave the user when the peer comes back.
                self.follow_up.take_if(|follow_up| follow_up.peer() == key);
            }
            self.publish_status();
            self.arm_pointer();
        }
    }

    fn arm_pointer(&self) {
        let sides = self
            .config
            .layout()
            .iter()
            .filter(|layout| {
                self.peers
                    .iter()
                    .any(|peer| peer.name == layout.peer && peer.link == LinkState::Connected)
            })
            .map(|layout| layout.edge);
        self.pointer.configure(PointerSettings {
            sides: ArmedSides::from_sides(sides),
            require_modifier: self.config.require_modifier,
        });
    }

    /// A crossing waits for the transfer that is being sent, and for the pointing
    /// device of one that is arriving.
    fn crossed(&mut self, crossing: &EdgeCrossing) {
        if self.outgoing.is_some() || self.ledger.awaits_pointer() {
            debug!(?crossing.side, "Flow transfer in progress; crossing ignored");
            return;
        }
        let Some(peer) = self
            .config
            .layout()
            .iter()
            .find(|layout| layout.edge == crossing.side)
            .and_then(|layout| self.peers.iter().find(|peer| peer.name == layout.peer))
        else {
            return;
        };
        let Some(connection) = peer.connection() else {
            debug!(peer = %peer.name, "Flow peer not connected; crossing ignored");
            return;
        };
        let devices = self.presence.devices().outgoing(&peer.name);
        if devices.is_empty() {
            debug!(peer = %peer.name, "no device to hand to the Flow peer");
            return;
        }
        if let Some(done) = self.ledger.leave() {
            self.finish(&done);
        }
        let entry = entry_point(crossing);
        let now = Instant::now();
        self.follow_up = Some(FollowUp::new(
            peer.key,
            entry.clone(),
            &devices,
            self.presence.resting_here(&peer.name, now),
            now,
        ));
        self.outgoing = Some(self.send_devices(peer, connection, devices, entry, None));
    }

    fn follow_up(&mut self) {
        let now = Instant::now();
        let Some(follow_up) = self.follow_up.as_mut() else {
            return;
        };
        if !follow_up.observe(&self.presence, now) {
            self.follow_up = None;
            return;
        }
        if self.outgoing.is_some() {
            return;
        }
        let Some((peer, connection)) = self
            .peers
            .iter()
            .find(|peer| peer.key == follow_up.peer())
            .and_then(|peer| Some((peer, peer.connection()?)))
        else {
            return;
        };
        let devices = follow_up.take_due(&self.presence, &peer.name);
        if devices.is_empty() {
            return;
        }
        info!(peer = %peer.name, "sending on devices that missed the crossing");
        let entry = follow_up.entry().clone();
        let follows = Some(follow_up.validity());
        self.outgoing = Some(self.send_devices(peer, connection, devices, entry, follows));
    }

    /// `follows` is set when the devices only follow an earlier crossing.
    fn send_devices(
        &self,
        peer: &ActorPeer,
        connection: Arc<FlowConnection>,
        devices: Vec<OutgoingDevice>,
        entry: proto::EntryPoint,
        follows: Option<Validity>,
    ) -> Outgoing {
        let mut departures = JoinSet::new();
        for outgoing in &devices {
            if let Some((route, unit)) = self
                .presence
                .devices()
                .find(&outgoing.identity)
                .and_then(super::super::devices::LocalDevice::arrival_target)
                && let Some(watch) = self.hardware.registry.watch_bolt_link(
                    route,
                    unit,
                    false,
                    self.hardware.device_io.clone(),
                )
            {
                departures.spawn(watch);
            }
        }
        let transfer_id = sender::new_transfer_id();
        info!(
            peer = %peer.name,
            transfer = transfer_id.get(),
            devices = devices.len(),
            "Flow handoff starting"
        );
        let (result_tx, result_rx) = oneshot::channel();
        let hardware = self.hardware.clone();
        let clipboard = self.clipboard.clone();
        let state = self.state.subscribe();
        let (recalled, recalled_rx) = watch::channel(false);
        let keyboard = KeyboardHold {
            modifiers: self.pointer.modifier_keys(),
            recalled: recalled_rx,
        };
        let stop = self.stop.clone();
        let events = self.events_tx.clone();
        let task = tokio::spawn(async move {
            let sent = match sender::acquire_and_prepare(&hardware, &devices).await {
                Ok((lease, switches)) => {
                    let negotiation = Negotiation {
                        connection,
                        transfer_id,
                        entry,
                        switches,
                        result: result_rx,
                        follows,
                        clipboard,
                        state,
                        keyboard,
                        stop,
                        device_io: hardware.device_io.clone(),
                    };
                    sender::negotiate(negotiation, lease).await
                }
                Err(report) => report.into(),
            };
            // The actor may have stopped; nothing is left to tell then.
            let _ = events.send(Event::Sent { transfer_id, sent }).await;
        });
        Outgoing {
            peer: peer.key,
            transfer_id,
            result: Some(result_tx),
            recalled,
            _departures: departures,
            task,
        }
    }

    fn sent(&mut self, transfer_id: TransferId, sent: &Sent) {
        let Sent { report, missed } = sent;
        let ended = self
            .outgoing
            .take_if(|outgoing| outgoing.transfer_id == transfer_id);
        if let Some(outgoing) = ended {
            if let Some(follow_up) = &mut self.follow_up {
                follow_up.sent(match report {
                    SendReport::Withdrawn
                    | SendReport::Cancelled(proto::HandoffCancelReason::Superseded) => {
                        AttemptOutcome::Withdrawn
                    }
                    _ => AttemptOutcome::Finished,
                });
                // Another peer's plan can have replaced the one of this transfer.
                if follow_up.peer() == outgoing.peer {
                    let devices = self.presence.devices();
                    for key in missed.iter().filter_map(|device| devices.key_of(device)) {
                        follow_up.missed(key);
                    }
                }
            }
            // A request can sample an already-empty state after its HID
            // checks. Publish a strict successor even if no inventory changes,
            // so that request cannot leave an equal-revision hold behind.
            self.publish_state();
        }
        info!(
            transfer = transfer_id.get(),
            ?report,
            missed = missed.len(),
            "Flow handoff sent"
        );
    }

    fn request(&mut self, peer: PublicKey, rpc: IncomingRpc) {
        let request = rpc.request();
        let encoded = if request.kind == FrameKind::HandoffRequest {
            match request.decode::<proto::HandoffRequest>(InboundRole::Request) {
                Ok(request) => self.handoff_request(peer, &request),
                Err(_) => error_envelope(proto::ErrorCode::Invalid, "malformed handoff request"),
            }
        } else {
            error_envelope(proto::ErrorCode::UnsupportedKind, "unsupported request")
        };
        let response = match encoded {
            Ok(response) => response,
            Err(error) => {
                // Dropping the stream resets it; the sender's deadline ends
                // the transfer.
                warn!(%error, "could not encode a Flow response");
                return;
            }
        };
        // A failed response does not disarm the transfer: the accept may have reached
        // the sender, so the transfer runs to its deadline.
        tokio::spawn(async move {
            match tokio::time::timeout(NOTIFY_TIMEOUT, rpc.respond(response)).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => debug!(%error, "Flow response not delivered"),
                Err(_) => debug!("Flow response timed out"),
            }
        });
    }

    fn handoff_request(
        &mut self,
        peer: PublicKey,
        request: &proto::HandoffRequest,
    ) -> Result<Envelope, TransportError> {
        let now = Instant::now();
        let decision = self.ledger.arm(
            peer,
            request,
            self.presence.devices(),
            self.config.enabled,
            now,
        );
        match &decision {
            ArmDecision::Armed { accept, entry } => {
                self.arrivals = JoinSet::new();
                for requested in &request.devices {
                    let Some(device) = self.presence.devices().find(requested) else {
                        continue;
                    };
                    let Some((route, expected)) = device.arrival_target() else {
                        continue;
                    };
                    if let Some(watch) = self.hardware.registry.watch_bolt_link(
                        route,
                        expected,
                        true,
                        self.hardware.device_io.clone(),
                    ) {
                        let key = device.key().clone();
                        self.arrivals
                            .spawn(async move { watch.await.then_some(key) });
                    }
                }
                info!(transfer = accept.transfer_id, "Flow handoff armed");
                if let Some(entry) = entry {
                    self.pointer.place(*entry);
                }
                if let Some(outgoing) = &self.outgoing {
                    outgoing.recalled.send_replace(true);
                }
                if self.presence.peer_sends(peer, request, now) {
                    self.devices_changed();
                }
                if self.follow_up.is_none() {
                    self.follow_up = FollowUp::receiving(peer, request, self.presence.devices());
                }
                if let Some(follow_up) = &mut self.follow_up
                    && let Some(target) = self.peers.iter().find(|p| p.key == follow_up.peer())
                {
                    follow_up.include(self.presence.resting_here(&target.name, now).filter(
                        |key| {
                            request.devices.iter().any(|identity| {
                                self.presence.devices().key_of(identity) == Some(*key)
                            })
                        },
                    ));
                }
                message_envelope(FrameKind::HandoffAccept, accept)
            }
            ArmDecision::Duplicate(accept) => message_envelope(FrameKind::HandoffAccept, accept),
            ArmDecision::Replay { accept, result } => {
                self.send(peer, message_envelope(FrameKind::HandoffResult, result));
                message_envelope(FrameKind::HandoffAccept, accept)
            }
            ArmDecision::Rejected(reject) => {
                debug!(transfer = reject.transfer_id, reason = ?reject.reason, "Flow handoff rejected");
                message_envelope(FrameKind::HandoffReject, reject)
            }
        }
    }

    fn notification(&mut self, peer: PublicKey, envelope: &Envelope) {
        match envelope.kind {
            FrameKind::HandoffCancel => {
                let Ok(cancel) = envelope.decode::<proto::HandoffCancel>(InboundRole::Notification)
                else {
                    debug!("malformed Flow handoff cancel");
                    return;
                };
                // Also when a crossing here ended the transfer already.
                self.presence.peer_keeps(peer, cancel.transfer_id);
                match self.ledger.cancel(peer, cancel.transfer_id) {
                    CancelOutcome::Disarmed => {
                        info!(transfer = cancel.transfer_id, "Flow handoff cancelled");
                        self.pointer.stop_waiting();
                    }
                    CancelOutcome::Ignored => {
                        info!(
                            transfer = cancel.transfer_id,
                            "Flow handoff cancel ignored: a device already arrived"
                        );
                    }
                    CancelOutcome::Unknown => {}
                }
            }
            FrameKind::HandoffResult => {
                let Ok(result) = envelope.decode::<proto::HandoffResult>(InboundRole::Notification)
                else {
                    debug!("malformed Flow handoff result");
                    return;
                };
                let waiting = self
                    .outgoing
                    .as_mut()
                    .filter(|outgoing| {
                        outgoing.peer == peer && outgoing.transfer_id.get() == result.transfer_id
                    })
                    .and_then(|outgoing| outgoing.result.take());
                if let Some(waiting) = waiting {
                    // Now, not when the sender reports back: it may still be
                    // writing, and the peer can let go in the meantime.
                    let mut changed = false;
                    for arrival in result.arrivals.iter().filter(|arrival| arrival.arrived) {
                        if let Some(identity) = arrival.device.as_option() {
                            changed |= self.presence.peer_holds(
                                peer,
                                std::slice::from_ref(identity),
                                arrival.state_revision,
                            );
                        }
                    }
                    if changed {
                        self.devices_changed();
                    }
                    // The sender may have given up already.
                    let _ = waiting.send(result);
                }
            }
            FrameKind::PeerState => {
                let Ok(state) = envelope.decode::<proto::PeerState>(InboundRole::Notification)
                else {
                    debug!("malformed Flow peer state");
                    return;
                };
                if self.presence.peer_reported(peer, state) {
                    self.devices_changed();
                }
            }
            kind => debug!(?kind, "Flow notification ignored"),
        }
    }

    /// Transfers already under way go on.
    fn config_changed(&mut self) {
        self.config = Arc::clone(&self.configs.borrow_and_update());
        self.presence.set_config(Arc::clone(&self.config));
        self.inventory_changed();
        self.arm_pointer();
    }

    fn inventory_changed(&mut self) {
        let inventory = Arc::clone(&self.inventory.borrow_and_update());
        self.presence.inventory_changed(&inventory);
        self.devices_changed();
    }

    fn devices_changed(&mut self) {
        if let Some(done) =
            self.ledger
                .observe(self.presence.devices(), Instant::now(), self.revision)
        {
            self.finish(&done);
        }
        self.publish_state();
    }

    fn expire(&mut self) {
        if let Some(done) = self.ledger.expire(Instant::now()) {
            self.finish(&done);
        } else if self.ledger.deadline().is_none() {
            // Given up, also on the devices that were late.
            self.pointer.stop_waiting();
        }
    }

    fn finish(&self, done: &CompletedTransfer) {
        info!(
            transfer = done.result.transfer_id,
            outcome = ?done.result.outcome,
            "Flow handoff finished"
        );
        self.send(
            done.peer,
            message_envelope(FrameKind::HandoffResult, &done.result),
        );
    }

    /// A full queue drops the frame.
    fn send(&self, key: PublicKey, encoded: Result<Envelope, TransportError>) {
        let Some(peer) = self.peers.iter().find(|peer| peer.key == key) else {
            return;
        };
        let envelope = match encoded {
            Ok(envelope) => envelope,
            Err(error) => {
                warn!(%error, "could not encode a Flow frame");
                return;
            }
        };
        let kind = envelope.kind;
        if peer.frames.try_send(envelope).is_err() {
            warn!(peer = %peer.name, ?kind, "Flow peer queue is full; dropped a frame");
        }
    }

    fn publish_state(&mut self) {
        self.revision += 1;
        let state = TrustedInitialState {
            announce_devices: self.presence.devices().announce(self.revision),
            peer_state: proto::PeerState {
                flow_enabled: self.config.enabled,
                held: self.presence.devices().held(),
                revision: self.revision,
                ..Default::default()
            },
        };
        self.state.send_replace(state);
    }

    fn publish_status(&self) {
        self.observable.set_flow_peers(
            self.config.enabled,
            self.peers
                .iter()
                .map(|peer| FlowPeerStatus {
                    name: peer.name.clone(),
                    public_key: peer.public_key,
                    state: match peer.link {
                        LinkState::Connected => FlowLinkState::Connected,
                        LinkState::Degraded => FlowLinkState::Degraded,
                        LinkState::Lost => FlowLinkState::Lost,
                    },
                })
                .collect(),
        );
    }
}

/// A revision above any this machine sent before a restart: peers drop state
/// older than what they hold, so counting from zero again would be ignored.
fn initial_revision() -> u64 {
    unix_millis()
}

#[cfg(test)]
mod tests;
