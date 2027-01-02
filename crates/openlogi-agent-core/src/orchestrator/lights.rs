//! The online standalone lights: what they report about themselves, their
//! camera-linked power, and the writes a config change causes.
//!
//! A light reached over HID++ `0x1990` is watched by
//! [`crate::watchers::light`]. Its state is published for the GUI, and a
//! value changed on the light itself — its buttons or another program —
//! stands in for the saved value until the GUI saves it. Logi Options+ makes
//! such a change the new setting, so a reconnect or an unrelated save must
//! not undo it.

use std::collections::{BTreeMap, HashMap};

use openlogi_core::config::{Config, ConfigKey, ConfigRevision, LightSettings};
use openlogi_core::device::{ChangedOnLight, LightCapabilities, LightState};
use openlogi_core::hid::WriteError;
use openlogi_hid::{
    DeviceRoute, LightChange, LightCommand, LightControls, commands_for_light_settings,
    litra_model_for_route,
};
use openlogi_ipc::{ChosenLight, ObservedLight, SavedConfig};
use tokio::sync::Mutex;
use tracing::{debug, info, warn};

use super::{AgentDevice, Orchestrator};
use crate::hardware::HardwareContext;
use crate::watchers::light::WatchedLight;

/// Keeps the light's config key, so a failed write puts the change back even
/// when the light went offline during the write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenLightChange {
    /// Config key of the light the change was taken from.
    pub key: ConfigKey,
    /// The values taken.
    pub changed: ChangedOnLight,
}

/// The orchestrator tracks every write, even one that took no change, until
/// [`Orchestrator::light_written`] or [`Orchestrator::light_write_failed`]
/// settles the write. A newer physical change or a successful overlapping write
/// retires the claim before its answer arrives.
#[derive(Debug, PartialEq, Eq)]
#[must_use = "settle the write with `light_written` or `light_write_failed`"]
pub struct LightWriteClaim(u64);

/// A write still owns its control even when it took no physical change.
#[derive(Debug)]
pub(super) struct PendingLightWrite {
    taken: TakenLightChange,
    control: LightControls,
}

impl PendingLightWrite {
    fn touches(&self, key: &ConfigKey, controls: LightControls) -> bool {
        self.taken.key == *key
            && ((self.control.power && controls.power)
                || (self.control.brightness && controls.brightness)
                || (self.control.temperature && controls.temperature))
    }
}

#[derive(Debug, PartialEq)]
pub(super) struct LightWrite {
    pub(super) route: DeviceRoute,
    pub(super) light: LightSettings,
    pub(super) capabilities: LightCapabilities,
}

/// What the agent knows of the online lights beyond their saved settings.
#[derive(Default)]
pub(super) struct Lights {
    /// `None` means the macOS watcher has not produced its first usable observation
    /// yet.
    camera_active: Option<bool>,
    /// A camera-use transition clears these transient choices; they are never
    /// written to the config.
    pub(super) manual_power: BTreeMap<ConfigKey, bool>,
    states: BTreeMap<ConfigKey, (DeviceRoute, LightState)>,
    /// Stand in for the saved values until a save or a GUI write of that control
    /// replaces them.
    pub(super) changed_on_light: BTreeMap<ConfigKey, ChangedOnLight>,
    /// A reload replaces these as it replaces the changes above, and a failed write
    /// puts back what is left. A write whose RPC is cancelled before it settles
    /// leaves its claim here; it is never put back.
    pub(super) writes: BTreeMap<u64, PendingLightWrite>,
    next_write: u64,
}

impl Orchestrator {
    pub(super) fn watched_lights(&self) -> Vec<WatchedLight> {
        self.online_lights()
            .filter(|(_, route, _)| litra_model_for_route(route).is_some())
            .map(|(_, route, _)| WatchedLight {
                route: route.clone(),
            })
            .collect()
    }

    /// Record what a watched light read as its watch began.
    pub fn light_read(&mut self, route: &DeviceRoute, state: LightState) {
        let Some(key) = self.online_light_key(route) else {
            return;
        };
        self.lights.states.insert(key, (route.clone(), state));
        self.publish_lights();
    }

