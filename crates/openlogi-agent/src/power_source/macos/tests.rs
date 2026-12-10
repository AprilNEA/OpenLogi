use super::*;
use openlogi_core::device::{
    BatteryInfo, BatteryLevel, DeviceModelInfo, DeviceTransports, PairedDevice, ReceiverInfo,
};

#[derive(Default)]
struct FakeBackend {
    live: BTreeMap<String, AccessoryPower>,
    prepares: usize,
    writes: usize,
    removals: std::rc::Rc<std::cell::Cell<usize>>,
    unavailable: bool,
    fail_write_slot: Option<u8>,
    fail_remove: bool,
}

impl PowerSourceBackend for FakeBackend {
    fn prepare(&mut self) -> Result<(), PowerSourceError> {
        self.prepares += 1;
        if self.unavailable {
            Err(PowerSourceError::Unavailable("missing test SPI"))
        } else {
            Ok(())
        }
    }

    fn upsert(&mut self, accessory: &AccessoryPower) -> Result<(), PowerSourceError> {
        self.writes += 1;
        if self
            .fail_write_slot
            .is_some_and(|slot| accessory.identifier.ends_with(&format!("slot:{slot}")))
        {
            return Err(PowerSourceError::Operation {
                operation: "set",
                code: -1,
            });
        }
        self.live
            .insert(accessory.identifier.clone(), accessory.clone());
        Ok(())
    }

    fn remove(&mut self, identifier: &str) -> Result<(), PowerSourceError> {
        self.removals.set(self.removals.get() + 1);
        self.live.remove(identifier);
        if self.fail_remove {
            Err(PowerSourceError::Operation {
                operation: "release",
                code: -2,
            })
        } else {
            Ok(())
        }
    }
}

fn enabled_config() -> Config {
    let mut config = Config::default();
    config.app_settings.macos_battery_widget = true;
    config
}

fn inventory() -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Logi Bolt Receiver".into(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("test-receiver".into()),
        },
        paired: vec![PairedDevice {
            slot: 1,
            codename: Some("MX Master 3S".into()),
            wpid: Some(0xb034),
            kind: DeviceKind::Mouse,
            online: true,
            battery: Some(BatteryInfo {
                percentage: Some(77),
                level: BatteryLevel::Good,
                status: BatteryStatus::Discharging,
            }),
            model_info: None,
            capabilities: None,
            settings_revision: 0,
            hidpp10: false,
        }],
    }
}

#[test]
fn default_config_never_loads_spi() {
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    publisher.reconcile(&Config::default(), &[inventory()], Instant::now());
    assert_eq!(publisher.status(), BatteryWidgetStatus::Disabled);
    assert_eq!(publisher.backend.prepares, 0);
    assert_eq!(publisher.backend.writes, 0);
}

#[test]
fn updates_only_changed_readings_and_uses_physical_custom_name() {
    let mut config = enabled_config();
    let mut inv = inventory();
    inv.paired[0].model_info = Some(DeviceModelInfo {
        entity_count: 1,
        serial_number: None,
        unit_id: [1, 2, 3, 4],
        transports: DeviceTransports::default(),
        model_ids: [0xb034, 0, 0],
        extended_model_id: 0,
    });
    config.set_device_custom_name("unit:01020304", Some("Office Mouse".into()));
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    let now = Instant::now();
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    let reading = publisher.backend.live.values().next().unwrap();
    assert_eq!(reading.name, "Office Mouse");
    assert_eq!(reading.percentage, 77);
    assert_eq!(reading.status, BatteryStatus::Discharging);
    publisher.reconcile(&config, std::slice::from_ref(&inv), now + OFFLINE_GRACE);
    assert_eq!(publisher.backend.writes, 1);
    config.set_device_custom_name("unit:01020304", Some("Renamed".into()));
    inv.paired[0].battery.as_mut().unwrap().status = BatteryStatus::ChargingSlow;
    publisher.reconcile(&config, &[inv], now + OFFLINE_GRACE);
    let reading = publisher.backend.live.values().next().unwrap();
    assert_eq!(reading.name, "Renamed");
    assert_eq!(reading.status, BatteryStatus::ChargingSlow);
    assert_eq!(publisher.backend.writes, 2);
}

