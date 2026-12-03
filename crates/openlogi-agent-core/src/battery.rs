//! Transport-independent inputs for the native battery menus and warnings.

use openlogi_core::config::{BatteryPreferences, Config, canonical_device_key};
use openlogi_core::device::{BatteryInfo, DeviceInventory};
use openlogi_core::device_order::{DeviceIdentity, DeviceStableId, PhysicalDeviceKey};
use openlogi_core::hid::DeviceRoute;

/// A paired device and the user's independently selected presentation options.
#[derive(Clone, Debug)]
pub struct Observation {
    /// Canonical GUI target when online or identified; otherwise a resolved or runtime key.
    pub key: String,
    /// Unit ID, or serial when no unit ID exists, for durable warning episodes.
    pub history_key: Option<String>,
    /// Route and model evidence for a connection session, never persisted.
    pub session_key: String,
    /// Offline pairings retain session history but never appear in the menu.
    pub online: bool,
    /// The user's alias, the persisted product name, or the tidied codename,
    /// in that order; "Logitech" without any.
    pub name: String,
    /// The latest reading, which may explicitly be a last-good cache replay.
    pub battery: Option<BatteryInfo>,
    /// Independent menu and notification switches.
    pub preferences: BatteryPreferences,
}

pub(super) fn observations(config: &Config, inventories: &[DeviceInventory]) -> Vec<Observation> {
    let mut devices = Vec::new();
    for inventory in inventories {
        for paired in &inventory.paired {
            let route = DeviceRoute::for_slot(inventory, paired.slot);
            let model = paired.model_info.as_ref();
            let serial = model.and_then(|model| model.serial_number.as_deref());
            let unit = model.map_or([0; 4], |model| model.unit_id);
            let identity = DeviceIdentity::from_parts(serial, unit);
            let stable = DeviceStableId::from_parts(route.as_ref(), paired.slot, serial, unit);
            // Unit ID arrives with mandatory device info; serial is optional and
            // can recover later. Enrichment must not start a new warning episode.
            // A receiver slot never identifies the device paired there.
            let history_key = DeviceIdentity::Unit(unit)
                .config_key()
                .or_else(|| identity.config_key());
            // A direct device's runtime key gains its identity after probing;
            // its connection session must survive that transition.
            let session_key = format!("{}:{:?}", stable.route_key(), paired.wpid);
            let resolved_key = config.resolve_device_key(&stable, Some(&identity));
            let preferences = resolved_key
                .as_ref()
                .map_or_else(BatteryPreferences::default, |key| {
                    config.battery_preferences(key.as_str())
                });
            let name = config
                .device_display_name(
                    resolved_key.as_ref().map(PhysicalDeviceKey::as_str),
                    paired.codename.as_deref(),
                )
                .unwrap_or_else(|| "Logitech".to_owned());
            let navigation_key = if paired.online || history_key.is_some() {
                canonical_device_key(&stable, Some(&identity))
            } else {
                resolved_key
            };
            let key =
                navigation_key.map_or_else(|| stable.runtime_key(), PhysicalDeviceKey::into_string);
            devices.push((
                stable,
                Observation {
                    key,
                    history_key,
                    session_key,
                    online: paired.online,
                    name,
                    battery: paired.battery.clone(),
                    preferences,
                },
            ));
        }
    }
    devices.sort_by(|a, b| a.0.cmp(&b.0));
    // A device can be visible through USB and its receiver at the same time.
    // Prefer a current reading, while preserving the shared canonical order.
    let mut unique: Vec<Observation> = Vec::new();
    for (_, observation) in devices {
        if let Some(existing) = unique.iter_mut().find(|device| {
            device.key == observation.key
                || (device.history_key.is_some() && device.history_key == observation.history_key)
        }) {
            if reading_priority(&observation) > reading_priority(existing) {
                existing.battery = observation.battery;
            }
            // A stale pairing must not override the addressable device's choices.
            if observation.online && !existing.online {
                existing.key = observation.key;
                existing.session_key = observation.session_key;
                existing.name = observation.name;
                existing.preferences = observation.preferences;
            }
            if existing.history_key.is_none() {
                existing.history_key = observation.history_key;
            }
            existing.online |= observation.online;
        } else {
            unique.push(observation);
        }
    }
    unique
}

