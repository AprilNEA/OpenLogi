use openlogi_core::config::LightSettings;
use openlogi_core::device::LightCapabilities;
use openlogi_hid::{
    DeviceRoute, HidppOperation, LightCommand, WriteError, commands_for_light_settings,
    litra_model_for_route,
};
use tracing::{debug, info, warn};

use super::HardwareContext;

/// Failures are logged because this path is best-effort; an explicit IPC
/// command returns the typed error to the caller instead.
pub(super) fn set_light_in_background(
    hardware: &HardwareContext,
    target: Option<DeviceRoute>,
    light: &LightSettings,
    capabilities: LightCapabilities,
) {
    let Some(target) = target else {
        debug!("no target device — light write skipped");
        return;
    };
    let ticket = hardware.light_order.request(&target);
    let hardware = hardware.clone();
    let light = *light;
    let _ = super::submit_background_write("light reapply", move || {
        tokio::task::spawn_local(async move {
            let result: Result<bool, WriteError> = ticket
                .clone()
                .in_order(|| async {
                    ticket
                        .write_or(
                            std::future::ready(()),
                            || async {
                                for command in commands_for_light_settings(light, capabilities) {
                                    if !hardware.device_io().allows_io() {
                                        return Ok(false);
                                    }
                                    apply_light_unlocked(&hardware, &target, command).await?;
                                }
                                Ok(true)
                            },
                            || async { Ok(false) },
                        )
                        .await
                })
                .await;
            match result {
                Ok(true) => info!(route = %target, "light re-apply completed"),
                Ok(false) => debug!(route = %target, "skipping canceled light re-apply"),
                Err(error) => warn!(route = %target, ?error, "light settings re-apply failed"),
            }
        });
    });
}

pub(super) async fn apply_light(
    hardware: &HardwareContext,
    route: &DeviceRoute,
    command: LightCommand,
) -> Result<(), WriteError> {
    if !hardware.device_io().allows_io() {
        return Err(WriteError::DeviceNotFound);
    }
    hardware
        .light_order
        .request(route)
        .in_order(|| async {
            if !hardware.device_io().allows_io() {
                return Err(WriteError::DeviceNotFound);
            }
            apply_light_unlocked(hardware, route, command).await
        })
        .await
}

