//! Which mice are flash-bindings mice, when the orchestrator asks their
//! flash for a change, and the bindings it hands the hook.

use std::collections::BTreeMap;
use std::sync::Arc;

use openlogi_core::binding::{
    Action, AgentButtonHook, Binding, ButtonId, FlashWrite, G700, MouseButtonNumber, RefusedSlot,
    SlotIntent,
};
use openlogi_core::config::{Config, ConfigKey};
use openlogi_core::device::{
    Capabilities, DeviceInventory, DeviceKind, PairedDevice, ReceiverInfo,
};
use openlogi_core::hid::{FlashProfileEdit, ProfileIndex};

use super::super::Orchestrator;
use super::flash_devices;
use crate::observable::ObservableState;
use crate::watchers::inventory::{InventoryRefreshKind, InventorySnapshot};

fn g700_inventory(online: bool) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "G700 receiver".into(),
            vendor_id: 0x046d,
            product_id: 0xc531,
            unique_id: Some("C531A1".into()),
        },
        paired: vec![PairedDevice {
            slot: 1,
            codename: None,
            wpid: Some(0x1023),
            kind: DeviceKind::Mouse,
            online,
            battery: None,
            model_info: None,
            capabilities: Some(Capabilities {
                pointer: true,
                report_rate: true,
                flash_bindings: true,
                ..Capabilities::default()
            }),
            settings_revision: 0,
            hidpp10: true,
        }],
    }
}

fn g700_key() -> ConfigKey {
    flash_devices(&Config::default(), &[g700_inventory(true)])
        .pop()
        .expect("the G700 is a flash-bindings mouse")
        .config_key
        .expect("a receiver G700 is keyed")
}

/// The page of the profile the settings app edits in these tests.
const EDITED: u8 = 4;
/// The page of another profile, whose G6 pastes.
const OTHER: u8 = 2;

/// `button` bound to `action` in the profile on [`EDITED`], and G6 to Paste
/// in the one on [`OTHER`].
fn config_binding(button: ButtonId, action: Action) -> Config {
    let mut config = Config::default();
    let key = g700_key();
    config.select_flash_profile(&key, OTHER);
    config.edit_device(&key, |device| {
        device
            .bindings
            .insert(ButtonId::G6, Binding::Single(Action::Paste));
    });
    config.select_flash_profile(&key, EDITED);
    config.edit_device(&key, |device| {
        device.bindings.insert(button, Binding::Single(action));
    });
    config
}

/// What a slot bound to an action only the agent runs asks on this host:
/// the agent's, unless its hook cannot see agent buttons.
fn routed() -> SlotIntent {
    match AgentButtonHook::CURRENT {
        AgentButtonHook::Sees => SlotIntent::Agent,
        AgentButtonHook::Blind => SlotIntent::Refused(RefusedSlot::HookBlind),
    }
}

fn orchestrator(config: Config) -> Orchestrator {
    Orchestrator::new(config, Arc::new(ObservableState::new("test".to_string())))
}

/// Apply an enumeration that found `inventories`.
fn refresh(orch: &mut Orchestrator, inventories: &[DeviceInventory]) {
    orch.refresh_inventory(
        InventorySnapshot {
            inventories: inventories.to_vec(),
            standalone: Vec::new(),
            hid_open_failures: false,
        },
        InventoryRefreshKind::Observed,
    );
}

fn route(orch: &Orchestrator) -> openlogi_hid::DeviceRoute {
    orch.flash_devices[0].route.clone()
}

#[test]
fn only_a_mouse_that_reports_flash_bindings_is_one() {
    let devices = flash_devices(&Config::default(), &[g700_inventory(false)]);
    assert_eq!(devices.len(), 1);
    assert_eq!(devices[0].layout.slots, G700.slots);
    assert!(!devices[0].online);

    let mut other = g700_inventory(true);
    other.paired[0].capabilities = Some(Capabilities::presumed_from_kind(DeviceKind::Mouse));
    assert!(flash_devices(&Config::default(), &[other]).is_empty());
}

