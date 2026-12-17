//! What the fast mic-mute watcher publishes and patches: headsets whose
//! driver reads the switch are watched, online or not, and a read lands on
//! the matching online device in the cached inventory snapshot without
//! disturbing anything else. Each watched headset is numbered per
//! connection, and an event from an earlier connection is dropped.
use std::sync::atomic::{AtomicUsize, Ordering};

use hidpp::async_trait;
use hidpp::channel::HidppChannel;
use openlogi_core::device::HeadsetCapabilities;
use openlogi_core::hid::{EqBands, EqGainSteps};
use openlogi_hid::backend::{BackendError, HidBackend, HotplugStream, NodeId, NodeInfo, RawIo};
use openlogi_hid::device_io_channel;

use super::*;
use crate::hardware::HardwareContext;
use crate::watchers::mic_mute::{MicMuteEvent, MicMuteReport, WatchedHeadset};

fn headset_route(identity: &str) -> DeviceRoute {
    DeviceRoute::RawHid {
        vendor_id: 0x046d,
        product_id: 0x0b45,
        usage_page: 0xffa0,
        usage_id: 0x0001,
        identity: identity.to_string(),
    }
}

fn headset(identity: &str, online: bool, mic_mute_status: bool) -> StandaloneDevice {
    StandaloneDevice {
        address: RawDeviceAddress {
            vendor_id: 0x046d,
            product_id: 0x0b45,
            usage_page: 0xffa0,
            usage_id: 0x0001,
            identity: identity.to_string(),
        },
        display_name: "G PRO X3 LIGHTSPEED Gaming Headset".to_string(),
        manufacturer: Some("Logitech".to_string()),
        serial_number: identity.strip_prefix("serial:").map(str::to_string),
        unit_id: [0; 4],
        kind: DeviceKind::Headset,
        online,
        capabilities: None,
        light_capabilities: None,
        headset_capabilities: Some(HeadsetCapabilities {
            mic_mute_status,
            ..HeadsetCapabilities::default()
        }),
        battery: None,
        mic_mute_status: None,
        hardware_version: None,
        driver_id: "logitech-gaming-headset".to_string(),
        registry_model_id: Some("0b45".to_string()),
    }
}

/// An offline headset is watched too: its poll answering again is how the
/// agent learns it woke.
#[test]
fn headsets_with_the_capability_are_watched_online_or_not() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(
        &[],
        &[
            headset("serial:online-with", true, true),
            headset("serial:online-without", true, false),
            headset("serial:offline-with", false, true),
        ],
        false,
    );

    let routes: Vec<DeviceRoute> = orch
        .watched_headsets()
        .into_iter()
        .map(|headset| headset.route)
        .collect();
    assert_eq!(
        routes,
        vec![
            headset_route("serial:online-with"),
            headset_route("serial:offline-with"),
        ]
    );
}

/// The watched headset at `identity`, as the orchestrator publishes it now.
fn watched(orch: &Orchestrator, identity: &str) -> WatchedHeadset {
    let route = headset_route(identity);
    orch.watched_headsets()
        .into_iter()
        .find(|headset| headset.route == route)
        .expect("the headset is watched")
}

fn event(headset: &WatchedHeadset, report: MicMuteReport) -> MicMuteEvent {
    MicMuteEvent {
        headset: headset.clone(),
        report,
    }
}

/// A headset keeps its connection number while snapshots agree it is online
/// (or offline), and gets a new one each time that changes.
#[test]
fn a_connection_is_renumbered_only_when_the_headset_comes_or_goes() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[], &[headset("serial:numbered", true, true)], false);
    let first = watched(&orch, "serial:numbered");

    orch.refresh_inventory(&[], &[headset("serial:numbered", true, true)], false);
    assert_eq!(
        watched(&orch, "serial:numbered"),
        first,
        "still online: same connection"
    );

    orch.refresh_inventory(&[], &[headset("serial:numbered", false, true)], false);
    let asleep = watched(&orch, "serial:numbered");
    assert_ne!(
        asleep.connection, first.connection,
        "going offline ends the connection"
    );

    orch.refresh_inventory(&[], &[headset("serial:numbered", true, true)], false);
    let awake = watched(&orch, "serial:numbered");
    assert_ne!(awake.connection, first.connection);
    assert_ne!(
        awake.connection, asleep.connection,
        "coming back is a new connection"
    );
}

