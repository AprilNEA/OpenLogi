//! G-series onboard memory, and the bindings a G700 holds in its flash.

use std::sync::Arc;
use std::time::Duration;

use gpui::App;
use openlogi_core::binding::{FlashBindingsState, GamingButtons, GamingLayout};
use openlogi_core::config::OnboardMemory;
use openlogi_core::hid::{Dpi, FlashProfileEdit, FlashProfiles, OnboardMode, OnboardState};
use tracing::{debug, warn};

use super::device_key::DeviceKey;
use super::events::StateEvents;
use super::flash_edit::PendingCopy;
use super::load::{FlashProfilesLoad, Load, OnboardLoad};
use super::{AppState, StateEvent};
use crate::state::devices::DeviceRecord;

impl AppState {
    #[must_use]
    pub fn current_onboard_supported(&self) -> bool {
        self.current_record()
            .and_then(|record| record.capabilities)
            .is_some_and(|capabilities| capabilities.onboard_profiles)
    }

    #[must_use]
    pub fn current_gaming_layout(&self) -> Option<&'static GamingLayout> {
        self.current_record()
            .and_then(|record| GamingLayout::for_model_key(&record.model_key))
    }

    /// The buttons the Buttons panel draws for a gaming mouse: its model's
    /// layout, or the standard buttons for a model nobody has dumped.
    #[must_use]
    pub fn current_button_layout(&self) -> Option<&'static GamingLayout> {
        self.current_record()
            .and_then(|record| {
                GamingButtons::for_device(&record.model_key, record.capabilities.as_ref())
            })
            .map(GamingButtons::layout)
    }

    /// The layout of the selected mouse if its flash holds its bindings
    /// (the G700): the agent writes them there.
    #[must_use]
    pub fn current_flash_layout(&self) -> Option<&'static GamingLayout> {
        self.current_record().and_then(flash_layout_of)
    }

    /// What the selected flash-bindings mouse holds, as the agent last read
    /// or wrote it, and where a write stands; `None` until read.
    #[must_use]
    pub fn current_flash_bindings(&self) -> Option<Arc<FlashBindingsState>> {
        let key = self.current_record()?.device_key();
        match self.pointer.reads.flash_bindings_load(&key)? {
            Load::Ready(reading) => Some(Arc::clone(reading)),
            _ => None,
        }
    }

    /// Read the selected flash-bindings mouse again once the agent has had
    /// time to take a binding change, which it then writes to the flash; the
    /// read repeats itself while that write is queued or running.
    pub(crate) fn refresh_flash_bindings_later(cx: &mut App) {
        const WAITS: [Duration; 2] = [Duration::from_millis(500), Duration::from_millis(1500)];
        Self::update(cx, |state, cx| {
            let Some(key) = state
                .current_record()
                .filter(|_| state.current_flash_layout().is_some())
                .map(DeviceRecord::device_key)
            else {
                return;
            };
            cx.spawn(async move |state, cx| {
                for wait in WAITS {
                    cx.background_executor().timer(wait).await;
                    state
                        .update(cx, |state, _| {
                            state.pointer.reads.refresh_flash_bindings(&key);
                        })
                        .ok();
                }
            })
            .detach();
        });
    }

    /// Whether an edit can reach the selected flash mouse now: it is online
    /// on a route (see [`DeviceRecord::addressable_route`]). A sleeping
    /// G700 keeps its receiver route and its last reading.
    #[must_use]
    pub fn current_flash_profiles_reachable(&self) -> bool {
        self.current_record()
            .is_some_and(|record| record.addressable_route().is_some())
    }

    /// Whether the selected mouse keeps its settings in flash profiles
    /// OpenLogi edits (the G700).
    #[must_use]
    pub fn current_flash_profiles_supported(&self) -> bool {
        self.current_flash_layout().is_some()
    }

    #[must_use]
    pub fn current_flash_profiles_load(&self) -> FlashProfilesLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.flash_profiles_load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    /// The selected flash mouse's profiles as last read, if they were.
    #[must_use]
    pub fn current_flash_profiles(&self) -> Option<Arc<FlashProfiles>> {
        match self.current_flash_profiles_load() {
            Load::Ready(reading) => Some(reading),
            _ => None,
        }
    }

    /// Read the selected flash mouse's profiles again — the "click to retry"
    /// affordance on a failed reading.
    pub(crate) fn retry_flash_profiles_read(&mut self, key: &DeviceKey) -> StateEvents {
        self.pointer.reads.refresh_flash_profiles(key);
        StateEvent::OnboardChanged(key.clone()).into()
    }

    /// Why the agent refused the last profile edit asked of the selected
    /// flash mouse.
    #[must_use]
    pub fn current_flash_edit_refusal(&self) -> Option<&str> {
        let key = self.current_record()?.device_key();
        self.pointer.flash_edits.get(&key)?.refusal()
    }

    /// Whether a profile edit of the selected flash mouse is in flight, so
    /// no other is offered.
    #[must_use]
    pub fn current_flash_edit_busy(&self) -> bool {
        self.current_record().is_some_and(|record| {
            self.pointer
                .flash_edits
                .get(&record.device_key())
                .is_some_and(super::flash_edit::FlashEdits::busy)
        })
    }

    /// The DPI presets the selected flash mouse plays: its played profile's
    /// modes, in order. `None` for any other device, whose presets live in
    /// configuration.
    #[must_use]
    pub(crate) fn current_flash_dpi_modes(&self) -> Option<Vec<Dpi>> {
        if !self.current_flash_profiles_supported() {
            return None;
        }
        Some(
            self.current_flash_profiles()
                .and_then(|profiles| {
                    profiles
                        .active
                        .as_ref()
                        .map(openlogi_core::hid::FlashProfileSettings::enabled_dpi_modes)
                })
                .unwrap_or_default(),
        )
    }

    /// How many DPI modes the selected flash mouse's played profile holds:
    /// none while its profiles are unread, failed, or it plays its factory
    /// profile, which no edit reaches. `None` for any other device, whose
    /// presets live in configuration.
    #[must_use]
    pub(crate) fn current_flash_dpi_slots(&self) -> Option<usize> {
        if !self.current_flash_profiles_supported() {
            return None;
        }
        Some(
            self.current_flash_profiles()
                .and_then(|profiles| Some(profiles.active.as_ref()?.dpi_modes.len()))
                .unwrap_or(0),
        )
    }

    /// Ask the agent to apply `edit` to the selected flash mouse, then read
    /// its profiles again as the edit lands: once the answer is in, and again
    /// while a flash write it queued runs.
    pub(crate) fn edit_flash_profiles(cx: &mut App, edit: FlashProfileEdit) {
        Self::update(cx, |state, cx| {
            let Some((key, route)) = state
                .current_record()
                .filter(|_| state.current_flash_profiles_supported())
                .and_then(|record| {
                    Some((record.device_key(), record.addressable_route()?.clone()))
                })
            else {
                debug!("no reachable flash mouse selected — profile edit dropped");
                return;
            };
            // A copy takes its source's OpenLogi bindings once it lands.
            let copy = match &edit {
                FlashProfileEdit::Duplicate(profile) => state
                    .current_flash_profiles()
                    .and_then(|profiles| PendingCopy::of(&profiles, *profile)),
                _ => None,
            };
            let edits = state.pointer.flash_edits.entry(key.clone()).or_default();
            let begun = if matches!(edit, FlashProfileEdit::DpiModes(_)) {
                edits.begin_modes()
            } else {
                edits.begin(copy)
            };
            let Some(attempt) = begun else {
                debug!("a profile edit is in flight — this one dropped");
                return;
            };
            let (reply, answer) = tokio::sync::oneshot::channel();
            if !state.send_ipc(crate::services::ipc::EditFlashProfiles { route, edit, reply }) {
                if let Some(edits) = state.pointer.flash_edits.get_mut(&key) {
                    edits.answered(
                        attempt,
                        Err(openlogi_core::hid::WriteError::AgentUnavailable.to_string()),
                    );
                }
                cx.emit(StateEvent::OnboardChanged(key));
                return;
            }
            cx.spawn(async move |state, cx| {
                let result = answer
                    .await
                    .unwrap_or(Err(openlogi_core::hid::WriteError::AgentUnavailable));
                state
                    .update(cx, |state, cx| {
                        if let Err(error) = &result {
                            warn!(%error, "the agent refused a profile edit");
                        }
                        if let Some(edits) = state.pointer.flash_edits.get_mut(&key) {
                            edits.answered(attempt, result.map_err(|error| error.to_string()));
                        }
                        let reads = &mut state.pointer.reads;
                        reads.refresh_flash_profiles(&key);
                        reads.refresh_flash_bindings(&key);
                        cx.emit(StateEvent::OnboardChanged(key));
                    })
                    .ok();
            })
            .detach();
        });
    }

    /// Make the profile on `page`, which the flash mouse `key` was just
    /// found playing, the one whose bindings the Buttons panel edits
    /// ([`openlogi_core::config::Config::select_flash_profile`]). Returns
    /// whether the edited profile changed.
    pub(crate) fn follow_flash_profile(&mut self, key: &DeviceKey, page: u8) -> bool {
        let Some(config_key) = self.flash_config_key(key) else {
            return false;
        };
        let selected = self
            .config
            .devices
            .get(&config_key)
            .and_then(|device| device.flash_page);
        if selected == Some(page) {
            return false;
        }
        self.config
            .edit(|config| config.select_flash_profile(&config_key, page));
        self.refresh_binding_projections();
        self.persist_and_reload("flash profile selection");
        true
    }

    /// Give a profile copy that landed, as `profiles` — a completed reading
    /// of the mouse `key`, taken at `read_at` — shows it, the OpenLogi
    /// bindings of the profile it copied. A copy whose write failed is
    /// forgotten; one still writing waits.
    pub(crate) fn settle_flash_copy(
        &mut self,
        key: &DeviceKey,
        profiles: &FlashProfiles,
        read_at: swr_core::Instant,
    ) {
        let Some(landed) = self
            .pointer
            .flash_edits
            .entry(key.clone())
            .or_default()
            .reading(profiles, read_at)
        else {
            return;
        };
        let (from, to) = (landed.from, landed.to);
        let Some(config_key) = self.flash_config_key(key) else {
            return;
        };
        if self
            .config
            .edit(|config| config.copy_flash_profile(&config_key, from, to))
        {
            self.persist_and_reload("flash profile copy");
        }
    }

    /// Whether the flash mouse `key` waits for a reading of DPI modes the
    /// agent queued: its profiles are read again until one shows them.
    #[must_use]
    pub(crate) fn flash_modes_awaited(&self, key: &DeviceKey) -> bool {
        self.pointer
            .flash_edits
            .get(key)
            .is_some_and(super::flash_edit::FlashEdits::awaits_modes)
    }

    /// The flash mouse `key` took a DPI the agent saves to its played
    /// profile: its DPI modes are read again, and no preset change is built
    /// on the old ones until a reading shows the save.
    pub(super) fn flash_dpi_saved(&mut self, key: &DeviceKey) {
        if self.devices.record(key).and_then(flash_layout_of).is_none() {
            return;
        }
        self.pointer
            .flash_edits
            .entry(key.clone())
            .or_default()
            .dpi_saved();
        self.pointer.reads.refresh_flash_profiles(key);
    }

    /// The agent left: a copy it queued is decided by the next idle reading
    /// (see [`super::flash_edit::FlashEdits::agent_left`]).
    pub(super) fn agent_left_flash_edits(&mut self) {
        for edits in self.pointer.flash_edits.values_mut() {
            edits.agent_left();
        }
    }

    /// Read again the profiles of each flash mouse an edit still waits on,
    /// once an agent answers again: the reading that decides it.
    pub(super) fn reread_awaited_flash_profiles(&mut self) {
        let awaited: Vec<DeviceKey> = self
            .pointer
            .flash_edits
            .iter()
            .filter(|(_, edits)| edits.busy())
            .map(|(key, _)| key.clone())
            .collect();
        for key in awaited {
            self.pointer.reads.refresh_flash_profiles(&key);
        }
    }

    /// The configuration key of the flash mouse `key`, when settings may be
    /// stored for it.
    fn flash_config_key(&self, key: &DeviceKey) -> Option<String> {
        self.devices
            .record(key)
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_owned)
    }

    pub(super) fn load_current_flash_profiles(&mut self, cx: &mut gpui::Context<Self>) {
        if !self.current_flash_profiles_supported() {
            return;
        }
        let Some((key, route)) = self
            .current_record()
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        self.pointer
            .reads
            .ensure_flash_profiles(key, route, self.ipc_sender(), cx);
    }

    #[must_use]
    pub fn current_onboard_load(&self) -> OnboardLoad {
        self.current_record()
            .and_then(|record| self.pointer.reads.onboard_load(&record.device_key()))
            .cloned()
            .unwrap_or_default()
    }

    #[must_use]
    pub fn current_onboard_memory(&self) -> Option<OnboardMemory> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?;
        self.config
            .effective_onboard_memory(key, self.current_gaming_layout())
    }

    /// Who controls the mouse now, which is not always who config asked for:
    /// a host setup the mouse rejected leaves it on its own profile.
    #[must_use]
    pub fn current_onboard_active(&self) -> Option<OnboardMemory> {
        let reading = match self.current_onboard_load() {
            Load::Ready(reading) => Some(reading),
            _ => None,
        };
        active_memory(reading.as_deref(), self.current_onboard_memory())
    }

    /// Whether a G-series mouse's stored profile owns its report rate: its
    /// `0x8060` takes a write only while OpenLogi controls the mouse.
    #[must_use]
    pub fn current_report_rate_locked(&self) -> bool {
        self.current_onboard_supported()
            && self.current_onboard_active() != Some(OnboardMemory::Off)
    }

    pub fn commit_onboard_memory(&mut self, memory: OnboardMemory) -> StateEvents {
        let events = self.for_current_device(StateEvent::OnboardChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        self.config
            .edit(|config| config.set_onboard_memory(&key, Some(memory)));
        self.persist_and_reload("onboard memory");
        events
    }

    /// Re-read the active G-series mouse now and once more after the agent has
    /// settled, for a change made outside the Pointer tab: a binding edit can
    /// move the mouse in or out of host mode.
    pub(crate) fn refresh_onboard(cx: &mut App) {
        let supported = Self::update(cx, |state, _| {
            let key = state
                .current_record()
                .filter(|_| state.current_onboard_supported())
                .map(DeviceRecord::device_key)?;
            state.pointer.reads.refresh_onboard(&key);
            Some(())
        });
        if supported.is_some() {
            Self::refresh_onboard_later(cx);
        }
    }

    /// Re-read the active mouse while the agent applies a change: early for
    /// the usual case, and again once it has had time to settle.
    pub(crate) fn refresh_onboard_later(cx: &mut App) {
        const WAITS: [Duration; 2] = [Duration::from_millis(700), Duration::from_millis(1300)];
        Self::update(cx, |state, cx| {
            let Some(key) = state.current_record().map(DeviceRecord::device_key) else {
                return;
            };
            cx.spawn(async move |state, cx| {
                for wait in WAITS {
                    cx.background_executor().timer(wait).await;
                    state
                        .update(cx, |state, _| {
                            state.pointer.reads.refresh_onboard(&key);
                            // A profile switch also changes the DPI and report rate.
                            state.pointer.reads.retry_dpi(&key);
                            state.pointer.reads.retry_report_rate(&key);
                        })
                        .ok();
                }
            })
            .detach();
        });
    }

    pub(super) fn load_current_flash_bindings(&mut self, cx: &mut gpui::Context<Self>) {
        if self.current_flash_layout().is_none() {
            return;
        }
        let Some((key, route)) = self
            .current_record()
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        self.pointer
            .reads
            .ensure_flash_bindings(key, route, self.ipc_sender(), cx);
    }

    pub(super) fn load_current_onboard(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| {
                record
                    .capabilities
                    .is_some_and(|capabilities| capabilities.onboard_profiles)
            })
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        self.pointer
            .reads
            .ensure_onboard(key, route, self.ipc_sender(), cx);
    }
}

