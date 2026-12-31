//! Tests at the backend seam: the measured exchange, deadlines and discovery.
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use hidpp::async_trait;
use hidpp::channel::HidppChannel;

use openlogi_core::device::{
    BatteryInfo, BatteryLevel, BatteryStatus, HeadsetBluetooth, HeadsetReading,
};

use super::{
    OPEN_TIMEOUT, REFRESH_BUDGET, REPLY_TIMEOUT, WRITE_TIMEOUT, open_headset_watch, query_battery,
};
use crate::backend::{
    BackendError, HidBackend, HotplugStream, NodeId, NodeInfo, RawChannel, RawWriter,
};
use tokio::time::Instant;

type Writes = Arc<Mutex<Vec<Vec<u8>>>>;

struct Channel {
    reports: VecDeque<Vec<u8>>,
    replies: HashMap<u8, Vec<Vec<u8>>>,
    writes: Writes,
    fail_write: bool,
}

#[async_trait]
impl RawWriter for Channel {
    async fn write_output_report(&mut self, report: &[u8]) -> Result<(), BackendError> {
        self.writes.lock().unwrap().push(report.to_vec());
        if self.fail_write {
            return Err(BackendError::Disconnected);
        }
        if let Some(replies) = self.replies.remove(&report[4]) {
            self.reports.extend(replies);
        }
        Ok(())
    }
}

#[async_trait]
impl RawChannel for Channel {
    async fn read_input_report(&mut self, buffer: &mut [u8]) -> Result<usize, BackendError> {
        let Some(report) = self.reports.pop_front() else {
            return std::future::pending().await;
        };
        buffer[..report.len()].copy_from_slice(&report);
        Ok(report.len())
    }
}

struct Backend {
    nodes: Vec<NodeInfo>,
    channel: Mutex<Option<Channel>>,
}

impl Backend {
    /// Queue reports only after the corresponding GET reaches the channel.
    fn on_request(&mut self, command: u8, replies: Vec<Vec<u8>>) {
        let channel = self.channel.get_mut().unwrap().as_mut().unwrap();
        channel.replies.insert(command, replies);
    }
}

#[async_trait]
impl HidBackend for Backend {
    async fn enumerate(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(self.nodes.clone())
    }
    async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(Vec::new())
    }
    async fn open_hidpp(&self, _: &NodeInfo) -> Result<Option<Arc<HidppChannel>>, BackendError> {
        panic!("A50 must not be probed as HID++")
    }
    async fn open_raw_writer(&self, _: &NodeInfo) -> Result<Box<dyn RawWriter>, BackendError> {
        panic!("A50 needs a duplex connection")
    }
    async fn open_raw_channel(&self, _: &NodeInfo) -> Result<Box<dyn RawChannel>, BackendError> {
        let channel = self
            .channel
            .lock()
            .unwrap()
            .take()
            .ok_or(BackendError::Disconnected)?;
        Ok(Box::new(channel))
    }
    fn watch(&self) -> Result<HotplugStream, BackendError> {
        Ok(Box::new(futures_lite::stream::empty()))
    }
}

fn node() -> NodeInfo {
    NodeInfo {
        id: NodeId::from("astro-test".to_owned()),
        vendor_id: 0x046d,
        product_id: 0x0b1c,
        usage_page: 0xff32,
        usage_id: 0x0074,
        name: "A50".into(),
        manufacturer: None,
        serial_number: None,
    }
}

fn capture_report(key: &str) -> Vec<u8> {
    let capture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/diagnostics/astro-a50-gen5-battery.json"
    ))
    .unwrap();
    let exchange = &capture["battery_query"];
    let report = if key == "output_report" {
        &exchange[key]
    } else {
        &exchange[key][0]
    };
    report["hex"]
        .as_str()
        .unwrap()
        .split_whitespace()
        .map(|byte| u8::from_str_radix(byte, 16).unwrap())
        .collect()
}

fn backend(reports: Vec<Vec<u8>>) -> (Backend, Writes) {
    let writes = Arc::new(Mutex::new(Vec::new()));
    (
        Backend {
            nodes: vec![node()],
            channel: Mutex::new(Some(Channel {
                reports: reports.into(),
                replies: HashMap::new(),
                writes: writes.clone(),
                fail_write: false,
            })),
        },
        writes,
    )
}

