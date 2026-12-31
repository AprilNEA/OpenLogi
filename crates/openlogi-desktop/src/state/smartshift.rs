//! SmartShift optimistic writes and post-write confirmation. Device reads are
//! swr-backed queries owned by the device-read service.

use gpui::App;
use openlogi_core::config::{SMARTSHIFT_AUTO_DISENGAGE_DEFAULT, SmartShift};
use openlogi_core::hid::{DeviceRoute, SmartShiftAutoDisengage, SmartShiftStatus};
use tracing::debug;

use super::device_key::DeviceKey;
use super::events::StateEvents;
use super::load::SmartShiftLoad;
use super::{AppState, SmartShiftWriteStatus, StateEvent, WriteId};

/// The expected value and write identity retire together after confirmation.
#[derive(Debug, Default)]
pub(super) enum SmartShiftDeviceState {
    #[default]
    Idle,
    Confirming {
        expected: SmartShiftStatus,
        write_id: WriteId,
    },
    Confirmed,
    Failed,
}

impl SmartShiftDeviceState {
    fn status(&self) -> Option<SmartShiftWriteStatus> {
        match *self {
            Self::Idle => None,
            Self::Confirming { .. } => Some(SmartShiftWriteStatus::Applying),
            Self::Confirmed => Some(SmartShiftWriteStatus::Confirmed),
            Self::Failed => Some(SmartShiftWriteStatus::Failed),
        }
    }

    fn confirming_expected(&self, write_id: WriteId) -> Option<SmartShiftStatus> {
        match *self {
            Self::Confirming {
                expected,
                write_id: current,
            } if current == write_id => Some(expected),
            Self::Idle | Self::Confirming { .. } | Self::Confirmed | Self::Failed => None,
        }
    }

    fn fail_confirmation(&mut self, write_id: WriteId) {
        if matches!(
            self,
            Self::Confirming {
                write_id: current,
                ..
            } if *current == write_id
        ) {
            *self = Self::Failed;
        }
    }

    pub(super) fn reset(&mut self) {
        *self = Self::Idle;
    }
}