#[test]
fn unnamed_device_uses_the_persisted_product_name() {
    let mut config = enabled_config();
    let mut inv = inventory();
    inv.paired[0].codename = Some("SYNTHETIC MOUSE".into());
    inv.paired[0].model_info = Some(DeviceModelInfo {
        entity_count: 1,
        serial_number: None,
        unit_id: [1, 2, 3, 4],
        transports: DeviceTransports::default(),
        model_ids: [0xb034, 0, 0],
        extended_model_id: 0,
    });
    config.set_device_identity(
        "unit:01020304",
        openlogi_core::config::DeviceIdentity {
            display_name: "MX Master 3S".to_owned(),
            model_info: None,
            codename: Some("SYNTHETIC MOUSE".to_owned()),
            kind: DeviceKind::Mouse,
            capabilities: openlogi_core::device::Capabilities::default(),
            light_capabilities: None,
            driver_id: None,
            registry_model_id: None,
        },
    );
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    publisher.reconcile(&config, &[inv], Instant::now());
    let reading = publisher.backend.live.values().next().unwrap();
    assert_eq!(reading.name, "MX Master 3S");
}

#[test]
fn full_charge_transition_is_published_without_losing_external_power_state() {
    let now = Instant::now();
    let config = enabled_config();
    let mut inv = inventory();
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    inv.paired[0].battery.as_mut().unwrap().percentage = Some(100);
    inv.paired[0].battery.as_mut().unwrap().status = BatteryStatus::Charging;
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    inv.paired[0].battery.as_mut().unwrap().status = BatteryStatus::Full;
    publisher.reconcile(&config, &[inv], now);
    assert_eq!(publisher.backend.writes, 2);
    assert_eq!(
        publisher.backend.live.values().next().unwrap().status,
        BatteryStatus::Full
    );
}

#[test]
fn offline_and_absent_devices_receive_the_full_grace_period() {
    for absent in [false, true] {
        let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
        let config = enabled_config();
        let now = Instant::now();
        let mut inv = inventory();
        publisher.reconcile(&config, std::slice::from_ref(&inv), now);
        inv.paired[0].online = false;
        let offline = if absent { vec![] } else { vec![inv] };
        let offline_at = now + Duration::from_secs(10);
        publisher.reconcile(&config, &offline, offline_at);
        assert_eq!(publisher.next_deadline(), Some(offline_at + OFFLINE_GRACE));
        publisher.reconcile(
            &config,
            &offline,
            offline_at + OFFLINE_GRACE.saturating_sub(Duration::from_secs(1)),
        );
        assert_eq!(publisher.backend.live.len(), 1);
        publisher.reconcile(&config, &offline, offline_at + OFFLINE_GRACE);
        assert!(publisher.backend.live.is_empty());
        assert_eq!(publisher.next_deadline(), None);
    }
}

#[test]
fn rename_without_telemetry_preserves_battery_and_cancels_offline_deadline() {
    let mut config = enabled_config();
    let key = "receiver:test-receiver:slot:1";
    config.set_device_custom_name(key, Some("Office Mouse".into()));
    let mut inv = inventory();
    inv.paired[0].battery.as_mut().unwrap().status = BatteryStatus::ChargingSlow;
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    let now = Instant::now();
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    assert_eq!(publisher.backend.live[key].name, "Office Mouse");

    publisher.reconcile(&config, &[], now + Duration::from_secs(1));
    assert!(publisher.next_deadline().is_some());
    inv.paired[0].battery = None;
    config.set_device_custom_name(key, Some("Renamed Mouse".into()));
    publisher.reconcile(
        &config,
        std::slice::from_ref(&inv),
        now + Duration::from_secs(2),
    );
    let accessory = &publisher.backend.live[key];
    assert_eq!(accessory.name, "Renamed Mouse");
    assert_eq!(accessory.percentage, 77);
    assert_eq!(accessory.status, BatteryStatus::ChargingSlow);
    assert_eq!(publisher.next_deadline(), None);
    assert_eq!(publisher.backend.writes, 2);

    publisher.reconcile(&config, &[inv], now + OFFLINE_GRACE * 2);
    assert_eq!(publisher.backend.live.len(), 1);
    assert_eq!(publisher.backend.writes, 2);
}

