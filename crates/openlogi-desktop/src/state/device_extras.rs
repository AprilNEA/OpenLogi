//! G HUB parity state: firmware reads, RGB lighting info/power config,
//! DPI shift preset marker, DPI LED always-on, Game Mode (`0x4522`), and
//! headset equalizer (`0x8310`).

use std::collections::BTreeMap;

use openlogi_core::binding::GamingLayout;
use openlogi_core::hid::{
    DeviceLightingInfo, DeviceRoute, Dpi, EqualizerState, FirmwareEntry, LightingPowerConfig,
};
use tokio::sync::oneshot;

use super::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::Load;
use super::{AppState, StateEvent};

/// Default DPI presets restored when a mouse has no dumped gaming layout.
const FALLBACK_DPI_PRESETS: [u16; 4] = [400, 800, 1600, 3200];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ExtrasReadKind {
    Firmware,
    LightingInfo,
    Equalizer,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ReadFlight {
    id: u64,
    route: DeviceRoute,
}

/// Generation/route ledger rejecting late read replies after reconnects,
/// route changes, or superseded retries.
#[derive(Default)]
pub(super) struct ExtrasReadFlights {
    next_id: u64,
    active: BTreeMap<(ExtrasReadKind, DeviceKey), ReadFlight>,
}

impl ExtrasReadFlights {
    fn begin(&mut self, kind: ExtrasReadKind, key: &DeviceKey, route: &DeviceRoute) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        self.active.insert(
            (kind, key.clone()),
            ReadFlight {
                id,
                route: route.clone(),
            },
        );
        id
    }

    fn is_current(
        &self,
        kind: ExtrasReadKind,
        key: &DeviceKey,
        id: u64,
        route: &DeviceRoute,
        live_route: Option<&DeviceRoute>,
    ) -> bool {
        live_route == Some(route)
            && self
                .active
                .get(&(kind, key.clone()))
                .is_some_and(|flight| flight.id == id && flight.route == *route)
    }

    pub(super) fn invalidate_device(&mut self, key: &DeviceKey) {
        self.active.retain(|(_, k), _| k != key);
    }

    pub(super) fn retain_present(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.active.retain(|(_, k), _| keep(k.as_str()));
    }
}

impl AppState {
    fn live_route_for(&self, key: &DeviceKey) -> Option<&DeviceRoute> {
        self.devices
            .records
            .iter()
            .find(|r| r.device_key() == *key && r.is_online())
            .and_then(|r| r.route.as_ref())
    }

    // ---- Firmware (`0x0003`) ------------------------------------------------

    #[must_use]
    pub fn current_firmware_load(&self) -> Load<Vec<FirmwareEntry>> {
        self.current_record()
            .and_then(|record| self.firmware_cache.get(&record.device_key()))
            .cloned()
            .unwrap_or(Load::Unknown)
    }

