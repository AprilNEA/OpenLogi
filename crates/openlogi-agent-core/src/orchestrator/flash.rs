//! The mice whose onboard flash holds their button bindings (the G700): which
//! are present, what the configuration of each of their onboard profiles
//! asks the flash to hold, and the bindings the hook runs for the slots the
//! agent takes. Each profile has a configuration of its own, kept by its
//! flash page (`openlogi_core::config::Config::flash_profile_config`).
//!
//! What goes to the flash and what to the agent is
//! `openlogi_core::binding::flash`'s decision; the writes are
//! [`crate::flash_writes`]'s. This module only connects the two to the
//! inventory and the configuration.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use openlogi_core::app::AppContext;
use openlogi_core::binding::flash::{flash_hook_binding, flash_intents};
use openlogi_core::binding::{
    Binding, ButtonId, FlashBindingsState, FlashHost, GamingButtons, GamingLayout, RefusedSlot,
    SlotIntent,
};
use openlogi_core::bindings::button_bindings_for;
use openlogi_core::config::{Config, ConfigKey};
use openlogi_core::device::DeviceInventory;
use openlogi_core::hid::{
    Dpi, FlashProfileEdit, FlashProfiles, ProfileIndex, ReportRate, ReportRateInfo,
};
use openlogi_hid::{DeviceRoute, G700DpiSave, HidppOperation, WriteError};

use super::devices::paired_config_key;
use super::{Orchestrator, SharedHandles};
use crate::capture_plan::buttons_unlike_focus;
use crate::flash_writes::{FlashBindingsRequest, FlashJob};
use crate::runtime::hook::FlashRoute;

/// One mouse whose flash holds its bindings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FlashDevice {
    /// The configuration entry its bindings are stored under; `None` when
    /// nothing identifies it beyond its route — a G700 on its cable — so
    /// no bindings can be kept for it. Its profiles, DPI and report rate
    /// live on the mouse and need none.
    pub(super) config_key: Option<ConfigKey>,
    pub(super) route: DeviceRoute,
    pub(super) online: bool,
    pub(super) layout: &'static GamingLayout,
}

/// The flash-bindings mice `inventories` lists, keyed as `config` keys them
/// where it can ([`paired_config_key`]).
pub(super) fn flash_devices(config: &Config, inventories: &[DeviceInventory]) -> Vec<FlashDevice> {
    let mut devices = Vec::new();
    for inv in inventories {
        for paired in &inv.paired {
            let Some(layout) = GamingButtons::flash_layout_for(paired.capabilities.as_ref()) else {
                continue;
            };
            let Some(route) = DeviceRoute::for_slot(inv, paired.slot) else {
                continue;
            };
            let config_key = paired_config_key(config, Some(&route), paired).map(ConfigKey::from);
            devices.push(FlashDevice {
                config_key,
                route,
                online: paired.online,
                layout,
            });
        }
    }
    devices
}

/// What the orchestrator last asked of the flash mice, so a rebuild asks
/// again only what changed.
#[derive(Debug, Default)]
pub(super) struct FlashAsks {
    /// What each online flash mouse was last asked to hold, so a rebuild
    /// asks again only for a change or a mouse that came back.
    pub(super) requested: HashMap<DeviceRoute, FlashBindingsRequest>,
    /// The online flash mice no configuration keys — a G700 on its cable —
    /// each asked for one sync when it came online: with no bindings to
    /// write, that job only reads which profile the mouse plays, so the
    /// watch of its profile button has one to compare with.
    pub(super) observed: HashSet<DeviceRoute>,
    /// The flash mouse the hook last ran the slots of, so a change of it asks
    /// the new one's flash where its agent buttons are.
    pub(super) owner: Option<DeviceRoute>,
}