    /// The power of a camera-linked light is kept as a manual choice, as the GUI's
    /// power switch keeps it, so the next camera transition still applies.
    pub fn light_changed(&mut self, route: &DeviceRoute, change: LightChange) {
        let Some(key) = self.online_light_key(route) else {
            return;
        };
        let LightChange { state, on_light } = change;
        self.lights
            .writes
            .retain(|_, write| !write.touches(&key, on_light));
        self.lights
            .states
            .insert(key.clone(), (route.clone(), state));
        let camera_linked = self
            .config
            .device(&key)
            .light
            .is_some_and(|light| light.auto_camera);
        let changed = self.lights.changed_on_light.entry(key.clone()).or_default();
        if on_light.power {
            if camera_linked {
                self.lights.manual_power.insert(key.clone(), state.on);
            } else {
                changed.enabled = Some(state.on);
            }
        }
        if on_light.brightness {
            let percent = state
                .brightness
                .zip(state.capabilities.brightness)
                .and_then(|(native, range)| range.percent_for_native(native));
            if let Some(percent) = percent {
                changed.brightness_percent = Some(percent);
            }
        }
        if on_light.temperature && state.temperature_kelvin.is_some() {
            changed.temperature_kelvin = state.temperature_kelvin;
        }
        let changed = *changed;
        if changed.is_empty() {
            self.lights.changed_on_light.remove(&key);
        }
        if on_light == LightControls::default() {
            debug!(device = %key, ?state, "a light reads back a new state");
        } else {
            info!(device = %key, ?on_light, ?changed, "a light was changed on the light itself");
        }
        self.publish_lights();
    }

    /// From here on the light is given the user's choice in OpenLogi, so no state
    /// published during the write still offers the older value as the setting. A
    /// change the light announces after this is newer than the write and stands.
    pub fn light_writing(
        &mut self,
        route: &DeviceRoute,
        command: LightCommand,
    ) -> Option<LightWriteClaim> {
        let key = self.online_light_key(route)?;
        let control = match command {
            LightCommand::Power(_) => LightControls {
                power: true,
                ..LightControls::default()
            },
            LightCommand::BrightnessPercent(_) | LightCommand::BrightnessNative(_) => {
                LightControls {
                    brightness: true,
                    ..LightControls::default()
                }
            }
            LightCommand::TemperatureKelvin(_) => LightControls {
                temperature: true,
                ..LightControls::default()
            },
        };
        let changed = self.lights.changed_on_light.entry(key.clone()).or_default();
        let taken = take_light_changes(changed, control);
        if changed.is_empty() {
            self.lights.changed_on_light.remove(&key);
        }
        if !taken.is_empty() {
            self.publish_lights();
        }
        let claim = self.lights.next_write;
        self.lights.next_write += 1;
        self.lights.writes.insert(
            claim,
            PendingLightWrite {
                taken: TakenLightChange {
                    key,
                    changed: taken,
                },
                control,
            },
        );
        Some(LightWriteClaim(claim))
    }

    /// No newer physical change retired this claim, so the write replaces every
    /// older change of its control, including one another failed write restored.
    pub fn light_written(&mut self, LightWriteClaim(claim): LightWriteClaim) {
        let Some(write) = self.lights.writes.remove(&claim) else {
            return;
        };
        let key = &write.taken.key;
        self.lights
            .writes
            .retain(|_, other| !other.touches(key, write.control));
        if let Some(changed) = self.lights.changed_on_light.get_mut(key) {
            take_light_changes(changed, write.control);
            if changed.is_empty() {
                self.lights.changed_on_light.remove(key);
            }
        }
        self.publish_lights();
    }

