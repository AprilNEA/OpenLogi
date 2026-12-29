//! Merging the old copies of a Bluetooth keyboard, as the Device tab offers it.
//! The query lists the copies that still hold settings; the commit folds the
//! chosen settings into the keyboard online.

use std::collections::BTreeSet;
use std::sync::Arc;

use gpui::AppContext;
use openlogi_core::binding::{Action, Binding, ButtonId};
use openlogi_core::config::{
    Config, DeviceConfig, DeviceIdentity, DisableKey, Leftover, LeftoverWinner, LinkConfig,
};
use openlogi_core::device::{
    Capabilities, DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports, PairedDevice,
    ReceiverInfo,
};
use openlogi_core::hid::{
    DIRECT_DEVICE_INDEX, DeviceRoute, DisableKeysMask, DisableKeysState, FnLockState,
};
use openlogi_ipc::SavedConfigVerdict;
use tokio::sync::mpsc::UnboundedReceiver;

use super::fn_lock::keyboard_inventory;
use crate::services::assets::AssetResolver;
use crate::services::ipc::{Command, ConfigReloadContext, ReadFnLock, SetFnLock};
use crate::state::devices::DeviceRecord;
use crate::state::events::{StateEvent, StateEvents};
use crate::state::load::{FnLockLoad, Load};
use crate::state::{AppState, ConfigPersistence, ConfigReconciliation, DeviceKey, Sources};

const K380_PID: u16 = 0xb342;
pub(crate) const K380_ROUTE: &str = "direct:046d:b342";
pub(crate) const SERIAL: &str = "00:00:5e:00:53:01";
pub(crate) const CANONICAL: &str = "serial:00:00:5e:00:53:01";
pub(crate) const COPY: &str = "unit:6b000000";

pub(crate) fn bluetooth() -> DeviceTransports {
    DeviceTransports {
        bluetooth: true,
        ..DeviceTransports::default()
    }
}

/// The K380 on its direct route, online, with `serial` as its OS serial.
pub(crate) fn keyboard(serial: Option<&str>, transports: DeviceTransports) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Keyboard K380".into(),
            vendor_id: 0x046d,
            product_id: K380_PID,
            unique_id: None,
        },
        paired: vec![PairedDevice {
            slot: DIRECT_DEVICE_INDEX,
            codename: Some("K380".into()),
            wpid: None,
            kind: DeviceKind::Keyboard,
            online: true,
            battery: None,
            model_info: Some(DeviceModelInfo {
                entity_count: 2,
                serial_number: serial.map(str::to_string),
                unit_id: [0x6b, 0, 0, 0],
                transports,
                model_ids: [K380_PID, 0, 0],
                extended_model_id: 0,
            }),
            capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Keyboard)),
            settings_revision: 0,
            hidpp10: false,
        }],
    }
}

/// The online keyboard's own entry: linked to its route, with one setting.
fn keyboard_entry() -> DeviceConfig {
    let mut entry = DeviceConfig::default();
    entry.fn_lock = Some(true);
    entry
        .links
        .insert(K380_ROUTE.to_string(), LinkConfig::default());
    entry
}

/// The copy left by an earlier connection: Bluetooth-only, linked to the same
/// route, with a binding and a setting that differs from the keyboard's own.
fn copy_entry() -> DeviceConfig {
    let mut entry = DeviceConfig::default();
    entry.identity = Some(DeviceIdentity {
        display_name: "K380".into(),
        model_info: Some(DeviceModelInfo {
            entity_count: 2,
            serial_number: None,
            unit_id: [0x6b, 0, 0, 0],
            transports: bluetooth(),
            model_ids: [K380_PID, 0, 0],
            extended_model_id: 0,
        }),
        codename: None,
        kind: DeviceKind::Keyboard,
        capabilities: Capabilities::presumed_from_kind(DeviceKind::Keyboard),
        light_capabilities: None,
        driver_id: None,
        registry_model_id: None,
    });
    entry.fn_lock = Some(false);
    entry
        .links
        .insert(K380_ROUTE.to_string(), LinkConfig::default());
    entry
        .bindings
        .insert(ButtonId::Back, Binding::Single(Action::Copy));
    entry
}

pub(crate) fn config_with_copy() -> Config {
    let mut config = Config::default();
    config
        .devices
        .insert(CANONICAL.to_string(), keyboard_entry());
    config.devices.insert(COPY.to_string(), copy_entry());
    config
}

