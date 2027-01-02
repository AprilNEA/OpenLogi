use std::sync::{Arc, Mutex};
use std::time::Duration;

use openlogi_core::device::UnitId;
use openlogi_device::test_support::ScriptedRawHidHandle;
use openlogi_hid::{ChannelRegistry, DeviceRoute};

pub(crate) const UNIT: UnitId = UnitId::new([0x12, 0x34, 0x56, 0x78]);

/// Feature index for the optional `0x1300` in the scripted DPI mouse.
pub(crate) const DPI_MOUSE_LED_INDEX: u8 = 5;

/// Isolated handles for tests; struct updates retain each scenario's shared handles.
pub(crate) fn device_access() -> crate::hardware::DeviceAccess {
    crate::hardware::DeviceAccess {
        channel: Arc::default(),
        registry: ChannelRegistry::default(),
        receiver_access: crate::receiver_access::ReceiverAccess::default(),
        device_io: openlogi_hid::device_io_channel().1,
        transport_turns: crate::hardware::TransportTurns::default(),
        sensor_dpis: crate::hardware::SensorDpis::default(),
    }
}

/// Panics when `wait` stalls. The limit is longer than one HID++ request may
/// take, so a request the mouse never answers fails with its own error first.
pub(crate) async fn in_time<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), wait)
        .await
        .unwrap_or_else(|_| panic!("{what} did not finish in time"))
}

/// Answers `0x0003` at a feature index no scripted device here uses.
pub(crate) fn reporting_unit(
    unit: Arc<Mutex<UnitId>>,
    responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    const DEVICE_INFORMATION: u8 = 0x0e;
    move |request| {
        let call = (request.get(2).copied()?, request.get(3)? >> 4);
        if call == (0, 0) && request.get(4..6)? == [0x00, 0x03] {
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(&request[..4]);
            response[0] = 0x11;
            response[4] = DEVICE_INFORMATION;
            return Some(response);
        }
        if call == (DEVICE_INFORMATION, 0) {
            // `getDeviceInfo`: one entity, then the unit ID.
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(&request[..4]);
            response[0] = 0x11;
            response[4] = 1;
            response[5..9].copy_from_slice(unit.lock().unwrap().as_bytes());
            return Some(response);
        }
        responder(request)
    }
}

/// A test changes the returned [`UNIT`] cell to stand another device in on the
/// route.
pub(crate) async fn publish_dpi_mouse(
    registry: &ChannelRegistry,
    route: DeviceRoute,
    accept: impl Fn() -> bool + Send + Sync + 'static,
) -> Arc<Mutex<UnitId>> {
    publish_dpi_mouse_with_handle(registry, route, accept)
        .await
        .0
}

/// As [`publish_dpi_mouse`], also providing barriers for response timing tests.
pub(crate) async fn publish_dpi_mouse_with_handle(
    registry: &ChannelRegistry,
    route: DeviceRoute,
    accept: impl Fn() -> bool + Send + Sync + 'static,
) -> (Arc<Mutex<UnitId>>, ScriptedRawHidHandle) {
    publish_scripted_dpi_mouse(registry, route, dpi_mouse(accept)).await
}

/// A mouse that also has one software-controlled DPI LED.
pub(crate) async fn publish_dpi_mouse_with_led(
    registry: &ChannelRegistry,
    route: DeviceRoute,
) -> ScriptedRawHidHandle {
    publish_scripted_dpi_mouse(registry, route, with_dpi_led(dpi_mouse(|| true)))
        .await
        .1
}

async fn publish_scripted_dpi_mouse(
    registry: &ChannelRegistry,
    route: DeviceRoute,
    responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> (Arc<Mutex<UnitId>>, ScriptedRawHidHandle) {
    let unit = Arc::new(Mutex::new(UNIT));
    let (_, handle) = in_time(
        "publishing the mouse",
        openlogi_device::test_support::publish_scripted_channel(
            registry,
            "dpi-mouse",
            route,
            reporting_unit(Arc::clone(&unit), responder),
        ),
    )
    .await;
    (unit, handle)
}

/// Starts at 800 DPI and lists only 800 and 1600; `accept` says whether it takes
/// each DPI write.
pub(crate) fn dpi_mouse(
    accept: impl Fn() -> bool + Send + Sync + 'static,
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    const DPI: u8 = 4;
    const INVALID_ARGUMENT: u8 = 2;
    let current = Mutex::new(800u16);
    move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(request.get(..4)?);
        response[0] = 0x11;
        let mut current = current.lock().unwrap();
        match (request[2], request[3] >> 4) {
            (0, 1) => response[4] = 4,
            (0, 0) => {
                response[4] = if request[4..6] == [0x22, 0x01] {
                    DPI
                } else {
                    0
                }
            }
            (DPI, 0) => response[4] = 1,
            (DPI, 1) => response[5..9].copy_from_slice(&[0x03, 0x20, 0x06, 0x40]),
            (DPI, 2) => response[5..7].copy_from_slice(&current.to_be_bytes()),
            (DPI, 3) if accept() => {
                *current = u16::from_be_bytes([request[5], request[6]]);
            }
            (DPI, 3) => {
                response[2..6].copy_from_slice(&[0xff, DPI, request[3], INVALID_ARGUMENT]);
            }
            _ => return None,
        }
        Some(response)
    }
}

/// Answers `0x1300` with one LED, software control already enabled.
fn with_dpi_led(
    responder: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static,
) -> impl Fn(&[u8]) -> Option<Vec<u8>> + Send + Sync + 'static {
    move |request| {
        let mut response = vec![0; 20];
        response[..4].copy_from_slice(request.get(..4)?);
        response[0] = 0x11;
        match (request[2], request[3] >> 4) {
            (0, 0) if request.get(4..6)? == [0x13, 0x00] => response[4] = DPI_MOUSE_LED_INDEX,
            (DPI_MOUSE_LED_INDEX, 0 | 2) => response[4] = 1,
            (DPI_MOUSE_LED_INDEX, 1) => response[4..9].copy_from_slice(&[0, 2, 1, 0, 3]),
            (DPI_MOUSE_LED_INDEX, 5) => {}
            _ => return responder(request),
        }
        Some(response)
    }
}
