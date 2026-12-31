//! Writing the saved settings a device lost: after a reconnect, a system wake,
//! or a write that was not confirmed.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;
use std::sync::{Arc, MutexGuard, PoisonError};

use openlogi_core::config::{Config, Lighting};
use openlogi_core::device_order::DeviceStableId;
use openlogi_core::hid::OnboardMode;
use openlogi_hid::{DeviceRoute, DisableKeysMask, HostOs, ModeMove};
use tracing::debug;

use crate::hardware::{VolatileMouseSettings, write_pointer_speed_in_background};
use crate::pointer_speed::{SavedSpeed, SpeedWrite};

use super::devices::{
    FollowerCookieState, FollowerCookieWrite, RECONNECT_REAPPLY_CONFIRM_RETRIES,
    VOLATILE_REAPPLY_CONFIRM_RETRIES, carry_lifecycle_budgets, configured_force_sensing,
    configured_report_rate, configured_wheel_mode, keeps_os_layout, plan_disabled_keys_recovery,
    plan_reapply, reapply_targets, reconnect_follower_cookies, saved_speed, stable_id,
};
use super::{AgentDevice, Orchestrator};

/// After a system wake or an unobserved device reconnect, devices may have
/// power-cycled while their set/route/online state looks identical across the
/// gap, so the refresh re-applies volatile settings to every online device
/// instead of only the ones whose snapshot shows a reconnect. Requests coalesce
/// until one refresh drains the latch.
///
/// Only the transitions below write a pending variant: the
/// `agent-forced-reapply-owner` ast-grep rule keeps every other path from
/// naming one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ForcedReapply {
    #[default]
    Quiet,
    /// Captures follow their own route and listener transitions: an armed listener
    /// owns its device's wake.
    ReapplyPending { budget: u8 },
    /// Also rearms every online capture, which may have lost its volatile
    /// diversion.
    ResumePending { budget: u8 },
}

/// What a keyboard's lighting is owed after it moved between onboard and host
/// mode.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum AfterMode {
    /// Write this colour, which the move dropped.
    Paint(Lighting),
    /// Leave the keys to the firmware.
    HandBack,
}

impl ForcedReapply {
    #[must_use]
    pub(super) fn settings_reset(self) -> Self {
        self.reapply(VOLATILE_REAPPLY_CONFIRM_RETRIES)
    }

    /// The device was already booted, so its forced re-apply needs only the
    /// link-race confirm.
    #[must_use]
    pub(super) fn device_reconnected(self) -> Self {
        self.reapply(RECONNECT_REAPPLY_CONFIRM_RETRIES)
    }

    #[must_use]
    pub(super) fn system_resumed(self) -> Self {
        Self::ResumePending {
            budget: self.coalesce(VOLATILE_REAPPLY_CONFIRM_RETRIES),
        }
    }

    /// A settings request keeps a pending resume's rearm, and the larger
    /// budget: a device reconnect arriving between a system wake and its
    /// snapshot must not shrink the wake's boot-race ladder.
    fn reapply(self, budget: u8) -> Self {
        let budget = self.coalesce(budget);
        match self {
            Self::Quiet | Self::ReapplyPending { .. } => Self::ReapplyPending { budget },
            Self::ResumePending { .. } => Self::ResumePending { budget },
        }
    }

    fn coalesce(self, budget: u8) -> u8 {
        self.budget().map_or(budget, |pending| pending.max(budget))
    }

    pub(super) fn budget(self) -> Option<u8> {
        match self {
            Self::Quiet => None,
            Self::ReapplyPending { budget } | Self::ResumePending { budget } => Some(budget),
        }
    }

    pub(super) fn rearms_every_capture(self) -> bool {
        matches!(self, Self::ResumePending { .. })
    }
}

/// Which devices still owe a re-apply, and how often each route was re-applied.
#[derive(Default)]
pub(super) struct Reapply {
    forced: ForcedReapply,
    /// Remaining confirming re-apply budget of devices first sighted (or targeted
    /// after wake) recently: the first write can race the device's own boot or
    /// reconnect and be lost.
    pub(super) followup: BTreeMap<DeviceStableId, u8>,
    /// For keyboards whose failed or cancelled manual Disable Keys request needs
    /// bounded recovery. Excludes volatile settings that are unrelated to the
    /// manual request.
    pub(super) disabled_keys_recovery: BTreeMap<DeviceStableId, u8>,
    /// Rearm epochs belong to exact routes. Discovery or wake on one link
    /// must not retire a still-running capture on another link.
    capture_generations: HashMap<DeviceRoute, u64>,
    /// Advanced with every re-apply of the route's volatile settings: the LCD
    /// images live in device RAM like them, and a reconnect the snapshot cannot
    /// show (a `0x1d4b` broadcast, a replaced channel) re-applies settings without
    /// moving any capture epoch.
    panel_generations: HashMap<DeviceRoute, u64>,
    panel_epoch: u64,
}