/// A reading queued while the headset slept and woke describes the
/// connection that ended, not the one now online.
#[test]
fn a_reading_from_an_earlier_connection_is_dropped() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[], &[headset("serial:stale", true, true)], false);
    let before = watched(&orch, "serial:stale");
    orch.refresh_inventory(&[], &[headset("serial:stale", false, true)], false);
    orch.refresh_inventory(&[], &[headset("serial:stale", true, true)], false);

    orch.headset_mic_mute_event(event(&before, MicMuteReport::Read { muted: true }));
    assert_eq!(
        orch.standalone()[0].mic_mute_status,
        None,
        "the old reading is dropped"
    );

    let current = watched(&orch, "serial:stale");
    orch.headset_mic_mute_event(event(&current, MicMuteReport::Read { muted: false }));
    assert_eq!(
        orch.standalone()[0].mic_mute_status,
        Some(false),
        "the current one lands"
    );
}

/// A read for a headset the snapshot marks offline keeps no reading — it may
/// predate the sleep — and asks for a rescan, since it may also be the
/// headset back from sleep.
#[test]
fn a_read_for_an_offline_headset_is_kept_out_and_asks_for_a_rescan() {
    let mut orch = orchestrator(Config::default());
    let (refresh, mut rescans) = crate::watchers::inventory::InventoryRefresh::test_rescans();
    orch.shared.publish_inventory_refresh(refresh);
    orch.refresh_inventory(&[], &[headset("serial:asleep", false, true)], false);

    orch.headset_mic_mute_read(&headset_route("serial:asleep"), true);

    assert_eq!(orch.standalone()[0].mic_mute_status, None);
    assert!(rescans.try_recv().is_ok(), "a rescan was requested");
}

#[test]
fn a_read_lands_on_the_matching_device_only() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(
        &[],
        &[
            headset("serial:target", true, true),
            headset("serial:other", true, true),
        ],
        false,
    );

    orch.headset_mic_mute_read(&headset_route("serial:target"), true);

    let standalone = orch.standalone();
    let target = standalone
        .iter()
        .find(|device| device.address.identity == "serial:target")
        .expect("the target headset stays in the snapshot");
    assert_eq!(target.mic_mute_status, Some(true));
    let other = standalone
        .iter()
        .find(|device| device.address.identity == "serial:other")
        .expect("the other headset stays in the snapshot");
    assert_eq!(other.mic_mute_status, None, "untouched by the other read");
}

#[test]
fn a_read_for_a_route_no_longer_in_the_snapshot_is_dropped() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[], &[headset("serial:known", true, true)], false);

    // The headset the read names left between the poll starting and
    // finishing — nothing in the snapshot matches, so nothing panics or
    // changes.
    orch.headset_mic_mute_read(&headset_route("serial:gone"), true);

    let standalone = orch.standalone();
    assert_eq!(standalone.len(), 1);
    assert_eq!(standalone[0].mic_mute_status, None);
}

/// A reconcile classifies the headset from scratch, with no reading; the
/// watcher's last one carries into the new snapshot instead of blanking.
#[test]
fn a_reconcile_keeps_the_last_reading_of_a_headset_still_online() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[], &[headset("serial:kept", true, true)], false);
    orch.headset_mic_mute_read(&headset_route("serial:kept"), true);

    orch.refresh_inventory(&[], &[headset("serial:kept", true, true)], false);

    assert_eq!(orch.standalone()[0].mic_mute_status, Some(true));
}

/// A reading from before the headset slept is not its position now, and
/// the watcher stops polling an offline headset — so nothing carries across
/// an offline snapshot, in either direction.
#[test]
fn a_reading_does_not_carry_across_an_offline_snapshot() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[], &[headset("serial:sleeps", true, true)], false);
    orch.headset_mic_mute_read(&headset_route("serial:sleeps"), true);

    orch.refresh_inventory(&[], &[headset("serial:sleeps", false, true)], false);
    assert_eq!(orch.standalone()[0].mic_mute_status, None, "asleep");

    orch.refresh_inventory(&[], &[headset("serial:sleeps", true, true)], false);
    assert_eq!(
        orch.standalone()[0].mic_mute_status,
        None,
        "awake, not yet read"
    );
}

/// Enumerates one PRO X3 dongle and counts its raw-IO opens: each Centurion
/// write opens the dongle once. Every open fails, which ends the write.
struct CountingDongle {
    node: NodeInfo,
    opens: AtomicUsize,
}