fn measured_wheel_reports() -> Vec<Vec<u8>> {
    let capture: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../docs/diagnostics/astro-a50-gen5-volume-wheel-arch.json"
    ))
    .expect("valid passive Arch capture");
    let reports = capture["reports"].as_array().expect("captured reports");
    reports
        .iter()
        .map(|captured| {
            let report: Vec<_> = captured["hex"]
                .as_str()
                .expect("volume report hex")
                .split_whitespace()
                .map(|byte| u8::from_str_radix(byte, 16).expect("hex byte"))
                .collect();
            assert_eq!(captured["length"], report.len());
            assert_eq!(report[5], 0x00);
            report
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn headset_stream_publishes_measured_reports_without_more_output_requests() {
    let wheel_reports = measured_wheel_reports();
    // The volume baseline supersedes the earlier wheel report. The next wheel
    // report arrives while the Bluetooth GET is pending and must be kept.
    let mut initial_reply = wheel_reports[0].clone();
    initial_reply[5] = 0x0c;
    initial_reply[8] = 17;
    let mut bluetooth_reply = vec![0; 64];
    bluetooth_reply[..7].copy_from_slice(&[0x02, 0x0c, 0x04, 0, 0x0e, 0x0d, 1]);
    let mut connected = bluetooth_reply.clone();
    connected[5] = 0;
    let mut disconnected = connected.clone();
    disconnected[6] = 0;
    let mut invalid = disconnected.clone();
    invalid[6] = 2;
    let mut docked = vec![0; 64];
    docked[..9].copy_from_slice(&[0x02, 0x0c, 0x06, 0, 0x06, 0, 0x47, 0x4b, 1]);
    let mut progress = docked.clone();
    progress[6..8].copy_from_slice(&[0x4c, 0x50]);
    let mut invalid_percent = docked.clone();
    invalid_percent[6] = 101;
    let charging = |percent| {
        HeadsetReading::Battery(BatteryInfo {
            percentage: Some(percent),
            level: BatteryLevel::Unknown,
            status: BatteryStatus::Charging,
        })
    };
    let mut queued = vec![
        wheel_reports[0].clone(),
        initial_reply.clone(),
        docked.clone(),
        wheel_reports[1].clone(),
        bluetooth_reply.clone(),
        initial_reply,
        bluetooth_reply,
        invalid,
        capture_report("input_reports"),
        docked[..63].to_vec(),
        invalid_percent,
        progress,
        disconnected[..7].to_vec(),
        disconnected,
    ];
    queued.extend(wheel_reports);
    queued.push(connected);
    let (mut backend, writes) = backend(Vec::new());
    backend.on_request(0x08, queued);
    let mut initial = Vec::new();
    let mut watch = open_headset_watch(
        &backend,
        &node(),
        Instant::now() + REFRESH_BUDGET,
        |reading| initial.push(reading),
    )
    .await
    .unwrap();
    assert_eq!(
        initial,
        [
            HeadsetReading::Volume(12),
            HeadsetReading::Volume(17),
            charging(71),
            HeadsetReading::Volume(11),
            HeadsetReading::Bluetooth(HeadsetBluetooth::Connected),
        ]
    );

    let readings = [
        charging(76),
        HeadsetReading::Bluetooth(HeadsetBluetooth::Disconnected),
        HeadsetReading::Volume(12),
        HeadsetReading::Volume(11),
        HeadsetReading::Volume(12),
        HeadsetReading::Volume(13),
        HeadsetReading::Volume(12),
        HeadsetReading::Bluetooth(HeadsetBluetooth::Connected),
    ];
    for expected in readings {
        let reading = tokio::time::timeout(std::time::Duration::from_secs(1), watch.next_reading())
            .await
            .expect("headset report available without a rescan")
            .unwrap();
        assert_eq!(reading, expected);
    }

    assert_initial_requests(&writes);
}

fn assert_initial_requests(writes: &Writes) {
    let get = |command, handle| {
        let mut request = vec![0; 64];
        request[..6].copy_from_slice(&[0x02, 0x0c, 0x03, 0, command, handle]);
        request
    };
    assert_eq!(
        *writes.lock().unwrap(),
        [
            capture_report("output_report"),
            get(0x0a, 0x0c),
            get(0x08, 0x0c),
            get(0x0e, 0x0d),
        ]
    );
}

#[tokio::test]
async fn charge_status_is_independent_of_percentage_and_requires_a_complete_reply() {
    for (raw, expected) in [
        (0x00, BatteryStatus::Discharging),
        (0x01, BatteryStatus::Charging),
        (0x03, BatteryStatus::Full),
        (0x02, BatteryStatus::Unknown),
        (0xff, BatteryStatus::Unknown),
    ] {
        let mut reply = capture_report("input_reports");
        reply[6..9].copy_from_slice(&[91, 95, raw]);
        let mut truncated = reply[..63].to_vec();
        truncated[8] = u8::from(raw == 0);
        let (backend, _) = backend(vec![reply[..8].to_vec(), truncated, reply]);
        let battery = query_battery(&backend, &node(), Instant::now() + REFRESH_BUDGET)
            .await
            .unwrap();
        assert_eq!(battery.status, expected, "byte 8 = {raw:#04x}");
        assert_eq!(battery.percentage, Some(91));
    }
}

#[tokio::test(start_paused = true)]
async fn measured_undocked_exchange_populates_discovery() {
    let response = capture_report("input_reports");
    let mut unrelated = response.clone();
    unrelated[4] = 0x08;
    let mut ack = response.clone();
    ack[2] = 3;
    let (backend, writes) = backend(vec![unrelated, ack, response[..8].to_vec(), response]);
    let devices = crate::inventory::standalone::enumerate_standalone(&backend)
        .await
        .unwrap();
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].display_name, "ASTRO A50 Gen 5");
    assert_eq!(devices[0].registry_model_id.as_deref(), Some("0b1c"));
    assert_eq!(devices[0].kind, openlogi_core::device::DeviceKind::Headset);
    assert_eq!(devices[0].chat_mix, None);
    let battery = devices[0].battery.as_ref().unwrap();
    assert_eq!(battery.percentage, Some(93));
    assert_eq!(battery.status, BatteryStatus::Discharging);
    assert_eq!(battery.level, openlogi_core::device::BatteryLevel::Unknown);
    assert_initial_requests(&writes);
}

