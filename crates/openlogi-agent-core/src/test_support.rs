use std::sync::{Arc, Mutex};
use std::time::Duration;

use openlogi_core::device::UnitId;
use openlogi_hid::{ChannelRegistry, DeviceRoute};

/// `future`, or a failure that names the step that never finished.
pub(crate) async fn bounded<T>(step: &str, future: impl Future<Output = T>) -> T {
    tokio::time::timeout(std::time::Duration::from_secs(10), future)
        .await
        .unwrap_or_else(|_| panic!("timed out: {step}"))
}

pub(crate) const UNIT: UnitId = UnitId::new([0x12, 0x34, 0x56, 0x78]);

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

/// An `0x8071` keyboard at `route` in `registry` with one cluster that offers
/// Static. Every claim, paint and release it is sent is noted in order.
/// `before_paint` runs on each paint before it answers.
pub(crate) async fn publish_rgb_keyboard(
    registry: &ChannelRegistry,
    route: DeviceRoute,
    before_paint: impl Fn() + Send + Sync + 'static,
) -> Arc<Mutex<Vec<RgbWrite>>> {
    const RGB: u8 = 8;
    let writes = Arc::new(Mutex::new(Vec::new()));
    let sent = Arc::clone(&writes);
    openlogi_device::test_support::publish_scripted_channel(
        registry,
        "rgb-keyboard",
        route,
        reporting_unit(Arc::new(Mutex::new(UNIT)), move |request| {
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(request.get(..4)?);
            response[0] = 0x11;
            match (request[2], request[3] >> 4) {
                (0, 1) => response[4] = 4,
                (0, 0) => {
                    response[4] = if request[4..6] == [0x80, 0x71] {
                        RGB
                    } else {
                        0
                    }
                }
                // Device info, then cluster 0's, then its only effect: Static.
                (RGB, 0) => {
                    response[4..7].copy_from_slice(&request[4..7]);
                    match (request[4], request[5]) {
                        (0xff, 0xff) => response[6] = 1,
                        (0, 0xff) => response[8] = 1,
                        _ => response[7] = 1,
                    }
                }
                (RGB, 1) => {
                    before_paint();
                    let color = [request[6], request[7], request[8]];
                    sent.lock().unwrap().push(RgbWrite::Paint(color));
                }
                (RGB, 5) if request[4] == 0 => response[4..7].copy_from_slice(&[0, 0, 0]),
                (RGB, 5) => {
                    response[4..7].copy_from_slice(&request[4..7]);
                    sent.lock().unwrap().push(if request[5] & 1 == 1 {
                        RgbWrite::Claim
                    } else {
                        RgbWrite::Release
                    });
                }
                _ => return None,
            }
            Some(response)
        }),
    )
    .await;
    writes
}

/// One write [`publish_rgb_keyboard`] was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RgbWrite {
    /// Software took the clusters.
    Claim,
    /// A cluster was painted.
    Paint([u8; 3]),
    /// The clusters went back to the firmware.
    Release,
}

/// A test changes the returned [`UNIT`] cell to stand another device in on the
/// route.
pub(crate) async fn publish_dpi_mouse(
    registry: &ChannelRegistry,
    route: DeviceRoute,
    accept: impl Fn() -> bool + Send + Sync + 'static,
) -> Arc<Mutex<UnitId>> {
    let unit = Arc::new(Mutex::new(UNIT));
    in_time(
        "publishing the mouse",
        openlogi_device::test_support::publish_scripted_channel(
            registry,
            "dpi-mouse",
            route,
            reporting_unit(Arc::clone(&unit), dpi_mouse(accept)),
        ),
    )
    .await;
    unit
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