/// The devices one inventory pass writes to, as indices into its device list.
pub(super) struct ReapplyTargets {
    pub(super) volatile: Vec<usize>,
    pub(super) disabled_keys: Vec<usize>,
}

impl Reapply {
    pub(super) fn capture_generation(&self, route: &DeviceRoute) -> u64 {
        self.capture_generations.get(route).copied().unwrap_or(0)
    }

    pub(super) fn panel_generation(&self, route: &DeviceRoute) -> u64 {
        self.panel_generations.get(route).copied().unwrap_or(0)
    }

    pub(super) fn take_forced(&mut self) -> ForcedReapply {
        std::mem::take(&mut self.forced)
    }

    pub(super) fn carry_disabled_keys_recovery(
        &mut self,
        previous: &[AgentDevice],
        next: &[AgentDevice],
    ) {
        self.disabled_keys_recovery =
            carry_lifecycle_budgets(previous, next, &self.disabled_keys_recovery);
    }

    pub(super) fn start_disabled_keys_recovery(&mut self, dev: &AgentDevice) {
        self.disabled_keys_recovery
            .entry(stable_id(dev))
            .and_modify(|remaining| {
                *remaining = (*remaining).max(VOLATILE_REAPPLY_CONFIRM_RETRIES);
            })
            .or_insert(VOLATILE_REAPPLY_CONFIRM_RETRIES);
    }

    /// Only a pass that `confirms` consumes one attempt of a device's budget.
    pub(super) fn plan(
        &mut self,
        previous: &[AgentDevice],
        next: &[AgentDevice],
        forced: ForcedReapply,
        confirms: bool,
    ) -> ReapplyTargets {
        let (disabled_keys, recovery) =
            plan_disabled_keys_recovery(next, &self.disabled_keys_recovery, confirms);
        self.disabled_keys_recovery = recovery;
        let (volatile, followup) =
            plan_reapply(previous, next, &self.followup, forced.budget(), confirms);
        self.followup = followup;
        ReapplyTargets {
            volatile,
            disabled_keys,
        }
    }
}

impl Orchestrator {
    /// A keyboard among the volatile targets already queued its write.
    pub(super) fn drive_disabled_keys_recovery(
        &mut self,
        devices: &[AgentDevice],
        targets: &ReapplyTargets,
    ) {
        let mut recovery_started = false;
        for &idx in &targets.disabled_keys {
            let Some(route) = &devices[idx].route else {
                continue;
            };
            if !targets.volatile.contains(&idx) {
                let _ = self.shared.reapply_disabled_keys(route);
            }
            self.inventory.bump_settings_epoch(route);
            recovery_started = true;
        }
        // Each recovery write above already holds its place in the keyboard's
        // queue, so a client's next read waits for it and sees the result.
        if recovery_started {
            self.publish_inventory();
        }
        for dev in devices {
            if dev.online
                && !self
                    .reapply
                    .disabled_keys_recovery
                    .contains_key(&stable_id(dev))
                && let Some(route) = &dev.route
            {
                self.shared
                    .write_orders
                    .disabled_keys
                    .finish_recovery(route);
            }
        }
    }

    /// Whether device settings still need a delayed inventory confirmation.
    #[must_use]
    pub fn needs_reapply_confirmation(&self) -> bool {
        !self.reapply.followup.is_empty() || !self.reapply.disabled_keys_recovery.is_empty()
    }

    pub(super) fn rearm_capture_routes(&mut self, devices: &[AgentDevice], forced: ForcedReapply) {
        self.reapply
            .capture_generations
            .retain(|route, _| devices.iter().any(|dev| dev.route.as_ref() == Some(route)));
        let targets = reapply_targets(&self.devices, devices, forced.rearms_every_capture());
        if targets.is_empty() {
            return;
        }
        let generation = self
            .shared
            .capture_rearm_generation
            .fetch_add(1, Ordering::Relaxed)
            .wrapping_add(1);
        for idx in targets {
            if let Some(route) = &devices[idx].route {
                self.reapply
                    .capture_generations
                    .insert(route.clone(), generation);
            }
        }
        debug!(generation, "device route(s) require capture re-arm");
    }

