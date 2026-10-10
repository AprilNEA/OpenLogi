//! Canonical device ordering shared by the GUI carousel and the agent's
//! no-selection fallback.
//!
//! HID enumeration order shifts as devices wake, sleep, or are reselected, so
//! both processes order devices by a stable, route-derived identity instead.
//! Sharing the key keeps device order deterministic. The agent additionally
//! excludes standalone raw-HID devices when choosing its input-capture target;
//! they remain ordered here for inventory, display, and settings re-apply.

use crate::device::{ReceiverUid, UnitId};
use crate::hid::DeviceRoute;

/// Identifies one physical device across inventory snapshots and restarts.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PhysicalDeviceKey(String);

/// Receiver UID + slot and serial/non-zero unit identities are stable and
/// unique. OS-node identities on raw HID routes are deliberately retained here
/// only so a transient inventory record can still be ordered; they cannot
/// become a [`PhysicalDeviceKey`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeviceStableId {
    /// Bolt and Unifying share this variant so order agrees regardless of receiver
    /// family.
    Bolt {
        /// Case-folded receiver unique id.
        receiver_uid: ReceiverUid,
        /// Pairing slot on the receiver.
        slot: u8,
    },
    /// Attached straight to the host (USB or Bluetooth).
    Direct {
        /// USB vendor id.
        vendor_id: u16,
        /// USB product id.
        product_id: u16,
        /// Disambiguates two same-model direct devices.
        identity: DeviceIdentity,
    },
    /// A standalone raw-HID device.
    RawHid {
        /// USB vendor id.
        vendor_id: u16,
        /// USB product id.
        product_id: u16,
        /// HID usage page.
        usage_page: u16,
        /// HID usage id.
        usage_id: u16,
        /// Case-folded OS-node- or serial-derived identity.
        identity: String,
    },
    /// No route was reported.
    Unknown {
        /// Pairing slot, when known.
        slot: u8,
        /// Disambiguates two same-model routeless devices.
        identity: DeviceIdentity,
    },
}

/// A device's own identity, used to disambiguate two same-model direct devices.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum DeviceIdentity {
    /// Case-folded serial number.
    Serial(String),
    /// Raw HID++ unit id, used when no serial is reported.
    Unit(UnitId),
}

impl DeviceIdentity {
    /// Prefer the serial number (case-folded) when present, else the unit id.
    #[must_use]
    pub fn from_parts(serial: Option<&str>, unit_id: UnitId) -> Self {
        serial
            .filter(|serial| !serial.is_empty())
            .map_or(Self::Unit(unit_id), |serial| {
                Self::Serial(serial.to_ascii_lowercase())
            })
    }
}

impl DeviceStableId {
    /// `slot` is only consulted for a routeless device (the Bolt/Direct cases carry
    /// their own slot / addressing inside the route).
    #[must_use]
    pub fn from_parts(
        route: Option<&DeviceRoute>,
        slot: u8,
        serial: Option<&str>,
        unit_id: UnitId,
    ) -> Self {
        match route {
            Some(
                DeviceRoute::Bolt { receiver_uid, slot }
                | DeviceRoute::Unifying { receiver_uid, slot }
                | DeviceRoute::Hidpp20Receiver { receiver_uid, slot },
            ) => Self::Bolt {
                receiver_uid: receiver_uid.case_folded(),
                slot: *slot,
            },
            Some(DeviceRoute::Direct {
                vendor_id,
                product_id,
            }) => Self::Direct {
                vendor_id: *vendor_id,
                product_id: *product_id,
                identity: DeviceIdentity::from_parts(serial, unit_id),
            },
            Some(DeviceRoute::RawHid {
                vendor_id,
                product_id,
                usage_page,
                usage_id,
                identity,
            }) => Self::RawHid {
                vendor_id: *vendor_id,
                product_id: *product_id,
                usage_page: *usage_page,
                usage_id: *usage_id,
                identity: identity.to_ascii_lowercase(),
            },
            None => Self::Unknown {
                slot,
                identity: DeviceIdentity::from_parts(serial, unit_id),
            },
        }
    }

