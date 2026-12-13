//! A permanent lighting refusal ends only this setting's confirmation run.
//! Other volatile writes and transient failures still need the inventory ladder.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use openlogi_core::config::Lighting;
use openlogi_core::hid::HidppFeatureErrorKind;
use openlogi_hid::{DeviceRoute, WeakSharedChannel, WriteError};

#[derive(Default)]
pub(crate) struct Attempts(Mutex<HashMap<DeviceRoute, Arc<Attempt>>>);

pub(super) struct Attempt {
    binding: WeakSharedChannel,
    pub(super) settings: Lighting,
    refusal: OnceLock<WriteError>,
}

impl Attempts {
    /// Share the outcome between IPC and background writes. Replacing the
    /// entry detaches old workers: a late refusal can only mark their own
    /// attempt, even if the settings later change back.
    pub(super) fn begin(
        &self,
        route: &DeviceRoute,
        binding: WeakSharedChannel,
        settings: &Lighting,
    ) -> Result<Arc<Attempt>, WriteError> {
        let mut routes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(attempt) = routes.get(route)
            && attempt.binding == binding
            && attempt.settings == *settings
        {
            if let Some(error) = attempt.refusal.get() {
                return Err(error.clone());
            }
            return Ok(Arc::clone(attempt));
        }
        let attempt = Arc::new(Attempt {
            binding,
            settings: settings.clone(),
            refusal: OnceLock::new(),
        });
        routes.insert(route.clone(), Arc::clone(&attempt));
        Ok(attempt)
    }

    /// The IPC write may have already tried the newly saved settings.
    /// Keep its result, but retire a policy removed or replaced on disk.
    pub(crate) fn settings_changed(&self, route: &DeviceRoute, current: Option<&Lighting>) {
        let mut routes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if routes
            .get(route)
            .is_some_and(|attempt| Some(&attempt.settings) != current)
        {
            routes.remove(route);
        }
    }

    /// A scan from a retired publication cannot rearm its replacement.
    pub(super) fn after_scan(&self, route: &DeviceRoute, binding: &WeakSharedChannel) {
        let mut routes = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if routes
            .get(route)
            .is_some_and(|attempt| attempt.binding == *binding)
        {
            routes.remove(route);
        }
    }

    pub(crate) fn reset(&self, route: &DeviceRoute) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(route);
    }
}

impl Attempt {
    pub(super) fn pending(&self) -> bool {
        self.refusal.get().is_none()
    }

    pub(super) fn record(&self, error: &WriteError) {
        if permanent(error) {
            let _ = self.refusal.set(error.clone());
        }
    }
}

/// A missing feature or an explicit rejection of the request cannot heal
/// on a confirmation pass. Busy, transport errors, timeouts and malformed
/// replies during boot remain retryable.
pub(super) fn permanent(error: &WriteError) -> bool {
    use HidppFeatureErrorKind::{InvalidArgument, InvalidFunctionId, OutOfRange, Unsupported};
    matches!(
        error,
        WriteError::LightUnsupported { .. }
            | WriteError::InvalidLightValue { .. }
            | WriteError::FeatureUnsupported { .. }
            | WriteError::HidppFeature {
                kind: InvalidArgument | OutOfRange | InvalidFunctionId | Unsupported,
                ..
            }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use openlogi_core::hid::HidppOperation;

    #[test]
    fn only_definitive_lighting_rejections_stop_confirmation() {
        use HidppFeatureErrorKind::{
            Busy, HwError, InvalidArgument, InvalidFunctionId, OutOfRange, Unsupported,
        };
        let feature_error = |kind| WriteError::HidppFeature {
            operation: HidppOperation::Lighting,
            feature_hex: 0x8071,
            kind,
        };
        for error in [
            WriteError::FeatureUnsupported {
                feature_hex: 0x8071,
            },
            WriteError::InvalidLightValue {
                control: "brightness".into(),
                value: 101,
            },
            feature_error(InvalidArgument),
            feature_error(InvalidFunctionId),
            feature_error(OutOfRange),
            feature_error(Unsupported),
        ] {
            assert!(permanent(&error), "{error:?}");
        }
        for error in [
            WriteError::DeviceNotFound,
            WriteError::RequestTimedOut {
                operation: HidppOperation::Lighting,
            },
            feature_error(Busy),
            feature_error(HwError),
        ] {
            assert!(!permanent(&error), "{error:?}");
        }
    }
}