    /// The panel may have reset, so the key-display watcher must repaint it.
    /// Confirming re-applies repaint nothing: the first write already did.
    pub(super) fn repaint_panels(&mut self, devices: &[AgentDevice], forced: bool) {
        self.reapply
            .panel_generations
            .retain(|route, _| devices.iter().any(|dev| dev.route.as_ref() == Some(route)));
        let targets = reapply_targets(&self.devices, devices, forced);
        if targets.is_empty() {
            return;
        }
        self.reapply.panel_epoch = self.reapply.panel_epoch.wrapping_add(1);
        for idx in targets {
            if let Some(route) = &devices[idx].route {
                self.reapply
                    .panel_generations
                    .insert(route.clone(), self.reapply.panel_epoch);
            }
        }
    }

    /// For a node change or recovery. Capture follows its own route and listener
    /// transitions; a general settings request must not cycle unrelated capture
    /// epochs.
    pub fn reapply_volatile_on_next_refresh(&mut self) {
        self.reapply.forced = self.reapply.forced.settings_reset();
    }

    /// Devices may have lost volatile diversion even when the snapshot looks
    /// identical; retain this intent until an authoritative refresh arrives.
    pub fn reapply_after_system_resume(&mut self) {
        self.reapply.forced = self.reapply.forced.system_resumed();
    }

    /// For a device that reconnected unobserved: it broadcast its own reconnection
    /// (`0x1d4b`), the firmware explicitly asking to be reconfigured, or the
    /// enumerator replaced its dead channel while still replaying it as online. As
    /// after a system wake, the snapshot that follows can look identical to the
    /// last one (a nap or a link drop short enough that no reconciliation ever
    /// observed the device offline), so the offline→online trigger cannot be relied
    /// on. The event channel is identity-free by design, so every online device
    /// re-applies; the writes are idempotent and the confirm budget is the short
    /// link-race one, not the boot ladder.
    pub fn reapply_reconnected_on_next_refresh(&mut self) {
        self.reapply.forced = self.reapply.forced.device_reconnected();
    }

    /// The keyboard at `route` moved to another mode: write the colour it lost.
    /// A move made before the keyboard was replaced is ignored before it takes
    /// a place among the lighting writes, where it would supersede one of the
    /// replacement's own.
    pub fn onboard_mode_set(&self, route: &DeviceRoute, moved: ModeMove) {
        let current = self.shared.channel_registry.lookup(route);
        if !current.is_some_and(|channel| moved.is_through(&channel)) {
            debug!(%route, mode = ?moved.mode, "mode move of a keyboard that is gone — ignored");
            return;
        }
        match self.lighting_after_mode(route, moved.mode) {
            Some(AfterMode::Paint(lighting)) => {
                self.shared
                    .set_lighting_in_background(route, &lighting, Some(moved));
            }
            Some(AfterMode::HandBack) => {
                self.shared.hand_back_lighting_in_background(route, moved);
            }
            None => {}
        }
    }

    /// A keyboard with no saved colour would stay dark in host mode, so it gets what the Lighting
    /// tab shows. In onboard mode its stored effect runs, as it does on a
    /// disabled keyboard, and a host-mode colour still on its way must not
    /// cover it: the hand-back supersedes the write, or clears it if it was
    /// faster.
    pub(super) fn lighting_after_mode(
        &self,
        route: &DeviceRoute,
        mode: OnboardMode,
    ) -> Option<AfterMode> {
        let dev = self
            .devices
            .iter()
            .find(|dev| dev.online && dev.route.as_ref() == Some(route))
            .filter(|dev| dev.capabilities.is_some_and(|c| c.lighting))?;
        let enabled = self.config.device_enabled(&dev.config_key);
        let saved = self
            .config
            .devices
            .get(dev.config_key.as_str())
            .filter(|_| enabled)
            .and_then(|device| device.effective_lighting(&stable_id(dev).route_key()));
        match (saved, mode) {
            (Some(lighting), _) => Some(AfterMode::Paint(lighting.clone())),
            (None, OnboardMode::Host) => enabled.then(|| AfterMode::Paint(Lighting::default())),
            (None, OnboardMode::Onboard) => Some(AfterMode::HandBack),
        }
    }