fn state_with(
    config: Config,
    inventories: &[DeviceInventory],
) -> (AppState, UnboundedReceiver<Command>) {
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories,
        ..Sources::in_memory(config, &AssetResolver::new(), commands)
    });
    (state, receiver)
}

fn online_key(state: &AppState) -> DeviceKey {
    state
        .devices()
        .iter()
        .find(|record| record.is_online())
        .expect("the keyboard is online")
        .device_key()
}

fn copy_keys(copies: &[Leftover]) -> Vec<&str> {
    copies.iter().map(|copy| copy.key.as_str()).collect()
}

#[test]
fn the_copy_that_holds_settings_is_offered_for_the_online_keyboard() {
    let (state, _commands) = state_with(config_with_copy(), &[keyboard(Some(SERIAL), bluetooth())]);

    let copies = state.device_leftovers(&online_key(&state));

    assert_eq!(copy_keys(&copies), [COPY]);
    assert_eq!(copies[0].settings.bindings.len(), 1);
}

#[test]
fn an_offline_keyboard_offers_no_copies() {
    let mut offline = keyboard(Some(SERIAL), bluetooth());
    offline.paired[0].online = false;
    let (state, _commands) = state_with(config_with_copy(), &[offline]);
    let record = state
        .devices()
        .iter()
        .find(|record| record.config_key == CANONICAL)
        .expect("the keyboard is listed while offline");

    assert!(state.device_leftovers(&record.device_key()).is_empty());
}

#[test]
fn a_usb_keyboard_offers_no_copies() {
    let usb = DeviceTransports {
        usb: true,
        ..DeviceTransports::default()
    };
    let (state, _commands) = state_with(config_with_copy(), &[keyboard(Some(SERIAL), usb)]);

    assert!(state.device_leftovers(&online_key(&state)).is_empty());
}

#[test]
fn a_keyboard_without_copies_offers_none() {
    let (state, _commands) = state_with(Config::default(), &[keyboard(Some(SERIAL), bluetooth())]);

    assert!(state.device_leftovers(&online_key(&state)).is_empty());
}

#[test]
fn a_query_changes_nothing() {
    let (state, _commands) = state_with(config_with_copy(), &[keyboard(Some(SERIAL), bluetooth())]);

    let _copies = state.device_leftovers(&online_key(&state));

    assert!(state.config.devices.contains_key(COPY));
    assert_eq!(state.config.devices[CANONICAL].fn_lock, Some(true));
}

#[test]
fn merging_with_this_keyboard_keeps_its_setting_and_takes_the_binding_of_the_copy() {
    let (mut state, _commands) =
        state_with(config_with_copy(), &[keyboard(Some(SERIAL), bluetooth())]);
    let key = online_key(&state);

    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::ThisKeyboard);

    assert!(!state.config.devices.contains_key(COPY));
    let merged = &state.config.devices[CANONICAL];
    assert_eq!(merged.fn_lock, Some(true));
    assert_eq!(
        merged.bindings.get(&ButtonId::Back),
        Some(&Binding::Single(Action::Copy))
    );
    assert_eq!(
        state.button_bindings().get(&ButtonId::Back),
        Some(&Action::Copy),
        "the bindings panel reads the merged entry"
    );
}

#[test]
fn merging_with_the_copy_takes_its_settings() {
    let (mut state, _commands) =
        state_with(config_with_copy(), &[keyboard(Some(SERIAL), bluetooth())]);
    let key = online_key(&state);

    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::Leftover(COPY.to_string()));

    assert!(!state.config.devices.contains_key(COPY));
    assert_eq!(state.config.devices[CANONICAL].fn_lock, Some(false));
}

#[test]
fn a_stale_key_changes_nothing() {
    let (mut state, _commands) =
        state_with(config_with_copy(), &[keyboard(Some(SERIAL), bluetooth())]);

    let _events = state.commit_merge_leftovers(
        &DeviceKey::from("serial:gone"),
        &LeftoverWinner::ThisKeyboard,
    );

    assert!(state.config.devices.contains_key(COPY));
    assert_eq!(state.config.devices[CANONICAL].fn_lock, Some(true));
}

#[test]
fn a_winner_that_is_not_a_copy_changes_nothing() {
    let (mut state, _commands) =
        state_with(config_with_copy(), &[keyboard(Some(SERIAL), bluetooth())]);
    let key = online_key(&state);

    let _events =
        state.commit_merge_leftovers(&key, &LeftoverWinner::Leftover("unit:9b000000".to_string()));

    assert!(state.config.devices.contains_key(COPY));
    assert_eq!(state.config.devices[CANONICAL].fn_lock, Some(true));
}