impl Orchestrator {
    /// Re-derive the flash-bindings mice from the latest inventory and the
    /// configuration, republish the hook's maps if they changed, and ask the
    /// flash of each online one for what the configuration now wants.
    pub(super) fn refresh_flash_devices(&mut self) {
        let devices = flash_devices(&self.config, self.inventory.inventories());
        if devices != self.flash_devices {
            self.flash_devices = devices;
            self.publish_hook_maps(self.hook_maps_for(self.current_device()));
        }
        let owner = self.flash_route_owner();
        if owner != self.flash_asked.owner {
            // The hook dropped the routes of the mouse it ran before; only a
            // job of the new one publishes its own.
            if let Some(route) = &owner {
                self.shared
                    .flash_writes
                    .request(route.clone(), FlashJob::default());
            }
            self.flash_asked.owner = owner;
        }
        self.request_flash_writes();
    }

    /// Ask the flash-write task to bring each online, enabled flash mouse to
    /// what the configuration of each of its profiles wants, when that
    /// changed since the last request or the mouse came back. A mouse that
    /// leaves, sleeps or is disabled is forgotten, so its return syncs it
    /// again — which reads its played profile and writes it only if its
    /// configuration changed since the agent last applied it. A mouse no
    /// configuration keys, with no bindings to ask for, is synced once as it
    /// comes online all the same, for the profile it plays. A disabled
    /// mouse's writes not yet started are dropped.
    fn request_flash_writes(&mut self) {
        let disabled = self
            .flash_devices
            .iter()
            .filter(|device| {
                device
                    .config_key
                    .as_ref()
                    .is_some_and(|key| !self.config.device(key).enabled)
            })
            .map(|device| device.route.clone())
            .collect();
        self.shared.flash_writes.refuse(disabled);
        let keyless: HashSet<DeviceRoute> = self
            .flash_devices
            .iter()
            .filter(|device| device.config_key.is_none() && self.flash_device_live(device))
            .map(|device| device.route.clone())
            .collect();
        for route in keyless.difference(&self.flash_asked.observed) {
            self.shared
                .flash_writes
                .request(route.clone(), FlashJob::default());
        }
        self.flash_asked.observed = keyless;
        let wanted: HashMap<DeviceRoute, _> = self
            .flash_devices
            .iter()
            .filter(|device| self.flash_device_live(device))
            .filter_map(|device| {
                let key = device.config_key.as_ref()?;
                let pages = flash_profile_intents(&self.config, key, device);
                let request = FlashBindingsRequest {
                    owner: key.to_owned(),
                    pages,
                };
                Some((device.route.clone(), (device.layout, request)))
            })
            .collect();
        let mut requested = HashMap::with_capacity(wanted.len());
        for (route, (layout, request)) in wanted {
            let changed = self.flash_asked.requested.get(&route) != Some(&request);
            if changed || self.shared.flash_writes.failed(&route) {
                if changed {
                    for intents in request.pages.values() {
                        log_refused_slots(layout, intents);
                    }
                }
                self.shared
                    .flash_writes
                    .request(route.clone(), FlashJob::bindings(request.clone()));
            }
            requested.insert(route, request);
        }
        self.flash_asked.requested = requested;
    }

    /// Whether `route` is a mouse whose flash holds its settings.
    #[must_use]
    pub fn is_flash_device(&self, route: &DeviceRoute) -> bool {
        self.flash_devices
            .iter()
            .any(|device| device.route == *route)
    }

    /// Note that `route` plays the profile at directory index `played`
    /// (`None`: its factory profile), as a read of it just found. When that
    /// is not the profile its last flash job left it on — a profile button
    /// on the mouse, or a selection from the settings app — the job runs
    /// again: it reads the new profile, whose own configuration it writes
    /// only if that changed since it was last applied, and the hook's agent
    /// buttons and the Buttons panel follow the profile it plays.
    ///
    /// Returns whether it plays another profile than the job left it on.
    pub fn note_played_profile(&self, route: &DeviceRoute, played: Option<u8>) -> bool {
        if !self.is_flash_device(route) {
            return false;
        }
        match self.shared.flash_writes.played(route) {
            Some(last) if last != played => {
                tracing::info!(
                    ?last,
                    ?played,
                    "the G700 plays another profile — syncing it"
                );
                self.shared
                    .flash_writes
                    .request(route.clone(), FlashJob::default());
                true
            }
            _ => false,
        }
    }

