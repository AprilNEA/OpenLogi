//! Canonical device ordering shared by the GUI carousel and the agent's
//! no-selection fallback.
//!
//! HID enumeration order shifts as devices wake, sleep, or are reselected, so
//! both processes order devices by a stable, route-derived identity instead.
//! Sharing the key keeps device order deterministic. The agent additionally
//! excludes standalone raw-HID devices when choosing its input-capture target;
//! they remain ordered here for inventory, display, and settings re-apply.

use std::cmp::Ordering;
use std::hash::{Hash, Hasher};

use crate::config::ConfigKey;
use crate::device::{ReceiverUid, UnitId};
use crate::hid::DeviceRoute;

/// Identifies one physical device across inventory snapshots and restarts.
#[derive(Debug, Clone)]
pub struct PhysicalDeviceKey {
    serialized: ConfigKey,
    parts: DeviceKeyParts,
}

/// Parsed facts retained by a [`PhysicalDeviceKey`], without normalizing its spelling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceKeyParts {
    /// The device's own serial or unit identity, independent of its transport.
    Identity(DeviceIdentity),
    /// A receiver slot, direct transport, raw HID interface, or routeless identity.
    Route(DeviceStableId),
}

impl PartialEq for PhysicalDeviceKey {
    fn eq(&self, other: &Self) -> bool {
        self.serialized == other.serialized
    }
}

impl Eq for PhysicalDeviceKey {}

impl PartialOrd for PhysicalDeviceKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for PhysicalDeviceKey {
    fn cmp(&self, other: &Self) -> Ordering {
        self.serialized.cmp(&other.serialized)
    }
}

impl Hash for PhysicalDeviceKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.serialized.hash(state);
    }
}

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
                | DeviceRoute::Unifying { receiver_uid, slot },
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
        self.is_physical().then(|| PhysicalDeviceKey {
            serialized: ConfigKey(self.runtime_key()),
            parts: DeviceKeyParts::Route(self.clone()),
        })
    }

    fn is_physical(&self) -> bool {
        match self {
            Self::Bolt { .. } => true,
            Self::Direct { identity, .. } | Self::Unknown { identity, .. } => {
                identity.is_physical()
            }
            Self::RawHid { identity, .. } => raw_identity_is_physical(identity),
        }
    }
}

impl DeviceIdentity {
    /// `None` when the device reported no identity worth keying on.
    #[must_use]
    pub fn physical_key(&self) -> Option<PhysicalDeviceKey> {
        self.is_physical().then(|| PhysicalDeviceKey {
            serialized: ConfigKey(self.key()),
            parts: DeviceKeyParts::Identity(self.clone()),
        })
    }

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
        let parts = DeviceKeyParts::parse(value)?;
        if !parts.is_physical() {
            return None;
        }
        Some(Self {
            parts,
            serialized: ConfigKey(value.to_owned()),
        })
    }

    /// Borrow the facts parsed when this key was created.
    #[must_use]
    pub const fn parts(&self) -> &DeviceKeyParts {
        &self.parts
    }

    /// In lowercase like [`DeviceIdentity::from_parts`]. `None` for a key that
    /// names a route that reaches the device.
    #[must_use]
    pub fn to_identity(&self) -> Option<Self> {
        match &self.parts {
            DeviceKeyParts::Identity(identity) => match identity {
                DeviceIdentity::Serial(serial) => {
                    DeviceIdentity::from_parts(Some(serial), UnitId::UNKNOWN).physical_key()
                }
                DeviceIdentity::Unit(unit) => DeviceIdentity::Unit(*unit).physical_key(),
            },
            DeviceKeyParts::Route(_) => None,
        }
    }

    /// A pairing-slot key passes to whichever device is paired into the slot next.
    #[must_use]
    pub fn names_pairing_slot(&self) -> bool {
        matches!(
            &self.parts,
            DeviceKeyParts::Route(DeviceStableId::Bolt { receiver_uid, .. })
                if !receiver_uid.is_empty()
        )
    }

    /// Whether `value`'s only device identity is an all-zero unit id or OS node id.
    #[must_use]
    pub fn is_transient(value: &str) -> bool {
        match DeviceKeyParts::parse(value) {
            Some(DeviceKeyParts::Route(
                DeviceStableId::Direct { identity, .. } | DeviceStableId::Unknown { identity, .. },
            )) => matches!(identity, DeviceIdentity::Unit(unit) if !unit.is_known()),
            Some(DeviceKeyParts::Route(DeviceStableId::RawHid { identity, .. })) => {
                identity.starts_with("id:")
            }
            _ => false,
        }
    }

    /// Borrow the serialized configuration key.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.serialized
    }

    /// Consume the wrapper and return its serialized configuration key.
    #[must_use]
    pub fn into_string(self) -> String {
        self.serialized.into_string()
    }

    /// Consume the parsed identity as an exact configuration entry key.
    #[must_use]
    pub fn into_config_key(self) -> ConfigKey {
        self.serialized
    }
}

