//! Centurion headset writes are numbered per route, so the newest request is
//! the one that lands. EQ is exercised here; sidetone and inactive time take
//! the same `WriteOrder::write_or` path with a read as their superseded arm. The driver's route lock only takes them one at a time,
//! in whatever order their tasks reach it; without the order ticket an older
//! EQ curve or sidetone level could be written after a newer one.
//!
//! Centurion's raw-IO protocol has no replay support, so the backend double
//! here counts and gates `open_raw_io` instead of answering frames: a write
//! that reaches the device opens it, and a superseded one never does.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use hidpp::async_trait;
use hidpp::channel::HidppChannel;
use openlogi_core::device::RawDeviceAddress;
use openlogi_core::hid::{EqBands, EqGainSteps, WriteError};
use openlogi_hid::backend::{BackendError, HidBackend, HotplugStream, NodeId, NodeInfo, RawIo};
use openlogi_hid::device_io_channel;
use tokio::sync::Notify;

use super::*;
use crate::hardware::HardwareContext;
use crate::orchestrator::SharedHandles;

/// Enumerates one PRO X3 dongle. Its first raw-IO open waits until the test
/// releases it; every open then fails, so a write that reached the device
/// answers with the backend error.
struct GatedBackend {
    node: NodeInfo,
    opens: AtomicUsize,
    release: Notify,
}

#[async_trait]
impl HidBackend for GatedBackend {
    async fn enumerate(&self) -> Result<Vec<NodeInfo>, BackendError> {
        Ok(vec![self.node.clone()])
    }

    async fn enumerate_hidpp(&self) -> Result<Vec<NodeInfo>, BackendError> {
        unimplemented!("a Centurion write never resolves a HID++ channel")
    }

    async fn open_hidpp(
        &self,
        _node: &NodeInfo,
    ) -> Result<Option<Arc<HidppChannel>>, BackendError> {
        unimplemented!("a Centurion write never resolves a HID++ channel")
    }

    async fn open_raw_writer(
        &self,
        _node: &NodeInfo,
    ) -> Result<Box<dyn openlogi_hid::backend::RawWriter>, BackendError> {
        unimplemented!("a Centurion write only opens bidirectional raw IO")
    }

    async fn open_raw_io(&self, _node: &NodeInfo) -> Result<Box<dyn RawIo>, BackendError> {
        if self.opens.fetch_add(1, Ordering::AcqRel) == 0 {
            self.release.notified().await;
        }
        Err(BackendError::Backend("reached the device".to_string()))
    }

    fn watch(&self) -> Result<HotplugStream, BackendError> {
        unimplemented!("a Centurion write does not subscribe to hotplug")
    }
}

fn gated_headset(tag: &str) -> (Arc<GatedBackend>, SharedHandles, DeviceRoute) {
    let node = NodeInfo {
        id: NodeId::from(format!("centurion-order-{tag}")),
        vendor_id: 0x046d,
        product_id: 0x0b45,
        usage_page: 0xffa0,
        usage_id: 0x0001,
        name: "Test G PRO X3 LIGHTSPEED".into(),
        manufacturer: Some("Logitech".into()),
        serial_number: Some(format!("centurion-order-{tag}")),
    };
    let route = DeviceRoute::from(&RawDeviceAddress {
        vendor_id: node.vendor_id,
        product_id: node.product_id,
        usage_page: node.usage_page,
        usage_id: node.usage_id,
        identity: node.identity(),
    });
    let backend = Arc::new(GatedBackend {
        node,
        opens: AtomicUsize::new(0),
        release: Notify::new(),
    });
    let (_, device_io) = device_io_channel();
    let hardware = HardwareContext::injected(backend.clone(), device_io);
    let observable = Arc::new(ObservableState::new("test".to_string()));
    let orchestrator = Orchestrator::with_hardware(Config::default(), observable, hardware);
    (backend, orchestrator.shared(), route)
}

/// Let every spawned task run until it waits on something.
async fn settle() {
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
}

/// The result of the push `task`, failing the test instead of hanging it
/// when a queue regression leaves the push waiting forever.
async fn joined(
    task: tokio::task::JoinHandle<Result<(), WriteError>>,
    push: &str,
) -> Result<(), WriteError> {
    tokio::time::timeout(std::time::Duration::from_secs(5), task)
        .await
        .unwrap_or_else(|_elapsed| panic!("the {push} did not finish within 5 s"))
        .unwrap_or_else(|error| panic!("the {push} task failed: {error}"))
}

fn reached_the_device(result: &Result<(), WriteError>) -> bool {
    matches!(result, Err(WriteError::Hid(message)) if message.contains("reached the device"))
}

#[tokio::test]
async fn a_superseded_eq_push_skips_the_device_and_the_newest_lands() {
    let (backend, shared, route) = gated_headset("eq");
    let curve = |band| EqBands::default().with_band(band, EqGainSteps::MAX);

    let first = tokio::spawn({
        let (shared, route) = (shared.clone(), route.clone());
        async move { shared.write_eq(&route, &curve(0)).await }
    });
    settle().await;
    assert_eq!(
        backend.opens.load(Ordering::Acquire),
        1,
        "the first push is writing"
    );

    let middle = tokio::spawn({
        let (shared, route) = (shared.clone(), route.clone());
        async move { shared.write_eq(&route, &curve(1)).await }
    });
    settle().await;
    let newest = tokio::spawn({
        let (shared, route) = (shared.clone(), route.clone());
        async move { shared.write_eq(&route, &curve(2)).await }
    });
    settle().await;

    backend.release.notify_one();
    let first = joined(first, "first push").await;
    let middle = joined(middle, "middle push").await;
    let newest = joined(newest, "newest push").await;

    assert!(reached_the_device(&first), "{first:?}");
    assert_eq!(middle, Ok(()), "a superseded curve is never written");
    assert!(reached_the_device(&newest), "{newest:?}");
    assert_eq!(backend.opens.load(Ordering::Acquire), 2);
}
