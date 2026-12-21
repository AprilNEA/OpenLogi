//! G HUB parity state: firmware reads, RGB lighting info/power config,
//! DPI shift preset marker, DPI LED always-on, Game Mode (`0x4522`), and
//! G-Key / M-Key layers (`0x8010` / `0x8020`).

use openlogi_core::binding::{Action, GamingLayout};
use openlogi_core::hid::{
    DeviceLightingInfo, Dpi, EqualizerState, FirmwareEntry, LightingPowerConfig, MKeyLayer,
};
use tokio::sync::oneshot;

use super::DeviceKey;
use super::devices::DeviceRecord;
use super::events::StateEvents;
use super::load::Load;
use super::{AppState, StateEvent};

/// Default DPI presets restored when a mouse has no dumped gaming layout.
const FALLBACK_DPI_PRESETS: [u16; 4] = [400, 800, 1600, 3200];

impl AppState {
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
        self.firmware_cache.insert(key.clone(), Load::Loading);
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::ReadFirmware { route, reply });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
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
        self.lighting_info_cache.insert(key.clone(), Load::Loading);
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::ReadLightingInfo { route, reply });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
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

    pub fn commit_startup_effect(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some(record) = self.current_record() else {
            return events;
        };
        let key = record.device_key();
        let route = record.route.clone();
        self.startup_effect_state.insert(key, enabled);
        if let Some(route) = route {
            self.send_ipc(crate::services::ipc::SetStartupEffect { route, enabled });
        }
        events
    }

    #[must_use]
    pub fn current_lighting_power_config(&self) -> LightingPowerConfig {
        self.current_record()
            .and_then(|r| self.power_config_state.get(&r.device_key()).copied())
            .unwrap_or(LightingPowerConfig {
                dim_after_secs: 600,
                off_after_secs: 900,
            })
    }

    pub fn commit_lighting_power_config(&mut self, config: LightingPowerConfig) -> StateEvents {
        let events = self.for_current_device(StateEvent::DeviceConfigChanged);
        let Some(record) = self.current_record() else {
            return events;
        };
        let key = record.device_key();
        let route = record.route.clone();
        self.power_config_state.insert(key, config);
        if let Some(route) = route {
            self.send_ipc(crate::services::ipc::SetLightingPowerConfig { route, config });
        }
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
            self.persist_and_reload("DPI LED always on");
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
            self.persist_and_reload("game mode disabled usages");
        }
        if let Some(route) = route {
            self.send_ipc(crate::services::ipc::SetDisabledUsages { route, usages });
        }
        events
    }

    // ---- G-Keys (`0x8010`) & M-Key layers (`0x8020`) ------------------------

    #[must_use]
    pub fn current_mkey_layer(&self) -> MKeyLayer {
        self.current_record()
            .and_then(|r| self.active_mkey_layer.get(&r.device_key()).copied())
            .unwrap_or(MKeyLayer::M1)
    }

    pub fn commit_mkey_layer(&mut self, layer: MKeyLayer) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(record) = self.current_record() else {
            return events;
        };
        let key = record.device_key();
        let route = record.route.clone();
        let caps_mkeys = record.capabilities.is_some_and(|c| c.mkeys);
        self.active_mkey_layer.insert(key, layer);
        if caps_mkeys && let Some(route) = route {
            self.send_ipc(crate::services::ipc::SetMKeyState {
                route,
                mask: layer.led_mask(),
            });
        }
        events
    }

    #[must_use]
    pub fn current_gkey_binding(&self, layer: MKeyLayer, index: u8) -> Option<Action> {
        let key = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)?;
        self.config.gkey_binding(key, layer, index).cloned()
    }

    pub fn commit_gkey_binding(
        &mut self,
        layer: MKeyLayer,
        index: u8,
        action: Option<Action>,
    ) -> StateEvents {
        let events = self.for_current_device(StateEvent::BindingsChanged);
        let Some(key) = self
            .current_record()
            .and_then(DeviceRecord::persistent_config_key)
            .map(str::to_string)
        else {
            return events;
        };
        self.config
            .edit(|config| config.set_gkey_binding(&key, layer, index, action));
        self.persist_and_reload("g-key binding");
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
            .filter(|record| record.online && record.capabilities.is_some_and(|c| c.equalizer))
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
        let Some(route) = self
            .devices
            .records
            .iter()
            .find(|r| r.device_key() == *key && r.online)
            .and_then(|r| r.route.clone())
        else {
            return;
        };
        self.start_equalizer_read(key.clone(), route, cx);
    }

    fn start_equalizer_read(
        &mut self,
        key: DeviceKey,
        route: openlogi_core::hid::DeviceRoute,
        cx: &mut gpui::Context<Self>,
    ) {
        self.equalizer_cache.insert(key.clone(), Load::Loading);
        let (reply, rx) = oneshot::channel();
        self.send_ipc(crate::services::ipc::ReadEqualizer { route, reply });
        cx.spawn(async move |this, cx| {
            let result = rx.await.ok();
            let _ = this.update(cx, |state, cx| {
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

    pub fn commit_equalizer_gains(&mut self, gains: Vec<i8>) -> StateEvents {
        let events = self.for_current_device(StateEvent::EqualizerChanged);
        let Some(record) = self
            .current_record()
            .filter(|r| r.online && r.capabilities.is_some_and(|c| c.equalizer))
        else {
            return events;
        };
        let key = record.device_key();
        let Some(route) = record.route.clone() else {
            return events;
        };
        let clamped = if let Some(Load::Ready(eq)) = self.equalizer_cache.get_mut(&key) {
            let next = eq.with_gains(&gains);
            let clamped = next.gains();
            *eq = next;
            clamped
        } else {
            gains
        };
        self.send_ipc(crate::services::ipc::SetEqualizerGains {
            route,
            gains: clamped,
        });
        events
    }

    pub fn commit_mic_noise_reduction(&mut self, enabled: bool) -> StateEvents {
        let events = self.for_current_device(StateEvent::EqualizerChanged);
        let Some(record) = self
            .current_record()
            .filter(|r| r.online && r.capabilities.is_some_and(|c| c.equalizer))
        else {
            return events;
        };
        let key = record.device_key();
        let Some(route) = record.route.clone() else {
            return events;
        };
        if let Some(Load::Ready(eq)) = self.equalizer_cache.get_mut(&key) {
            eq.mic_noise_reduction = Some(enabled);
        }
        self.send_ipc(crate::services::ipc::SetMicNoiseReduction { route, enabled });
        events
    }
}