#[test]
fn filters_receivers_vendor_direct_devices_and_unsupported_kinds() {
    for (vendor, product, kind, expected) in [
        (0x046d, 0xc548, DeviceKind::Mouse, 1),
        (0x046d, 0xc52b, DeviceKind::Keyboard, 1),
        (0x046d, 0xc539, DeviceKind::Mouse, 0),
        (0x046d, 0xb807, DeviceKind::Keyboard, 0),
        (0x1234, 0xc548, DeviceKind::Mouse, 0),
        (0x046d, 0xc548, DeviceKind::Unknown, 0),
    ] {
        let mut inv = inventory();
        inv.receiver.vendor_id = vendor;
        inv.receiver.product_id = product;
        inv.paired[0].kind = kind;
        let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
        publisher.reconcile(&enabled_config(), &[inv], Instant::now());
        assert_eq!(
            publisher.backend.live.len(),
            expected,
            "{vendor:x}:{product:x} {kind:?}"
        );
    }
}

#[test]
fn offline_first_sighting_and_missing_initial_reading_never_publish_zero() {
    for online in [false, true] {
        let mut inv = inventory();
        inv.paired[0].online = online;
        inv.paired[0].battery = None;
        let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
        publisher.reconcile(&enabled_config(), &[inv], Instant::now());
        assert_eq!(publisher.backend.writes, 0);
        assert_eq!(publisher.next_deadline(), None);
    }
}

#[test]
fn per_device_failure_preserves_successful_count_and_recovers_on_next_pass() {
    let backend = FakeBackend {
        fail_write_slot: Some(1),
        ..FakeBackend::default()
    };
    let mut publisher = PowerSourcePublisher::new(backend);
    let mut inv = inventory();
    let mut keyboard = inv.paired[0].clone();
    keyboard.slot = 2;
    keyboard.kind = DeviceKind::Keyboard;
    inv.paired.push(keyboard);
    let config = enabled_config();
    let now = Instant::now();
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    assert!(matches!(
        publisher.status(),
        BatteryWidgetStatus::Failed {
            published_devices: 1,
            ..
        }
    ));
    assert_eq!(publisher.backend.writes, 2);
    publisher.backend.fail_write_slot = None;
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    assert_eq!(
        publisher.status(),
        BatteryWidgetStatus::Active {
            published_devices: 2
        }
    );
    assert_eq!(publisher.backend.writes, 3);
    publisher.backend.fail_write_slot = Some(1);
    inv.paired[0].battery.as_mut().unwrap().percentage = Some(50);
    publisher.reconcile(&config, &[inv], now);
    assert!(matches!(
        publisher.status(),
        BatteryWidgetStatus::Failed {
            published_devices: 2,
            ..
        }
    ));
    assert_eq!(
        publisher.backend.live["receiver:test-receiver:slot:1"].percentage,
        77
    );
}

#[test]
fn unavailable_is_visible_without_devices_and_disable_clears_status() {
    let backend = FakeBackend {
        unavailable: true,
        ..FakeBackend::default()
    };
    let mut publisher = PowerSourcePublisher::new(backend);
    publisher.reconcile(&enabled_config(), &[], Instant::now());
    assert_eq!(
        publisher.status(),
        BatteryWidgetStatus::Unavailable {
            reason: "missing test SPI".into()
        }
    );
    publisher.reconcile(&Config::default(), &[], Instant::now());
    assert_eq!(publisher.status(), BatteryWidgetStatus::Disabled);
    assert_eq!(publisher.backend.prepares, 1);
}

#[test]
fn disable_removes_immediately_and_reenable_republishes() {
    let now = Instant::now();
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    publisher.reconcile(&enabled_config(), &[inventory()], now);
    publisher.reconcile(&Config::default(), &[inventory()], now);
    assert_eq!(publisher.status(), BatteryWidgetStatus::Disabled);
    assert!(publisher.backend.live.is_empty());
    assert_eq!(publisher.backend.removals.get(), 1);
    publisher.reconcile(&enabled_config(), &[inventory()], now);
    assert_eq!(
        publisher.status(),
        BatteryWidgetStatus::Active {
            published_devices: 1
        }
    );
    assert_eq!(publisher.backend.writes, 2);
}

