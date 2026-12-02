//! HID++ `0x2150 Thumbwheel` native reporting inversion reads and writes.

use std::sync::Arc;

use hidpp::{channel::HidppChannel, device::Device};
use tracing::debug;

use super::{HidppOperation, WriteError, classify_hidpp_error, with_route};
use crate::SharedChannel;
use crate::backend::HidBackend;
use crate::channel::route::DeviceRoute;
use crate::thumbwheel::{self, ReportingMode, Thumbwheel, ThumbwheelStatus, WheelDirection};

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

async fn set_thumbwheel_inversion_on_channel(
    channel: &Arc<HidppChannel>,
    index: u8,
    inverted: bool,
) -> Result<(), WriteError> {
    let device = Device::new(Arc::clone(channel), index)
        .await
        .map_err(|_| WriteError::DeviceUnreachable { index })?;
    let info = device
        .root()
        .get_feature(thumbwheel::FEATURE_ID)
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
    let current = tw.get_status().await.map_err(|error| {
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

    tw.set_reporting(desired.mode, desired.direction)
        .await
        .map_err(|error| {
            classify_hidpp_error(
                error,
                HidppOperation::WriteWheelMode,
                thumbwheel::FEATURE_ID,
            )
        })?;
    let read_back = tw.get_status().await.map_err(|error| {
        classify_hidpp_error(error, HidppOperation::ReadWheelMode, thumbwheel::FEATURE_ID)
    })?;
    validate_applied(read_back, desired)?;
    debug!(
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

    use super::*;
    use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};

    const THUMBWHEEL_INDEX: u8 = 0x06;

    fn stateful_thumbwheel(
        has_feature: bool,
        initial: [u8; 2],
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
                    if has_feature
                        && u16::from_be_bytes([request[4], request[5]]) == thumbwheel::FEATURE_ID
                    {
                        payload[0] = THUMBWHEEL_INDEX;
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
}
