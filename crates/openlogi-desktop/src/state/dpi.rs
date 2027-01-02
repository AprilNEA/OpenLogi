//! A DPI write persists nothing until the device answers. The agent writes the
//! saved DPI again at every reconnect, so saving a value the device refused or
//! did not apply would show that value and re-send it at each reconnect.

use openlogi_core::hid::{Dpi, DpiCapabilities, DpiInfo, WriteError};
use tracing::{debug, warn};

use crate::state::devices::DeviceRecord;

use super::events::StateEvents;
use super::load::DpiLoad;
use super::{AppState, DEFAULT_DPI, StateEvent};
use openlogi_core::config::{ConfigKey, LinkSetting};

impl AppState {
    /// HID++ `0x2201` / `0x2202`. A device without it has no DPI to read, so none
    /// is asked for.
    #[must_use]
    pub(crate) fn current_dpi_supported(&self) -> bool {
        self.current_record().is_some_and(has_adjustable_dpi)
    }

    pub(crate) fn retry_dpi_read(&mut self, key: &ConfigKey) -> StateEvents {
        self.retry_read::<DpiInfo>(key)
    }

    /// Replace the DPI preset list for the currently selected device: persist
    /// it to `config.toml` and reload the agent, so the next `CycleDpiPresets`
    /// press sees it.
    ///
    /// No-op when no device is selected (binding panel won't expose the
    /// editor in that state).
    pub fn commit_dpi_presets(&mut self, presets: Vec<Dpi>) -> StateEvents {
        let events = self.for_current_device(StateEvent::DpiChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .cloned()
        else {
            debug!("no persistent device key — DPI presets kept in memory only");
            return events;
        };
        self.config
            .edit(|config| config.edit_device(&key, |device| device.dpi_presets = presets));
        self.persist_and_reload("DPI presets");
        events
    }
    /// Replace the selected device's DPI presets from a view: a flash mouse
    /// keeps them as its played profile's DPI modes, written by the agent
    /// (an empty list or one longer than the profile holds is dropped — the
    /// editor offers neither); every other device keeps them in
    /// configuration through [`Self::commit_dpi_presets`].
    pub(crate) fn edit_dpi_presets(cx: &mut gpui::App, presets: Vec<Dpi>) {
        let flash_slots = Self::try_read(cx).and_then(Self::current_flash_dpi_slots);
        match flash_slots {
            Some(slots) if presets.is_empty() || presets.len() > slots => {
                debug!(
                    count = presets.len(),
                    slots, "flash DPI modes out of range — edit dropped"
                );
            }
            Some(_) => Self::edit_flash_profiles(
                cx,
                openlogi_core::hid::FlashProfileEdit::DpiModes(presets),
            ),
            None => Self::apply(cx, |state| state.commit_dpi_presets(presets)),
        }
    }
    /// Read the DPI preset list for the active device, or an empty `Vec`
    /// when no device is selected: a flash mouse's played profile modes,
    /// else the configured presets. UI helper.
    #[must_use]
    pub fn dpi_presets(&self) -> Vec<Dpi> {
        if let Some(modes) = self.current_flash_dpi_modes() {
            return modes;
        }
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map_or_else(Default::default, |key| {
                self.config.device(key).dpi_presets.clone()
            })
    }
    /// Without the config fallback, a device with a real configured DPI briefly
    /// (or, if the read never completes, indefinitely) showed the unrelated
    /// hardcoded default instead of the value the user actually set.
    #[must_use]
    pub(crate) fn dpi_for_current(&self) -> Dpi {
        let Some(record) = self.current_record() else {
            return DEFAULT_DPI;
        };
        let live = self.pointer.reads.load::<DpiInfo>(&record.device_key());
        let configured = record
            .persistent_config_key()
            .and_then(|key| self.config.devices.get(key))
            .and_then(|device| device.effective_dpi(&record.route_key));
        resolve_dpi(live, configured)
    }
    /// Query flights fence disconnected routes; this selected-device check prevents
    /// an old gallery card from changing the shared visible value.
    pub(crate) fn apply_dpi_read(&mut self, key: &ConfigKey) {
        if !self.is_current_device(key) {
            return;
        }
        if let Some(DpiLoad::Ready(info)) = self.pointer.reads.load::<DpiInfo>(key) {
            self.pointer.dpi = info.current;
        }
    }
    /// DPI capabilities for the active device, if discovery succeeded.
    #[must_use]
    pub fn active_dpi_capabilities(&self) -> Option<&DpiCapabilities> {
        self.current_record()
            .and_then(|record| self.pointer.reads.load::<DpiInfo>(&record.device_key()))
            .and_then(|status| match status {
                DpiLoad::Ready(info) => Some(&info.capabilities),
                DpiLoad::Unknown
                | DpiLoad::Loading
                | DpiLoad::Failed(_)
                | DpiLoad::Unsupported(_) => None,
            })
    }
    /// Snap `dpi` to the active device's supported list when known.
    #[must_use]
    pub fn normalize_active_dpi(&self, dpi: Dpi) -> Dpi {
        self.active_dpi_capabilities()
            .map_or(dpi, |caps| caps.nearest(dpi))
    }
    /// Show `dpi` for the active device and write it through the agent. The
    /// device's answer arrives as [`Self::apply_dpi_written`], which persists
    /// `dpi` only if the device took it. With no device selected, or none
    /// reachable to write, the value is shown and kept in memory only.
    pub fn commit_dpi(&mut self, dpi: Dpi) -> StateEvents {
        let events = self.for_current_device(StateEvent::DpiChanged);
        self.pointer.dpi = dpi;
        let Some(record) = self.current_record() else {
            debug!("no active device — DPI change kept in memory only");
            return events;
        };
        let key = record.device_key();
        let Some(route) = record.route.clone() else {
            debug!(key = %key, "device unreachable — DPI change kept in memory only");
            return events;
        };
        let write = self.begin_device_write::<DpiInfo>(&key);
        self.send_ipc(crate::services::ipc::SetDpi {
            route,
            dpi,
            key,
            write,
        });
        events
    }

    /// `Ok` persists `dpi` per device, because the sensor value lives in device RAM
    /// and resets on a power cycle (#189). [`WriteError::DpiUnsupported`] wrote
    /// nothing, so the device's last known DPI is shown again. Any failure other
    /// than that and [`WriteError::DpiNotApplied`] also reads the device again,
    /// because the write may or may not have reached it.
    ///
    /// The agent answers writes in the order they were sent. An older write's
    /// answer still records what the device did, but only the newest write's answer
    /// changes the shown DPI.
    ///
    /// A write that a newer one at the mouse, such as a precision-mode press,
    /// superseded before its turn answers [`WriteError::WriteSuperseded`]. It wrote
    /// nothing, so it is not saved, and the device is read again for the DPI the
    /// newer write left.
    pub fn apply_dpi_written(
        &mut self,
        key: &ConfigKey,
        write: super::WriteId,
        dpi: Dpi,
        result: Result<(), WriteError>,
    ) -> StateEvents {
        let Some(newest) = self.finish_ordered_device_write::<DpiInfo>(key, write) else {
            return StateEvents::none();
        };
        let refresh = self.take_device_write_refresh::<DpiInfo>(key);
        // `None` shows the DPI the device is known to run at.
        let reported = match result {
            Ok(()) => {
                if newest && !refresh {
                    self.pointer.reads.set_dpi_current(key, dpi);
                }
                self.persist_dpi(key, dpi);
                self.flash_dpi_saved(key);
                Some(dpi)
            }
            Err(WriteError::DpiNotApplied { actual, .. }) => {
                warn!(key = %key, requested = %dpi, %actual, "device kept another DPI — not saving the request");
                if newest && !refresh {
                    self.pointer.reads.set_dpi_current(key, actual);
                }
                Some(actual)
            }
            Err(error @ WriteError::DpiUnsupported { .. }) => {
                warn!(%error, key = %key, "device refused the DPI — not saving it");
                None
            }
            Err(error) => {
                warn!(%error, key = %key, requested = %dpi, "DPI write did not land — not saving it, re-reading the device");
                self.pointer.reads.refresh::<DpiInfo>(key);
                None
            }
        };
        if refresh {
            self.pointer.reads.refresh::<DpiInfo>(key);
        } else if newest && self.is_current_device(key) {
            self.pointer.dpi = reported.unwrap_or_else(|| self.dpi_for_current());
        }
        StateEvent::DpiChanged(key.clone()).into()
    }

    /// A device with a transient identity, or one forgotten while the write was in
    /// flight, has nothing to save under.
    fn persist_dpi(&mut self, key: &ConfigKey, dpi: Dpi) {
        let Some((persistent_key, route_key)) = self
            .devices
            .records
            .iter()
            .find(|record| &record.config_key == key)
            .and_then(|record| {
                Some((
                    record.persistent_config_key()?.clone(),
                    record.route_key.clone(),
                ))
            })
        else {
            debug!(key = %key, "transient device DPI applied without persistence");
            return;
        };
        self.config.edit(|config| {
            config.edit_device(&persistent_key, |device| {
                device.set_link_setting(&route_key, LinkSetting::Dpi(Some(dpi)));
            });
        });
        self.persist_and_reload("DPI");
    }

    /// The DPI value currently shown by the active pointer editor.
    #[must_use]
    pub fn dpi(&self) -> Dpi {
        self.pointer.dpi
    }

    /// Update the pointer editor's in-progress DPI value without committing it.
    pub fn set_dpi_preview(&mut self, dpi: Dpi) -> StateEvents {
        self.pointer.dpi = dpi;
        self.for_current_device(StateEvent::DpiChanged)
    }

    pub(crate) fn dpi_load_for(&self, key: &ConfigKey) -> DpiLoad {
        self.pointer
            .reads
            .load::<DpiInfo>(key)
            .cloned()
            .unwrap_or_default()
    }
}

/// The live read always wins once it lands — the point of reading it at all is
/// to show the sensor's real value, not the user's request, which a firmware
/// that clamps or rejects it may not have honored.
#[must_use]
pub(super) fn resolve_dpi(live: Option<&DpiLoad>, configured: Option<Dpi>) -> Dpi {
    let from_live = live.and_then(|status| match status {
        DpiLoad::Ready(info) => Some(info.current),
        _ => None,
    });
    from_live.or(configured).unwrap_or(DEFAULT_DPI)
}

/// An unprobed mouse is presumed to have it, a keyboard is not.
fn has_adjustable_dpi(record: &DeviceRecord) -> bool {
    record.capabilities_or_presumed().pointer
}
