//! Which mice are flash-bindings mice, when the orchestrator asks their
//! flash for a change, and the bindings it hands the hook.

use std::sync::Arc;

use openlogi_core::binding::{
    Action, AgentButtonHook, Binding, ButtonId, FlashWrite, G700, RefusedSlot, SlotIntent,
};
use openlogi_core::config::Config;
use openlogi_core::device::{
    Capabilities, DeviceInventory, DeviceKind, PairedDevice, ReceiverInfo,
};
use openlogi_core::hid::{FlashProfileEdit, ProfileIndex};

use super::super::Orchestrator;
use super::flash_devices;
use crate::observable::ObservableState;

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

fn g700_key() -> String {
    flash_devices(&Config::default(), &[g700_inventory(true)])
        .pop()
        .expect("the G700 is a flash-bindings mouse")
        .config_key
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
    config.set_binding(&key, ButtonId::G6, Binding::Single(Action::Paste));
    config.select_flash_profile(&key, EDITED);
    config.set_binding(&key, button, Binding::Single(action));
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
    orch.refresh_inventory(&[g700_inventory(true)], &[], false);
    let route = route(&orch);
    assert_eq!(
        orch.shared.flash_writes.state(&route).write,
        FlashWrite::Pending
    );
    let asked = orch.flash_requested.get(&route).cloned().expect("asked");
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
    orch.refresh_inventory(&[g700_inventory(true)], &[], false);
    assert_eq!(orch.flash_requested.get(&route), Some(&asked));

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
    orch.refresh_inventory(&[g700_inventory(true)], &[], false);
    let route = route(&orch);
    orch.refresh_inventory(&[g700_inventory(false)], &[], false);
    assert!(orch.flash_requested.is_empty());
    assert!(
        orch.shared
            .hook_maps
            .read()
            .expect("maps")
            .flash_slot_bindings
            .is_empty(),
        "an offline mouse runs nothing"
    );
    orch.refresh_inventory(&[g700_inventory(true)], &[], false);
    assert!(orch.flash_requested.contains_key(&route));
}

#[test]
fn a_config_change_asks_the_flash_again() {
    let mut orch = orchestrator(config_binding(ButtonId::G6, Action::Copy));
    orch.refresh_inventory(&[g700_inventory(true)], &[], false);
    let route = route(&orch);
    orch.reload_config(config_binding(ButtonId::G6, Action::None));
    let slot = usize::from(G700.slot_of(ButtonId::G6).expect("slot"));
    let pages = &orch.flash_requested[&route].pages;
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
    orch.refresh_inventory(&[g700_inventory(true)], &[], false);
    let route = route(&orch);
    let asked = orch.flash_requested[&route].clone();
    let mut config = config_binding(ButtonId::G6, Action::Copy);
    assert!(config.select_flash_profile(&g700_key(), OTHER));
    orch.reload_config(config);
    assert_eq!(
        orch.flash_requested[&route], asked,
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
    orch.refresh_inventory(&[g700_inventory(true)], &[], false);
    assert!(orch.flash_requested.is_empty());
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

/// A profile selection asked while a flash write of the same mouse is queued
/// ahead of it waits for that write: both take the mouse's flash write order,
/// so neither lands on a profile the other was about to change.
#[tokio::test]
async fn a_profile_selection_waits_for_the_flash_write_asked_before_it() {
    let mut orch = orchestrator(Config::default());
    orch.refresh_inventory(&[g700_inventory(true)], &[], false);
    let route = route(&orch);
    let shared = orch.shared.clone();
    let earlier = shared.flash_order.request(&route);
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
    write.await.expect("write");
    let result = select.await.expect("select");
    assert!(
        matches!(result, Err(openlogi_hid::WriteError::DeviceNotFound)),
        "then it runs, and finds no mouse here: {result:?}"
    );
}