impl AsRef<ConfigKey> for PhysicalDeviceKey {
    fn as_ref(&self) -> &ConfigKey {
        &self.serialized
    }
}

impl DeviceKeyParts {
    fn is_physical(&self) -> bool {
        match self {
            Self::Identity(identity) => identity.is_physical(),
            Self::Route(route) => route.is_physical(),
        }
    }

    fn parse(value: &str) -> Option<Self> {
        if let Some(identity) = parse_identity(value) {
            return Some(Self::Identity(identity));
        }
        let route = if let Some(receiver) = value.strip_prefix("receiver:") {
            let (uid, slot) = receiver.rsplit_once(":slot:")?;
            if uid.is_empty() {
                return None;
            }
            DeviceStableId::Bolt {
                receiver_uid: uid.into(),
                slot: slot.parse().ok()?,
            }
        } else if let Some(direct) = value.strip_prefix("direct:") {
            let mut parts = direct.splitn(3, ':');
            DeviceStableId::Direct {
                vendor_id: parse_hex_word(parts.next()?)?,
                product_id: parse_hex_word(parts.next()?)?,
                identity: parse_identity(parts.next()?)?,
            }
        } else if let Some(raw) = value.strip_prefix("raw:") {
            let mut parts = raw.splitn(5, ':');
            let vendor_id = parse_hex_word(parts.next()?)?;
            let product_id = parse_hex_word(parts.next()?)?;
            let usage_page = parse_hex_word(parts.next()?)?;
            let usage_id = parse_hex_word(parts.next()?)?;
            let identity = parts.next()?;
            if identity.is_empty() {
                return None;
            }
            DeviceStableId::RawHid {
                vendor_id,
                product_id,
                usage_page,
                usage_id,
                identity: identity.to_owned(),
            }
        } else {
            let (slot, identity) = value.strip_prefix("unknown:slot:")?.split_once(':')?;
            DeviceStableId::Unknown {
                slot: slot.parse().ok()?,
                identity: parse_identity(identity)?,
            }
        };
        Some(Self::Route(route))
    }
}

fn parse_identity(value: &str) -> Option<DeviceIdentity> {
    if let Some(serial) = value.strip_prefix("serial:") {
        return (!serial.is_empty()).then(|| DeviceIdentity::Serial(serial.to_owned()));
    }
    let unit = value.strip_prefix("unit:")?;
    if unit.len() != 8 || !unit.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let unit = UnitId::new(u32::from_str_radix(unit, 16).ok()?.to_be_bytes());
    Some(DeviceIdentity::Unit(unit))
}

fn raw_identity_is_physical(value: &str) -> bool {
    value
        .strip_prefix("serial:")
        .is_some_and(|serial| !serial.is_empty())
        || value
            .strip_prefix("stable:")
            .is_some_and(|identity| !identity.is_empty())
}