#[test]
fn an_online_g700_is_asked_for_its_configured_bindings_once() {
    let mut orch = orchestrator(config_binding(ButtonId::G6, Action::Copy));
    refresh(&mut orch, &[g700_inventory(true)]);
    let route = route(&orch);
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Pending
    );
    let asked = orch
        .flash_asked
        .requested
        .get(&route)
        .cloned()
        .expect("asked");
    assert_eq!(asked.owner, g700_key());
    assert_eq!(
        asked.pages.keys().copied().collect::<Vec<_>>(),
        [OTHER, EDITED]
    );
    let g6 = G700.slot_of(ButtonId::G6).map(usize::from).expect("slot");
    for (page, intents) in &asked.pages {
        assert_eq!(intents[g6], routed(), "page {page}");
        assert!(
            intents
                .iter()
                .enumerate()
                .all(|(slot, intent)| slot == g6 || *intent == SlotIntent::Keep),
            "{intents:?}"
        );
    }
    refresh(&mut orch, &[g700_inventory(true)]);
    assert_eq!(orch.flash_asked.requested.get(&route), Some(&asked));

    let maps = orch.shared.hook_maps.read().expect("maps");
    assert_eq!(
        maps.flash_slot_bindings[&EDITED].get(&ButtonId::G6),
        Some(&Binding::Single(Action::Copy))
    );
    assert_eq!(
        maps.flash_slot_bindings[&OTHER].get(&ButtonId::G6),
        Some(&Binding::Single(Action::Paste)),
        "each profile runs its own binding"
    );
    assert!(
        maps.flash_slot_bindings
            .values()
            .flat_map(|bindings| bindings.keys())
            .all(|button| G700.slots.iter().any(|slot| slot.button == *button)),
        "only the G700's own slots"
    );
}

#[test]
fn a_mouse_that_sleeps_is_synced_again_when_it_returns() {
    let mut orch = orchestrator(config_binding(ButtonId::G6, Action::Copy));
    refresh(&mut orch, &[g700_inventory(true)]);
    let route = route(&orch);
    refresh(&mut orch, &[g700_inventory(false)]);
    assert!(orch.flash_asked.requested.is_empty());
    assert!(
        orch.shared
            .hook_maps
            .read()
            .expect("maps")
            .flash_slot_bindings
            .is_empty(),
        "an offline mouse runs nothing"
    );
    refresh(&mut orch, &[g700_inventory(true)]);
    assert!(orch.flash_asked.requested.contains_key(&route));
}

#[test]
fn a_config_change_asks_the_flash_again() {
    let mut orch = orchestrator(config_binding(ButtonId::G6, Action::Copy));
    refresh(&mut orch, &[g700_inventory(true)]);
    let route = route(&orch);
    orch.reload_config(config_binding(ButtonId::G6, Action::None));
    let slot = usize::from(G700.slot_of(ButtonId::G6).expect("slot"));
    let pages = &orch.flash_asked.requested[&route].pages;
    assert!(matches!(pages[&EDITED][slot], SlotIntent::Native(_)));
    assert_eq!(
        pages[&OTHER][slot],
        routed(),
        "the other profile is as it was"
    );
}

#[test]
fn selecting_another_profile_to_edit_asks_the_flash_nothing() {
    let mut orch = orchestrator(config_binding(ButtonId::G6, Action::Copy));
    refresh(&mut orch, &[g700_inventory(true)]);
    let route = route(&orch);
    let asked = orch.flash_asked.requested[&route].clone();
    let mut config = config_binding(ButtonId::G6, Action::Copy);
    assert!(config.select_flash_profile(&g700_key(), OTHER));
    orch.reload_config(config);
    assert_eq!(
        orch.flash_asked.requested[&route], asked,
        "the same profiles ask the same"
    );
}

#[test]
fn a_disabled_g700_is_left_alone() {
    let mut config = config_binding(ButtonId::G6, Action::Copy);
    if let Some(device) = config.devices.get_mut(&g700_key()) {
        device.enabled = false;
    }
    let mut orch = orchestrator(config);
    refresh(&mut orch, &[g700_inventory(true)]);
    assert!(orch.flash_asked.requested.is_empty());
    assert_eq!(
        orch.shared.flash_writes.state(&route(&orch)).write,
        FlashWrite::Idle
    );
    assert!(
        orch.shared
            .hook_maps
            .read()
            .expect("maps")
            .flash_slot_bindings
            .is_empty()
    );
}