#[test]
fn failed_removal_is_reported_but_consumed_handle_is_never_released_twice() {
    let now = Instant::now();
    let config = enabled_config();
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    publisher.reconcile(&config, &[inventory()], now);
    publisher.backend.fail_remove = true;
    publisher.reconcile(&config, &[], now);
    publisher.reconcile(&config, &[], now + OFFLINE_GRACE);
    assert!(matches!(
        publisher.status(),
        BatteryWidgetStatus::Failed {
            published_devices: 0,
            ..
        }
    ));
    assert_eq!(publisher.next_deadline(), None);
    // Disabling cannot retry a consumed handle, so it reports plain Disabled.
    publisher.reconcile(&Config::default(), &[], now + OFFLINE_GRACE);
    assert_eq!(publisher.status(), BatteryWidgetStatus::Disabled);
    assert_eq!(publisher.backend.removals.get(), 1);
    publisher.reconcile(&config, &[inventory()], now + OFFLINE_GRACE);
    assert_eq!(
        publisher.status(),
        BatteryWidgetStatus::Active {
            published_devices: 1
        }
    );
}

#[test]
fn shutdown_cleans_up_a_failed_initial_publication() {
    let backend = FakeBackend {
        fail_write_slot: Some(1),
        ..FakeBackend::default()
    };
    let removals = backend.removals.clone();
    let mut publisher = PowerSourcePublisher::new(backend);
    publisher.reconcile(&enabled_config(), &[inventory()], Instant::now());
    assert!(matches!(
        publisher.status(),
        BatteryWidgetStatus::Failed {
            published_devices: 0,
            ..
        }
    ));
    drop(publisher);
    assert_eq!(removals.get(), 1);
}

#[test]
fn replacement_without_telemetry_does_not_inherit_previous_occupant_reading() {
    for same_model in [false, true] {
        let config = enabled_config();
        let now = Instant::now();
        let mut inv = inventory();
        inv.paired[0].model_info = Some(DeviceModelInfo {
            entity_count: 1,
            serial_number: None,
            unit_id: [1, 2, 3, 4],
            transports: DeviceTransports::default(),
            model_ids: [0xb034, 0, 0],
            extended_model_id: 0,
        });
        let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
        publisher.reconcile(&config, std::slice::from_ref(&inv), now);
        publisher.reconcile(&config, &[], now + Duration::from_secs(1));
        inv.paired[0].battery = None;
        if same_model {
            inv.paired[0].model_info.as_mut().unwrap().unit_id = [5, 6, 7, 8];
        } else {
            inv.paired[0].wpid = Some(0xb035);
            inv.paired[0].codename = Some("Replacement Mouse".into());
            inv.paired[0].model_info = None;
        }
        publisher.reconcile(
            &config,
            std::slice::from_ref(&inv),
            now + Duration::from_secs(2),
        );
        assert!(
            publisher.backend.live.is_empty(),
            "replacement must wait for its own reading"
        );
        assert_eq!(publisher.backend.writes, 1);
        assert_eq!(publisher.backend.removals.get(), 1);
        assert_eq!(
            publisher.status(),
            BatteryWidgetStatus::Active {
                published_devices: 0
            }
        );
        inv.paired[0].battery = Some(BatteryInfo {
            percentage: Some(42),
            level: BatteryLevel::Good,
            status: BatteryStatus::Charging,
        });
        publisher.reconcile(&config, &[inv], now + Duration::from_secs(3));
        let reading = publisher.backend.live.values().next().unwrap();
        assert_eq!(reading.percentage, 42);
        assert_eq!(reading.status, BatteryStatus::Charging);
    }
}

#[test]
fn cleanup_failure_survives_repeated_empty_reconciliation_until_publication_recovers() {
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    let config = enabled_config();
    let now = Instant::now();
    publisher.reconcile(&config, &[inventory()], now);
    publisher.backend.fail_remove = true;
    publisher.reconcile(&config, &[], now);
    publisher.reconcile(&config, &[], now + OFFLINE_GRACE);
    let failure = publisher.status();
    assert!(matches!(
        failure,
        BatteryWidgetStatus::Failed {
            published_devices: 0,
            ..
        }
    ));
    for offset in [1, 2, 3] {
        publisher.reconcile(
            &config,
            &[],
            now + OFFLINE_GRACE + Duration::from_secs(offset),
        );
        assert_eq!(publisher.status(), failure);
    }
    publisher.backend.fail_remove = false;
    publisher.reconcile(&config, &[inventory()], now + OFFLINE_GRACE);
    assert_eq!(
        publisher.status(),
        BatteryWidgetStatus::Active {
            published_devices: 1
        }
    );
    assert_eq!(publisher.backend.removals.get(), 1);
}