#[test]
fn merging_removes_the_card_of_the_copy() {
    let (mut state, _commands) =
        state_with(config_with_copy(), &[keyboard(Some(SERIAL), bluetooth())]);
    let key = online_key(&state);
    assert!(
        state
            .devices()
            .iter()
            .any(|record| record.config_key == COPY)
    );

    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::ThisKeyboard);

    assert!(
        state
            .devices()
            .iter()
            .all(|record| record.config_key != COPY)
    );
    assert!(
        state
            .devices()
            .iter()
            .any(|record| record.config_key == CANONICAL)
    );
}

#[test]
fn merging_away_the_selected_copy_selects_the_keyboard_it_merged_into() {
    let (mut state, _commands) = state_with(
        config_with_copy(),
        &[
            keyboard_inventory(true),
            keyboard(Some(SERIAL), bluetooth()),
        ],
    );
    let key = record_key(&state, CANONICAL);
    let copy = state
        .devices()
        .iter()
        .position(|record| record.config_key == COPY)
        .expect("the copy is listed");
    let _events = state.select_device(copy);

    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::ThisKeyboard);

    assert_ne!(
        state.devices()[0].config_key,
        CANONICAL,
        "the first card is another keyboard"
    );
    assert_eq!(
        state.current_record().expect("selected").config_key,
        CANONICAL
    );
}

#[test]
fn two_online_twins_offer_no_copies_and_merge_nothing() {
    let twin = keyboard(Some("00:00:5e:00:53:02"), bluetooth());
    let (mut state, _commands) = state_with(
        config_with_copy(),
        &[keyboard(Some(SERIAL), bluetooth()), twin],
    );
    let keys: Vec<DeviceKey> = state
        .devices()
        .iter()
        .filter(|record| record.is_online())
        .map(super::super::devices::DeviceRecord::device_key)
        .collect();
    assert_eq!(keys.len(), 2, "both twins are online");
    for key in &keys {
        assert!(state.device_leftovers(key).is_empty());
    }

    let _events =
        state.commit_merge_leftovers(&keys[0], &LeftoverWinner::Leftover(COPY.to_string()));

    assert!(state.config.devices.contains_key(COPY));
    assert_eq!(state.config.devices[CANONICAL].fn_lock, Some(true));
}

#[test]
fn a_failed_save_rolls_the_merge_back() {
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[keyboard(Some(SERIAL), bluetooth())],
        persistence: ConfigPersistence::ReadOnly("read-only".into()),
        ..Sources::in_memory(config_with_copy(), &AssetResolver::new(), commands)
    });
    let key = online_key(&state);
    let bindings_before = state.button_bindings().clone();

    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::ThisKeyboard);

    assert!(state.config.devices.contains_key(COPY));
    assert_eq!(state.config.devices[CANONICAL].fn_lock, Some(true));
    assert!(
        state
            .devices()
            .iter()
            .any(|record| record.config_key == COPY)
    );
    assert_eq!(state.button_bindings(), &bindings_before);
}

fn card_name(state: &AppState, config_key: &str) -> String {
    state
        .devices()
        .iter()
        .find(|record| record.config_key == config_key)
        .expect("the keyboard is listed")
        .display_name
        .clone()
}

#[test]
fn merging_shows_the_custom_name_the_copy_held() {
    let mut config = config_with_copy();
    config.set_device_custom_name(COPY, Some("Office".to_string()));
    let (mut state, _commands) = state_with(config, &[keyboard(Some(SERIAL), bluetooth())]);
    let key = online_key(&state);
    assert_ne!(card_name(&state, CANONICAL), "Office");

    let events = state.commit_merge_leftovers(&key, &LeftoverWinner::ThisKeyboard);

    assert_eq!(card_name(&state, CANONICAL), "Office");
    assert!(events.contains(&StateEvent::InventoryChanged));
}

#[test]
fn the_winners_custom_name_wins_when_both_have_one() {
    let named_both = || {
        let mut config = config_with_copy();
        config.set_device_custom_name(CANONICAL, Some("Mine".to_string()));
        config.set_device_custom_name(COPY, Some("Office".to_string()));
        config
    };
    let (mut state, _commands) = state_with(named_both(), &[keyboard(Some(SERIAL), bluetooth())]);
    let key = online_key(&state);
    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::ThisKeyboard);
    assert_eq!(card_name(&state, CANONICAL), "Mine");

    let (mut state, _commands) = state_with(named_both(), &[keyboard(Some(SERIAL), bluetooth())]);
    let key = online_key(&state);
    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::Leftover(COPY.to_string()));
    assert_eq!(card_name(&state, CANONICAL), "Office");
}