/// A G700 disabled while its flash write waits out the debounce is not
/// written: the write is dropped, not left to run on a mouse the agent no
/// longer manages.
#[test]
fn disable_g700_before_flash_admission_boundary() {
    let mut orch = orchestrator(config_binding(ButtonId::G6, Action::Copy));
    refresh(&mut orch, &[g700_inventory(true)]);
    let route = route(&orch);
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Pending
    );

    let mut config = config_binding(ButtonId::G6, Action::Copy);
    config
        .devices
        .get_mut(&g700_key())
        .expect("the G700")
        .enabled = false;
    orch.reload_config(config);

    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Idle,
        "the queued write is dropped"
    );
    orch.shared
        .flash_writes
        .request(route.clone(), crate::flash_writes::FlashJob::default());
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Idle,
        "and no other is queued"
    );

    orch.reload_config(config_binding(ButtonId::G6, Action::Copy));
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Pending,
        "enabled again, it is synced"
    );
}

/// The flash of a disabled mouse is not written, so a profile edit asked of
/// it is refused rather than accepted and dropped: the settings app would
/// wait for a copy that never lands.
#[tokio::test]
async fn disabled_g700_copy_refusal_boundary() {
    for enabled in [false, true] {
        let mut config = config_binding(ButtonId::G6, Action::Copy);
        config.edit_device(&g700_key(), |device| device.enabled = enabled);
        let mut orch = orchestrator(config);
        refresh(&mut orch, &[g700_inventory(true)]);
        let route = route(&orch);
        let first = ProfileIndex::new(1).expect("profile 1");

        let result = orch
            .shared
            .edit_flash_profiles(&route, FlashProfileEdit::Duplicate(first))
            .await;

        // Enabled, the edit goes on to the mouse, and there is none here.
        let expected = if enabled {
            openlogi_hid::WriteError::DeviceNotFound
        } else {
            openlogi_hid::WriteError::DeviceDisabled
        };
        assert_eq!(result, Err(expected), "enabled: {enabled}");
    }
}

/// A profile selection asked while a flash write of the same mouse is queued
/// ahead of it waits for that write: both take the mouse's flash write order,
/// so neither lands on a profile the other was about to change.
#[tokio::test]
async fn a_profile_selection_waits_for_the_flash_write_asked_before_it() {
    let mut orch = orchestrator(Config::default());
    refresh(&mut orch, &[g700_inventory(true)]);
    let route = route(&orch);
    let shared = orch.shared.clone();
    let earlier = shared.write_orders.flash.request(&route);
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let write = tokio::spawn(earlier.in_order(|| async move {
        released.await.ok();
    }));
    let select = tokio::spawn({
        let shared = shared.clone();
        let route = route.clone();
        async move {
            let first = ProfileIndex::new(1).expect("profile 1");
            shared
                .edit_flash_profiles(&route, FlashProfileEdit::Activate(first))
                .await
        }
    });
    for _ in 0..32 {
        tokio::task::yield_now().await;
    }
    assert!(!select.is_finished(), "the selection waits its turn");

    release.send(()).expect("the write waits for its release");
    let bound = std::time::Duration::from_secs(5);
    tokio::time::timeout(bound, write)
        .await
        .expect("the write ends once released")
        .expect("write");
    let result = tokio::time::timeout(bound, select)
        .await
        .expect("the selection runs once the write ends")
        .expect("select");
    assert!(
        matches!(result, Err(openlogi_hid::WriteError::DeviceNotFound)),
        "then it runs, and finds no mouse here: {result:?}"
    );
}

/// Stands in for the G700: every job finds it playing directory profile `0`.
struct Plays(u8);

impl crate::flash_writes::FlashExecutor for Plays {
    fn execute(
        &self,
        _route: &openlogi_hid::DeviceRoute,
        job: &mut openlogi_hid::G700Job,
        admission: &crate::flash_writes::Admission<'_>,
    ) -> impl Future<Output = Result<crate::flash_writes::FlashOutcome, String>> + Send {
        let outcome = if admission.admit() {
            job.edits.clear();
            Ok(crate::flash_writes::FlashOutcome {
                profile: Some(self.0),
                page: Some(OTHER),
                plan: openlogi_core::binding::FlashPlan::default(),
            })
        } else {
            Err("not admitted".into())
        };
        std::future::ready(outcome)
    }
}