    /// [`Self::note_played_profile`], and when the mouse plays another
    /// profile, ask clients to read its settings again: its DPI, report rate
    /// and buttons are that profile's.
    pub fn follow_played_profile(&mut self, route: &DeviceRoute, played: Option<u8>) {
        if self.note_played_profile(route, played) {
            self.observable.announce_settings_changed(route);
        }
    }

    /// The routes of the online, enabled flash mice.
    #[must_use]
    pub fn online_flash_routes(&self) -> Vec<DeviceRoute> {
        self.flash_devices
            .iter()
            .filter(|device| self.flash_device_live(device))
            .map(|device| device.route.clone())
            .collect()
    }

    /// Whether `device` is online and not disabled. One the configuration
    /// cannot key cannot be disabled either.
    fn flash_device_live(&self, device: &FlashDevice) -> bool {
        device.online
            && device
                .config_key
                .as_ref()
                .is_none_or(|key| self.config.device(key).enabled)
    }

    /// What `route`'s flash bindings were last found to be and where their
    /// write stands, from the flash-write task's record;
    /// [`WriteError::DeviceNotFound`] for a route that is no flash-bindings
    /// mouse.
    pub fn read_flash_bindings(
        &self,
        route: &DeviceRoute,
    ) -> Result<FlashBindingsState, WriteError> {
        if !self
            .flash_devices
            .iter()
            .any(|device| device.route == *route)
        {
            return Err(WriteError::DeviceNotFound);
        }
        Ok(self.shared.flash_writes.state(route))
    }

    /// The bindings the hook runs for the agent-run slots of each profile
    /// of the first online, enabled flash mouse, by the profile's flash
    /// page, for the app in front. The hook cannot tell two such mice
    /// apart, so a second one shares the first's.
    pub(super) fn flash_hook_bindings(&self) -> BTreeMap<u8, BTreeMap<ButtonId, Binding>> {
        let Some((device, key)) = self.hooked_flash_device() else {
            return BTreeMap::new();
        };
        let (app, _) = self.mouse_context();
        self.config
            .flash_profile_pages(key)
            .into_iter()
            .map(|page| {
                let profile = self.config.flash_profile_config(key, page);
                let bindings = button_bindings_for(
                    &profile,
                    Some(key),
                    app.map(AppContext::Foreground),
                    Some(device.layout),
                )
                .into_iter()
                .filter(|(button, _)| device.layout.slot_of(*button).is_some())
                .map(|(button, binding)| (button, flash_hook_binding(binding)))
                .collect();
                (page, bindings)
            })
            .collect()
    }

    /// The slots of each profile of the flash mouse [`Self::flash_hook_bindings`]
    /// serves that the app under the pointer binds otherwise than the focused
    /// app: a press of one runs its keystrokes only while that window has
    /// focus. Empty when bindings follow focus.
    pub(super) fn flash_unlike_focus(&self) -> BTreeSet<FlashRoute> {
        let Some((device, key)) = self.hooked_flash_device() else {
            return BTreeSet::new();
        };
        let (app, Some(_)) = self.mouse_context() else {
            return BTreeSet::new();
        };
        self.config
            .flash_profile_pages(key)
            .into_iter()
            .flat_map(|page| {
                let profile = self.config.flash_profile_config(key, page);
                buttons_unlike_focus(&profile, Some(key), app, self.current_app.as_ref())
                    .into_iter()
                    .filter(|slot| device.layout.slot_of(*slot).is_some())
                    .map(move |slot| FlashRoute { page, slot })
            })
            .collect()
    }

    /// The route of the flash mouse whose slots the hook runs
    /// ([`Self::hooked_flash_device`]).
    pub(super) fn flash_route_owner(&self) -> Option<DeviceRoute> {
        self.hooked_flash_device()
            .map(|(device, _)| device.route.clone())
    }

    /// The flash mouse whose slots the hook runs, and its configuration key:
    /// the first online, enabled one. The hook cannot tell two such mice
    /// apart, so a second one shares the first's.
    fn hooked_flash_device(&self) -> Option<(&FlashDevice, &ConfigKey)> {
        self.flash_devices.iter().find_map(|device| {
            let key = device.config_key.as_ref()?;
            self.flash_device_live(device).then_some((device, key))
        })
    }
}