#[test]
fn a_failed_save_keeps_the_old_card_name() {
    let mut config = config_with_copy();
    config.set_device_custom_name(COPY, Some("Office".to_string()));
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[keyboard(Some(SERIAL), bluetooth())],
        persistence: ConfigPersistence::ReadOnly("read-only".into()),
        ..Sources::in_memory(config, &AssetResolver::new(), commands)
    });
    let key = online_key(&state);
    let before = card_name(&state, CANONICAL);

    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::ThisKeyboard);

    assert_eq!(card_name(&state, CANONICAL), before);
}

/// The K380 with the Fn-lock control, online on its Bluetooth route.
fn fn_lock_keyboard() -> DeviceInventory {
    let mut inventory = keyboard(Some(SERIAL), bluetooth());
    inventory.paired[0].capabilities = Some(Capabilities {
        fn_lock: true,
        ..Capabilities::presumed_from_kind(DeviceKind::Keyboard)
    });
    inventory
}

/// [`config_with_copy`] with the Fn-lock setting of each entry as given.
fn config_with_fn_locks(keyboard: Option<bool>, copy: Option<bool>) -> Config {
    let mut config = config_with_copy();
    config
        .devices
        .get_mut(CANONICAL)
        .expect("the keyboard entry")
        .fn_lock = keyboard;
    config
        .devices
        .get_mut(COPY)
        .expect("the copy entry")
        .fn_lock = copy;
    config
}

fn drain_commands(receiver: &mut UnboundedReceiver<Command>) -> Vec<Command> {
    std::iter::from_fn(|| receiver.try_recv().ok()).collect()
}

fn fn_lock_writes(commands: &[Command]) -> Vec<&SetFnLock> {
    commands
        .iter()
        .filter_map(|command| match command {
            Command::SetFnLock(write) => Some(write),
            _ => None,
        })
        .collect()
}

fn reload_count(commands: &[Command]) -> usize {
    commands
        .iter()
        .filter(|command| matches!(command, Command::ReloadConfig(_)))
        .count()
}

fn route_of(state: &AppState, key: &DeviceKey) -> DeviceRoute {
    state
        .devices()
        .iter()
        .find(|record| record.device_key() == *key)
        .and_then(DeviceRecord::addressable_route)
        .cloned()
        .expect("the keyboard is online with a route")
}

/// Install `state` as the GPUI state, with the device reads of its selected
/// device loaded.
fn install_state(cx: &mut gpui::TestAppContext, state: AppState) {
    cx.update(|cx| {
        let runtime: Arc<dyn swr_core::Runtime> = Arc::new(swr_gpui::GpuiRuntime::new(cx));
        let client = swr_core::SwrClient::builder().build(runtime.clone());
        let state = cx.new(|_| {
            let mut state = state;
            state.connect_device_reads(client, runtime);
            state
        });
        AppState::set_global(state, cx);
        AppState::load_current_device_reads(cx);
    });
    cx.run_until_parked();
}

/// Answer every Fn-lock read asked for, with `fn_lock`; the number answered.
fn answer_fn_lock_reads(receiver: &mut UnboundedReceiver<Command>, fn_lock: bool) -> usize {
    let mut answered = 0;
    for command in drain_commands(receiver) {
        if let Command::ReadFnLock(ReadFnLock { reply, .. }) = command {
            let _ = reply.send(Ok(FnLockState {
                fn_lock,
                default_fn_lock: Some(true),
            }));
            answered += 1;
        }
    }
    answered
}

fn shown_fn_lock(cx: &gpui::TestAppContext) -> bool {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_fn_lock_shown()
    })
}

fn merge_into(cx: &mut gpui::TestAppContext, key: &DeviceKey) -> StateEvents {
    cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.commit_merge_leftovers(key, &LeftoverWinner::Leftover(COPY.to_string()))
        })
    })
}

/// The key of the record whose config entry is `config_key`.
fn record_key(state: &AppState, config_key: &str) -> DeviceKey {
    state
        .devices()
        .iter()
        .find(|record| record.config_key == config_key)
        .expect("the record is listed")
        .device_key()
}