#[test]
fn replacement_publication_does_not_hide_same_pass_cleanup_failure() {
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    let config = enabled_config();
    let now = Instant::now();
    let mut inv = inventory();
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    publisher.backend.fail_remove = true;
    inv.paired[0].wpid = Some(0xb035);
    inv.paired[0].battery.as_mut().unwrap().percentage = Some(42);
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    let failure = publisher.status();
    assert!(matches!(
        failure,
        BatteryWidgetStatus::Failed {
            published_devices: 1,
            ..
        }
    ));
    assert_eq!(
        publisher.backend.live.values().next().unwrap().percentage,
        42
    );
    assert_eq!(publisher.backend.removals.get(), 1);
    publisher.reconcile(&config, &[inv], now);
    assert_eq!(publisher.status(), failure);
    publisher.backend.fail_remove = false;
    let removals = publisher.backend.removals.clone();
    drop(publisher);
    assert_eq!(removals.get(), 2, "each occupant is released exactly once");
}

#[test]
fn missing_metadata_keeps_reading_but_later_identity_conflict_retires_it() {
    for physical_identity in [false, true] {
        let config = enabled_config();
        let now = Instant::now();
        let mut inv = inventory();
        if physical_identity {
            inv.paired[0].model_info = Some(DeviceModelInfo {
                entity_count: 1,
                serial_number: None,
                unit_id: [1, 2, 3, 4],
                transports: DeviceTransports::default(),
                model_ids: [0xb034, 0, 0],
                extended_model_id: 0,
            });
        }
        inv.paired[0].battery.as_mut().unwrap().status = BatteryStatus::Charging;
        let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
        publisher.reconcile(&config, std::slice::from_ref(&inv), now);
        publisher.reconcile(&config, &[], now + Duration::from_secs(1));
        inv.paired[0].wpid = None;
        inv.paired[0].battery = None;
        for offset in [2, 3] {
            publisher.reconcile(
                &config,
                std::slice::from_ref(&inv),
                now + Duration::from_secs(offset),
            );
            let reading = publisher
                .backend
                .live
                .values()
                .next()
                .expect("missing metadata must not remove the source");
            assert_eq!(reading.percentage, 77);
            assert_eq!(reading.status, BatteryStatus::Charging);
            assert_eq!(publisher.backend.writes, 1);
            assert_eq!(publisher.backend.removals.get(), 0);
            assert_eq!(publisher.next_deadline(), None);
        }
        if physical_identity {
            inv.paired[0].model_info.as_mut().unwrap().unit_id = [5, 6, 7, 8];
        } else {
            inv.paired[0].wpid = Some(0xb035);
        }
        publisher.reconcile(&config, &[inv], now + Duration::from_secs(4));
        assert!(
            publisher.backend.live.is_empty(),
            "conflicting identity must still retire the previous occupant"
        );
        assert_eq!(publisher.backend.removals.get(), 1);
    }
}

#[test]
fn serial_enrichment_without_telemetry_preserves_source_and_remembers_identity() {
    let config = enabled_config();
    let now = Instant::now();
    let mut inv = inventory();
    inv.paired[0].model_info = Some(DeviceModelInfo {
        entity_count: 1,
        serial_number: None,
        unit_id: [1, 2, 3, 4],
        transports: DeviceTransports::default(),
        model_ids: [0xb034, 0, 0],
        extended_model_id: 0,
    });
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    inv.paired[0].battery = None;
    inv.paired[0].wpid = None;
    inv.paired[0].model_info.as_mut().unwrap().serial_number = Some("first-serial".into());
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    let model = inv.paired[0].model_info.take().unwrap();
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    assert_eq!(
        publisher.backend.live.values().next().unwrap().percentage,
        77
    );
    assert_eq!(publisher.backend.writes, 1);
    assert_eq!(publisher.backend.removals.get(), 0);
    // The serial learned without telemetry remains authoritative even after a
    // sparse snapshot and when the next probe cannot supply a unit id.
    inv.paired[0].model_info = Some(DeviceModelInfo {
        serial_number: Some("replacement-serial".into()),
        unit_id: [0; 4],
        ..model
    });
    publisher.reconcile(&config, &[inv], now);
    assert!(publisher.backend.live.is_empty());
    assert_eq!(publisher.backend.removals.get(), 1);
}

