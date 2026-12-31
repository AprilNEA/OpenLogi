use std::collections::BTreeMap;

use openlogi_core::hid::{DeviceRoute, ReceiverProtocol};

use super::device_session::{DeviceSession, ObservedConnection};
use super::devices::{DeviceRecord, pick_initial_device};
use openlogi_core::config::ConfigKey;

/// Keeps the active index valid.
pub(super) struct DeviceStore {
    selected: Option<usize>,
    /// The saved device has not been listed yet and nothing was picked since,
    /// so the selection is a fallback.
    awaiting_saved: bool,
    pub(super) records: Vec<DeviceRecord>,
    pub(super) sessions: BTreeMap<ConfigKey, DeviceSession>,
}

impl DeviceStore {
    pub(super) fn new(records: Vec<DeviceRecord>, saved: Option<&ConfigKey>) -> Self {
        let mut store = Self {
            selected: None,
            awaiting_saved: saved.is_some(),
            records: Vec::new(),
            sessions: BTreeMap::new(),
        };
        store.refresh(records, saved);
        store
    }

    pub(super) fn selected_index(&self) -> Option<usize> {
        self.selected
    }

    pub(super) fn current(&self) -> Option<&DeviceRecord> {
        self.selected.and_then(|index| self.records.get(index))
    }

    pub(super) fn record(&self, key: &ConfigKey) -> Option<&DeviceRecord> {
        self.records
            .iter()
            .find(|record| record.device_key() == *key)
    }

    /// Picking the fallback already shown is a choice too: it ends the wait for
    /// the saved device.
    pub(super) fn select(&mut self, index: usize) -> bool {
        let already_chosen = self.selected == Some(index) && !self.awaiting_saved;
        if index >= self.records.len() || already_chosen {
            return false;
        }
        self.selected = Some(index);
        self.awaiting_saved = false;
        true
    }

    /// Show `records` with the selection kept on its device. HID, the audio
    /// stack and the camera scan each report on their own time, so the `saved`
    /// device takes the selection the first time it is listed, and only then.
    pub(super) fn refresh(&mut self, records: Vec<DeviceRecord>, saved: Option<&ConfigKey>) {
        let initial = pick_initial_device(&records, saved);
        let saved_is_listed = records
            .get(initial)
            .and_then(DeviceRecord::persistent_config_key)
            .is_some_and(|key| Some(key) == saved);
        let selected = if self.awaiting_saved && saved_is_listed {
            self.awaiting_saved = false;
            initial
        } else {
            self.current()
                .map(DeviceRecord::inventory_key)
                .and_then(|key| records.iter().position(|r| r.inventory_key() == key))
                .unwrap_or(0)
        };
        self.replace(records, selected);
    }

    pub(super) fn replace(&mut self, records: Vec<DeviceRecord>, selected: usize) {
        self.selected = (!records.is_empty()).then(|| selected.min(records.len() - 1));
        self.records = records;
        self.observe_connections();
    }

    fn observe_connections(&mut self) {
        for record in &self.records {
            let transport = match record.addressable_route() {
                Some(DeviceRoute::Direct { product_id, .. }) => record
                    .model_info
                    .as_ref()
                    .and_then(|model| model.transport_for_product_id(*product_id))
                    .map(ObservedConnection::Direct),
                Some(DeviceRoute::Bolt { .. }) => {
                    Some(ObservedConnection::Receiver(ReceiverProtocol::Bolt))
                }
                Some(DeviceRoute::Unifying { .. }) => {
                    Some(ObservedConnection::Receiver(ReceiverProtocol::Unifying))
                }
                _ => None,
            };
            // An incomplete probe is not evidence of a connection-mode change.
            if let Some(transport) = transport {
                self.sessions
                    .entry(record.device_key())
                    .or_default()
                    .last_connection = Some(transport);
            }
        }
    }
}