/// How often the agent looks at the profile each online flash mouse plays.
/// Its profile button tells the host nothing, and with no settings app open
/// nothing else reads the mouse: one register read per mouse per tick.
pub const FLASH_PROFILE_POLL: std::time::Duration = std::time::Duration::from_secs(2);

/// The ticks of [`watch_played_flash_profiles`], the first one period out:
/// the flash-write task's first sync reads the played profile at startup.
fn flash_profile_ticks() -> tokio::time::Interval {
    let mut tick = tokio::time::interval_at(
        tokio::time::Instant::now() + FLASH_PROFILE_POLL,
        FLASH_PROFILE_POLL,
    );
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    tick
}

/// Follow the profile each online flash mouse plays, for as long as the task
/// runs ([`Orchestrator::follow_played_profile`]). A mouse whose flash job
/// is queued or running is left to it: the job reads the profile itself.
pub async fn watch_played_flash_profiles(
    orchestrator: std::sync::Arc<tokio::sync::Mutex<Orchestrator>>,
    shared: SharedHandles,
) {
    let mut tick = flash_profile_ticks();
    loop {
        tick.tick().await;
        let routes = orchestrator.lock().await.online_flash_routes();
        for route in routes {
            if shared.flash_writes.played(&route).is_none() {
                continue;
            }
            match shared.read_played_flash_profile(&route).await {
                Ok(played) => orchestrator
                    .lock()
                    .await
                    .follow_played_profile(&route, played),
                Err(error) => tracing::debug!(%error, "the G700's played profile did not read"),
            }
        }
    }
}

impl SharedHandles {
    /// The onboard profiles of the flash mouse at `route`, read from it,
    /// with where its queued flash writes stand.
    pub async fn read_flash_profiles(
        &self,
        route: &DeviceRoute,
    ) -> Result<FlashProfiles, WriteError> {
        let mut profiles = self
            .device(route)
            .run(HidppOperation::ReadOnboard, |c| async move {
                openlogi_hid::read_g700_profiles_on(&c)
                    .await
                    .map_err(WriteError::from)
            })
            .await?;
        profiles.write = self.flash_writes.state(route).write;
        Ok(profiles)
    }

    /// The directory index of the profile the flash mouse at `route`
    /// plays, `None` for its factory profile: one register read.
    pub async fn read_played_flash_profile(
        &self,
        route: &DeviceRoute,
    ) -> Result<Option<u8>, WriteError> {
        self.device(route)
            .run(HidppOperation::ReadOnboard, |c| async move {
                openlogi_hid::read_g700_played_profile_on(&c)
                    .await
                    .map_err(WriteError::from)
            })
            .await
    }

    /// Apply `edit` to the flash mouse at `route`: a profile selection at
    /// once, anything else checked and queued with its other flash writes, or
    /// refused when they are ([`crate::flash_writes::FlashWrites::accepts`]).
    pub async fn edit_flash_profiles(
        &self,
        route: &DeviceRoute,
        edit: FlashProfileEdit,
    ) -> Result<(), WriteError> {
        if let FlashProfileEdit::Activate(profile) = edit {
            return self.select_flash_profile(route, profile).await;
        }
        openlogi_hid::check_g700_edit(&edit).map_err(WriteError::from)?;
        self.flash_writes.accepts(route)?;
        // Aimed at a page now: the slot an edit names moves when an earlier
        // queued edit disables a profile, and the played profile changes
        // with the mouse's profile button.
        let aimed = self
            .device(route)
            .run(HidppOperation::ReadOnboard, |c| async move {
                openlogi_hid::resolve_g700_edit_on(&c, &edit)
                    .await
                    .map_err(WriteError::from)
            })
            .await?;
        self.flash_writes
            .try_request(route.clone(), FlashJob::edit(aimed))
    }

    async fn select_flash_profile(
        &self,
        route: &DeviceRoute,
        profile: ProfileIndex,
    ) -> Result<(), WriteError> {
        let ticket = self.write_orders.flash.request(route);
        self.device(route)
            .run_in_order(
                HidppOperation::SelectOnboardProfile,
                ticket,
                |c| async move {
                    openlogi_hid::activate_g700_profile_on(&c, profile)
                        .await
                        .map_err(WriteError::from)
                },
            )
            .await
    }