    pub(super) fn load_current_firmware(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        if !matches!(
            self.firmware_cache.get(&key),
            None | Some(Load::Unknown | Load::Failed(_))
        ) {
            return;
        }
        let flight = self
            .extras_reads
            .begin(ExtrasReadKind::Firmware, &key, &route);
        self.firmware_cache.insert(key.clone(), Load::Loading);
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::ReadFirmware {
            route: route.clone(),
            reply,
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
                if !state.extras_reads.is_current(
                    ExtrasReadKind::Firmware,
                    &key,
                    flight,
                    &route,
                    state.live_route_for(&key),
                ) {
                    return;
                }
                let next = match result {
                    Some(Ok(entries)) => Load::Ready(entries),
                    Some(Err(err)) => Load::Failed(err.to_string()),
                    None => Load::Failed("agent unavailable".to_string()),
                };
                state.firmware_cache.insert(key.clone(), next);
                cx.emit(StateEvent::DeviceConfigChanged(key));
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Lighting info (`0x8070` / `0x8071`) --------------------------------

    #[must_use]
    pub fn current_lighting_info_load(&self) -> Load<DeviceLightingInfo> {
        self.current_record()
            .and_then(|record| self.lighting_info_cache.get(&record.device_key()))
            .cloned()
            .unwrap_or(Load::Unknown)
    }

    pub(super) fn load_current_lighting_info(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| {
                record
                    .capabilities
                    .is_some_and(|caps| caps.lighting || caps.color_led_nv || caps.rgb_power_config)
            })
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        if !matches!(
            self.lighting_info_cache.get(&key),
            None | Some(Load::Unknown | Load::Failed(_))
        ) {
            return;
        }
        let flight = self
            .extras_reads
            .begin(ExtrasReadKind::LightingInfo, &key, &route);
        self.lighting_info_cache.insert(key.clone(), Load::Loading);
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::ReadLightingInfo {
            route: route.clone(),
            reply,
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
                if !state.extras_reads.is_current(
                    ExtrasReadKind::LightingInfo,
                    &key,
                    flight,
                    &route,
                    state.live_route_for(&key),
                ) {
                    return;
                }
                let next = match result {
                    Some(Ok(info)) => {
                        if let Some(enabled) = info.startup_effect {
                            state.startup_effect_state.insert(key.clone(), enabled);
                        }
                        if let Some(power) = info.power_config {
                            state.power_config_state.insert(key.clone(), power);
                        }
                        Load::Ready(info)
                    }
                    Some(Err(err)) => Load::Failed(err.to_string()),
                    None => Load::Failed("agent unavailable".to_string()),
                };
                state.lighting_info_cache.insert(key.clone(), next);
                cx.emit(StateEvent::LightingChanged(key.clone()));
                cx.emit(StateEvent::DeviceConfigChanged(key));
                cx.notify();
            });
        })
        .detach();
    }

    // ---- Startup effect (`0x8070` NV) & inactivity timeouts (`0x8071`) ------

    #[must_use]
    pub fn current_startup_effect(&self) -> bool {
        self.current_record()
            .and_then(|r| self.startup_effect_state.get(&r.device_key()).copied())
            .unwrap_or(true)
    }

    pub fn commit_startup_effect(
        &mut self,
        enabled: bool,
        cx: &mut gpui::Context<Self>,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some(record) = self.current_record() else {
            return events;
        };
        let key = record.device_key();
        let Some(route) = record.route.clone() else {
            return events;
        };
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::SetStartupEffect {
            route: route.clone(),
            enabled,
            reply,
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
                if state.live_route_for(&key) != Some(&route) {
                    return;
                }
                if matches!(result, Some(Ok(()))) {
                    state.startup_effect_state.insert(key.clone(), enabled);
                } else {
                    state.lighting_info_cache.remove(&key);
                    state.load_current_lighting_info(cx);
                }
                cx.emit(StateEvent::DeviceConfigChanged(key));
                cx.notify();
            });
        })
        .detach();
        events
    }

    #[must_use]
    pub fn current_lighting_power_config(&self) -> LightingPowerConfig {
        let Some(record) = self.current_record() else {
            return LightingPowerConfig {
                dim_after_secs: 0,
                off_after_secs: 0,
            };
        };
        if let Some(live) = self.power_config_state.get(&record.device_key()).copied() {
            return live;
        }
        if let Some(saved) = record
            .persistent_config_key()
            .and_then(|k| self.config.lighting_power_config(k))
        {
            return saved;
        }
        if record
            .capabilities
            .is_some_and(|caps| caps.rgb_power_config)
        {
            LightingPowerConfig {
                dim_after_secs: 600,
                off_after_secs: 900,
            }
        } else {
            LightingPowerConfig {
                dim_after_secs: 0,
                off_after_secs: 0,
            }
        }
    }

    pub fn commit_lighting_power_config(
        &mut self,
        config: LightingPowerConfig,
        cx: &mut gpui::Context<Self>,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some(record) = self.current_record() else {
            return events;
        };
        let key = record.device_key();
        let persistent_key = record.persistent_config_key().map(str::to_string);
        let has_hw_power_config = record
            .capabilities
            .is_some_and(|caps| caps.rgb_power_config);
        let route = record.route.clone();

        if let Some(config_key) = persistent_key {
            self.config
                .edit(|cfg| cfg.set_lighting_power_config(&config_key, Some(config)));
            if !self.persist_and_reload("inactivity lighting") {
                return events;
            }
        }

        if !has_hw_power_config {
            self.power_config_state.insert(key, config);
            return events;
        }

        let Some(route) = route else {
            return events;
        };
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::SetLightingPowerConfig {
            route: route.clone(),
            config,
            reply,
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
                if state.live_route_for(&key) != Some(&route) {
                    return;
                }
                if matches!(result, Some(Ok(()))) {
                    state.power_config_state.insert(key.clone(), config);
                } else {
                    state.lighting_info_cache.remove(&key);
                    state.load_current_lighting_info(cx);
                }
                cx.emit(StateEvent::DeviceConfigChanged(key));
                cx.notify();
            });
        })
        .detach();
        events
    }

    // ---- DPI shift preset & restore defaults --------------------------------

    #[must_use]
    pub fn current_dpi_shift_preset(&self) -> Option<Dpi> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?;
        self.config.dpi_shift_preset(key)
    }

    pub fn commit_dpi_shift_preset(&mut self, preset: Option<Dpi>) -> StateEvents {
        let events = self.for_current_device(StateEvent::DpiChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        self.config
            .edit(|config| config.set_dpi_shift_preset(&key, preset));
        self.persist_and_reload("DPI shift preset");
        events
    }

    pub fn restore_default_dpi_presets(&mut self) -> StateEvents {
        let defaults: Vec<Dpi> = self
            .current_record()
            .and_then(|r| GamingLayout::for_model_key(&r.model_key))
            .map_or_else(
                || FALLBACK_DPI_PRESETS.into_iter().map(Dpi::new).collect(),
                |layout| {
                    layout
                        .stock_dpi_presets
                        .iter()
                        .copied()
                        .map(Dpi::new)
                        .collect()
                },
            );
        if let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        {
            self.config
                .edit(|config| config.set_dpi_shift_preset(&key, None));
        }
        self.commit_dpi_presets(defaults)
    }

    // ---- DPI LED always-on (`0x1300`) ---------------------------------------

    #[must_use]
    pub fn current_dpi_led_always_on(&self) -> bool {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .and_then(|key| self.config.dpi_led_always_on(key))
            .unwrap_or(false)
    }

    pub fn commit_dpi_led_always_on(&mut self, always_on: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some(record) = self.current_record() else {
            return events;
        };
        let key = record.persistent_config_key().map(str::to_string);
        let route = record.route.clone();
        if let Some(key) = key {
            self.config
                .edit(|config| config.set_dpi_led_always_on(&key, Some(always_on)));
            if !self.persist_and_reload("DPI LED always on") {
                return events;
            }
        }
        if let Some(route) = route {
            self.send_ipc(crate::services::ipc::SetDpiLed {
                route,
                on: always_on,
            });
        }
        events
    }

    // ---- Game Mode (`0x4522 DisableKeysByUsage`) ----------------------------

    #[must_use]
    pub fn current_game_mode_disabled_usages(&self) -> Vec<u8> {
        self.current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map_or_default(|key| self.config.game_mode_disabled_usages(key))
    }

    pub fn commit_game_mode_usage(&mut self, usage: u8, disabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some(record) = self.current_record() else {
            return events;
        };
        let key = record.persistent_config_key().map(str::to_string);
        let route = record.route.clone();
        let mut usages = key
            .as_deref()
            .map_or_default(|k| self.config.game_mode_disabled_usages(k));
        if disabled {
            if !usages.contains(&usage) {
                usages.push(usage);
            }
        } else {
            usages.retain(|&u| u != usage);
        }
        usages.sort_unstable();
        usages.dedup();
        if let Some(key) = key {
            self.config
                .edit(|config| config.set_game_mode_disabled_usages(&key, usages.clone()));
            if !self.persist_and_reload("game mode disabled usages") {
                return events;
            }
        }
        if let Some(route) = route {
            self.send_ipc(crate::services::ipc::SetDisabledUsages { route, usages });
        }
        events
    }

    // ---- Equalizer & hardware mic noise reduction (`0x8310`) ----------------

    #[must_use]
    pub fn current_equalizer_supported(&self) -> bool {
        self.current_record()
            .is_some_and(|r| r.capabilities.is_some_and(|caps| caps.equalizer))
    }

    #[must_use]
    pub fn current_equalizer_load(&self) -> Load<EqualizerState> {
        self.current_record()
            .and_then(|record| self.equalizer_cache.get(&record.device_key()))
            .cloned()
            .unwrap_or(Load::Unknown)
    }

    pub(super) fn load_current_equalizer(&mut self, cx: &mut gpui::Context<Self>) {
        let Some((key, route)) = self
            .current_record()
            .filter(|record| record.is_online() && record.capabilities.is_some_and(|c| c.equalizer))
            .and_then(|record| Some((record.device_key(), record.route.clone()?)))
        else {
            return;
        };
        if !matches!(
            self.equalizer_cache.get(&key),
            None | Some(Load::Unknown | Load::Failed(_))
        ) {
            return;
        }
        self.start_equalizer_read(key, route, cx);
    }

    pub(crate) fn retry_equalizer_read(&mut self, key: &DeviceKey, cx: &mut gpui::Context<Self>) {
        let Some(route) = self.live_route_for(key).cloned() else {
            return;
        };
        self.start_equalizer_read(key.clone(), route, cx);
    }

    fn start_equalizer_read(
        &mut self,
        key: DeviceKey,
        route: DeviceRoute,
        cx: &mut gpui::Context<Self>,
    ) {
        let flight = self
            .extras_reads
            .begin(ExtrasReadKind::Equalizer, &key, &route);
        self.equalizer_cache.insert(key.clone(), Load::Loading);
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::ReadEqualizer {
            route: route.clone(),
            reply,
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
                if !state.extras_reads.is_current(
                    ExtrasReadKind::Equalizer,
                    &key,
                    flight,
                    &route,
                    state.live_route_for(&key),
                ) {
                    return;
                }
                let next = match result {
                    Some(Ok(eq)) => Load::Ready(eq),
                    Some(Err(err)) => Load::Failed(err.to_string()),
                    None => Load::Failed("agent unavailable".to_string()),
                };
                state.equalizer_cache.insert(key.clone(), next);
                cx.emit(StateEvent::EqualizerChanged(key));
                cx.notify();
            });
        })
        .detach();
    }

    pub fn commit_equalizer_gains(
        &mut self,
        gains: Vec<i8>,
        cx: &mut gpui::Context<Self>,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::EqualizerChanged);
        let Some(record) = self
            .current_record()
            .filter(|r| r.is_online() && r.capabilities.is_some_and(|c| c.equalizer))
        else {
            return events;
        };
        let key = record.device_key();
        let Some(route) = record.route.clone() else {
            return events;
        };
        let clamped = if let Some(Load::Ready(eq)) = self.equalizer_cache.get(&key) {
            eq.with_gains(&gains).gains()
        } else {
            gains
        };
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::SetEqualizerGains {
            route: route.clone(),
            gains: clamped,
            reply,
        });
        // Update `equalizer_cache` ONLY after the DAC confirms the gains; on
        // failure keep/refresh the real hardware reading instead of looking saved.
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
                if state.live_route_for(&key) != Some(&route) {
                    return;
                }
                match result {
                    Some(Ok(confirmed)) => {
                        if let Some(Load::Ready(eq)) = state.equalizer_cache.get_mut(&key) {
                            *eq = eq.with_gains(&confirmed);
                        }
                    }
                    _ => {
                        state.start_equalizer_read(key.clone(), route, cx);
                    }
                }
                cx.emit(StateEvent::EqualizerChanged(key));
                cx.notify();
            });
        })
        .detach();
        events
    }

    pub fn commit_mic_noise_reduction(
        &mut self,
        enabled: bool,
        cx: &mut gpui::Context<Self>,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::EqualizerChanged);
        let Some(record) = self
            .current_record()
            .filter(|r| r.is_online() && r.capabilities.is_some_and(|c| c.equalizer))
        else {
            return events;
        };
        let key = record.device_key();
        let Some(route) = record.route.clone() else {
            return events;
        };
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::SetMicNoiseReduction {
            route: route.clone(),
            enabled,
            reply,
        });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
                if state.live_route_for(&key) != Some(&route) {
                    return;
                }
                match result {
                    Some(Ok(confirmed)) => {
                        if let Some(Load::Ready(eq)) = state.equalizer_cache.get_mut(&key) {
                            eq.mic_noise_reduction = Some(confirmed);
                        }
                    }
                    _ => {
                        state.start_equalizer_read(key.clone(), route, cx);
                    }
                }
                cx.emit(StateEvent::EqualizerChanged(key));
                cx.notify();
            });
        })
        .detach();
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(slot: u8) -> DeviceRoute {
        DeviceRoute::Bolt {
            receiver_uid: "TEST".to_string(),
            slot,
        }
    }

    #[test]
    fn stale_read_replies_are_rejected_after_route_change_or_retry() {
        let mut flights = ExtrasReadFlights::default();
        let key = DeviceKey::from("unit:abc");
        let r1 = route(1);
        let r2 = route(2);

        let f1 = flights.begin(ExtrasReadKind::Equalizer, &key, &r1);
        assert!(flights.is_current(ExtrasReadKind::Equalizer, &key, f1, &r1, Some(&r1)));

        // Reconnect on slot 2 starts a newer read; old flight f1 must be rejected.
        flights.invalidate_device(&key);
        let f2 = flights.begin(ExtrasReadKind::Equalizer, &key, &r2);
        assert!(!flights.is_current(ExtrasReadKind::Equalizer, &key, f1, &r1, Some(&r2)));
        assert!(flights.is_current(ExtrasReadKind::Equalizer, &key, f2, &r2, Some(&r2)));
    }
}
