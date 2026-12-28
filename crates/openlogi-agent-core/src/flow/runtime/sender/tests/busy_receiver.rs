//! A crossing while the agent still writes settings to a mouse.

use std::sync::RwLock;
use std::sync::atomic::AtomicBool;

use openlogi_core::hid::Dpi;
use openlogi_device::test_support::{ScriptedRawHidHandle, publish_scripted_channel};
use openlogi_hid::DeviceRoute;

use super::*;
use crate::flow::devices::OutgoingDevice;
use crate::flow::runtime::sender::FlowHardware;
use crate::hardware::{
    DeviceAccess, TransportTurns, VolatileMouseSettings, WriteOrder,
    reapply_mouse_volatile_in_background,
};

const MOVING: u8 = 1;
const STAYING: u8 = 2;
const CHANGE_HOST: u8 = 4;
const ADJUSTABLE_DPI: u8 = 5;
const DPI: u16 = 800;

/// Publish a mouse on `unit`'s receiver slot. While `silent` holds it answers
/// nothing, as on a link that has only just come up.
async fn publish_mouse(
    hardware: &FlowHardware,
    unit: u8,
    silent: Arc<AtomicBool>,
) -> (DeviceRoute, ScriptedRawHidHandle) {
    let route = record(MOUSE, DeviceKind::Mouse, unit, true).route.unwrap();
    let (_, wire) = publish_scripted_channel(
        &hardware.registry,
        &format!("mouse-{unit}"),
        route.clone(),
        move |request| {
            if silent.load(Ordering::SeqCst) {
                return None;
            }
            let mut response = vec![0; 20];
            response[0] = 0x11;
            response[1..4].copy_from_slice(&request[1..4]);
            match (request[2], request[3] >> 4) {
                (0, 1) => {
                    response[4] = 4; // HID++ protocol version
                    response[6] = request[6];
                }
                (0, 0) => {
                    response[4] = match u16::from_be_bytes([request[4], request[5]]) {
                        0x1814 => CHANGE_HOST,
                        0x2201 => ADJUSTABLE_DPI,
                        _ => 0,
                    };
                }
                (CHANGE_HOST, 0) => response[4..6].copy_from_slice(&[2, 0]),
                // The sensor's DPI list, with one entry.
                (ADJUSTABLE_DPI, 1) => response[5..7].copy_from_slice(&DPI.to_be_bytes()),
                (ADJUSTABLE_DPI, 3) => return Some(request.to_vec()),
                _ => {}
            }
            Some(response)
        },
    )
    .await;
    (route, wire)
}

async fn wait_for_report(wire: &ScriptedRawHidHandle, what: &str, is: impl Fn(&[u8]) -> bool) {
    tokio::time::timeout(WAIT, async {
        while !wire.written_reports().iter().any(|report| is(report)) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "the agent never wrote {what}: {:02x?}",
            wire.written_reports()
        )
    });
}

/// Start the reconnect replay on `route`, whose mouse is silent, and wait
/// until its first request is on the wire.
async fn start_unanswered_replay(
    hardware: &FlowHardware,
    route: &DeviceRoute,
    wire: &ScriptedRawHidHandle,
) {
    let access = DeviceAccess {
        channel: Arc::new(RwLock::new(None)),
        registry: hardware.registry.clone(),
        receiver_access: hardware.receiver_access.clone(),
        device_io: hardware.device_io.clone(),
        transport_turns: TransportTurns::default(),
    };
    reapply_mouse_volatile_in_background(
        &access.op(route),
        VolatileMouseSettings {
            dpi: Some(Dpi::new(DPI)),
            ..VolatileMouseSettings::default()
        },
        &WriteOrder::default(),
        &watch::channel(Arc::default()).1,
    );
    wait_for_report(wire, "the replay's first request", |_| true).await;
}

fn moving_mouse() -> Vec<OutgoingDevice> {
    let config = config(vec![configured(MOUSE, Some(1))]);
    LocalDevices::join(&config, &[record(MOUSE, DeviceKind::Mouse, MOVING, true)]).outgoing(&peer())
}

/// The replay's first request got lost while the link came up. The crossing
/// does not wait for its answer, and a mouse that stays after all still gets
/// its settings.
#[tokio::test]
async fn a_replay_stands_aside_for_a_crossing_and_finishes_after_it() {
    let (_signal, hardware) = no_hardware();
    let silent = Arc::new(AtomicBool::new(true));
    let (route, wire) = publish_mouse(&hardware, MOVING, Arc::clone(&silent)).await;
    start_unanswered_replay(&hardware, &route, &wire).await;
    silent.store(false, Ordering::SeqCst);

    let (lease, switches) = acquire_and_prepare(&hardware, &moving_mouse())
        .await
        .expect("the crossing does not wait for the lost answer");
    assert_eq!(switches.len(), 1);
    let sets_dpi = |report: &[u8]| {
        report[2] == ADJUSTABLE_DPI && report[3] >> 4 == 3 && report[5..7] == u16::to_be_bytes(DPI)
    };
    assert!(
        !wire.written_reports().iter().any(|report| sets_dpi(report)),
        "the crossing has the mouse to itself"
    );

    // The peer refuses, so the mouse stays.
    drop((lease, switches));
    wait_for_report(&wire, "the DPI after the crossing", sets_dpi).await;
}

#[tokio::test]
async fn a_write_to_a_mouse_that_stays_does_not_delay_a_crossing() {
    let (_signal, hardware) = no_hardware();
    let (staying, wire) = publish_mouse(&hardware, STAYING, Arc::new(AtomicBool::new(true))).await;
    publish_mouse(&hardware, MOVING, Arc::default()).await;
    start_unanswered_replay(&hardware, &staying, &wire).await;

    let (_lease, switches) = acquire_and_prepare(&hardware, &moving_mouse())
        .await
        .expect("the other mouse has a lease of its own");
    assert_eq!(switches.len(), 1);
}
