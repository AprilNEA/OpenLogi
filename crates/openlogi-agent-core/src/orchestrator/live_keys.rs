//! The keypad keys that show a live value: which sources are due for a read,
//! what a finished read changes, and which key is active.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use openlogi_core::binding::ButtonId;
use openlogi_core::config::{ConfigKey, LiveSource, PictureRevisions};
use openlogi_core::device::BatteryInfo;
use openlogi_core::device_order::PhysicalDeviceKey;
use openlogi_hid::key_display_for;
use tokio::sync::Notify;

use crate::live_keys::{
    ConfiguredKey, LiveAction, LiveKeyId, LiveRead, LiveReadDone, LiveReadTicket,
};

use super::publish::publish_arc_if_changed;
use super::{AgentDevice, Orchestrator};

impl Orchestrator {
    /// The live keys of the online, enabled devices with a key display.
    fn configured_live_keys(&self) -> Vec<ConfiguredKey> {
        self.devices
            .iter()
            .filter(|dev| dev.online && self.config.device(&dev.config_key).enabled)
            .filter(|dev| {
                dev.route
                    .as_ref()
                    .is_some_and(|route| key_display_for(route).is_some())
            })
            .flat_map(|dev| {
                let page = self.keypad_page(&dev.config_key);
                self.config
                    .device(&dev.config_key)
                    .live_keys
                    .iter()
                    .filter_map(move |(slot, key)| {
                        Some(ConfiguredKey {
                            in_view: slot.grid_slot()?.page == page,
                            id: (dev.config_key.clone(), *slot),
                            key: key.clone(),
                        })
                    })
            })
            .collect()
    }

    /// The live-key sources due for a read at `now`, with what each needs.
    pub fn live_key_reads(&mut self, now: Instant) -> Vec<LiveRead> {
        let keys = self.configured_live_keys();
        self.live
            .due(&keys, now)
            .into_iter()
            .map(|(id, source, ticket)| {
                let battery = match &source {
                    LiveSource::Battery(device) => live_battery(&self.devices, device),
                    _ => None,
                };
                LiveRead {
                    id,
                    ticket,
                    source,
                    battery,
                }
            })
            .collect()
    }

    /// The live-key reads still worth running, for the watcher to withdraw the
    /// rest before their commands run.
    #[must_use]
    pub fn live_reads_in_view(&self) -> HashSet<LiveReadTicket> {
        self.live.reads_in_view()
    }

    /// When the live keys next need [`Self::live_key_reads`] or
    /// [`Self::expire_live_keys`], unless [`Self::live_keys_changed`] says
    /// earlier.
    #[must_use]
    pub fn next_live_change(&self) -> Option<Instant> {
        self.live.next_change()
    }

    /// Notified when a live key became due other than by time: its page came
    /// into view, or its action ended.
    #[must_use]
    pub fn live_keys_changed(&self) -> Arc<Notify> {
        Arc::clone(&self.live_changed)
    }

    /// Take in one live-key read that ended at `now` and repaint when what it
    /// shows changed. A read the key's configuration has moved past is
    /// dropped.
    pub fn set_live_value(&mut self, done: LiveReadDone, now: Instant) {
        if self.live.set_value(done, now) {
            self.publish_device_runtime();
        }
    }

    /// What the live key `id` ran can be seen from `now` on: read it at once
    /// instead of after its interval.
    pub fn read_live_key_again(&mut self, id: &LiveKeyId, now: Instant) {
        self.live.read_again(id, now);
        self.live_changed.notify_one();
    }

    /// End an active live key whose time is up at `now`, and repaint it
    /// without its frame, whatever reads are in flight.
    pub fn expire_live_keys(&mut self, now: Instant) {
        if self.live.expire(now) {
            self.publish_device_runtime();
        }
    }

    /// Every picture a key face is configured with, for the live-key watcher
    /// to follow the versions of
    /// ([`PictureWatch`](openlogi_core::config::PictureWatch)). Touches no file.
    #[must_use]
    pub fn key_picture_paths(&self) -> BTreeSet<PathBuf> {
        self.config.key_picture_paths()
    }

    /// Take in freshly read picture versions and repaint the keys whose
    /// picture changed on disk. A face carries its picture's version
    /// ([`KeyPicture`]), so a file replaced at the same path — which saves no
    /// config — is drawn again within two watcher ticks. Publishes nothing when
    /// every face is unchanged.
    ///
    /// [`KeyPicture`]: crate::watchers::key_display::KeyPicture
    pub fn set_picture_revisions(&mut self, revisions: &PictureRevisions) {
        if self.picture_revisions != *revisions {
            self.picture_revisions = revisions.clone();
            publish_arc_if_changed(
                &self.publications.key_display_specs,
                self.key_display_specs_for(),
            );
        }
    }

    /// Whose value a live key showing `source` shows, for the keys whose
    /// number does not say it: a battery's device. Read when the key is drawn,
    /// so a renamed device is named right at once.
    pub(super) fn live_value_owner(&self, source: &LiveSource) -> Option<String> {
        let LiveSource::Battery(shown) = source else {
            return None;
        };
        let device = live_battery_device(&self.devices, shown);
        self.device_name(
            device.map_or(shown, |device| &device.config_key),
            device.and_then(|device| device.codename.as_deref()),
        )
    }

    /// A press of the live key `slot` on `device_key`: activate or end it.
    /// Answers the action to run.
    pub fn press_live_key(
        &mut self,
        device_key: Option<&ConfigKey>,
        slot: ButtonId,
        now: Instant,
    ) -> Option<LiveAction> {
        let key = device_key?.to_owned();
        let live = self.config.device(&key).live_keys.get(&slot)?.clone();
        let action = self.live.press((key, slot), &live, now);
        self.publish_device_runtime();
        action
    }
}

/// The battery a live key showing `config_key`'s battery reads.
pub(super) fn live_battery(devices: &[AgentDevice], config_key: &ConfigKey) -> Option<BatteryInfo> {
    live_battery_device(devices, config_key).and_then(|dev| dev.battery.clone())
}

/// The device a live key showing `config_key`'s battery is about. One device
/// can have several records — a sleeping receiver slot and the cable it is
/// on now — so the online, addressable record wins; the first record of the
/// device is the fallback while none is. The inventory keys a device by its
/// serial when it has one, but a hand-edited source may name it by its unit
/// id.
fn live_battery_device<'a>(
    devices: &'a [AgentDevice],
    config_key: &ConfigKey,
) -> Option<&'a AgentDevice> {
    let identity = PhysicalDeviceKey::parse(config_key).and_then(|key| key.to_identity());
    devices
        .iter()
        .filter(|dev| {
            dev.config_key == *config_key
                || identity
                    .as_ref()
                    .is_some_and(|key| key.names_identity(dev.serial.as_deref(), dev.unit_id))
        })
        .min_by_key(|dev| !(dev.online && dev.route.is_some()))
}