#[async_trait]
impl HidBackend for CountingDongle {
    async fn enumerate(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(vec![self.node.clone()])
    }

    async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(Vec::new())
    }

    async fn open_hidpp(
        &self,
        _node: &NodeInfo,
    ) -> Result<Option<Arc<HidppChannel>>, BackendError> {
        Ok(None)
    }

    async fn open_raw_writer(
        &self,
        _node: &NodeInfo,
    ) -> Result<Box<dyn openlogi_hid::backend::RawWriter>, BackendError> {
        Err(BackendError::Backend("no raw writer".to_string()))
    }

    async fn open_raw_io(&self, _node: &NodeInfo) -> Result<Box<dyn RawIo>, BackendError> {
        self.opens.fetch_add(1, Ordering::AcqRel);
        Err(BackendError::Backend("reached the device".to_string()))
    }

    fn watch(&self) -> Result<HotplugStream, BackendError> {
        unimplemented!("a Centurion write does not subscribe to hotplug")
    }
}

/// Let every spawned write run until it finishes or waits.
async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

/// An off-and-on quicker than the inventory pass leaves both snapshots
/// online, so the offline→online reapply never fires and the headset —
/// whose EQ lives in its RAM — would keep a flat curve. The headset's own
/// connection announcement forces that reapply instead.
#[tokio::test]
async fn a_reconnect_no_snapshot_saw_still_pushes_the_saved_eq() {
    let identity = "serial:quick-cycle";
    let backend = Arc::new(CountingDongle {
        node: NodeInfo {
            id: NodeId::from("quick-cycle".to_string()),
            vendor_id: 0x046d,
            product_id: 0x0b45,
            usage_page: 0xffa0,
            usage_id: 0x0001,
            name: "Test G PRO X3 LIGHTSPEED".into(),
            manufacturer: Some("Logitech".into()),
            serial_number: Some("quick-cycle".into()),
        },
        opens: AtomicUsize::new(0),
    });
    let (_, device_io) = device_io_channel();
    let hardware = HardwareContext::injected(backend.clone(), device_io);
    let observable = Arc::new(ObservableState::new("test".to_string()));
    let mut orch = Orchestrator::with_hardware(Config::default(), observable, hardware);
    let (refresh, mut rescans) = crate::watchers::inventory::InventoryRefresh::test_rescans();
    orch.shared.publish_inventory_refresh(refresh);
    let snapshot = [headset(identity, true, true)];

    orch.refresh_inventory(&[], &snapshot, false);
    let key = orch
        .devices
        .iter()
        .find(|dev| dev.route == Some(headset_route(identity)))
        .expect("the headset is a device")
        .config_key
        .clone();
    orch.config
        .set_eq(&key, EqBands::default().with_band(0, EqGainSteps::MAX));
    settle().await;
    let opened = backend.opens.load(Ordering::Acquire);

    orch.refresh_inventory(&[], &snapshot, false);
    settle().await;
    assert_eq!(
        backend.opens.load(Ordering::Acquire),
        opened,
        "a snapshot that saw no reconnect reapplies nothing"
    );

    let connection = watched(&orch, identity);
    orch.headset_mic_mute_event(event(&connection, MicMuteReport::ConnectionChanged));
    assert!(
        rescans.try_recv().is_ok(),
        "the announcement asks for a rescan"
    );
    orch.refresh_inventory(&[], &snapshot, false);
    settle().await;
    assert_eq!(
        backend.opens.load(Ordering::Acquire),
        opened + 1,
        "the rescan after the announcement pushes the saved curve"
    );
}

/// An announcement from a connection that has since ended forces nothing:
/// the inventory already saw that reconnect, and reapplied on it.
#[test]
fn a_connection_change_from_an_earlier_connection_is_dropped() {
    let mut orch = orchestrator(Config::default());
    let (refresh, mut rescans) = crate::watchers::inventory::InventoryRefresh::test_rescans();
    orch.shared.publish_inventory_refresh(refresh);
    orch.refresh_inventory(&[], &[headset("serial:ended", true, true)], false);
    let before = watched(&orch, "serial:ended");
    orch.refresh_inventory(&[], &[headset("serial:ended", false, true)], false);

    orch.headset_mic_mute_event(event(&before, MicMuteReport::ConnectionChanged));

    assert!(rescans.try_recv().is_err(), "no rescan is requested");
    assert_eq!(orch.forced_reapply.budget(), None, "no reapply is forced");
}
