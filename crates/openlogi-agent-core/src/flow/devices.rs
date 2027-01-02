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
use openlogi_core::device::{DeviceKind, UnitId};
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_flow::generated as proto;
use openlogi_flow::identity::{CanonicalDeviceIdentifier, same_device};
use openlogi_flow::sas::PublicKey;
use openlogi_hid::DeviceRoute;

pub(crate) use presence::{Place, Presence};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct InventoryDevice {
    pub(crate) key: PhysicalDeviceKey,
    pub(crate) route: Option<DeviceRoute>,
    pub(crate) serial: Option<String>,
    /// All zeros when unknown.
    pub(crate) unit_id: UnitId,
    pub(crate) kind: DeviceKind,
    pub(crate) online: bool,
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Holder {
    /// No peer claims the device, so the inventory decides.
    Unclaimed,
    /// A peer holds the device, whatever the inventory still lists.
    Peer { key: PublicKey, since: Hold },
    /// The peer that held the device let go of it. A device the inventory
    /// lists is then taken to be here, but peers are not told so: that would
    /// pass their own report back to them as news, and two hosts with late
    /// inventories could take the device from each other forever.
    LetGo,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hold {
    /// An old peer supplied no causal revision and has not listed the device.
    Unconfirmed,
    /// Only a state newer than this evidence can end the hold.
    Revision(u64),
    /// Every state on the new connection is newer than the hold.
    PreviousConnection,
}

impl Hold {
    const fn released_by(self, revision: u64) -> bool {
        match self {
            Self::Unconfirmed => false,
            Self::Revision(since) => revision > since,
            Self::PreviousConnection => true,
        }
    }
}

impl LocalDevice {
    pub(crate) const fn key(&self) -> &PhysicalDeviceKey {
        self.config.key()
    }

    pub(crate) const fn identity(&self) -> &proto::DeviceIdentity {
        &self.identity
    }

    pub(crate) const fn is_here(&self) -> bool {
        self.online && !matches!(self.holder, Holder::Peer { .. })
    }

    const fn is_reported(&self) -> bool {
        self.online && matches!(self.holder, Holder::Unclaimed)
    }

    pub(crate) fn arrival_target(&self) -> Option<(&DeviceRoute, UnitId)> {
        let route = self.route.as_ref()?;
        let unit = self.identity.ids.iter().find_map(|id| {
            match CanonicalDeviceIdentifier::try_from(id).ok()? {
                CanonicalDeviceIdentifier::UnitId(unit) => Some(unit.to_be_bytes()),
                _ => None,
            }
        })?;
        Some((route, unit.into()))
    }

    /// A pointing device's arrival places the cursor.
    pub(crate) const fn is_pointing(&self) -> bool {
        self.kind.is_pointing()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct OutgoingDevice {
    pub(crate) key: PhysicalDeviceKey,
    pub(crate) route: DeviceRoute,
    pub(crate) slot: FlowHostSlot,
    pub(crate) identity: proto::DeviceIdentity,
    /// Whether a peer is said to hold the device although the inventory lists
    /// it online. Only the device can tell which is right.
    pub(crate) claimed: bool,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct LocalDevices {
    /// In handoff order: pointing devices first, keyboards last.
    listed: Vec<LocalDevice>,
    unlisted: Vec<PhysicalDeviceKey>,
}

impl LocalDevices {
    /// A listed device that has neither a serial nor a unit id cannot take part
    /// and is left out.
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

    pub(crate) fn iter(&self) -> impl Iterator<Item = &LocalDevice> {
        self.listed.iter()
    }

    /// A device that a peer is said to hold is marked as claimed instead of left
    /// out: it can have come back without the inventory seeing it, and would then
    /// stay behind the others.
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

    /// Returns whether local presence or the state reported to peers changed.
    fn assign_holders(&mut self, mut holder: impl FnMut(&LocalDevice) -> Holder) -> bool {
        let mut changed = false;
        for device in &mut self.listed {
            let was_here = device.is_here();
            let was_reported = device.is_reported();
            device.holder = holder(device);
            changed |= device.is_here() != was_here || device.is_reported() != was_reported;
        }
        changed
    }

    pub(crate) fn find(&self, identity: &proto::DeviceIdentity) -> Option<&LocalDevice> {
        self.listed
            .iter()
            .find(|device| same_device(identity, &device.identity).unwrap_or(false))
    }

    /// An unlisted device has no identity here yet: after a restart a Unifying
    /// device away on another computer has no cached probe, and a Bluetooth device
    /// connected to another computer is not enumerated at all.
    pub(crate) fn find_unlisted(
        &self,
        identity: &proto::DeviceIdentity,
    ) -> Option<&PhysicalDeviceKey> {
        let mut ids = Vec::with_capacity(identity.ids.len());
        for id in &identity.ids {
            ids.push(match CanonicalDeviceIdentifier::try_from(id).ok()? {
                CanonicalDeviceIdentifier::Serial(serial) => (Some(serial), UnitId::UNKNOWN),
                CanonicalDeviceIdentifier::UnitId(unit) => (None, unit.to_be_bytes().into()),
                CanonicalDeviceIdentifier::BluetoothAddress(_) => continue,
            });
        }
        self.unlisted.iter().find(|unlisted| {
            ids.iter()
                .any(|(serial, unit)| unlisted.names_identity(serial.as_deref(), *unit))
        })
    }

    pub(crate) fn key_of(&self, identity: &proto::DeviceIdentity) -> Option<&PhysicalDeviceKey> {
        self.find(identity)
            .map(LocalDevice::key)
            .or_else(|| self.find_unlisted(identity))
    }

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

    pub(crate) fn held(&self) -> Vec<proto::DeviceIdentity> {
        self.listed
            .iter()
            .filter(|device| device.is_reported())
            .map(|device| device.identity.clone())
            .collect()
    }
}

fn identity(key: &PhysicalDeviceKey, record: &InventoryDevice) -> Option<proto::DeviceIdentity> {
    let mut ids = Vec::with_capacity(2);
    if let Some(serial) = record.serial.as_deref().filter(|serial| !serial.is_empty()) {
        ids.push(CanonicalDeviceIdentifier::serial(serial).into());
    }
    if record.unit_id.is_known() {
        ids.push(
            CanonicalDeviceIdentifier::unit_id(u32::from_be_bytes(record.unit_id.into_inner()))
                .into(),
        );
    }
    (!ids.is_empty()).then(|| proto::DeviceIdentity {
        ids,
        name: key.as_str().to_owned(),
        category: category(record.kind).into(),
        ..Default::default()
    })
}

/// Goes by the category the peer gave: this host may not know the device's
/// kind yet.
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
    if kind.is_pointing() {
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
        | DeviceKind::Remote
        | DeviceKind::Tablet
        | DeviceKind::Gamepad
        | DeviceKind::Joystick
        | DeviceKind::Headset
        | DeviceKind::Camera
        | DeviceKind::Unknown
        | DeviceKind::Light
        | DeviceKind::Microphone => proto::DeviceCategory::Other,
    }
}

#[cfg(test)]
mod tests;
