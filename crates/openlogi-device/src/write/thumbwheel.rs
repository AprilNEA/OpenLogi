//! HID++ `0x2150 Thumbwheel` native reporting inversion reads and writes.

use std::sync::Arc;
use std::time::Duration;

use hidpp::channel::{ChannelError, HidppChannel, SEND_RESPONSE_TIMEOUT};
use hidpp::device::{Device, DeviceError};
use tracing::{debug, info};

use super::unit_id::unit_id_write_through_within;
use super::{HidppOperation, WriteError, classify_hidpp_error, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;
use crate::thumbwheel::{self, ReportingMode, Thumbwheel, ThumbwheelStatus, WheelDirection};

/// Maximum sequential HID++ steps executed by
/// [`set_thumbwheel_inversion_write_through_on`]:
/// 1 ping + 2 steps for `0x0003` unit ID verification (`getFeature` +
/// `getDeviceInfo`) + 1 `0x2150` feature resolve + 1 `getThumbwheelStatus` +
/// 1 `setThumbwheelReporting` + 1 read-back `getThumbwheelStatus`.
pub const THUMBWHEEL_WRITE_MAX_STEPS: u32 = 7;

/// Write the device's native `0x2150` thumb-wheel inversion flag.
///
/// Enabling inversion selects native HID reporting; disabling it preserves
/// the current reporting mode so an unrelated host-side consumer does not lose
/// diverted wheel events.
///
/// Returns [`WriteError::FeatureUnsupported`] when the device lacks `0x2150`.
pub async fn set_thumbwheel_inversion(
    backend: &dyn HidBackend,
    route: &DeviceRoute,
    inverted: bool,
) -> Result<(), WriteError> {
    let index = route.device_index();
    with_route(backend, route, move |channel| async move {
        set_thumbwheel_inversion_on_channel(&channel, index, inverted).await
    })
    .await
}

/// Write thumb-wheel inversion on an already-open [`SharedChannel`], with the
/// same reporting-mode behavior as [`set_thumbwheel_inversion`].
pub async fn set_thumbwheel_inversion_on(
    shared: &SharedChannel,
    inverted: bool,
) -> Result<(), WriteError> {
    set_thumbwheel_inversion_on_channel(shared.channel(), shared.device_index(), inverted).await
}

/// Write thumb-wheel inversion on `shared` inside an owned write-through
/// transaction whose checkpoints run before every HID++ step and each HID++ step
/// uses at most `step_timeout`.
///
/// When `expected_unit` is `Some(unit)`, reads `0x0003` `DeviceInformation` on
/// the same channel before writing `0x2150` and refuses a mismatched device with
/// [`WriteError::DeviceNotFound`]. Once `setThumbwheelReporting` starts, the
/// native write drains to completion even if `check` would stop new work.
pub async fn set_thumbwheel_inversion_write_through_on(
    shared: &SharedChannel,
    inverted: bool,
    expected_unit: Option<[u8; 4]>,
    step_timeout: Duration,
    check: impl Fn() -> Result<(), WriteError>,
) -> Result<(), WriteError> {
    set_thumbwheel_inversion_with(
        shared.channel(),
        shared.device_index(),
        inverted,
        expected_unit,
        step_timeout,
        check,
    )
    .await
}

async fn set_thumbwheel_inversion_on_channel(
    channel: &Arc<HidppChannel>,
    index: u8,
    inverted: bool,
) -> Result<(), WriteError> {
    set_thumbwheel_inversion_with(
        channel,
        index,
        inverted,
        None,
        SEND_RESPONSE_TIMEOUT,
        || Ok(()),
    )
    .await
}

async fn set_thumbwheel_inversion_with(
    channel: &Arc<HidppChannel>,
    index: u8,
    inverted: bool,
    expected_unit: Option<[u8; 4]>,
    step_timeout: Duration,
    check: impl Fn() -> Result<(), WriteError>,
) -> Result<(), WriteError> {
    check()?;
    let mut device =
        Device::new_write_through_with_timeout(Arc::clone(channel), index, step_timeout)
            .await
            .map_err(|error| match error {
                DeviceError::Channel(ChannelError::Timeout) => WriteError::RequestTimedOut {
                    operation: HidppOperation::WriteWheelMode,
                },
                _ => WriteError::DeviceUnreachable { index },
            })?;
    if let Some(expected) = expected_unit {
        check()?;
        let found =
            unit_id_write_through_within(&mut device, HidppOperation::WriteWheelMode, step_timeout)
                .await?;
        if found != Some(expected) {
            debug!(
                index,
                ?expected,
                ?found,
                "another device answers on route; refusing thumbwheel write"
            );
            return Err(WriteError::DeviceNotFound);
        }
    }
    check()?;
    let info = device
        .root()
        .get_feature_write_through_with_timeout(thumbwheel::FEATURE_ID, step_timeout)
        .await
        .map_err(|error| {
            classify_hidpp_error(
                error,
                HidppOperation::ResolveFeature,
                thumbwheel::FEATURE_ID,
            )
        })?
        .ok_or(WriteError::FeatureUnsupported {
            feature_hex: thumbwheel::FEATURE_ID,
        })?;
    let tw = Thumbwheel::new(Arc::clone(channel), index, info.index);
    check()?;
    let current = tw.get_status_within(step_timeout).await.map_err(|error| {
        classify_hidpp_error(error, HidppOperation::ReadWheelMode, thumbwheel::FEATURE_ID)
    })?;
    let desired = desired_status(current, inverted);
    if current == desired {
        debug!(
            index,
            ?desired,
            "thumbwheel reporting already set; skipping"
        );
        return Ok(());
    }

    check()?;
    tw.set_reporting_within(desired.mode, desired.direction, step_timeout)
        .await
        .map_err(|error| {
            classify_hidpp_error(
                error,
                HidppOperation::WriteWheelMode,
                thumbwheel::FEATURE_ID,
            )
        })?;
    let read_back = tw.get_status_within(step_timeout).await.map_err(|error| {
        classify_hidpp_error(error, HidppOperation::ReadWheelMode, thumbwheel::FEATURE_ID)
    })?;
    validate_applied(read_back, desired)?;
    info!(
        index,
        ?read_back,
        "thumbwheel inversion written and verified"
    );
    Ok(())
}

fn desired_status(current: ThumbwheelStatus, inverted: bool) -> ThumbwheelStatus {
    ThumbwheelStatus {
        mode: if inverted {
            ReportingMode::Native
        } else {
            current.mode
        },
        direction: WheelDirection::from_inverted(inverted),
    }
}

fn validate_applied(actual: ThumbwheelStatus, desired: ThumbwheelStatus) -> Result<(), WriteError> {
    if actual == desired {
        Ok(())
    } else {
        Err(WriteError::UnsupportedResponse {
            operation: HidppOperation::WriteWheelMode,
            feature_hex: thumbwheel::FEATURE_ID,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use hidpp::feature::{CreatableFeature as _, device_information::DeviceInformationFeature};
    use tracing::{Level, Subscriber};

    use super::*;
    use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

    const THUMBWHEEL_INDEX: u8 = 0x06;
    const DEVICE_INFO_INDEX: u8 = 0x05;
    static THUMBWHEEL_LOG_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    struct LogLevelCapture(Arc<Mutex<Vec<Level>>>);

    impl Subscriber for LogLevelCapture {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            metadata
                .target()
                .starts_with("openlogi_device::write::thumbwheel")
                && metadata.level() <= &Level::DEBUG
        }

        fn event(&self, event: &tracing::Event<'_>) {
            if event
                .metadata()
                .target()
                .starts_with("openlogi_device::write::thumbwheel")
            {
                self.0
                    .lock()
                    .expect("log capture")
                    .push(*event.metadata().level());
            }
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    fn stateful_thumbwheel_with_unit(
        has_feature: bool,
        initial: [u8; 2],
        unit_id: Option<[u8; 4]>,
    ) -> (ScriptedRawHidChannel, crate::replay::ReplayChannelHandle) {
        let state = Mutex::new(initial);
        ScriptedRawHidChannel::with_dynamic_responder(move |request| {
            if request.len() < 7 || !matches!(request[0], 0x10 | 0x11) {
                return None;
            }
            let mut payload = [0u8; 16];
            match (request[2], request[3] >> 4) {
                (0x00, 0x01) => payload[0] = 4,
                (0x00, 0x00) => {
                    let feature_id = u16::from_be_bytes([request[4], request[5]]);
                    if has_feature && feature_id == thumbwheel::FEATURE_ID {
                        payload[0] = THUMBWHEEL_INDEX;
                    } else if unit_id.is_some() && feature_id == DeviceInformationFeature::ID {
                        payload[0] = DEVICE_INFO_INDEX;
                    }
                }
                (DEVICE_INFO_INDEX, 0x00) => {
                    if let Some(unit) = unit_id {
                        payload[1..5].copy_from_slice(&unit);
                    }
                }
                (THUMBWHEEL_INDEX, 0x01) => {
                    let current = state.lock().expect("thumbwheel state");
                    payload[0] = current[0];
                    payload[1] = current[1];
                }
                (THUMBWHEEL_INDEX, 0x02) => {
                    let mut current = state.lock().expect("thumbwheel state");
                    current.copy_from_slice(&request[4..6]);
                    payload[0] = current[0];
                    payload[1] = current[1];
                }
                _ => return None,
            }
            let mut response = Vec::with_capacity(20);
            response.push(0x11);
            response.extend_from_slice(&request[1..4]);
            response.extend_from_slice(&payload);
            Some(response)
        })
    }

    fn stateful_thumbwheel(
        has_feature: bool,
        initial: [u8; 2],
    ) -> (ScriptedRawHidChannel, crate::replay::ReplayChannelHandle) {
        stateful_thumbwheel_with_unit(has_feature, initial, None)
    }

    fn status_writes(handle: &crate::replay::ReplayChannelHandle) -> Vec<[u8; 2]> {
        handle
            .written_reports()
            .into_iter()
            .filter(|report| {
                report.len() >= 7 && report[2] == THUMBWHEEL_INDEX && report[3] >> 4 == 0x02
            })
            .map(|report| [report[4], report[5]])
            .collect()
    }

    #[tokio::test]
    async fn enabling_inversion_writes_native_inverted_and_verifies_readback()
    -> Result<(), WriteError> {
        let _lock = THUMBWHEEL_LOG_LOCK.lock().await;
        let (raw, handle) = stateful_thumbwheel(true, [0x00, 0x00]);
        let shared = SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb034,
            },
        );

        set_thumbwheel_inversion_on(&shared, true).await?;

        assert_eq!(status_writes(&handle), vec![[0x00, 0x01]]);
        Ok(())
    }

    #[tokio::test]
    async fn disabling_inversion_clears_sign_and_preserves_diverted_mode() -> Result<(), WriteError>
    {
        let _lock = THUMBWHEEL_LOG_LOCK.lock().await;
        let (raw, handle) = stateful_thumbwheel(true, [0x01, 0x01]);
        let shared = SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb034,
            },
        );

        set_thumbwheel_inversion_on(&shared, false).await?;

        assert_eq!(status_writes(&handle), vec![[0x01, 0x00]]);
        Ok(())
    }

    #[tokio::test]
    async fn unchanged_status_skips_write() -> Result<(), WriteError> {
        let _lock = THUMBWHEEL_LOG_LOCK.lock().await;
        let (raw, handle) = stateful_thumbwheel(true, [0x00, 0x01]);
        let shared = SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb034,
            },
        );

        set_thumbwheel_inversion_on(&shared, true).await?;

        assert!(status_writes(&handle).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn missing_feature_returns_unsupported() {
        let _lock = THUMBWHEEL_LOG_LOCK.lock().await;
        let (raw, _handle) = stateful_thumbwheel(false, [0x00, 0x00]);
        let shared = SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb034,
            },
        );

        let result = set_thumbwheel_inversion_on(&shared, true).await;
        assert!(matches!(
            result,
            Err(WriteError::FeatureUnsupported {
                feature_hex: 0x2150
            })
        ));
    }

    #[tokio::test]
    async fn thumbwheel_applied_change_log_level() -> Result<(), WriteError> {
        let _lock = THUMBWHEEL_LOG_LOCK.lock().await;
        let (raw, _handle) = stateful_thumbwheel(true, [0x00, 0x00]);
        let shared = SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Direct {
                vendor_id: 0x046d,
                product_id: 0xb034,
            },
        );
        let levels = Arc::new(Mutex::new(Vec::new()));
        let dispatch = tracing::Dispatch::new(LogLevelCapture(Arc::clone(&levels)));
        let _guard = tracing::dispatcher::set_default(&dispatch);
        tracing::callsite::rebuild_interest_cache();

        set_thumbwheel_inversion_on(&shared, true).await?;
        let after_write = std::mem::take(&mut *levels.lock().expect("log capture"));
        assert!(
            after_write.contains(&Level::INFO),
            "confirmed change must log at info, got {after_write:?}"
        );

        set_thumbwheel_inversion_on(&shared, true).await?;
        let after_noop = std::mem::take(&mut *levels.lock().expect("log capture"));
        assert_eq!(after_noop, vec![Level::DEBUG]);
        Ok(())
    }

    #[tokio::test]
    async fn thumbwheel_unit_id_mismatch_refuses_before_writing() {
        let _lock = THUMBWHEEL_LOG_LOCK.lock().await;
        let (raw, handle) = stateful_thumbwheel_with_unit(true, [0x00, 0x00], Some([9, 9, 9, 9]));
        let shared = SharedChannel::new(
            scripted_channel(raw).await,
            DeviceRoute::Bolt {
                receiver_uid: "rx".into(),
                slot: 1,
            },
        );

        let result = set_thumbwheel_inversion_write_through_on(
            &shared,
            true,
            Some([1, 2, 3, 4]),
            SEND_RESPONSE_TIMEOUT,
            || Ok(()),
        )
        .await;

        assert!(matches!(result, Err(WriteError::DeviceNotFound)));
        assert!(status_writes(&handle).is_empty());
    }
}