#[gpui::test]
fn merging_writes_the_merged_fn_lock_to_the_survivor_and_shows_it(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = state_with(
        config_with_fn_locks(Some(true), Some(false)),
        &[fn_lock_keyboard()],
    );
    let key = record_key(&state, CANONICAL);
    let route = route_of(&state, &key);
    install_state(cx, state);
    assert_eq!(answer_fn_lock_reads(&mut receiver, true), 1);
    cx.run_until_parked();
    assert!(shown_fn_lock(cx));
    drain_commands(&mut receiver);

    let events = merge_into(cx, &key);

    assert!(events.contains(&StateEvent::FnLockChanged(key.clone())));
    assert!(!shown_fn_lock(cx), "the row shows the merged value");
    let commands = drain_commands(&mut receiver);
    assert_eq!(reload_count(&commands), 1);
    let [write] = fn_lock_writes(&commands)[..] else {
        panic!("expected exactly one Fn-lock write");
    };
    assert_eq!(write.route, route);
    assert!(!write.fn_lock);
    assert_eq!(write.key, key);
    let kept = cx.read(|cx| {
        let state = AppState::try_read(cx).expect("state installed");
        matches!(
            state.pointer.reads.fn_lock_load(&key),
            Some(FnLockLoad::Ready(reading)) if reading.default_fn_lock == Some(true)
        )
    });
    assert!(kept, "the optimistic reading keeps default_fn_lock");
}

#[test]
fn merging_an_unchanged_or_absent_fn_lock_writes_nothing() {
    for (keyboard_setting, copy_setting) in [(Some(true), Some(true)), (Some(true), None)] {
        let (mut state, mut receiver) = state_with(
            config_with_fn_locks(keyboard_setting, copy_setting),
            &[fn_lock_keyboard()],
        );
        let key = online_key(&state);
        drain_commands(&mut receiver);

        let events =
            state.commit_merge_leftovers(&key, &LeftoverWinner::Leftover(COPY.to_string()));

        assert!(!events.contains(&StateEvent::FnLockChanged(key.clone())));
        assert!(fn_lock_writes(&drain_commands(&mut receiver)).is_empty());
    }
}

#[test]
fn merging_into_an_offline_survivor_writes_no_fn_lock_and_does_not_panic() {
    let mut offline = fn_lock_keyboard();
    offline.paired[0].online = false;
    let (mut state, mut receiver) =
        state_with(config_with_fn_locks(Some(true), Some(false)), &[offline]);
    let key = state
        .devices()
        .iter()
        .find(|record| record.config_key == CANONICAL)
        .expect("the keyboard is listed while offline")
        .device_key();
    drain_commands(&mut receiver);

    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::Leftover(COPY.to_string()));

    assert!(fn_lock_writes(&drain_commands(&mut receiver)).is_empty());
}

#[gpui::test]
fn a_failed_save_writes_no_fn_lock_and_keeps_the_shown_value(cx: &mut gpui::TestAppContext) {
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[fn_lock_keyboard()],
        persistence: ConfigPersistence::ReadOnly("read-only".into()),
        ..Sources::in_memory(
            config_with_fn_locks(Some(true), Some(false)),
            &AssetResolver::new(),
            commands,
        )
    });
    let key = record_key(&state, CANONICAL);
    install_state(cx, state);
    assert_eq!(answer_fn_lock_reads(&mut receiver, true), 1);
    cx.run_until_parked();
    drain_commands(&mut receiver);

    let events = merge_into(cx, &key);

    assert!(!events.contains(&StateEvent::FnLockChanged(key.clone())));
    assert!(
        !events.contains(&StateEvent::InventoryChanged),
        "nothing was saved"
    );
    assert!(
        shown_fn_lock(cx),
        "the reading the keyboard gave still shows"
    );
    assert!(fn_lock_writes(&drain_commands(&mut receiver)).is_empty());
}

#[gpui::test]
fn merging_a_changed_fn_lock_into_another_selected_keyboard_leaves_its_own_value(
    cx: &mut gpui::TestAppContext,
) {
    let (mut state, mut receiver) = state_with(
        config_with_fn_locks(Some(true), Some(false)),
        &[fn_lock_keyboard(), keyboard_inventory(true)],
    );
    let key = record_key(&state, CANONICAL);
    let selected = state
        .devices()
        .iter()
        .position(|record| record.is_online() && record.config_key != CANONICAL)
        .expect("the other keyboard is online");
    let _events = state.select_device(selected);
    let selected_key = state.current_record().expect("selected").device_key();
    assert_ne!(selected_key, key);
    install_state(cx, state);
    assert_eq!(answer_fn_lock_reads(&mut receiver, true), 1);
    cx.run_until_parked();
    drain_commands(&mut receiver);

    let events = merge_into(cx, &key);

    assert!(events.contains(&StateEvent::FnLockChanged(key.clone())));
    assert!(
        shown_fn_lock(cx),
        "the selected keyboard keeps its own value"
    );
    let commands = drain_commands(&mut receiver);
    let [write] = fn_lock_writes(&commands)[..] else {
        panic!("expected exactly one Fn-lock write");
    };
    assert_eq!(write.key, key, "the write goes to the survivor");
    assert!(!write.fn_lock);
}