/// A press of the mouse's profile button reaches the host only through a
/// read of its current profile: the agent syncs the new profile and asks
/// clients to read its settings again, once.
#[tokio::test(start_paused = true)]
async fn a_profile_switched_on_the_mouse_is_synced_and_announced() {
    let mut orch = orchestrator(config_binding(ButtonId::G6, Action::Copy));
    refresh(&mut orch, &[g700_inventory(true)]);
    let route = route(&orch);
    assert_eq!(orch.online_flash_routes(), std::slice::from_ref(&route));
    orch.shared.flash_writes.start(Plays(0));
    tokio::time::sleep(crate::flash_writes::DEBOUNCE * 2).await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(orch.shared.flash_writes.played(&route), Some(Some(0)));
    let epoch =
        |orch: &Orchestrator| orch.observable.snapshot().inventory[0].paired[0].settings_revision;
    let before = epoch(&orch);

    orch.follow_played_profile(&route, Some(0));
    assert_eq!(epoch(&orch), before, "the same profile: nothing to say");

    orch.follow_played_profile(&route, Some(1));
    assert_eq!(epoch(&orch), before + 1, "clients read the new profile");
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Pending,
        "and its buttons are synced"
    );
    orch.follow_played_profile(&route, Some(1));
    assert_eq!(epoch(&orch), before + 1, "announced once");
    tokio::time::timeout(
        crate::flash_writes::DEBOUNCE * 10,
        orch.shared.flash_writes.shutdown(),
    )
    .await
    .expect("the exit has no write to wait for");
}

/// The watch's first look at the mouse is one period after it starts, not at
/// once: the agent's first flash sync reads the played profile itself.
#[tokio::test(start_paused = true)]
async fn flash_profile_first_poll_boundary() {
    let started = tokio::time::Instant::now();
    let mut ticks = super::flash_profile_ticks();
    assert_eq!(ticks.tick().await - started, super::FLASH_PROFILE_POLL);
    assert_eq!(ticks.tick().await - started, super::FLASH_PROFILE_POLL * 2);
}

/// A G700 on its cable as the probe lists it: no model info, no receiver
/// identity.
fn wired_g700_inventory() -> DeviceInventory {
    let mut inventory = g700_inventory(true);
    inventory.receiver = ReceiverInfo {
        name: "G700".into(),
        vendor_id: 0x046d,
        product_id: 0xc06b,
        unique_id: None,
    };
    inventory.paired[0].slot = 0xff;
    inventory.paired[0].wpid = None;
    inventory
}

/// Nothing identifies a G700 on its cable beyond its route, so no bindings
/// are kept for it — but it is a flash mouse all the same: its profiles,
/// DPI and report rate, which live on the mouse, are served.
#[test]
fn a_wired_g700_is_a_flash_mouse_without_bindings() {
    let mut orch = orchestrator(Config::default());
    refresh(&mut orch, &[wired_g700_inventory()]);
    let [device] = orch.flash_devices.as_slice() else {
        panic!("one flash mouse: {:?}", orch.flash_devices);
    };
    assert_eq!(device.config_key, None);
    let route = device.route.clone();
    assert!(matches!(route, openlogi_hid::DeviceRoute::Direct { .. }));
    assert!(orch.is_flash_device(&route));
    orch.read_flash_bindings(&route)
        .expect("its flash state is served");
    assert_eq!(orch.online_flash_routes(), std::slice::from_ref(&route));
    assert!(orch.flash_asked.requested.is_empty(), "no bindings to sync");
    assert!(orch.flash_hook_bindings().is_empty());
}