    /// Unlike [`Self::physical_key`], this also represents a direct or
    /// routeless device whose only reported identity is an all-zero unit id.
    /// Such a key is suitable for short-lived UI bookkeeping only and must not
    /// be written to configuration.
    ///
    /// This intentionally keys receiver-connected devices by receiver UID +
    /// pairing slot rather than model id, so two identical mice paired to the
    /// same receiver can carry different settings.
    #[must_use]
    pub fn runtime_key(&self) -> String {
        match self {
            Self::Bolt { receiver_uid, slot } => format!("receiver:{receiver_uid}:slot:{slot}"),
            Self::Direct {
                vendor_id,
                product_id,
                identity,
            } => format!("direct:{vendor_id:04x}:{product_id:04x}:{}", identity.key()),
            Self::RawHid {
                vendor_id,
                product_id,
                usage_page,
                usage_id,
                identity,
            } => format!(
                "raw:{vendor_id:04x}:{product_id:04x}:{usage_page:04x}:{usage_id:04x}:{identity}"
            ),
            Self::Unknown { slot, identity } => format!("unknown:slot:{slot}:{}", identity.key()),
        }
    }

    /// Names only the *path*, so one device reached two ways indexes one entry of a
    /// config's `links` table. Only [`Self::Direct`] carries a device identity that
    /// moves to the entry key; the others keep [`Self::runtime_key`] unchanged — a
    /// receiver key already names the receiver rather than the paired device, and a
    /// raw/routeless key must still find the legacy entry written under it.
    #[must_use]
    pub fn route_key(&self) -> String {
        match self {
            Self::Direct {
                vendor_id,
                product_id,
                ..
            } => format!("direct:{vendor_id:04x}:{product_id:04x}"),
            Self::Bolt { .. } | Self::RawHid { .. } | Self::Unknown { .. } => self.runtime_key(),
        }
    }

    /// The inverse of [`Self::route_key`]'s direct arm, so an offline entry still
    /// says how it was reached: a route-keyed fact such as [`DeviceRoute::keypad`]
    /// holds while the device is unplugged.
    #[must_use]
    pub fn direct_route_of_key(key: &str) -> Option<DeviceRoute> {
        let (vendor_id, product_id) = key.strip_prefix("direct:")?.split_once(':')?;
        let vendor_id = u16::from_str_radix(vendor_id, 16).ok()?;
        let product_id = u16::from_str_radix(product_id, 16).ok()?;
        Some(DeviceRoute::Direct {
            vendor_id,
            product_id,
        })
    }

    /// `None` for OS node identities and all-zero unit ids, which are transient
    /// probe results, not physical identities.
    #[must_use]
    pub fn physical_key(&self) -> Option<PhysicalDeviceKey> {
        match self {
            Self::Bolt { .. } => Some(PhysicalDeviceKey(self.runtime_key())),
            Self::Direct { identity, .. } | Self::Unknown { identity, .. } => identity
                .is_physical()
                .then(|| PhysicalDeviceKey(self.runtime_key())),
            Self::RawHid { identity, .. } => {
                raw_identity_is_physical(identity).then(|| PhysicalDeviceKey(self.runtime_key()))
            }
        }
    }
}

impl DeviceIdentity {
    /// A device that reports neither a serial nor a non-zero unit id has no
    /// identity worth keying on.
    pub(crate) fn is_physical(&self) -> bool {
        match self {
            Self::Serial(serial) => !serial.is_empty(),
            Self::Unit(unit) => unit.is_known(),
        }
    }

    /// Callers that only want a key for a physical identity should gate this behind
    /// [`Self::is_physical`] first.
    pub(crate) fn key(&self) -> String {
        match self {
            Self::Serial(serial) => format!("serial:{serial}"),
            Self::Unit(unit) => format!("unit:{unit}"),
        }
    }
}

impl PhysicalDeviceKey {
    /// Legacy model-scoped configuration keys intentionally return `None`; callers
    /// can use that distinction when applying compatibility behavior without
    /// treating a model identifier as a physical identity.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        if receiver_key_is_valid(value)
            || direct_identity_fragment(value).is_some_and(identity_fragment_is_physical)
            || raw_identity_fragment(value).is_some_and(raw_identity_is_physical)
            || unknown_identity_fragment(value).is_some_and(identity_fragment_is_physical)
            || identity_fragment_is_physical(value)
        {
            Some(Self(value.to_string()))
        } else {
            None
        }
    }

    /// In lowercase like [`DeviceIdentity::config_key`]. `None` for a key that
    /// names a route that reaches the device.
    #[must_use]
    pub fn to_identity(&self) -> Option<Self> {
        identity_fragment_is_physical(&self.0).then(|| Self(self.0.to_ascii_lowercase()))
    }

    /// A pairing-slot key passes to whichever device is paired into the slot next.
    #[must_use]
    pub fn names_pairing_slot(&self) -> bool {
        receiver_key_is_valid(&self.0)
    }

    /// Whether `value`'s only device identity is an all-zero unit id or OS node id.
    #[must_use]
    pub fn is_transient(value: &str) -> bool {
        direct_identity_fragment(value)
            .or_else(|| unknown_identity_fragment(value))
            .is_some_and(|identity| identity == "unit:00000000")
            || raw_identity_fragment(value)
                .is_some_and(|identity| identity.starts_with("id:") || identity.is_empty())
    }

    /// Borrow the serialized configuration key.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Consume the wrapper and return its serialized configuration key.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

