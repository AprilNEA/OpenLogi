//! The local devices Flow can move, and how they are described to peers.
//!
//! The orchestrator publishes every inventory device that has a physical key,
//! online or not. [`LocalDevices::join`] keeps the ones the Flow configuration
//! names. An offline device stays in the view because its transition to
//! online is the receiver's evidence that a handoff arrived. A configured
//! device the inventory does not list at all, such as a Bluetooth device
//! connected to another computer, can still be named by a peer's request.
//! [`Presence`] keeps that view up to date and says who holds each device.

mod presence;

use openlogi_core::config::{FlowConfig, FlowDevice, FlowHostSlot, FlowPeerName};
use openlogi_core::device::DeviceKind;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::generated as proto;
use openlogi_flow::identity::{CanonicalDeviceIdentifier, same_device};
use openlogi_flow::sas::PublicKey;
use openlogi_hid::DeviceRoute;

pub(crate) use presence::{Place, Presence};

/// One inventory device as the orchestrator reports it to Flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InventoryDevice {
    /// The key the Flow configuration names the device by.
    pub(crate) key: PhysicalDeviceKey,
    /// How to address the device, when the inventory can.
    pub(crate) route: Option<DeviceRoute>,
    /// The device serial, when the transport reports one.
    pub(crate) serial: Option<String>,
    /// The HID++ unit id; all zeros when unknown.
    pub(crate) unit_id: [u8; 4],
    /// What the device is.
    pub(crate) kind: DeviceKind,
    /// Whether the device is present and awake on this host.
    pub(crate) online: bool,
}

/// One configured Flow device joined with its inventory record.
#[derive(Clone, Debug)]
pub(crate) struct LocalDevice {
    config: FlowDevice,
    identity: proto::DeviceIdentity,
    route: Option<DeviceRoute>,
    kind: DeviceKind,
    /// The last local observation, from inventory or a confirmed radio arrival.
    online: bool,
    holder: Holder,
}

/// Who holds a device, as far as the peers told this host.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holder {
    /// No peer claims the device, so the inventory decides.
    Unclaimed,
    /// A peer holds the device, whatever the inventory still lists.
    Peer {
        /// The peer.
        key: PublicKey,
        /// Whether a `PeerState` without the device ends the hold. Until the
        /// peer has listed the device, such a state may be older than the
        /// hold: states, requests and results travel on separate streams.
        confirmed: bool,
    },
    /// The peer that held the device let go of it. A device the inventory
    /// lists is then taken to be here, but peers are not told so: that would
    /// pass their own report back to them as news, and two hosts with late
    /// inventories could take the device from each other forever.
    LetGo,
}

impl LocalDevice {
    /// The configuration key.
    pub(crate) const fn key(&self) -> &PhysicalDeviceKey {
        self.config.key()
    }

    /// The identity announced to peers.
    pub(crate) const fn identity(&self) -> &proto::DeviceIdentity {
        &self.identity
    }

    /// Whether the device was seen online here and no peer is known to hold it.
    pub(crate) const fn is_here(&self) -> bool {
        self.online && !matches!(self.holder, Holder::Peer { .. })
    }

    /// Tell peers when this host saw the device connect since a peer last held it.
    const fn is_reported(&self) -> bool {
        self.online && matches!(self.holder, Holder::Unclaimed)
    }

    /// The local receiver slot and physical unit ID to verify on arrival.
    pub(crate) fn arrival_target(&self) -> Option<(&DeviceRoute, [u8; 4])> {
        let route = self.route.as_ref()?;
        let unit = self.identity.ids.iter().find_map(|id| {
            match CanonicalDeviceIdentifier::try_from(id).ok()? {
                CanonicalDeviceIdentifier::UnitId(unit) => Some(unit.to_be_bytes()),
                _ => None,
            }
        })?;
        Some((route, unit))
    }

    /// Whether the device moves the cursor, so its arrival places the cursor.
    pub(crate) const fn is_pointing(&self) -> bool {
        is_pointing(self.kind)
    }
}

/// A device this host can send to one peer.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OutgoingDevice {
    /// The configuration key.
    pub(crate) key: PhysicalDeviceKey,
    /// How to address the device.
    pub(crate) route: DeviceRoute,
    /// The Easy-Switch slot that reaches the peer.
    pub(crate) slot: FlowHostSlot,
    /// The identity named in the handoff request.
    pub(crate) identity: proto::DeviceIdentity,
    /// Whether a peer is said to hold the device although the inventory lists
    /// it online. Only the device can tell which is right.
    pub(crate) claimed: bool,
}