/// A G700 on its cable has no bindings to sync, yet it is synced once as it
/// comes online, so the watch of its profile button knows the profile it
/// plays and follows a switch to another.
#[tokio::test(start_paused = true)]
async fn wired_g700_initial_profile_poll_boundary() {
    let mut orch = orchestrator(Config::default());
    refresh(&mut orch, &[wired_g700_inventory()]);
    let route = route(&orch);
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Pending,
        "one sync is asked"
    );
    orch.shared.flash_writes.start(Plays(0));
    tokio::time::sleep(crate::flash_writes::DEBOUNCE * 2).await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(orch.shared.flash_writes.played(&route), Some(Some(0)));
    refresh(&mut orch, &[wired_g700_inventory()]);
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Idle,
        "asked once while it stays online"
    );

    orch.follow_played_profile(&route, Some(1));
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Pending,
        "a switch on the mouse is followed"
    );
    tokio::time::timeout(
        crate::flash_writes::DEBOUNCE * 10,
        orch.shared.flash_writes.shutdown(),
    )
    .await
    .expect("the exit has no write to wait for");
}

/// The hook runs the slots of one G700 only. A sync of another — one on its
/// cable, which has no bindings to route — leaves that mouse's agent buttons
/// alone; a change of the mouse the hook serves drops them.
#[test]
fn keyless_g700_sync_preserves_hook_routes_boundary() {
    use crate::runtime::hook::FlashRoute;

    let mut orch = orchestrator(config_binding(ButtonId::G6, Action::Copy));
    let both = [g700_inventory(true), wired_g700_inventory()];
    refresh(&mut orch, &both);
    let wireless = orch
        .flash_devices
        .iter()
        .find(|device| device.config_key.is_some())
        .expect("the wireless G700")
        .route
        .clone();
    let wired = orch
        .flash_devices
        .iter()
        .find(|device| device.config_key.is_none())
        .expect("the wired G700")
        .route
        .clone();
    let number = MouseButtonNumber::try_new(16).expect("a button number");
    let routed = BTreeMap::from([(
        number,
        FlashRoute {
            page: EDITED,
            slot: ButtonId::G6,
        },
    )]);
    let published = |orch: &Orchestrator| {
        orch.shared
            .hook_maps
            .read()
            .expect("maps")
            .flash_routes
            .clone()
    };
    crate::flash_writes::publish_flash_routes(&orch.shared.hook_maps, &wireless, routed.clone());

    crate::flash_writes::publish_flash_routes(&orch.shared.hook_maps, &wired, BTreeMap::new());
    assert_eq!(
        published(&orch),
        routed,
        "the wired mouse's sync routes nothing here"
    );
    refresh(&mut orch, &both);
    assert_eq!(published(&orch), routed, "a rebuild keeps them");

    let mut config = config_binding(ButtonId::G6, Action::Copy);
    config
        .devices
        .get_mut(&g700_key())
        .expect("the G700")
        .enabled = false;
    orch.reload_config(config);
    assert!(
        published(&orch).is_empty(),
        "the hook no longer runs that mouse's slots"
    );
}

/// The hook's flash slots carry the pointer context their bindings were
/// chosen for: a slot the app under the pointer binds otherwise than the
/// focused app is marked so, on its own profile's page, and no other.
#[test]
fn flash_pointer_profile_focus_boundary() {
    use openlogi_core::app::{ForegroundApp, ProcessId};
    use openlogi_hook::{PointerContext, PointerTarget};

    let mut config = config_binding(ButtonId::G6, Action::Copy);
    config.edit_device(&g700_key(), |device| {
        device.set_per_app_binding(&"browser".into(), ButtonId::G6, Some(Action::Undo));
    });
    let mut orch = orchestrator(config);
    refresh(&mut orch, &[g700_inventory(true)]);
    orch.set_current_app(Some(ForegroundApp::unnamed("editor".into())));
    orch.set_pointer_context(PointerContext {
        app: Some(ForegroundApp::unnamed("browser".into())),
        target: PointerTarget::Window {
            process_id: ProcessId::new(41).expect("a process id"),
            window_id: 7,
        },
    });

    let maps = orch.shared.hook_maps.read().expect("maps");
    assert_eq!(
        maps.flash_unlike_focus,
        std::collections::BTreeSet::from([crate::runtime::hook::FlashRoute {
            page: EDITED,
            slot: ButtonId::G6,
        }])
    );
    assert_eq!(
        maps.flash_slot_bindings[&EDITED].get(&ButtonId::G6),
        Some(&Binding::Single(Action::Undo)),
        "the hovered browser's binding"
    );
}