/// The mode the mouse reports, or `requested` until it has been read.
fn active_memory(
    reading: Option<&OnboardState>,
    requested: Option<OnboardMemory>,
) -> Option<OnboardMemory> {
    reading
        .map(|reading| match (reading.mode, reading.active_profile) {
            (OnboardMode::Onboard, Some(index)) => OnboardMemory::Profile(index),
            _ => OnboardMemory::Off,
        })
        .or(requested)
}

/// The binding layout of `record`'s mouse when its flash holds its bindings.
fn flash_layout_of(record: &DeviceRecord) -> Option<&'static GamingLayout> {
    GamingButtons::for_device(&record.model_key, record.capabilities.as_ref())
        .and_then(GamingButtons::flash_layout)
}

#[cfg(test)]
mod tests {
    use openlogi_core::hid::ProfileIndex;

    use super::*;

    fn profile(index: u8) -> ProfileIndex {
        ProfileIndex::new(index).unwrap()
    }

    fn reading(mode: OnboardMode, active_profile: Option<ProfileIndex>) -> OnboardState {
        OnboardState {
            mode,
            active_profile,
            profiles: Vec::new(),
        }
    }

    /// Host mode was requested, but the mouse rejected it and is back on a
    /// profile: the card must not claim OpenLogi is in control.
    #[test]
    fn the_mouse_reading_wins_over_the_requested_mode() {
        let on_profile = reading(OnboardMode::Onboard, Some(profile(5)));
        assert_eq!(
            active_memory(Some(&on_profile), Some(OnboardMemory::Off)),
            Some(OnboardMemory::Profile(profile(5)))
        );
        let in_host = reading(OnboardMode::Host, None);
        assert_eq!(
            active_memory(Some(&in_host), Some(OnboardMemory::Profile(profile(1)))),
            Some(OnboardMemory::Off)
        );
    }

    #[test]
    fn the_requested_mode_stands_in_until_the_mouse_is_read() {
        assert_eq!(
            active_memory(None, Some(OnboardMemory::Profile(profile(2)))),
            Some(OnboardMemory::Profile(profile(2)))
        );
        assert_eq!(active_memory(None, None), None);
    }
}