async fn apply_light_unlocked(
    hardware: &HardwareContext,
    route: &DeviceRoute,
    command: LightCommand,
) -> Result<(), WriteError> {
    let Some(model) = litra_model_for_route(route) else {
        return Err(WriteError::LightUnsupported {
            control: "raw_hid_route".into(),
        });
    };
    super::timed(
        HidppOperation::Light,
        hardware.apply_litra(route, model, command),
    )
    .await
    .map(drop)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use openlogi_hid::replay::{
        ChannelConnection, NodePresence, OpenOutcome, RawWriterAvailability, ReplayBackend,
        ReplayNode, ReplayTopology,
    };
    use openlogi_hid::{NodeId, NodeInfo, device_io_channel};

    const PRODUCT_ID: u16 = 0xc900;
    const USAGE_PAGE: u16 = 0xff43;
    const USAGE_ID: u16 = 0x0202;

    #[tokio::test]
    async fn an_explicit_command_supersedes_a_queued_light_reapply() {
        let node_id = NodeId::from("agent-litra-order".to_string());
        let route = DeviceRoute::RawHid {
            vendor_id: 0x046d,
            product_id: PRODUCT_ID,
            usage_page: USAGE_PAGE,
            usage_id: USAGE_ID,
            identity: "serial:agent-litra".to_string(),
        };
        let backend =
            Arc::new(ReplayBackend::new(litra_topology(node_id.clone()), Vec::new()).unwrap());
        let writer = backend.raw_writer_handle(&node_id).unwrap();
        let (_signal, gate) = device_io_channel();
        let hardware = HardwareContext::injected(backend, gate);
        let blocker = hardware.light_order.reserve(&route);
        hardware.set_light_in_background(
            Some(route.clone()),
            &LightSettings {
                enabled: true,
                ..LightSettings::default()
            },
            LightCapabilities {
                power: true,
                ..LightCapabilities::default()
            },
        );
        let mut explicit = std::pin::pin!(hardware.apply_light(&route, LightCommand::Power(false)));
        assert!(
            futures_lite::future::poll_once(&mut explicit)
                .await
                .is_none()
        );
        assert!(writer.written_reports().is_empty());
        drop(blocker);
        explicit.await.unwrap();
        let reports = writer.written_reports();
        assert_eq!(reports.len(), 1, "the superseded reapply sends no command");
        assert_eq!(&reports[0][..5], &[0x11, 0xff, 0x04, 0x1c, 0]);
    }

    #[tokio::test]
    async fn injected_light_falls_back_to_the_raw_writer_and_remembers_it() {
        let node_id = NodeId::from("agent-litra-node".to_string());
        let route = DeviceRoute::RawHid {
            vendor_id: 0x046d,
            product_id: PRODUCT_ID,
            usage_page: USAGE_PAGE,
            usage_id: USAGE_ID,
            identity: "serial:agent-litra".to_string(),
        };
        let backend = Arc::new(
            ReplayBackend::new(litra_topology(node_id.clone()), Vec::new())
                .expect("valid raw-light replay topology"),
        );
        let writer = backend
            .raw_writer_handle(&node_id)
            .expect("known raw-light node");
        let (device_io_signal, device_io) = device_io_channel();
        let hardware = HardwareContext::injected(backend.clone(), device_io);

        hardware
            .apply_light(&route, LightCommand::TemperatureKelvin(4600))
            .await
            .expect("semantic light command succeeds through replay raw writer");
        let mut expected = vec![0; 20];
        expected[..6].copy_from_slice(&[0x11, 0xff, 0x04, 0x9c, 0x11, 0xf8]);
        assert_eq!(writer.written_reports(), vec![expected]);
        assert_eq!(
            backend.open_count(&node_id).expect("known raw-light node"),
            1,
            "the first command asks the light for HID++ 0x1990 once"
        );

        writer.set_connection(ChannelConnection::Disconnected);
        let disconnected = hardware
            .apply_light(&route, LightCommand::Power(false))
            .await
            .expect_err("a disconnected raw writer must fail");
        assert!(matches!(
            disconnected,
            WriteError::Hid(message) if message.contains("not connected")
        ));
        assert_eq!(writer.written_reports().len(), 1);

        writer.set_connection(ChannelConnection::Connected);
        assert!(device_io_signal.suspend());
        let suspended = hardware
            .apply_light(&route, LightCommand::Power(false))
            .await
            .expect_err("the context gate must stop raw-light I/O");
        assert!(matches!(suspended, WriteError::DeviceNotFound));
        assert_eq!(writer.written_reports().len(), 1);
        assert_eq!(
            backend.open_count(&node_id).expect("known raw-light node"),
            1,
            "a light that is not HID++ is not asked again"
        );
        backend
            .require_complete()
            .expect("raw-light replay has no HID++ cassette traffic");
    }

    fn litra_topology(node_id: NodeId) -> ReplayTopology {
        ReplayTopology {
            nodes: vec![ReplayNode {
                info: NodeInfo {
                    id: node_id,
                    vendor_id: 0x046d,
                    product_id: PRODUCT_ID,
                    usage_page: USAGE_PAGE,
                    usage_id: USAGE_ID,
                    name: "Agent Replay Litra Glow".to_string(),
                    manufacturer: Some("Logitech".to_string()),
                    serial_number: Some("AGENT-LITRA".to_string()),
                },
                presence: NodePresence::Present,
                open_outcome: OpenOutcome::NotHidpp,
                channel: None,
                raw_writer: RawWriterAvailability::Capture,
                receiver_slots: Vec::new(),
            }],
            channels: Vec::new(),
        }
    }
}