// A current charging route outranks a receiver that still reports discharge.
// Reading quality is independent of which online route owns presentation choices.
fn reading_priority(observation: &Observation) -> (bool, bool, bool, bool) {
    observation
        .battery
        .as_ref()
        .map_or((observation.online, false, false, false), |battery| {
            let current = battery.freshness != openlogi_core::device::BatteryFreshness::Cached;
            (
                observation.online,
                current,
                current
                    && (battery.is_charging()
                        || battery.status == openlogi_core::device::BatteryStatus::Full),
                battery.usable_percentage().is_some(),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_core::device::{
        BatteryFreshness, BatteryLevel, BatteryStatus, DeviceKind, DeviceModelInfo,
        DeviceTransports, PairedDevice, ReceiverInfo,
    };

    fn inventory(product_id: u16, slot: u8, unit: [u8; 4]) -> DeviceInventory {
        DeviceInventory {
            receiver: ReceiverInfo {
                name: "Logitech".into(),
                vendor_id: 0x046d,
                product_id,
                unique_id: (slot != 0xff).then(|| "receiver".into()),
            },
            paired: vec![PairedDevice {
                hidpp10: false,
                slot,
                codename: Some("Keyboard".into()),
                wpid: None,
                kind: DeviceKind::Keyboard,
                online: true,
                battery: Some(BatteryInfo {
                    percentage: Some(18),
                    level: BatteryLevel::Good,
                    status: BatteryStatus::Discharging,
                    freshness: BatteryFreshness::Current,
                }),
                model_info: Some(DeviceModelInfo {
                    entity_count: 1,
                    unit_id: unit,
                    transports: DeviceTransports::default(),
                    model_ids: [0xb369, 0, 0],
                    extended_model_id: 0,
                    serial_number: None,
                }),
                capabilities: None,
                settings_revision: 0,
            }],
        }
    }

    #[test]
    fn serial_enrichment_preserves_the_warning_episode_identity() {
        for (product, slot) in [(0xc548, 1), (0xc52b, 1), (0xb369, 0xff), (0xc343, 0xff)] {
            let mut before = inventory(product, slot, [1, 2, 3, 4]);
            before.paired[0].battery.as_mut().unwrap().percentage = Some(8);
            let mut enriched = before.clone();
            enriched.paired[0]
                .model_info
                .as_mut()
                .unwrap()
                .serial_number = Some("ABC".into());
            let initial = observations(&Config::default(), &[before.clone()]).remove(0);
            let after = observations(&Config::default(), &[enriched.clone()]).remove(0);
            assert_eq!(initial.history_key.as_deref(), Some("unit:01020304"));
            assert_eq!(after.history_key, initial.history_key);
            assert_eq!(
                after.key, "serial:abc",
                "GUI navigation still uses its canonical identity"
            );
            assert_eq!(
                observations(&Config::default(), &[before, enriched.clone()]).len(),
                1
            );

            enriched.paired[0].model_info.as_mut().unwrap().unit_id = [0; 4];
            let serial_only = observations(&Config::default(), &[enriched]).remove(0);
            assert_eq!(serial_only.history_key.as_deref(), Some("serial:abc"));
        }
    }

    #[test]
    fn native_rows_use_the_overlay_notice_name() {
        let mut config = Config::default();
        let product = inventory(0xc548, 1, [1, 2, 3, 4]);
        product_name(&mut config, "MX Keys S");
        let rows = observations(&config, std::slice::from_ref(&product));
        assert_eq!(rows[0].name, "MX Keys S");

        config.set_device_custom_name("unit:01020304", Some("Desk keyboard".into()));
        let rows = observations(&config, std::slice::from_ref(&product));
        assert_eq!(rows[0].name, "Desk keyboard");

        let mut shouted = product;
        shouted.paired[0].codename = Some("MX KEYS".into());
        let rows = observations(&Config::default(), &[shouted]);
        assert_eq!(rows[0].name, "MX Keys");
    }

    fn product_name(config: &mut Config, name: &str) {
        config.set_device_identity(
            "unit:01020304",
            openlogi_core::config::DeviceIdentity {
                display_name: name.to_owned(),
                model_info: None,
                codename: Some("Keyboard".to_owned()),
                kind: DeviceKind::Keyboard,
                capabilities: openlogi_core::device::Capabilities::default(),
                light_capabilities: None,
                driver_id: None,
                registry_model_id: None,
            },
        );
    }

    #[test]
    fn direct_battery_session_survives_identity_recovery() {
        let config = Config::default();
        for product in [0xb369, 0xc343] {
            let identified = inventory(product, 0xff, [1, 2, 3, 4]);
            let mut anonymous = identified.clone();
            anonymous.paired[0].model_info = None;
            let before = observations(&config, &[anonymous]).remove(0);
            let after = observations(&config, &[identified]).remove(0);
            assert_eq!(before.history_key, None);
            assert_eq!(after.history_key.as_deref(), Some("unit:01020304"));
            assert_eq!(
                before.session_key, after.session_key,
                "product {product:04x}"
            );
        }
    }

    #[test]
    fn battery_settings_and_identity_follow_bolt_unifying_bluetooth_and_usb() {
        let mut config = Config::default();
        let settings = config.devices.entry("unit:01020304".into()).or_default();
        settings.custom_name = Some("Work keyboard".into());
        settings.battery = BatteryPreferences {
            show_in_menu: false,
            warn_low: true,
        };
        for (product_id, slot) in [(0xc548, 1), (0xc52b, 1), (0xb369, 0xff), (0xc343, 0xff)] {
            let rows = observations(&config, &[inventory(product_id, slot, [1, 2, 3, 4])]);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].key, "unit:01020304");
            assert_eq!(rows[0].history_key.as_deref(), Some("unit:01020304"));
            assert_eq!(rows[0].name, "Work keyboard");
            assert!(!rows[0].preferences.show_in_menu);
            assert!(rows[0].preferences.warn_low);
        }
    }

    #[test]
    fn duplicate_transports_use_current_reading_and_preserve_offline_pairings() {
        let config = Config::default();
        let mut receiver = inventory(0xc548, 1, [1, 2, 3, 4]);
        receiver.paired[0].battery.as_mut().unwrap().freshness = BatteryFreshness::Cached;
        let usb = inventory(0xc343, 0xff, [1, 2, 3, 4]);
        let rows = observations(&config, &[receiver.clone(), usb]);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].battery.as_ref().unwrap().usable_percentage(),
            Some(18)
        );
        receiver.paired[0].online = false;
        let rows = observations(&config, &[receiver]);
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].online);
    }

    #[test]
    fn online_route_supplies_identity_missing_from_offline_pairing() {
        let mut config = Config::default();
        let identity = PhysicalDeviceKey::parse("unit:01020304").unwrap();
        config.adopt_route(&identity, "receiver:receiver:slot:1", None);
        let mut receiver = inventory(0xc548, 1, [0; 4]);
        receiver.paired[0].model_info = None;
        receiver.paired[0].online = false;
        let cable = inventory(0xc343, 0xff, [1, 2, 3, 4]);
        let rows = observations(&config, &[receiver, cable]);
        assert_eq!(rows.len(), 1);
        assert!(rows[0].online);
        assert_eq!(rows[0].history_key.as_deref(), Some("unit:01020304"));
    }

    #[test]
    fn online_identity_missing_navigation_follows_the_gui_adoption_target() {
        let mut config = Config::default();
        let physical = PhysicalDeviceKey::parse("unit:01020304").unwrap();
        let route_key = "receiver:receiver:slot:1";
        config.adopt_route(&physical, route_key, None);
        let mut receiver = inventory(0xc548, 1, [0; 4]);
        receiver.paired[0].model_info = None;
        let rows = observations(&config, &[receiver]);
        assert_eq!(rows[0].key, route_key);
        assert!(rows[0].online);
    }

    #[test]
    fn anonymous_navigation_uses_the_same_runtime_key_as_the_gui() {
        let config = Config::default();
        let direct = inventory(0xb369, 0xff, [0; 4]);
        let rows = observations(&config, &[direct]);
        assert_eq!(rows[0].key, "direct:046d:b369:unit:00000000");
        assert_eq!(rows[0].history_key, None);
    }

    #[test]
    fn battery_navigation_survives_legacy_route_adoption_without_changing_preferences() {
        let mut config = Config::default();
        let legacy_key = "receiver:receiver:slot:1";
        let legacy = config.devices.entry(legacy_key.into()).or_default();
        legacy.custom_name = Some("Work keyboard".into());
        legacy.battery = BatteryPreferences {
            show_in_menu: false,
            warn_low: false,
        };
        let rows = observations(&config, &[inventory(0xc548, 1, [1, 2, 3, 4])]);
        assert_eq!(rows[0].key, "unit:01020304");
        assert_eq!(rows[0].name, "Work keyboard");
        assert!(!rows[0].preferences.show_in_menu);
        assert!(!rows[0].preferences.warn_low);
        assert!(config.devices.contains_key(legacy_key));
        let physical = PhysicalDeviceKey::parse("unit:01020304").unwrap();
        assert!(config.adopt_route(&physical, legacy_key, None));
        let adopted = observations(&config, &[inventory(0xc548, 1, [1, 2, 3, 4])]);
        assert_eq!(adopted[0].key, rows[0].key);
        assert_eq!(adopted[0].name, rows[0].name);
        assert_eq!(adopted[0].preferences, rows[0].preferences);
        let replacement = observations(&config, &[inventory(0xc548, 1, [5, 6, 7, 8])]);
        assert_eq!(replacement[0].key, "unit:05060708");
        assert_ne!(replacement[0].key, rows[0].key);
        assert_eq!(replacement[0].preferences, BatteryPreferences::default());
    }

    #[test]
    fn transient_direct_devices_ignore_previously_saved_battery_opt_outs() {
        let mut config = Config::default();
        let runtime_key = "direct:046d:b369:unit:00000000";
        config.set_battery_preferences(
            runtime_key,
            BatteryPreferences {
                show_in_menu: false,
                warn_low: false,
            },
        );
        let rows = observations(&config, &[inventory(0xb369, 0xff, [0; 4])]);
        assert_eq!(rows[0].key, runtime_key);
        assert_eq!(rows[0].preferences, BatteryPreferences::default());
        assert!(!config.battery_preferences(runtime_key).show_in_menu);
    }

    #[test]
    fn receiver_slot_is_not_a_durable_warning_identity() {
        for product in [0xc548, 0xc52b] {
            let mut receiver = inventory(product, 1, [0; 4]);
            for missing_model in [false, true] {
                if missing_model {
                    receiver.paired[0].model_info = None;
                }
                let rows = observations(&Config::default(), &[receiver.clone()]);
                assert_eq!(rows[0].key, "receiver:receiver:slot:1");
                assert_eq!(rows[0].history_key, None);
            }
        }
    }

    #[test]
    fn receiver_session_key_tracks_model_but_not_sleep() {
        let mut receiver = inventory(0xc548, 1, [0; 4]);
        receiver.paired[0].wpid = Some(0xb369);
        let first = observations(&Config::default(), &[receiver.clone()]).remove(0);
        receiver.paired[0].online = false;
        let sleeping = observations(&Config::default(), &[receiver.clone()]).remove(0);
        assert_eq!(first.session_key, sleeping.session_key);
        receiver.paired[0].online = true;
        receiver.paired[0].wpid = Some(0xb034);
        let replacement = observations(&Config::default(), &[receiver]).remove(0);
        assert_eq!(first.key, replacement.key);
        assert_ne!(first.session_key, replacement.session_key);
        assert_eq!(replacement.history_key, None);
    }

    #[test]
    fn duplicate_pairing_preserves_battery_opt_out() {
        let mut config = Config::default();
        let old = config
            .devices
            .entry("receiver:receiver:slot:1".into())
            .or_default();
        old.dpi = Some(openlogi_core::hid::Dpi::new(1600));
        old.custom_name = Some("Old pairing".into());
        let live = config
            .devices
            .entry("receiver:receiver:slot:2".into())
            .or_default();
        live.custom_name = Some("Live pairing".into());
        live.battery = BatteryPreferences {
            show_in_menu: false,
            warn_low: false,
        };
        let mut offline = inventory(0xc548, 1, [1, 2, 3, 4]);
        offline.paired[0].online = false;
        let mut online = inventory(0xc548, 2, [1, 2, 3, 4]);
        online.paired[0].battery.as_mut().unwrap().percentage = Some(8);
        for inventories in [vec![offline.clone(), online.clone()], vec![online, offline]] {
            let rows = observations(&config, &inventories);
            assert_eq!(rows.len(), 1);
            assert!(rows[0].online);
            assert_eq!(rows[0].key, "unit:01020304");
            assert!(!rows[0].preferences.warn_low);
            assert!(!rows[0].preferences.show_in_menu);
            assert_eq!(rows[0].name, "Live pairing");
            assert_eq!(rows[0].battery.as_ref().unwrap().percentage, Some(8));
        }
    }

    #[test]
    fn charging_usb_route_suppresses_receiver_discharge_warning() {
        let receiver = inventory(0xc548, 1, [1, 2, 3, 4]);
        let mut cable = inventory(0xc343, 0xff, [1, 2, 3, 4]);
        cable.paired[0].battery.as_mut().unwrap().status = BatteryStatus::Charging;
        for routes in [vec![receiver.clone(), cable.clone()], vec![cable, receiver]] {
            let rows = observations(&Config::default(), &routes);
            assert_eq!(rows.len(), 1);
            assert!(rows[0].battery.as_ref().unwrap().is_charging());
            assert!(!rows[0].battery.as_ref().unwrap().needs_attention());
        }
    }
}