fn receiver_key_is_valid(value: &str) -> bool {
    value
        .strip_prefix("receiver:")
        .and_then(|rest| rest.rsplit_once(":slot:"))
        .is_some_and(|(receiver_uid, slot)| !receiver_uid.is_empty() && slot.parse::<u8>().is_ok())
}

fn direct_identity_fragment(value: &str) -> Option<&str> {
    let mut parts = value.strip_prefix("direct:")?.splitn(3, ':');
    let vendor_id = parts.next()?;
    let product_id = parts.next()?;
    let identity = parts.next()?;
    (is_hex_word(vendor_id) && is_hex_word(product_id)).then_some(identity)
}

fn raw_identity_fragment(value: &str) -> Option<&str> {
    let mut parts = value.strip_prefix("raw:")?.splitn(5, ':');
    let vendor_id = parts.next()?;
    let product_id = parts.next()?;
    let usage_page = parts.next()?;
    let usage_id = parts.next()?;
    let identity = parts.next()?;
    (is_hex_word(vendor_id)
        && is_hex_word(product_id)
        && is_hex_word(usage_page)
        && is_hex_word(usage_id)
        && !identity.is_empty())
    .then_some(identity)
}

fn unknown_identity_fragment(value: &str) -> Option<&str> {
    let (slot, identity) = value.strip_prefix("unknown:slot:")?.split_once(':')?;
    slot.parse::<u8>().ok().map(|_| identity)
}

fn identity_fragment_is_physical(value: &str) -> bool {
    value
        .strip_prefix("serial:")
        .is_some_and(|serial| !serial.is_empty())
        || value.strip_prefix("unit:").is_some_and(|unit| {
            unit.len() == 8
                && unit.bytes().all(|byte| byte.is_ascii_hexdigit())
                && unit != "00000000"
        })
}

fn raw_identity_is_physical(value: &str) -> bool {
    value
        .strip_prefix("serial:")
        .is_some_and(|serial| !serial.is_empty())
        || value
            .strip_prefix("stable:")
            .is_some_and(|identity| !identity.is_empty())
}

fn is_hex_word(value: &str) -> bool {
    value.len() == 4 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(test)]
mod tests {
    use crate::device::UnitId;
    use crate::hid::DeviceRoute;

    use super::{DeviceIdentity, DeviceStableId, PhysicalDeviceKey};

    #[test]
    fn unifying_route_maps_to_bolt_stable_id() {
        let route = DeviceRoute::Unifying {
            receiver_uid: "DA2699E1".into(),
            slot: 2,
        };
        let id = DeviceStableId::from_parts(Some(&route), 2, None, UnitId::UNKNOWN);
        assert!(
            matches!(id, DeviceStableId::Bolt { ref receiver_uid, slot: 2 }
                if receiver_uid.as_str() == "da2699e1"),
            "Unifying route should map to DeviceStableId::Bolt with case-folded uid"
        );
    }

    #[test]
    fn bolt_and_unifying_same_uid_slot_produce_identical_stable_id() {
        let bolt = DeviceRoute::Bolt {
            receiver_uid: "AABB".into(),
            slot: 1,
        };
        let unifying = DeviceRoute::Unifying {
            receiver_uid: "AABB".into(),
            slot: 1,
        };
        assert_eq!(
            DeviceStableId::from_parts(Some(&bolt), 1, None, UnitId::UNKNOWN),
            DeviceStableId::from_parts(Some(&unifying), 1, None, UnitId::UNKNOWN),
        );
    }

    #[test]
    fn config_key_is_physical_not_model_scoped() {
        let route = DeviceRoute::Bolt {
            receiver_uid: "AABB".into(),
            slot: 2,
        };

        assert_eq!(
            DeviceStableId::from_parts(Some(&route), 2, Some("SERIAL"), [1, 2, 3, 4].into())
                .physical_key()
                .map(PhysicalDeviceKey::into_string),
            Some("receiver:aabb:slot:2".to_string())
        );
    }

    #[test]
    fn zero_unit_direct_identity_is_transient() {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb023,
        };
        let id = DeviceStableId::from_parts(Some(&route), 0xff, None, UnitId::UNKNOWN);