#[tokio::test(start_paused = true)]
async fn battery_event_during_chat_mix_reaches_inventory() {
    let baseline = capture_report("input_reports");
    let mut docked = baseline.clone();
    docked[5] = 0;
    docked[8] = 1;
    let (mut backend, writes) = backend(vec![baseline]);
    backend.on_request(0x0a, vec![docked, center_chat_mix()]);
    let devices = crate::inventory::standalone::enumerate_standalone(&backend)
        .await
        .unwrap();
    assert_eq!(devices[0].chat_mix, Some(6));
    assert_eq!(
        devices[0].battery.as_ref().unwrap().status,
        BatteryStatus::Charging
    );
    assert_initial_requests(&writes);
}

#[tokio::test(start_paused = true)]
async fn battery_event_survives_chat_mix_timeout_and_late_get_reply() {
    let mut baseline = capture_report("input_reports");
    baseline[5] = 0x31;
    let mut docked = baseline.clone();
    docked[5] = 0;
    docked[8] = 1;
    let (mut backend, writes) = backend(vec![baseline.clone()]);
    backend.on_request(0x0a, vec![docked, baseline]);
    let start = Instant::now();
    let devices = crate::inventory::standalone::enumerate_standalone(&backend)
        .await
        .unwrap();
    assert_eq!(start.elapsed(), 3 * REPLY_TIMEOUT);
    assert_eq!(devices[0].chat_mix, None);
    assert_eq!(
        devices[0].battery.as_ref().unwrap().status,
        BatteryStatus::Charging
    );
    assert_initial_requests(&writes);
}

fn center_chat_mix() -> Vec<u8> {
    let mut report = vec![0; 64];
    report[..7].copy_from_slice(&[0x02, 0x0c, 0x04, 0, 0x0a, 0x0c, 6]);
    report
}

#[tokio::test(start_paused = true)]
async fn chat_mix_is_reported_when_battery_times_out() {
    let (mut backend, writes) = backend(Vec::new());
    backend.on_request(0x0a, vec![center_chat_mix()]);
    let devices = crate::inventory::standalone::enumerate_standalone(&backend)
        .await
        .unwrap();
    assert!(devices[0].battery.is_none());
    assert_eq!(devices[0].chat_mix, Some(6));
    assert_initial_requests(&writes);
}

