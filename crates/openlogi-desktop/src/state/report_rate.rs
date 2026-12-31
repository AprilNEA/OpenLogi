//! The list of offered rates belongs to the connection, not the mouse — a
//! gaming mouse offers more over its receiver than over Bluetooth — so the
//! panel only ever offers what the reading lists.
//!
//! The answer to a write is the mouse's read-back, so the selected rate is
//! never a guess about a write still in flight.

use openlogi_core::hid::{DeviceRoute, ReportRate, ReportRateInfo, WriteError};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::events::StateEvents;
use super::load::ReportRateLoad;
use super::{AppState, StateEvent};

impl AppState {
    /// Whether the active device reports a report-rate control (HID++
    /// `0x8060` or `0x8061`).
    #[must_use]
    pub fn current_report_rate_supported(&self) -> bool {
        self.current_record()
            .and_then(|record| record.capabilities)
            .is_some_and(|capabilities| capabilities.report_rate)
    }

    /// What is known of the active mouse's report rate.
    #[must_use]
    pub fn current_report_rate_load(&self) -> ReportRateLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// The panel only offers listed rates, so a `rate` that [`pick_target`] finds
    /// in no reading is a click from before the list changed.
    pub fn commit_report_rate(&mut self, rate: ReportRate) -> StateEvents {
        if !self.current_report_rate_supported() {
            return self.for_current_device(StateEvent::ReportRateChanged);
        }
        let load = self.current_report_rate_load();
        let Some(info) = pick_target(&load, rate) else {
            debug!(%rate, "the mouse's last reading does not offer this rate — ignoring the pick");
            return self.for_current_device(StateEvent::ReportRateChanged);
        };
        let supported = info.supported.clone();
        self.write_report_rate(rate, supported)
    }

    /// `rate` is already known to be one of the `supported` rates the active mouse
    /// last read back.
    pub(super) fn write_report_rate(
        &mut self,
        rate: ReportRate,
        supported: Vec<ReportRate>,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::ReportRateChanged);
        let Some(record) = self.current_record() else {
            return events;
        };
        let device_key = record.device_key();
        let persistent_key = record.persistent_config_key().map(str::to_string);
        let route = record.route.clone();
        if let Some(persistent_key) = persistent_key {
            self.config
                .edit(|config| config.set_report_rate(&persistent_key, rate));
            if !self.persist_and_reload("report rate") {
                return events;
            }
        }
        let Some(route) = route else {
            return events;
        };
        self.pointer.reads.set_report_rate_ready(
            &device_key,
            &route,
            ReportRateInfo {
                current: rate,
                supported,
            },
        );
        self.send_ipc(crate::services::ipc::SetReportRate {
            route,
            rate,
            key: device_key,
        });
        events
    }

    /// When the mouse refused or could not be reached, it is asked again so the
    /// optimistic value does not stand in for its own.
    ///
    /// `route` is the connection the write went out on. A mouse that has since
    /// moved — receiver to cable, say — keeps its key but offers that connection's
    /// rates, so only a read still subscribed on `route` takes the answer;
    /// otherwise it is dropped and the new connection's own read stands.
    pub fn apply_report_rate_written(
        &mut self,
        key: &DeviceKey,
        route: &DeviceRoute,
        result: Result<ReportRateInfo, WriteError>,
    ) -> StateEvents {
        let landed = match result {
            Ok(info) => self.pointer.reads.set_report_rate_ready(key, route, info),
            Err(error) => {
                let refreshed = self.pointer.reads.refresh_report_rate(key, route);
                if refreshed {
                    warn!(%error, key = %key, "report-rate write did not land — re-reading the mouse");
                }
                refreshed
            }
        };
        if !landed {
            debug!(key = %key, "report-rate answer for a connection no read is on — dropping it");
            return StateEvents::none();
        }
        StateEvent::ReportRateChanged(key.clone()).into()
    }

    pub(crate) fn retry_report_rate_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.retry::<ReportRateInfo>(key);
        StateEvent::ReportRateChanged(key.clone()).into()
    }

    pub(super) fn load_current_report_rate(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| {
                record
                    .capabilities
                    .is_some_and(|capabilities| capabilities.report_rate)
            })
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        self.pointer
            .reads
            .ensure::<ReportRateInfo>(key, route, self.ipc_sender(), cx);
    }
}

pub(super) fn pick_target(load: &ReportRateLoad, rate: ReportRate) -> Option<&ReportRateInfo> {
    match load {
        ReportRateLoad::Ready(info) if info.supports(rate) => Some(info),
        ReportRateLoad::Ready(_)
        | ReportRateLoad::Unknown
        | ReportRateLoad::Loading
        | ReportRateLoad::Failed(_)
        | ReportRateLoad::Unsupported(_) => None,
    }
}