    /// The light may still hold the value changed on it. That holds as well for a
    /// light that went offline during the write, so its reconnect writes the change
    /// back too.
    pub fn light_write_failed(&mut self, LightWriteClaim(claim): LightWriteClaim) {
        let Some(write) = self.lights.writes.remove(&claim) else {
            return;
        };
        let TakenLightChange {
            key,
            changed: taken,
        } = write.taken;
        if taken.is_empty() {
            return;
        }
        let changed = self.lights.changed_on_light.entry(key).or_default();
        changed.enabled = changed.enabled.or(taken.enabled);
        changed.brightness_percent = changed.brightness_percent.or(taken.brightness_percent);
        changed.temperature_kelvin = changed.temperature_kelvin.or(taken.temperature_kelvin);
        self.publish_lights();
    }

    #[cfg(test)]
    pub(super) fn claimed(&self, claim: &LightWriteClaim) -> Option<&TakenLightChange> {
        self.lights
            .writes
            .get(&claim.0)
            .map(|write| &write.taken)
            .filter(|taken| !taken.changed.is_empty())
    }

    /// Parameter-only edits must not erase a transient manual choice while the light
    /// remains camera-linked. Changing the policy invalidates it.
    pub(super) fn forget_unlinked_manual_power(&mut self) {
        let config = &self.config;
        self.lights.manual_power.retain(|key, _| {
            config
                .device(key)
                .light
                .is_some_and(|light| light.auto_camera)
        });
    }

    /// Also covers the changes that writes in flight took, so a write that fails
    /// after the reload does not put a replaced value back.
    pub(super) fn forget_saved_light_changes(
        &mut self,
        previous: &Config,
        source: ConfigSource<'_>,
    ) {
        let config = &self.config;
        self.lights.changed_on_light.retain(|key, changed| {
            forget_saved_changes(key, changed, previous, config, source);
            !changed.is_empty()
        });
        for write in self.lights.writes.values_mut() {
            let taken = &mut write.taken;
            forget_saved_changes(&taken.key, &mut taken.changed, previous, config, source);
        }
    }

    /// A light read on a route it no longer has is left out until its new watch
    /// reads it.
    pub(super) fn publish_lights(&self) {
        let lights = self
            .online_lights()
            .filter_map(|(dev, route, _)| {
                let (read_on, state) = self.lights.states.get(&dev.config_key)?;
                (read_on == route).then(|| ObservedLight {
                    route: route.clone(),
                    state: *state,
                    changed_on_light: self
                        .lights
                        .changed_on_light
                        .get(&dev.config_key)
                        .copied()
                        .unwrap_or_default(),
                })
            })
            .collect();
        self.observable.set_lights(lights);
    }

    fn online_light_key(&self, route: &DeviceRoute) -> Option<ConfigKey> {
        self.online_lights()
            .find(|(_, light_route, _)| *light_route == route)
            .map(|(dev, _, _)| dev.config_key.clone())
    }

    /// Only effective power is transient; persisted manual power and the remaining
    /// light settings are unchanged.
    pub fn set_camera_active(&mut self, active: bool) {
        let writes = self.camera_transition(active);
        self.write_lights(writes);
    }

    pub(super) fn camera_transition(&mut self, active: bool) -> Vec<LightWrite> {
        if self.lights.camera_active == Some(active) {
            return Vec::new();
        }
        let previous = self.lights.camera_active;
        self.lights.camera_active = Some(active);
        self.observable.set_camera_active(active);
        self.lights.manual_power.clear();
        let writes: Vec<_> = self
            .online_lights()
            .filter(|(dev, _, _)| self.config.device(&dev.config_key).enabled)
            .filter_map(|(dev, route, capabilities)| {
                let light = self
                    .effective_light_settings(&dev.config_key)
                    .filter(|light| light.auto_camera)?;
                Some(LightWrite {
                    route: route.clone(),
                    light,
                    capabilities,
                })
            })
            .collect();
        info!(previous = ?previous, active, lights = writes.len(), "applied camera-linked light state");
        writes
    }