#[tokio::test(start_paused = true)]
async fn measured_volume_reaches_inventory_when_other_queries_time_out() {
    let (mut backend, writes) = backend(Vec::new());
    let mut reply = vec![0; 64];
    reply[..9].copy_from_slice(&[0x02, 0x0c, 0x06, 0, 0x08, 0x0c, 0x19, 0, 0x11]);
    backend.on_request(0x08, vec![reply]);
    let devices = crate::inventory::standalone::enumerate_standalone(&backend)
        .await
        .unwrap();
    assert_eq!(devices[0].headset_volume, Some(17));
    assert_eq!(devices[0].chat_mix, None);
    assert!(devices[0].battery.is_none());
    assert_eq!(
        devices[0].headset_bluetooth,
        Some(HeadsetBluetooth::Unknown)
    );
    assert_initial_requests(&writes);
}

#[tokio::test(start_paused = true)]
async fn silent_headset_does_not_delay_other_inventory() {
    let (mut backend, writes) = backend(Vec::new());
    backend.nodes.push(NodeInfo {
        id: NodeId::from("litra-test".to_owned()),
        product_id: 0xc900,
        usage_page: 0xff43,
        usage_id: 0x0202,
        name: "Litra Glow".into(),
        ..node()
    });
    let start = Instant::now();
    let devices = tokio::time::timeout(
        std::time::Duration::from_millis(600),
        crate::inventory::standalone::enumerate_standalone(&backend),
    )
    .await
    .expect("the inventory returns within the headset refresh budget")
    .unwrap();
    let commands: Vec<_> = writes
        .lock()
        .unwrap()
        .iter()
        .map(|report| report[4])
        .collect();
    assert_eq!(commands, [0x06, 0x0a, 0x08, 0x0e]);
    let requests = u32::try_from(commands.len()).unwrap();
    let max_round = OPEN_TIMEOUT + requests * (WRITE_TIMEOUT + REPLY_TIMEOUT);
    assert!(max_round <= REFRESH_BUDGET);
    assert_eq!(start.elapsed(), requests * REPLY_TIMEOUT);
    assert_eq!(devices.len(), 2);
    assert_eq!(devices[1].display_name, "Litra Glow");
    assert!(devices[1].online);
    assert!(devices[0].battery.is_none());
    assert!(devices[0].chat_mix.is_none());
    assert!(devices[0].headset_volume.is_none());
    assert_eq!(
        devices[0].headset_bluetooth,
        Some(HeadsetBluetooth::Unknown)
    );
}

#[tokio::test]
async fn write_failure_is_not_retried() {
    let (backend, writes) = backend(Vec::new());
    backend.channel.lock().unwrap().as_mut().unwrap().fail_write = true;
    assert!(matches!(
        query_battery(&backend, &node(), Instant::now() + REFRESH_BUDGET).await,
        Err(BackendError::Disconnected)
    ));
    assert_eq!(writes.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn wrong_collection_and_a50x_are_never_opened() {
    let (backend, writes) = backend(Vec::new());
    for field in 0..4 {
        let mut other = node();
        match field {
            0 => other.vendor_id ^= 1,
            1 => other.product_id ^= 1,
            2 => other.usage_page ^= 1,
            _ => other.usage_id ^= 1,
        }
        assert!(matches!(
            query_battery(&backend, &other, Instant::now() + REFRESH_BUDGET).await,
            Err(BackendError::Backend(_))
        ));
    }
    let mut other = node();
    other.product_id = 0x0b1a;
    assert!(matches!(
        query_battery(&backend, &other, Instant::now() + REFRESH_BUDGET).await,
        Err(BackendError::Backend(_))
    ));
    assert!(writes.lock().unwrap().is_empty());
    assert!(backend.channel.lock().unwrap().is_some());
}

#[tokio::test]
async fn indistinguishable_devices_are_rejected_before_querying() {
    let (mut backend, writes) = backend(Vec::new());
    let mut duplicate = node();
    duplicate.id = NodeId::from("other-node".to_owned());
    backend.nodes.push(duplicate);
    assert!(matches!(
        crate::inventory::standalone::enumerate_standalone(&backend).await,
        Err(crate::InventoryError::AmbiguousRawDevice)
    ));
    assert!(writes.lock().unwrap().is_empty());
}
