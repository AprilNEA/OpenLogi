use std::sync::{Arc, Mutex};
use std::time::Duration;

use openlogi_core::device::UnitId;
use openlogi_hid::{ChannelRegistry, DeviceRoute};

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

/// A Yeti X at `route` in `registry` that keeps the gain, mute, headphone
/// volume, polar pattern and blend last written. Returns the setter requests it
/// received, each as its feature ID and payload.
pub(crate) async fn publish_yeti_x(
    registry: &ChannelRegistry,
    route: DeviceRoute,
) -> Arc<Mutex<Vec<(u16, [u8; 3])>>> {
    const PATTERN: u8 = 5;
    const BLEND: u8 = 6;
    const HEADPHONES: u8 = 7;
    const SETTINGS: u8 = 8;
    let writes = Arc::new(Mutex::new(Vec::new()));
    let received = Arc::clone(&writes);
    let current = Mutex::new((3u8, 51u8, 94u8, [0u8, 62u8]));
    openlogi_device::test_support::publish_scripted_channel(
        registry,
        "yeti-x",
        route,
        move |request| {
            let mut response = vec![0; 20];
            response[..4].copy_from_slice(request.get(..4)?);
            response[0] = 0x11;
            let payload = [request[4], request[5], request[6]];
            let record = |feature| received.lock().unwrap().push((feature, payload));
            let mut current = current.lock().unwrap();
            let (pattern, blend, volume, settings) = &mut *current;
            match (request[2], request[3] >> 4) {
                (0, 1) => response[4] = 4,
                (0, 0) => {
                    response[4] = match [request[4], request[5]] {
                        [0x83, 0x30] => PATTERN,
                        [0x83, 0x50] => BLEND,
                        [0x83, 0x60] => HEADPHONES,
                        [0x83, 0x70] => SETTINGS,
                        _ => 0,
                    }
                }
                (PATTERN, 1) => response[4] = *pattern,
                (PATTERN, 2) => {
                    record(0x8330);
                    *pattern = payload[0];
                    response[4] = *pattern;
                }
                (BLEND, 2) if payload[0] == 0 => response[6] = *blend,
                (BLEND, 2) => {
                    record(0x8350);
                    *blend = payload[2];
                    response[4..8].copy_from_slice(&[1, 0, *blend, 1]);
                }
                (HEADPHONES, 2) => response[4..8].copy_from_slice(&[0, 0, 2, *volume]),
                (HEADPHONES, 3) => {
                    record(0x8360);
                    *volume = payload[2];
                    response[4..7].copy_from_slice(&payload);
                }
                (SETTINGS, 2) => {
                    let field = payload[1];
                    let value = *settings.get(usize::from(field))?;
                    response[4..8].copy_from_slice(&[0, field, field * 2, value]);
                }
                (SETTINGS, 3) => {
                    record(0x8370);
                    settings[usize::from(payload[1] / 2)] = payload[2];
                    response[4..7].copy_from_slice(&payload);
                }
                _ => return None,
            }
            Some(response)
        },
    )
    .await;
    writes
}