    /// Mouse settings share the channel inventory publishes so concurrent
    /// multi-open of the same receiver cannot cross-talk (#485); lighting stays a
    /// separate path (keyboards / different feature).
    ///
    /// `devices` is the inventory that `dev` comes from. The cookie plan reads
    /// it, not `self.devices`, which still holds the previous inventory while
    /// [`Self::refresh_inventory`] runs: there `dev` and the keyboards that
    /// came online with it would still look offline.
    pub(super) fn reapply_volatile_settings(&self, dev: &AgentDevice, devices: &[AgentDevice]) {
        // A disabled device is left fully native — no writes of any kind.
        if !self.config.device_enabled(&dev.config_key) {
            return;
        }
        let Some(route) = dev.route.clone() else {
            return;
        };
        let key = &dev.config_key;
        let route_key = stable_id(dev).route_key();
        let device = self.config.devices.get(key.as_str());
        let saved = saved_speed(&self.config, dev);
        let speed_write =
            saved.and_then(|saved| self.shared.pointer_speeds.reapply(key, &route, saved));
        // A DPI mouse gets its DPI from `speed_write`, numbered with the
        // precision presses and the settings-app writes, so a newer one
        // supersedes it. The volatile reapply leaves the DPI out then.
        let dpi_overridden = matches!(saved, Some(SavedSpeed::Dpi(_))) && speed_write.is_some();
        let settings = VolatileMouseSettings {
            // Against the incoming inventory: a mouse first seen on a receiver
            // changes that receiver's vote.
            wheel: self.wheel_mode_change_among(dev, devices),
            dpi: device
                .and_then(|d| d.effective_dpi(&route_key))
                .filter(|_| !dpi_overridden),
            report_rate: configured_report_rate(&self.config, dev),
            smartshift: device
                .and_then(|d| d.effective_smartshift(&route_key))
                .map(openlogi_hid::SmartShiftStatus::from),
        };
        let written_dpi = settings
            .dpi
            .or_else(|| speed_write.as_ref().and_then(SpeedWrite::dpi));
        if let Ok(mut cycles) = self.shared.dpi_cycle.write() {
            cycles.reconnected(key);
            if let Some(dpi) = written_dpi {
                cycles.reapplied(key, dpi);
            }
        }
        #[cfg(test)]
        if let Some(change) = settings.wheel {
            self.note_wheel_write(dev, change);
        }
        if !settings.is_empty() {
            crate::hardware::reapply_mouse_volatile_in_background(
                &self.shared.device(&route),
                settings,
                &self.shared.write_orders.report_rate,
                &self.shared.write_orders.wheel,
                &self.shared.capture_plans,
            );
        }
        // A disabled entry is re-applied too: it writes black, and a device
        // whose firmware powers its lighting back on would otherwise ignore the
        // user's "off" after every reconnect.
        if let Some(lighting) = device.and_then(|d| d.effective_lighting(&route_key)) {
            self.shared
                .set_lighting_in_background(&route, lighting, None);
        }
        if let Some(fn_lock) = self.config.fn_lock(key) {
            self.shared.write_fn_lock_in_background(&route, fn_lock);
        }
        if let Some(force) = configured_force_sensing(&self.config, dev) {
            self.shared.write_force_sensing_in_background(&route, force);
        }
        if let Some(write) = speed_write {
            self.write_pointer_speed(write);
        }
        self.keep_os_layout(dev);
        let _ = self.shared.reapply_disabled_keys(&route);
        if let Some(capabilities) = dev.light_capabilities
            && let Some(light) = self.effective_light_settings(key)
        {
            self.shared
                .hardware
                .set_light_in_background(Some(route), &light, capabilities);
        }
        let writes =
            reconnect_follower_cookies(&self.config, devices, dev, &mut self.follower_cookies());
        self.write_follower_cookies(writes);
    }

    /// Lets Logi Options+ on a keyboard's other hosts move the same devices.
    pub(super) fn write_follower_cookies(&self, writes: Vec<FollowerCookieWrite>) {
        for write in writes {
            let state = Arc::clone(&self.follower_cookies);
            let key = write.key;
            crate::hardware::write_follower_cookies_in_background(
                self.shared.device(&write.follower),
                self.shared
                    .write_orders
                    .follower_cookies
                    .request(&write.follower),
                write.release,
                write.link,
                move |leads| {
                    state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .requeue(&key, leads);
                },
            );
        }
    }