impl AppState {
    pub(crate) fn retry_smartshift_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.retry_smartshift(key);
        StateEvent::SmartShiftChanged(key.clone()).into()
    }

    /// Not an [`AppState::apply`] call because the confirming read is a query
    /// subscription, which only the entity's own context can open.
    pub(crate) fn update_smartshift(cx: &mut App, status: SmartShiftStatus) {
        Self::update(cx, |state, cx| {
            let (events, confirmation) = state.commit_smartshift(status);
            if let Some((key, route, write_id)) = confirmation
                && !state.pointer.reads.confirm_smartshift(
                    key.clone(),
                    route,
                    write_id,
                    state.ipc_sender(),
                    cx,
                )
            {
                state.fail_smartshift_confirm(&key, write_id);
            }
            events.emit(cx);
        });
    }

    /// Callers use it to preserve fields they don't mean to change (e.g. tunable
    /// torque) when writing back.
    #[must_use]
    pub fn current_smartshift_ready(&self) -> Option<SmartShiftStatus> {
        self.current_record()
            .and_then(|record| {
                self.pointer
                    .reads
                    .load::<SmartShiftStatus>(&record.device_key())
            })
            .and_then(|status| match status {
                SmartShiftLoad::Ready(s) => Some(**s),
                SmartShiftLoad::Unknown
                | SmartShiftLoad::Loading
                | SmartShiftLoad::Failed(_)
                | SmartShiftLoad::Unsupported(_) => None,
            })
    }

    pub(crate) fn smartshift_load_for(&self, key: &DeviceKey) -> SmartShiftLoad {
        self.pointer
            .reads
            .load::<SmartShiftStatus>(key)
            .cloned()
            .unwrap_or_default()
    }

    /// Post-write confirmation status for the active device.
    #[must_use]
    pub fn current_smartshift_write_status(&self) -> Option<SmartShiftWriteStatus> {
        self.current_record().and_then(|record| {
            self.devices
                .sessions
                .get(&record.device_key())
                .and_then(|entry| entry.smartshift.status())
        })
    }
    /// Drop `key`'s recorded SmartShift status so the caller can re-run
    /// discovery, and clear any post-write confirmation banner along with it.
    /// Backs the "click to retry" affordance on a [`SmartShiftLoad::Failed`]
    /// device and on a failed write confirmation.
    pub fn retry_smartshift(&mut self, key: &DeviceKey) {
        self.pointer.reads.retry::<SmartShiftStatus>(key);
        if let Some(entry) = self.devices.sessions.get_mut(key) {
            entry.smartshift.reset();
        }
    }
    /// The service's flight guard independently rejects callbacks from queries
    /// replaced by a newer confirmation.
    pub(crate) fn apply_smartshift_read(&mut self, key: &DeviceKey, write_id: WriteId) {
        let expected = self
            .devices
            .sessions
            .get(key)
            .and_then(|entry| entry.smartshift.confirming_expected(write_id));
        let Some(expected) = expected else {
            return;
        };
        if let Some(outcome) =
            smartshift_write_outcome(expected, self.pointer.reads.load::<SmartShiftStatus>(key))
        {
            self.devices
                .sessions
                .entry(key.clone())
                .or_default()
                .smartshift = match outcome {
                ConfirmationOutcome::Confirmed => SmartShiftDeviceState::Confirmed,
                ConfirmationOutcome::Failed => SmartShiftDeviceState::Failed,
            };
        }
    }
    /// Persisted to `config.toml` because the values live in device RAM and reset
    /// on a power cycle (#189), so the agent re-applies them when the device
    /// reconnects.
    pub(super) fn commit_smartshift(
        &mut self,
        status: SmartShiftStatus,
    ) -> (StateEvents, Option<(DeviceKey, DeviceRoute, WriteId)>) {
        let status = with_persistable_threshold(status);
        let events = self.for_current_device(StateEvent::SmartShiftChanged);
        let Some(record) = self.current_record() else {
            debug!("no active device — SmartShift change ignored");
            return (events, None);
        };
        let key = record.device_key();
        let persistent_key = record.persistent_config_key().map(str::to_string);
        let route = record.route.clone();
        if let Some(persistent_key) = persistent_key {
            self.config.edit(|config| {
                config.edit_device(&persistent_key, |device| {
                    device.smartshift = Some(openlogi_core::config::SmartShift::from(status));
                });
            });
            if !self.persist_and_reload("SmartShift") {
                return (events, None);
            }
        }
        if let Some(route) = &route {
            self.send_ipc(crate::services::ipc::SetSmartShift {
                route: route.clone(),
                status,
            });
        }
        // Reflect the write immediately so the panel doesn't flicker back to
        // the previous value before a re-read lands, but queue a confirming
        // re-read: the write is fire-and-forget, so a sleeping device that
        // rejected or timed it out would otherwise leave this optimistic value
        // showing as "applied" forever (Ready blocks any further read).
        let expected = status;
        self.pointer.reads.set_ready(&key, expected);
        let confirmation = route.map(|route| {
            let write_id = WriteId::next();
            self.devices
                .sessions
                .entry(key.clone())
                .or_default()
                .smartshift = SmartShiftDeviceState::Confirming { expected, write_id };
            (key.clone(), route, write_id)
        });
        if confirmation.is_none() {
            self.devices.sessions.entry(key).or_default().smartshift =
                SmartShiftDeviceState::Failed;
        }
        (events, confirmation)
    }
    /// Mark a post-write confirmation as failed when its reply channel closes.
    pub fn fail_smartshift_confirm(&mut self, key: &DeviceKey, write_id: WriteId) {
        if let Some(entry) = self.devices.sessions.get_mut(key) {
            entry.smartshift.fail_confirmation(write_id);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfirmationOutcome {
    Confirmed,
    Failed,
}

/// Firmware can report a threshold below the configuration floor (an MX Master
/// 3 reports `4`, #2079). A write that keeps the read threshold — the free-spin
/// pill, the torque slider — would then save a `config.toml` the next launch
/// refuses to parse. Such a threshold becomes the default, the value the
/// SmartShift panel already shows for it, before the write reaches the device,
/// the cache, or the config.
fn with_persistable_threshold(status: SmartShiftStatus) -> SmartShiftStatus {
    if SmartShift::accepts_auto_disengage(status.auto_disengage) {
        status
    } else {
        SmartShiftStatus {
            auto_disengage: SmartShiftAutoDisengage::Threshold(SMARTSHIFT_AUTO_DISENGAGE_DEFAULT),
            ..status
        }
    }
}

pub(crate) fn smartshift_write_outcome(
    expected: SmartShiftStatus,
    load: Option<&SmartShiftLoad>,
) -> Option<ConfirmationOutcome> {
    match load {
        Some(SmartShiftLoad::Ready(actual)) if **actual == expected => {
            Some(ConfirmationOutcome::Confirmed)
        }
        Some(SmartShiftLoad::Ready(_)) => Some(ConfirmationOutcome::Failed),
        Some(SmartShiftLoad::Failed(_) | SmartShiftLoad::Unsupported(_)) => {
            Some(ConfirmationOutcome::Failed)
        }
        None | Some(SmartShiftLoad::Unknown | SmartShiftLoad::Loading) => None,
    }
}
