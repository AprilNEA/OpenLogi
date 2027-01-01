use super::*;

/// The watcher only forwards completed enumerations, so "checked and found
/// nothing" must not be reported as "still scanning".
#[test]
fn empty_refresh_marks_inventory_ready() {
    let mut orch = orchestrator(Config::default());
    assert_eq!(orch.inventory_health(), InventoryHealth::Scanning);
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: Vec::new(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(orch.inventory_health(), InventoryHealth::Ready);
}

#[test]
fn unavailable_only_downgrades_a_pending_inventory() {
    let mut orch = orchestrator(Config::default());
    orch.mark_inventory_unavailable();
    assert_eq!(orch.inventory_health(), InventoryHealth::Unavailable);
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: Vec::new(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(orch.inventory_health(), InventoryHealth::Ready);
    orch.mark_inventory_unavailable();
    assert_eq!(orch.inventory_health(), InventoryHealth::Ready);
}

#[test]
fn every_inventory_mutator_republishes_what_the_ipc_server_answers() {
    let observable = Arc::new(ObservableState::new("test".to_string()));
    let mut orch = Orchestrator::new(Config::default(), Arc::clone(&observable));
    assert_eq!(
        observable.snapshot().status.inventory,
        InventoryHealth::Scanning,
        "a fresh agent has not enumerated yet"
    );

    orch.mark_inventory_unavailable();
    assert_eq!(
        observable.snapshot().status.inventory,
        InventoryHealth::Unavailable
    );

    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![direct_inventory(Some("serial-1"), [1, 2, 3, 4].into())],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    let published = observable.snapshot();
    assert_eq!(published.status.inventory, InventoryHealth::Ready);
    assert_eq!(published.inventory, orch.inventory());
    assert_eq!(published.standalone, orch.standalone());
    assert_eq!(published.inventory.len(), 1);

    // A camera sample and a config reload must also reach the cell from inside
    // the mutator.
    orch.set_camera_active(true);
    assert!(observable.snapshot().camera_active);

    let mut config = Config::default();
    config.app_settings.launch_at_login = true;
    orch.reload_config(config);
    assert!(observable.snapshot().status.launch_at_login);
}

#[test]
fn settings_changes_only_publish_for_online_inventory_routes() {
    let observable = Arc::new(ObservableState::new("test".to_string()));
    let mut orch = Orchestrator::new(Config::default(), observable.clone());
    let mut inventory = direct_inventory(Some("synthetic-keyboard"), [1, 2, 3, 4].into());
    let route = DeviceRoute::for_slot(&inventory, 0xff).unwrap();
    let mut observation = observable.subscribe();

    orch.announce_settings_changed(&route);
    assert!(
        !observation.has_changed().unwrap(),
        "scanning does not invent a route"
    );
    orch.mark_inventory_unavailable();
    observation.borrow_and_update();
    orch.announce_settings_changed(&route);
    assert!(
        !observation.has_changed().unwrap(),
        "unavailable is not ready"
    );

    inventory.paired[0].online = false;
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![inventory.clone()],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    observation.borrow_and_update();
    orch.announce_settings_changed(&route);
    assert!(
        !observation.has_changed().unwrap(),
        "offline routes stay offline"
    );

    inventory.paired[0].online = true;
    inventory.paired[0].settings_revision = 5;
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![inventory.clone()],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    observation.borrow_and_update();
    orch.announce_settings_changed(&route);
    assert!(observation.has_changed().unwrap());
    assert_eq!(
        observable.snapshot().inventory[0].paired[0].settings_revision,
        6
    );
    assert_eq!(
        orch.inventory(),
        &[inventory.clone()],
        "publication never mutates device-reported revisions"
    );

    inventory.paired[0].settings_revision = 6;
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: vec![inventory],
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
    assert_eq!(
        observable.snapshot().inventory[0].paired[0].settings_revision,
        7
    );
}

#[test]
fn equal_runtime_projection_does_not_wake_managers() {
    let mut orch = orchestrator(Config::default());
    orch.devices = vec![dev("a", 1, true)];
    orch.rebuild();
    let mut capture_plans = orch.shared.capture_plans.clone();
    let mut keyboard_specs = orch.shared.keyboard_specs.clone();
    let mut host_switch_links = orch.shared.host_switch_links.clone();
    let _ = capture_plans.borrow_and_update();
    let _ = keyboard_specs.borrow_and_update();
    let _ = host_switch_links.borrow_and_update();

    orch.publish_device_runtime();

    assert!(
        !capture_plans
            .has_changed()
            .expect("publication remains open")
    );
    assert!(
        !keyboard_specs
            .has_changed()
            .expect("publication remains open")
    );
    assert!(
        !host_switch_links
            .has_changed()
            .expect("publication remains open")
    );
}
