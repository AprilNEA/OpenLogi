use std::collections::BTreeMap;

use openlogi_core::hid::{DeviceRoute, ReceiverProtocol};

use super::device_session::{DeviceSession, ObservedConnection};
use super::devices::{DeviceRecord, saved_device_index};
use openlogi_core::config::ConfigKey;

/// Keeps the active index valid.
pub(super) struct DeviceStore {
    selection: Selection,
    pub(super) records: Vec<DeviceRecord>,
    pub(super) sessions: BTreeMap<ConfigKey, DeviceSession>,
}

impl DeviceStore {
    pub(super) fn new(records: Vec<DeviceRecord>, saved: Option<&ConfigKey>) -> Self {
        let selection = if saved.is_some() {
            Selection::AwaitingSaved { fallback: None }
        } else {
            Selection::Settled { selected: None }
        };
        let mut store = Self {
            selection,
            records: Vec::new(),
            sessions: BTreeMap::new(),
        };
        store.refresh(records, saved);
        store
    }

    pub(super) fn selected_index(&self) -> Option<usize> {
        self.selection.index()
    }

    pub(super) fn current(&self) -> Option<&DeviceRecord> {
        self.selected_index()
            .and_then(|index| self.records.get(index))
    }

    pub(super) fn record(&self, key: &ConfigKey) -> Option<&DeviceRecord> {
        self.records
            .iter()
            .find(|record| record.device_key() == *key)
    }

    /// Picking the fallback already shown is a choice too: it ends the wait for
    /// the saved device.
    pub(super) fn select(&mut self, index: usize) -> bool {
        let choice = Selection::Settled {
            selected: Some(index),
        };
        if index >= self.records.len() || self.selection == choice {
            return false;
        }
        self.selection = choice;
        true
    }

    /// Show `records` with the selection kept on its device. HID, the audio
    /// stack and the camera scan each report on their own time, so the `saved`
    /// device takes the selection the first time it is listed, and only then.
    pub(super) fn refresh(&mut self, records: Vec<DeviceRecord>, saved: Option<&ConfigKey>) {
        let restored = match self.selection {
            Selection::AwaitingSaved { .. } => {
                saved.and_then(|key| saved_device_index(&records, key))
            }
            Selection::Settled { .. } => None,
        };
        let selected = if let Some(index) = restored {
            self.selection = Selection::Settled {
                selected: self.selected_index(),
            };
            index
        } else {
            self.current()
                .map(DeviceRecord::inventory_key)
                .and_then(|key| records.iter().position(|r| r.inventory_key() == key))
                .unwrap_or(0)
        };
        self.replace(records, selected);
    }

    pub(super) fn replace(&mut self, records: Vec<DeviceRecord>, selected: usize) {
        let index = (!records.is_empty()).then(|| selected.min(records.len() - 1));
        self.selection = self.selection.moved_to(index);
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

/// The active index, and whether the saved device can still take it. The index
/// is `None` only while nothing is listed.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    /// The saved device has not been listed yet and nothing was picked since.
    AwaitingSaved {
        fallback: Option<usize>,
    },
    Settled {
        selected: Option<usize>,
    },
}

impl Selection {
    fn index(self) -> Option<usize> {
        match self {
            Self::AwaitingSaved { fallback: index } | Self::Settled { selected: index } => index,
        }
    }

    /// The list changed under the selection, which settles nothing.
    fn moved_to(self, index: Option<usize>) -> Self {
        match self {
            Self::AwaitingSaved { .. } => Self::AwaitingSaved { fallback: index },
            Self::Settled { .. } => Self::Settled { selected: index },
        }
    }
}