/// The configured Flow devices, split by whether the inventory lists them.
#[derive(Clone, Debug, Default)]
pub(crate) struct LocalDevices {
    /// The devices the inventory lists, in handoff order: pointing devices
    /// first, keyboards last.
    listed: Vec<LocalDevice>,
    /// The keys of the configured devices the inventory does not list.
    unlisted: Vec<PhysicalDeviceKey>,
}

impl LocalDevices {
    /// Join the configured devices with the inventory. A listed device that
    /// has neither a serial nor a unit id cannot take part and is left out.
    pub(crate) fn join(config: &FlowConfig, inventory: &[InventoryDevice]) -> Self {
        let mut listed = Vec::new();
        let mut unlisted = Vec::new();
        for configured in config.devices() {
            // The inventory keys a device by its serial when it has one, but
            // the configuration may name the same device by its unit id. A
            // device seen on two routes, such as a receiver and Bluetooth, has
            // a record for each; the online, addressable one is the device.
            let Some(record) = inventory
                .iter()
                .filter(|record| {
                    record.key == *configured.key()
                        || configured
                            .key()
                            .names_identity(record.serial.as_deref(), record.unit_id)
                })
                .min_by_key(|record| (!record.online, record.route.is_none()))
            else {
                unlisted.push(configured.key().clone());
                continue;
            };
            if let Some(identity) = identity(configured.key(), record) {
                listed.push(LocalDevice {
                    config: configured.clone(),
                    identity,
                    route: record.route.clone(),
                    kind: record.kind,
                    online: record.online,
                    holder: Holder::Unclaimed,
                });
            }
        }
        listed.sort_by(|a, b| {
            handoff_rank(a.kind)
                .cmp(&handoff_rank(b.kind))
                .then_with(|| a.key().cmp(b.key()))
        });
        Self { listed, unlisted }
    }

    /// Every listed device, in handoff order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = &LocalDevice> {
        self.listed.iter()
    }

    /// The devices the inventory lists online that can be sent to `peer`, in
    /// handoff order. One that a peer is said to hold is marked as claimed
    /// instead of left out: it can have come back without the inventory seeing
    /// it, and would then stay behind the others.
    pub(crate) fn outgoing(&self, peer: &FlowPeerName) -> Vec<OutgoingDevice> {
        self.listed
            .iter()
            .filter(|device| device.online)
            .filter_map(|device| {
                Some(OutgoingDevice {
                    key: device.key().clone(),
                    route: device.route.clone()?,
                    slot: device.config.peer_slot(peer.as_str())?,
                    identity: device.identity.clone(),
                    claimed: !device.is_here(),
                })
            })
            .collect()
    }

    /// Set each listed device's holder to what `holder` decides. Returns
    /// whether a device came here or left.
    fn assign_holders(&mut self, mut holder: impl FnMut(&LocalDevice) -> Holder) -> bool {
        let mut changed = false;
        for device in &mut self.listed {
            let was_here = device.is_here();
            device.holder = holder(device);
            changed |= device.is_here() != was_here;
        }
        changed
    }

    /// The listed device a peer's identity denotes. A malformed identity
    /// matches nothing.
    pub(crate) fn find(&self, identity: &proto::DeviceIdentity) -> Option<&LocalDevice> {
        self.listed
            .iter()
            .find(|device| same_device(identity, &device.identity).unwrap_or(false))
    }

    /// The key of the configured, unlisted device a peer's identity denotes.
    ///
    /// Such a device has no identity here yet: after a restart a Unifying
    /// device away on another computer has no cached probe, and a Bluetooth
    /// device connected to another computer is not enumerated at all. Each of
    /// the peer's serial and unit id is matched against the configured keys
    /// with [`PhysicalDeviceKey::names_identity`]. A malformed identity matches
    /// nothing.
    pub(crate) fn find_unlisted(
        &self,
        identity: &proto::DeviceIdentity,
    ) -> Option<&PhysicalDeviceKey> {
        let mut ids = Vec::with_capacity(identity.ids.len());
        for id in &identity.ids {
            ids.push(match CanonicalDeviceIdentifier::try_from(id).ok()? {
                CanonicalDeviceIdentifier::Serial(serial) => (Some(serial), [0; 4]),
                CanonicalDeviceIdentifier::UnitId(unit) => (None, unit.to_be_bytes()),
                CanonicalDeviceIdentifier::BluetoothAddress(_) => continue,
            });
        }
        self.unlisted.iter().find(|unlisted| {
            ids.iter()
                .any(|(serial, unit)| unlisted.names_identity(serial.as_deref(), *unit))
        })
    }

    /// The key of the configured device a peer's identity denotes, listed or not.
    fn key_of(&self, identity: &proto::DeviceIdentity) -> Option<&PhysicalDeviceKey> {
        self.find(identity)
            .map(LocalDevice::key)
            .or_else(|| self.find_unlisted(identity))
    }

    /// The `AnnounceDevices` whole-state notification at `revision`.
    pub(crate) fn announce(&self, revision: u64) -> proto::AnnounceDevices {
        proto::AnnounceDevices {
            devices: self
                .listed
                .iter()
                .map(|device| {
                    let mut view = proto::DeviceView {
                        channel_to_me: u32::from(device.config.self_slot().get()),
                        connected: device.is_reported(),
                        // The inventory does not read HID++ 0x1814 host info;
                        // zero tells the peer the count is unknown.
                        host_count: 0,
                        ..Default::default()
                    };
                    *view.identity.get_or_insert_default() = device.identity.clone();
                    view
                })
                .collect(),
            revision,
            ..Default::default()
        }
    }

    /// The identities of the devices this host tells peers it holds.
    pub(crate) fn held(&self) -> Vec<proto::DeviceIdentity> {
        self.listed
            .iter()
            .filter(|device| device.is_reported())
            .map(|device| device.identity.clone())
            .collect()
    }
}