#[test]
fn merging_a_changed_disable_keys_policy_waits_for_the_agents_receipt() {
    // Differing policies are a clash, so the copy is kept for the merge; equal
    // ones would fold it away when the state is created.
    let mut config = config_with_fn_locks(Some(true), Some(true));
    config.set_disabled_keys(CANONICAL, BTreeSet::from([DisableKey::CapsLock]));
    config.set_disabled_keys(COPY, BTreeSet::from([DisableKey::WindowsCommand]));
    let (mut state, mut receiver) = state_with(config, &[fn_lock_keyboard()]);
    let key = online_key(&state);
    state.disable_keys_reads.set_confirmed(
        &key,
        DisableKeysState {
            supported: DisableKeysMask::CAPS_LOCK,
            disabled: DisableKeysMask::EMPTY,
        },
    );
    assert!(matches!(state.disable_keys_load_for(&key), Load::Ready(_)));
    drain_commands(&mut receiver);

    let events = state.commit_merge_leftovers(&key, &LeftoverWinner::Leftover(COPY.to_string()));

    assert!(
        events.contains(&StateEvent::InventoryChanged),
        "events: {events:?}"
    );
    assert!(!matches!(state.disable_keys_load_for(&key), Load::Ready(_)));
    let ConfigReconciliation::Awaiting(ConfigReloadContext::Reconciled(receipt)) =
        *state.disable_keys_config_reconciliation()
    else {
        panic!("the merged file awaits its receipt");
    };
    let commands = drain_commands(&mut receiver);
    let [Command::ReloadConfig(reload)] = commands.as_slice() else {
        panic!("exactly one reload");
    };
    assert_eq!(
        reload.contexts[0].context(),
        ConfigReloadContext::Reconciled(receipt)
    );

    let _events =
        state.apply_reconciled_config_reload_result(receipt, Ok(SavedConfigVerdict::Accepted));

    assert_eq!(
        state.disable_keys_config_reconciliation(),
        &ConfigReconciliation::Confirmed
    );
}

#[test]
fn merging_an_unchanged_disable_keys_policy_keeps_the_fence_confirmed() {
    // A differing smooth-wheel setting is a clash, so the copy is kept for the
    // merge, and the Disable Keys policy stays as it was.
    let mut config = config_with_fn_locks(Some(true), Some(true));
    config
        .devices
        .get_mut(COPY)
        .expect("the copy entry")
        .smooth_wheel = true;
    let (mut state, mut receiver) = state_with(config, &[fn_lock_keyboard()]);
    let key = online_key(&state);
    drain_commands(&mut receiver);

    let _events = state.commit_merge_leftovers(&key, &LeftoverWinner::Leftover(COPY.to_string()));

    let commands = drain_commands(&mut receiver);
    let [Command::ReloadConfig(reload)] = commands.as_slice() else {
        panic!(
            "exactly one plain reload: {} commands, {} reloads",
            commands.len(),
            reload_count(&commands)
        );
    };
    assert!(matches!(
        reload.contexts.as_slice(),
        [context] if context.context() == ConfigReloadContext::General
    ));
    assert_eq!(
        state.disable_keys_config_reconciliation(),
        &ConfigReconciliation::Confirmed
    );
}

impl AppState {
    /// The persisted config, for the GPUI tests that check what a dialog wrote.
    pub(crate) fn config_for_test(&self) -> &Config {
        &self.config
    }

    /// Drop `key`'s config entry as another window would, without a save.
    pub(crate) fn remove_config_entry_for_test(&mut self, key: &str) -> StateEvents {
        self.config.edit(|config| config.remove_device(key));
        StateEvents::none()
    }

    /// Save `entry` under `key` as a refresh would, without a save to disk.
    pub(crate) fn insert_config_entry_for_test(
        &mut self,
        key: &str,
        entry: DeviceConfig,
    ) -> StateEvents {
        self.config.edit(|config| {
            config.devices.insert(key.to_string(), entry);
        });
        StateEvents::none()
    }
}