        assert!(id.physical_key().is_none());
        assert_eq!(id.runtime_key(), "direct:046d:b023:unit:00000000");
        assert!(PhysicalDeviceKey::is_transient(&id.runtime_key()));
        assert!(PhysicalDeviceKey::parse(&id.runtime_key()).is_none());
    }

    #[test]
    fn serial_identity_is_physical_when_unit_is_zero() {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb023,
        };
        let key = DeviceStableId::from_parts(Some(&route), 0xff, Some("ABCDEF"), UnitId::UNKNOWN)
            .physical_key()
            .map(PhysicalDeviceKey::into_string);

        assert_eq!(key, Some("direct:046d:b023:serial:abcdef".to_string()));
    }

    #[test]
    fn nonzero_unit_identity_is_physical_without_serial() {
        let route = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xb023,
        };
        let key =
            DeviceStableId::from_parts(Some(&route), 0xff, None, [0xa3, 0x93, 0xca, 0xe0].into())
                .physical_key()
                .map(PhysicalDeviceKey::into_string);

        assert_eq!(key, Some("direct:046d:b023:unit:a393cae0".to_string()));
    }

    #[test]
    fn parser_distinguishes_physical_keys_from_legacy_model_keys() {
        assert!(PhysicalDeviceKey::parse("receiver:d0289db2:slot:1").is_some());
        assert!(PhysicalDeviceKey::parse("direct:046d:b023:unit:a393cae0").is_some());
        assert!(PhysicalDeviceKey::parse("2b034").is_none());
    }

    #[test]
    fn raw_os_identity_is_transient_across_reconnects() {
        let old = DeviceRoute::RawHid {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "id:old-node".into(),
        };
        let new = DeviceRoute::RawHid {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "id:new-node".into(),
        };
        let old_id = DeviceStableId::from_parts(Some(&old), 0xff, None, UnitId::UNKNOWN);
        let new_id = DeviceStableId::from_parts(Some(&new), 0xff, None, UnitId::UNKNOWN);
        assert_ne!(old_id.runtime_key(), new_id.runtime_key());
        assert!(old_id.physical_key().is_none());
        assert!(new_id.physical_key().is_none());
    }

    #[test]
    fn raw_serial_identity_survives_a_changed_os_node() {
        let route = DeviceRoute::RawHid {
            vendor_id: 0x046d,
            product_id: 0xc900,
            usage_page: 0xff43,
            usage_id: 0x0202,
            identity: "serial:glow-1".into(),
        };
        let key = DeviceStableId::from_parts(Some(&route), 0xff, Some("glow-1"), UnitId::UNKNOWN)
            .physical_key()
            .map(PhysicalDeviceKey::into_string);
        assert_eq!(key, Some("raw:046d:c900:ff43:0202:serial:glow-1".into()));
    }

    #[test]
    fn a_direct_route_key_drops_the_device_identity() {
        let id = DeviceStableId::Direct {
            vendor_id: 0x046d,
            product_id: 0xc08d,
            identity: DeviceIdentity::Unit([0x6b, 0xe9, 0xd3, 0x00].into()),
        };
        assert_eq!(id.runtime_key(), "direct:046d:c08d:unit:6be9d300");
        assert_eq!(id.route_key(), "direct:046d:c08d");
    }

    #[test]
    fn other_routes_keep_their_runtime_key() {
        let bolt = DeviceStableId::Bolt {
            receiver_uid: "82839805".into(),
            slot: 1,
        };
        assert_eq!(bolt.route_key(), bolt.runtime_key());

        let unknown = DeviceStableId::Unknown {
            slot: 255,
            identity: DeviceIdentity::Unit([1, 2, 3, 4].into()),
        };
        assert_eq!(unknown.route_key(), unknown.runtime_key());
    }

    #[test]
    fn a_saved_direct_key_names_its_route_and_nothing_else_does() {
        let wired = DeviceRoute::Direct {
            vendor_id: 0x046d,
            product_id: 0xc354,
        };
        let id = DeviceStableId::Direct {
            vendor_id: 0x046d,
            product_id: 0xc354,
            identity: DeviceIdentity::from_parts(Some("2603WD7076V8"), UnitId::UNKNOWN),
        };
        assert_eq!(
            DeviceStableId::direct_route_of_key(&id.route_key()),
            Some(wired)
        );
        // A runtime key carries the device identity after the route.
        for key in [
            id.runtime_key().as_str(),
            "direct:046d:c355:extra",
            "receiver:82839805:slot:1",
            "serial:2603wd7076v8",
            "unit:4f4c4403",
            "raw:046d:c900:ff43:0202:abc",
            "direct:046d",
            "direct:zz:c354",
        ] {
            assert_eq!(DeviceStableId::direct_route_of_key(key), None, "{key}");
        }
    }
}
