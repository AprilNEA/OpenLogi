use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use openlogi_core::config::{
    FlowConfig, FlowConfigParts, FlowDevice, FlowHostSlot, FlowPeer, FlowPeerName, FlowPublicKey,
    KeyModifiers,
};
use openlogi_core::device::DeviceKind;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::generated as proto;
use openlogi_flow::identity::CanonicalDeviceIdentifier;
use openlogi_hid::replay::{ReplayBackend, ReplayTopology};
use openlogi_hid::{ChannelPool, DeviceIoSignal, DeviceRoute, device_io_channel};
use openlogi_hook::{
    DesktopPoint, DisplayBounds, EdgeSegment, PointerProbe, PointerState, Sighting, WarpError,
};

use super::devices::InventoryDevice;
use super::runtime::FlowHardware;
use crate::receiver_access::ReceiverAccess;

pub(super) const MOUSE: &str = "unit:0000000a";
pub(super) const KEYBOARD: &str = "unit:0000000b";
pub(super) const PRESENTER: &str = "unit:0000000c";

pub(super) fn key(value: &str) -> PhysicalDeviceKey {
    PhysicalDeviceKey::parse(value).expect("test keys are canonical")
}

pub(super) fn peer() -> FlowPeerName {
    FlowPeerName::new("desk").expect("valid peer name")
}

pub(super) fn slot(value: u8) -> FlowHostSlot {
    FlowHostSlot::new(value).expect("valid slot")
}

pub(super) fn configured(device: &str, peer_slot: Option<u8>) -> FlowDevice {
    let peers = peer_slot.map_or_else(Default::default, |value| {
        BTreeMap::from([(peer(), slot(value))])
    });
    FlowDevice::new(key(device), slot(0), peers).expect("distinct slots")
}

pub(super) fn config(devices: Vec<FlowDevice>) -> FlowConfig {
    config_with_key(FlowPublicKey::from_bytes([7; 32]), devices)
}

pub(super) fn config_with_key(public_key: FlowPublicKey, devices: Vec<FlowDevice>) -> FlowConfig {
    FlowConfig::try_from(FlowConfigParts {
        enabled: true,
        require_modifier: false,
        clipboard: true,
        peers: vec![FlowPeer {
            name: peer(),
            public_key,
            addresses: Vec::new(),
        }],
        layout: Vec::new(),
        devices,
    })
    .expect("valid Flow config")
}

pub(super) fn record(device: &str, kind: DeviceKind, unit: u8, online: bool) -> InventoryDevice {
    InventoryDevice {
        key: key(device),
        route: Some(DeviceRoute::Bolt {
            receiver_uid: "cafe".into(),
            slot: unit,
        }),
        serial: None,
        unit_id: [0, 0, 0, unit].into(),
        kind,
        online,
    }
}

pub(super) fn unit_identity(unit: u8) -> proto::DeviceIdentity {
    proto::DeviceIdentity {
        ids: vec![CanonicalDeviceIdentifier::unit_id(u32::from(unit)).into()],
        ..Default::default()
    }
}

/// The gate starts open.
pub(super) fn no_hardware() -> (DeviceIoSignal, FlowHardware) {
    let topology = ReplayTopology {
        nodes: Vec::new(),
        channels: Vec::new(),
    };
    let backend = ReplayBackend::new(topology, Vec::new()).expect("an empty topology is valid");
    let (signal, device_io) = device_io_channel();
    let hardware = FlowHardware {
        registry: openlogi_hid::ChannelRegistry::default(),
        channel_pool: ChannelPool::with_backend(Arc::new(backend)),
        receiver_access: ReceiverAccess::default(),
        device_io,
    };
    (signal, hardware)
}

/// What the session of a test shows.
#[derive(Default)]
pub(super) struct FakeDesktop {
    /// What a compositor that does not show the cursor everywhere reports next.
    pub(super) sighting: Option<Sighting>,
    /// The session does not answer.
    pub(super) silent: bool,
    pub(super) armed: Vec<EdgeSegment>,
    pub(super) position: (f64, f64),
    /// A position the desktop shows only after the next read, as when the
    /// hook reports motion before the desktop applies it.
    pub(super) catch_up: Option<(f64, f64)>,
    pub(super) control: bool,
    pub(super) displays: Vec<DisplayBounds>,
    pub(super) warps: Vec<(f64, f64)>,
}

/// A desktop session that a test moves the cursor and the keys of.
#[derive(Clone, Default)]
pub(super) struct FakeSession(pub(super) Arc<Mutex<FakeDesktop>>);

impl FakeSession {
    pub(super) fn with_displays(displays: &[(f64, f64, f64, f64)]) -> Self {
        let fake = Self::default();
        fake.set_displays(displays);
        fake
    }

    pub(super) fn update(&self, change: impl FnOnce(&mut FakeDesktop)) {
        change(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner));
    }

    pub(super) fn set_displays(&self, displays: &[(f64, f64, f64, f64)]) {
        self.update(|state| {
            state.displays = displays
                .iter()
                .map(|&(x, y, width, height)| DisplayBounds {
                    x,
                    y,
                    width,
                    height,
                })
                .collect();
        });
    }

    pub(super) fn at(&self, x: f64, y: f64, control: bool) {
        self.update(|state| {
            state.position = (x, y);
            state.control = control;
        });
    }

    pub(super) fn warps(&self) -> Vec<(f64, f64)> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .warps
            .clone()
    }
}

impl PointerProbe for FakeSession {
    fn arm(&mut self, edges: &[EdgeSegment]) {
        self.update(|state| state.armed = edges.to_vec());
    }

    fn observe(&mut self) -> Option<Sighting> {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.silent {
            return None;
        }
        if let Some(sighting) = state.sighting.take() {
            return Some(sighting);
        }
        let position = state.position;
        if let Some(caught_up) = state.catch_up.take() {
            state.position = caught_up;
        }
        Some(Sighting::At(PointerState {
            position: DesktopPoint {
                x: position.0,
                y: position.1,
            },
            modifiers: Some(KeyModifiers {
                control: state.control,
                ..KeyModifiers::default()
            }),
        }))
    }

    fn modifiers(&mut self) -> Option<KeyModifiers> {
        let state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        Some(KeyModifiers {
            control: state.control,
            ..KeyModifiers::default()
        })
    }

    fn displays(&mut self) -> Vec<DisplayBounds> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .displays
            .clone()
    }

    fn warp(&mut self, to: DesktopPoint) -> Result<(), WarpError> {
        self.update(|state| state.warps.push((to.x, to.y)));
        Ok(())
    }
}