    pub(super) fn effective_light_settings(&self, key: &ConfigKey) -> Option<LightSettings> {
        let mut light = self.config.device(key).light?;
        if let Some(changed) = self.lights.changed_on_light.get(key) {
            light.apply_changes_on_light(*changed);
        }
        if light.auto_camera {
            if let Some(override_enabled) = self.lights.manual_power.get(key) {
                light.enabled = *override_enabled;
            } else if let Some(active) = self.lights.camera_active {
                light.enabled = active;
            }
        }
        Some(light)
    }

    /// The IPC write can race the config reload that first enabled camera
    /// automation, so route/capability identity—not the possibly-stale config
    /// bit—is the acceptance condition.
    pub fn set_manual_light_power(&mut self, route: &DeviceRoute, enabled: bool) -> bool {
        let Some(device) = self.devices.iter().find(|device| {
            device.route.as_ref() == Some(route) && device.light_capabilities.is_some()
        }) else {
            return false;
        };
        self.lights
            .manual_power
            .insert(device.config_key.clone(), enabled);
        true
    }

    pub(super) fn write_lights(&self, writes: Vec<LightWrite>) {
        for write in writes {
            self.shared.hardware.set_light_in_background(
                Some(write.route),
                &write.light,
                write.capabilities,
            );
        }
    }

    pub(super) fn effective_online_lights(&self) -> HashMap<ConfigKey, LightSettings> {
        self.online_lights()
            .filter(|(dev, _, _)| self.config.device(&dev.config_key).enabled)
            .filter_map(|(dev, _, _)| {
                let light = self.effective_light_settings(&dev.config_key)?;
                Some((dev.config_key.clone(), light))
            })
            .collect()
    }

    /// Only a light whose effective settings now send other commands is written, so
    /// an unrelated save never undoes a change made on the light itself — the same
    /// rule as [`Self::apply_changed_fn_locks`]. A flipped camera policy or a
    /// dropped manual override changes the effective power, so it is written too.
    pub(super) fn changed_lights(
        &self,
        previous: &HashMap<ConfigKey, LightSettings>,
    ) -> Vec<LightWrite> {
        self.online_lights()
            .filter(|(dev, _, _)| self.config.device(&dev.config_key).enabled)
            .filter_map(|(dev, route, capabilities)| {
                let light = self.effective_light_settings(&dev.config_key)?;
                let unchanged = previous.get(&dev.config_key).is_some_and(|before| {
                    commands_for_light_settings(*before, capabilities)
                        == commands_for_light_settings(light, capabilities)
                });
                (!unchanged).then(|| LightWrite {
                    route: route.clone(),
                    light,
                    capabilities,
                })
            })
            .collect()
    }

    fn online_lights(
        &self,
    ) -> impl Iterator<Item = (&AgentDevice, &DeviceRoute, LightCapabilities)> {
        self.devices
            .iter()
            .filter(|dev| dev.online)
            .filter_map(|dev| Some((dev, dev.route.as_ref()?, dev.light_capabilities?)))
    }
}

/// The GUI saves the light's published changes as its settings and receives the
/// snapshots answered during a write after the write's own result, so a
/// snapshot from inside the write must already show the control as the user's
/// choice.
///
/// # Errors
///
/// Returns the write's error.
pub async fn write_light(
    orchestrator: &Mutex<Orchestrator>,
    route: &DeviceRoute,
    command: LightCommand,
    write: impl Future<Output = Result<(), WriteError>>,
) -> Result<(), WriteError> {
    let claim = orchestrator.lock().await.light_writing(route, command);
    let written = write.await;
    if let Some(claim) = claim {
        let mut orchestrator = orchestrator.lock().await;
        match written {
            Ok(()) => orchestrator.light_written(claim),
            Err(_) => orchestrator.light_write_failed(claim),
        }
    }
    written
}

/// The manual choice lasts until the next camera transition, as the settings
/// app's power switch does for a light linked to the camera.
///
/// # Errors
///
/// Returns the write's error.
pub async fn write_manual_light_power(
    orchestrator: &Mutex<Orchestrator>,
    hardware: &HardwareContext,
    route: &DeviceRoute,
    enabled: bool,
) -> Result<(), WriteError> {
    hardware
        .apply_light(route, LightCommand::Power(enabled))
        .await?;
    if !orchestrator
        .lock()
        .await
        .set_manual_light_power(route, enabled)
    {
        warn!(?route, "manual light power applied without camera override");
    }
    Ok(())
}