#[test]
fn level_only_readings_never_invent_percentage_and_preserve_last_reported_value() {
    let mut config = enabled_config();
    let mut inv = inventory();
    inv.paired[0].battery.as_mut().unwrap().percentage = None;
    let mut publisher = PowerSourcePublisher::new(FakeBackend::default());
    let now = Instant::now();
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    assert!(publisher.backend.live.is_empty());
    assert_eq!(publisher.backend.writes, 0);

    inv.paired[0].battery.as_mut().unwrap().percentage = Some(0);
    publisher.reconcile(&config, std::slice::from_ref(&inv), now);
    let key = "receiver:test-receiver:slot:1";
    assert_eq!(publisher.backend.live[key].percentage, 0);

    inv.paired[0].battery.as_mut().unwrap().percentage = None;
    config.set_device_custom_name(key, Some("Renamed Mouse".into()));
    for (ix, status) in [
        BatteryStatus::Charging,
        BatteryStatus::Full,
        BatteryStatus::Error,
    ]
    .into_iter()
    .enumerate()
    {
        inv.paired[0].battery.as_mut().unwrap().status = status;
        publisher.reconcile(&config, std::slice::from_ref(&inv), now);
        assert_eq!(publisher.backend.live[key].percentage, 0);
        assert_eq!(publisher.backend.live[key].name, "Renamed Mouse");
        assert_eq!(publisher.backend.live[key].status, status);
        assert_eq!(publisher.backend.writes, ix + 2);
    }
    inv.paired[0].battery = None;
    publisher.reconcile(&config, &[inv], now);
    assert_eq!(publisher.backend.live[key].percentage, 0);
    assert_eq!(publisher.backend.live[key].status, BatteryStatus::Error);
    assert_eq!(publisher.backend.writes, 4);
}

#[tokio::test]
async fn saved_widget_setting_is_reconciled_before_any_inventory_or_config_event() {
    use std::sync::Arc;
    use std::task::Poll;

    let observable = Arc::new(ObservableState::new("test".into()));
    let orchestrator = Orchestrator::new(enabled_config(), observable);
    let mut sources = PowerSources::new();
    sources.watch_config(orchestrator.subscribe_config_changes());

    // This is Armed::run's subscription and first select-loop poll. There has
    // been no inventory snapshot or configuration reload to wake the publisher.
    assert!(
        matches!(
            futures::poll!(std::pin::pin!(sources.wake())),
            Poll::Ready(())
        ),
        "the loaded setting must get an initial reconciliation without an inventory event"
    );
}

#[tokio::test]
async fn disabled_startup_consumes_initial_wake_then_stays_idle() {
    use std::sync::Arc;
    use std::task::Poll;

    let observable = Arc::new(ObservableState::new("test".into()));
    let orchestrator = Mutex::new(Orchestrator::new(
        Config::default(),
        Arc::clone(&observable),
    ));
    let mut sources = PowerSources::new();
    sources.watch_config(orchestrator.lock().await.subscribe_config_changes());
    assert!(matches!(
        futures::poll!(std::pin::pin!(sources.wake())),
        Poll::Ready(())
    ));
    // default_config_never_loads_spi checks backend preparation with FakeBackend.
    // This test checks that startup consumes its wake without enabling retries.
    sources.reconcile(&orchestrator, &observable).await;
    assert_eq!(
        observable.snapshot().status.battery_widget,
        BatteryWidgetStatus::Disabled
    );
    assert!(matches!(
        futures::poll!(std::pin::pin!(sources.wake())),
        Poll::Pending
    ));
}

#[tokio::test(start_paused = true)]
async fn the_first_retry_waits_one_full_period() {
    let mut sources = PowerSources::new();
    sources.enabled = true;
    let started = tokio::time::Instant::now();
    tokio::time::timeout(
        RETRY_INTERVAL
            .checked_sub(Duration::from_millis(1))
            .unwrap(),
        sources.wake(),
    )
    .await
    .expect_err("startup reconciliation must not be followed by an immediate retry");
    tokio::time::timeout(RETRY_INTERVAL, sources.wake())
        .await
        .expect("the first retry must wake within one full period");
    assert_eq!(started.elapsed(), RETRY_INTERVAL);
}