    /// A panic while the state was held leaves at worst a clear too many or too
    /// few.
    pub(super) fn follower_cookies(&self) -> MutexGuard<'_, FollowerCookieState> {
        self.follower_cookies
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn keep_os_layout(&self, dev: &AgentDevice) {
        if !dev.online || !keeps_os_layout(&self.config, dev) {
            return;
        }
        self.kept_os_layouts.keep(&dev.config_key);
        let (Some(route), Some(host)) = (dev.route.as_ref(), HostOs::current()) else {
            return;
        };
        crate::hardware::keep_os_layout_in_background(
            self.shared.device(route),
            host,
            Arc::clone(&self.kept_os_layouts),
            dev.config_key.clone(),
        );
    }

    /// Separated from [`Self::rebuild`] (which also runs on foreground-app changes)
    /// because the HID++ write is only needed when config or device presence
    /// changes. The write short-circuits at the `0x2121` layer when the wheel
    /// already holds the desired state, so calling it on every reload costs at most
    /// one wheel-mode read per device — and still recovers a device whose earlier
    /// write timed out while it was waking.
    pub(super) fn apply_native_wheel_modes(&self) {
        self.apply_native_wheel_modes_where(|_| true);
    }

    pub(super) fn apply_native_wheel_modes_where(&self, select: impl Fn(&AgentDevice) -> bool) {
        for dev in self.devices.iter().filter(|dev| dev.online && select(dev)) {
            let Some(route) = dev.route.clone() else {
                continue;
            };
            let Some(change) = self.wheel_mode_change(dev) else {
                debug!("no configured wheel mode fields — write skipped");
                continue;
            };
            #[cfg(test)]
            self.note_wheel_write(dev, change);
            crate::hardware::write_scroll_wheel_mode_in_background(
                self.shared.device(&route),
                self.shared.write_orders.wheel.request(&route),
                change,
                self.shared.capture_plans.clone(),
            );
        }
    }

    /// `None` includes a wheel its capture session diverts: the session writes the
    /// same fields with its divert, and a write here would select native reporting
    /// under it.
    pub(super) fn wheel_mode_change(
        &self,
        dev: &AgentDevice,
    ) -> Option<crate::hardware::WheelModeChange> {
        self.wheel_mode_change_among(dev, &self.devices)
    }

    /// Decides the software reversal over `devices`, which may be an inventory not
    /// yet adopted as `self.devices`.
    fn wheel_mode_change_among(
        &self,
        dev: &AgentDevice,
        devices: &[AgentDevice],
    ) -> Option<crate::hardware::WheelModeChange> {
        configured_wheel_mode(
            &self.config,
            dev,
            self.os_mouse_hook_available,
            &self.software_scroll_inversion_among(devices),
        )
    }

    #[cfg(test)]
    fn note_wheel_write(&self, dev: &AgentDevice, change: crate::hardware::WheelModeChange) {
        self.publications
            .wheel_writes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((dev.config_key.clone(), change));
    }

    pub(super) fn sync_disabled_keys_policy(&self, dev: &AgentDevice) -> bool {
        let Some(route) = &dev.route else {
            return false;
        };
        self.shared.write_orders.disabled_keys.sync_policy(
            route,
            dev.resolve_config_key(&self.config)
                .and_then(|key| configured_disabled_keys(&self.config, key.as_str())),
        )
    }

    pub(super) fn write_pointer_speed(&self, write: SpeedWrite) {
        let SpeedWrite {
            route,
            target,
            ticket,
            restore,
            led,
        } = write;
        let speeds = Arc::clone(&self.shared.pointer_speeds);
        write_pointer_speed_in_background(
            self.shared.device(&route),
            ticket,
            target,
            led,
            None,
            move || {
                if let Some(restore) = restore {
                    speeds.restored(&restore);
                }
            },
            || {},
        );
    }
}

pub(super) fn configured_disabled_keys(
    config: &Config,
    device_key: &str,
) -> Option<DisableKeysMask> {
    if !config.device_enabled(device_key) {
        return None;
    }
    config.disabled_keys(device_key).map(|keys| {
        keys.iter()
            .fold(DisableKeysMask::EMPTY, |mask, key| mask | key.mask())
    })
}