/// The identity peers correlate the device by. `None` when the inventory has
/// neither a serial nor a unit id for it.
fn identity(key: &PhysicalDeviceKey, record: &InventoryDevice) -> Option<proto::DeviceIdentity> {
    let mut ids = Vec::with_capacity(2);
    if let Some(serial) = record.serial.as_deref().filter(|serial| !serial.is_empty()) {
        ids.push(CanonicalDeviceIdentifier::serial(serial).into());
    }
    if record.unit_id != [0; 4] {
        ids.push(CanonicalDeviceIdentifier::unit_id(u32::from_be_bytes(record.unit_id)).into());
    }
    (!ids.is_empty()).then(|| proto::DeviceIdentity {
        ids,
        name: key.as_str().to_owned(),
        category: category(record.kind).into(),
        ..Default::default()
    })
}

const fn is_pointing(kind: DeviceKind) -> bool {
    matches!(
        kind,
        DeviceKind::Mouse | DeviceKind::Trackball | DeviceKind::Touchpad
    )
}

/// [`is_pointing`] for a device a peer describes, by the category the peer gave
/// it. This host may not know the device's kind yet.
pub(crate) fn names_pointing_device(identity: &proto::DeviceIdentity) -> bool {
    identity.category.as_known().is_some_and(|category| {
        matches!(
            category,
            proto::DeviceCategory::Mouse
                | proto::DeviceCategory::Trackball
                | proto::DeviceCategory::Touchpad
        )
    })
}

/// Pointing devices move first so the cursor follows the user's hand;
/// keyboards move last.
const fn handoff_rank(kind: DeviceKind) -> u8 {
    if is_pointing(kind) {
        0
    } else if kind.is_keyboard_family() {
        2
    } else {
        1
    }
}

const fn category(kind: DeviceKind) -> proto::DeviceCategory {
    if kind.is_keyboard_family() {
        return proto::DeviceCategory::Keyboard;
    }
    match kind {
        DeviceKind::Mouse => proto::DeviceCategory::Mouse,
        DeviceKind::Trackball => proto::DeviceCategory::Trackball,
        DeviceKind::Touchpad => proto::DeviceCategory::Touchpad,
        DeviceKind::Presenter => proto::DeviceCategory::Presenter,
        // The keyboard family returned above.
        DeviceKind::Keyboard
        | DeviceKind::Numpad
        | DeviceKind::Dialpad
        | DeviceKind::Remote
        | DeviceKind::Tablet
        | DeviceKind::Gamepad
        | DeviceKind::Joystick
        | DeviceKind::Headset
        | DeviceKind::Camera
        | DeviceKind::Unknown
        | DeviceKind::Light => proto::DeviceCategory::Other,
    }
}

#[cfg(test)]
mod tests;