    /// The flash-write task's executor for this agent's devices, ordered
    /// with the profile selections it makes ([`Self::edit_flash_profiles`]).
    #[must_use]
    pub fn flash_executor(&self) -> crate::flash_writes::G700FlashExecutor {
        crate::flash_writes::G700FlashExecutor {
            device: self.device_access(),
            hook_maps: self.hook_maps.clone(),
            order: self.write_orders.flash.clone(),
        }
    }

    /// Set the flash mouse at `route` to `dpi` live, then save it to the
    /// played profile's DPI mode the mouse was in — the one whose value it
    /// ran at — once the edits settle ([`crate::flash_writes::DEBOUNCE`]).
    /// When the DPI it ran at does not read, the change stays live only.
    pub async fn set_flash_dpi(&self, route: &DeviceRoute, dpi: Dpi) -> Result<(), WriteError> {
        let before = self
            .device(route)
            .run(HidppOperation::ReadDpi, |c| async move {
                let page = openlogi_hid::read_g700_played_page_on(&c)
                    .await
                    .map_err(WriteError::from)?;
                let from = openlogi_hid::get_dpi_info_on(&c).await?.current;
                Ok((page, from))
            })
            .await;
        self.set_dpi(route, dpi).await?;
        match before {
            Ok((Some(page), from)) if from != dpi => self.flash_writes.request(
                route.clone(),
                FlashJob::dpi(page, G700DpiSave { from, to: dpi }),
            ),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "the G700's profile or DPI did not read before the change — kept live only");
            }
        }
        Ok(())
    }

    /// Set `rate` on the flash mouse at `route`, then save it to the profile
    /// it played when it was set, once the edits settle. When that profile
    /// does not read, the change stays live only.
    pub async fn set_flash_report_rate(
        &self,
        route: &DeviceRoute,
        rate: ReportRate,
    ) -> Result<ReportRateInfo, WriteError> {
        let page = self
            .device(route)
            .run(HidppOperation::ReadOnboard, |c| async move {
                openlogi_hid::read_g700_played_page_on(&c)
                    .await
                    .map_err(WriteError::from)
            })
            .await;
        let info = self.set_report_rate(route, rate).await?;
        match page {
            Ok(Some(page)) if info.current == rate => self
                .flash_writes
                .request(route.clone(), FlashJob::rate(page, rate)),
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(%error, "the G700's profile did not read before the change — kept live only");
            }
        }
        Ok(info)
    }
}

/// What the configuration of each onboard profile of `device` wants of its
/// slots, by the profile's flash page.
fn flash_profile_intents(
    config: &Config,
    key: &ConfigKey,
    device: &FlashDevice,
) -> BTreeMap<u8, Vec<SlotIntent>> {
    config
        .flash_profile_pages(key)
        .into_iter()
        .map(|page| {
            let profile = config.flash_profile_config(key, page);
            let intents = flash_intents(&profile, key, device.layout, FlashHost::CURRENT);
            (page, intents)
        })
        .collect()
}

/// Logs each slot whose configured action the agent may not run, once per
/// change of what the configuration asks.
fn log_refused_slots(layout: &GamingLayout, intents: &[SlotIntent]) {
    for (button, intent) in layout.slots.iter().zip(intents) {
        match intent {
            SlotIntent::Refused(RefusedSlot::PrimaryButton) => tracing::warn!(
                ?button,
                "a primary button keeps its native click: an action only OpenLogi runs is refused there"
            ),
            SlotIntent::Refused(RefusedSlot::HookBlind) => tracing::info!(
                ?button,
                "this platform's hook cannot see agent buttons — the slot keeps its flash binding"
            ),
            SlotIntent::Refused(RefusedSlot::DeviceAction) => tracing::info!(
                ?button,
                "an action on the selected device cannot run for a flash slot — the slot keeps its flash binding"
            ),
            SlotIntent::Keep | SlotIntent::Native(_) | SlotIntent::Agent => {}
        }
    }
}

#[cfg(test)]
mod tests;