/// Decides whether a saved value replaces a change made on a light.
#[derive(Debug, Clone, Copy)]
pub enum ConfigSource<'a> {
    /// A file the agent did not see saved: at startup, or after a hand edit
    /// or a CLI edit, also when the hand edit came after a save of the GUI.
    /// A saved value that differs from the one before is a new choice and
    /// replaces the change.
    Loaded,
    /// A save of the GUI. The GUI writes a light it changes, and the write
    /// takes the change first, so a saved value that differs is the GUI's
    /// copy of an earlier report and the change stands. Only the controls
    /// in `chosen`, which the user set without a write, give way, and the
    /// values the save removed: a copy of a report always holds a value.
    Saved {
        /// The controls the user set without a write, by light.
        chosen: &'a [ChosenLight],
    },
}

impl<'a> ConfigSource<'a> {
    /// Only the file the GUI wrote is its save: a file at another revision was
    /// edited since, so it is loaded.
    #[must_use]
    pub fn of_saved(read: ConfigRevision, saved: &'a SavedConfig) -> Self {
        if read == saved.revision {
            Self::Saved {
                chosen: &saved.chosen,
            }
        } else {
            Self::Loaded
        }
    }
}

fn take_light_changes(changed: &mut ChangedOnLight, controls: LightControls) -> ChangedOnLight {
    ChangedOnLight {
        enabled: if controls.power {
            changed.enabled.take()
        } else {
            None
        },
        brightness_percent: if controls.brightness {
            changed.brightness_percent.take()
        } else {
            None
        },
        temperature_kelvin: if controls.temperature {
            changed.temperature_kelvin.take()
        } else {
            None
        },
    }
}

fn removed<T: Copy>(before: Option<T>, after: Option<T>) -> bool {
    before.is_some() && after.is_none()
}

fn forget_saved_changes(
    key: &ConfigKey,
    changed: &mut ChangedOnLight,
    previous: &Config,
    config: &Config,
    source: ConfigSource<'_>,
) {
    let (before, after) = (previous.device(key).light, config.device(key).light);
    let replaced = |differs: bool, removed: bool, chose: fn(&ChosenLight) -> bool| match source {
        ConfigSource::Loaded => differs,
        ConfigSource::Saved { chosen } => {
            removed
                || chosen
                    .iter()
                    .any(|light| &light.device == key && chose(light))
        }
    };
    let (enabled_before, enabled_after) = (
        before.map(|light| light.enabled),
        after.map(|light| light.enabled),
    );
    forget_saved(
        &mut changed.enabled,
        enabled_after,
        replaced(
            enabled_before != enabled_after,
            removed(enabled_before, enabled_after),
            |light| light.power,
        ),
    );
    let (brightness_before, brightness_after) = (
        before.map(|light| light.brightness_percent),
        after.map(|light| light.brightness_percent),
    );
    forget_saved(
        &mut changed.brightness_percent,
        brightness_after,
        replaced(
            brightness_before != brightness_after,
            removed(brightness_before, brightness_after),
            |light| light.brightness,
        ),
    );
    let (temperature_before, temperature_after) = (
        before.and_then(|light| light.temperature_kelvin),
        after.and_then(|light| light.temperature_kelvin),
    );
    forget_saved(
        &mut changed.temperature_kelvin,
        temperature_after,
        replaced(
            temperature_before != temperature_after,
            removed(temperature_before, temperature_after),
            |light| light.temperature,
        ),
    );
}

fn forget_saved<T: Copy + PartialEq>(changed: &mut Option<T>, after: Option<T>, replaced: bool) {
    let Some(value) = *changed else {
        return;
    };
    if after == Some(value) || replaced {
        *changed = None;
    }
}