fn parse_hex_word(value: &str) -> Option<u16> {
    if value.len() != 4 || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    u16::from_str_radix(value, 16).ok()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::hash::{DefaultHasher, Hash, Hasher};

    use crate::device::UnitId;
    use crate::hid::DeviceRoute;

    use super::{DeviceIdentity, DeviceKeyParts, DeviceStableId, PhysicalDeviceKey};

    #[test]
    fn parsed_parts_preserve_exact_keys_and_typed_route_facts() {
        let cases = [
            (
                "unit:00aF0123",
                DeviceKeyParts::Identity(DeviceIdentity::Unit([0, 0xaf, 1, 0x23].into())),
            ),
            (
                "serial:Desk:ABC",
                DeviceKeyParts::Identity(DeviceIdentity::Serial("Desk:ABC".into())),
            ),
            (
                "receiver:UID:slot:note:slot:+01",
                DeviceKeyParts::Route(DeviceStableId::Bolt {
                    receiver_uid: "UID:slot:note".into(),
                    slot: 1,
                }),
            ),
            (
                "direct:046D:C08D:serial:Desk:ABC",
                DeviceKeyParts::Route(DeviceStableId::Direct {
                    vendor_id: 0x046d,
                    product_id: 0xc08d,
                    identity: DeviceIdentity::Serial("Desk:ABC".into()),
                }),
            ),
            (
                "raw:046D:C900:ff43:0202:stable:Desk:ABC",
                DeviceKeyParts::Route(DeviceStableId::RawHid {
                    vendor_id: 0x046d,
                    product_id: 0xc900,
                    usage_page: 0xff43,
                    usage_id: 0x0202,
                    identity: "stable:Desk:ABC".into(),
                }),
            ),
            (
                "unknown:slot:255:unit:00000001",
                DeviceKeyParts::Route(DeviceStableId::Unknown {
                    slot: 255,
                    identity: DeviceIdentity::Unit([0, 0, 0, 1].into()),
                }),
            ),
        ];
        for (text, expected) in cases {
            let key = PhysicalDeviceKey::parse(text).expect("physical key");
            assert_eq!(key.parts(), &expected);
            assert_eq!(key.as_str(), text);
            assert_eq!(key.into_string(), text);
        }
    }

    #[test]
    fn key_equality_order_and_hash_use_the_original_spelling() {
        let upper = PhysicalDeviceKey::parse("unit:00AF0123").expect("physical key");
        let mixed = PhysicalDeviceKey::parse("unit:00aF0123").expect("physical key");
        let lower = PhysicalDeviceKey::parse("unit:00af0123").expect("physical key");
        assert_eq!(upper.parts(), lower.parts());
        assert_ne!(upper, lower);
        assert_eq!(upper.to_identity(), Some(lower.clone()));
        assert_eq!(mixed.to_identity(), Some(lower.clone()));
        let keys = BTreeSet::from([lower.clone(), upper.clone(), mixed.clone()]);
        assert_eq!(
            keys.into_iter().collect::<Vec<_>>(),
            [upper, mixed, lower.clone()]
        );

        let mut key_hash = DefaultHasher::new();
        let mut text_hash = DefaultHasher::new();
        lower.hash(&mut key_hash);
        lower.as_str().hash(&mut text_hash);
        assert_eq!(key_hash.finish(), text_hash.finish());
    }

    #[test]
    fn transient_and_malformed_keys_do_not_become_physical_keys() {
        for text in [
            "unit:00000000",
            "unit:+0000001",
            "serial:",
            "receiver:UID:slot:256",
            "receiver::slot:1",
            "direct:046d:c08d:unit:00000000",
            "direct:46d:c08d:unit:00000001",
            "raw:046d:c900:ff43:0202:id:node",
            "raw:046d:c900:ff43:0202:stable:",
            "unknown:slot:255:unit:00000000",
            "unknown:slot:256:unit:00000001",
        ] {
            assert!(PhysicalDeviceKey::parse(text).is_none(), "{text}");
        }
        assert!(PhysicalDeviceKey::is_transient(
            "direct:046d:c08d:unit:00000000"
        ));
        assert!(PhysicalDeviceKey::is_transient(
            "raw:046d:c900:ff43:0202:id:node"
        ));
        assert!(!PhysicalDeviceKey::is_transient(
            "direct:46d:c08d:unit:00000000"
        ));
    }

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
