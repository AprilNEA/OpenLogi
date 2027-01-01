use super::*;
use crate::services::ipc::{Command, ReadFnLock, SetFnLock};
use crate::state::FnLockLoad;
use openlogi_core::hid::FnLockState;

pub(super) fn keyboard_inventory(fn_lock: bool) -> DeviceInventory {
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Bolt Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("OL-BOLT-0001".into()),
        },
        paired: vec![PairedDevice {
            slot: 3,
            codename: Some("MX Keys Mini".to_string()),
            wpid: None,
            kind: DeviceKind::Keyboard,
            online: true,
            battery: None,
            settings_revision: 0,
            hidpp10: false,
            model_info: Some(DeviceModelInfo {
                entity_count: 1,
                serial_number: None,
                unit_id: [0x4f, 0x4c, 0x44, 0x02].into(),
                transports: DeviceTransports::default(),
                model_ids: [0xb369, 0, 0],
                extended_model_id: 0,
            }),
            capabilities: Some(Capabilities {
                fn_lock,
                ..Capabilities::presumed_from_kind(DeviceKind::Keyboard)
            }),
        }],
    }
}

fn keyboard_state(fn_lock: bool) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    state_with_inventory(Config::default(), &[keyboard_inventory(fn_lock)])
}

pub(super) fn drain(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<Command> {
    std::iter::from_fn(|| receiver.try_recv().ok()).collect()
}

#[test]
fn fn_lock_toggle_persists_the_setting_and_writes_the_keyboard_directly() {
    let (mut state, mut receiver) = keyboard_state(true);
    drain(&mut receiver);
    let record = state.current_record().expect("the keyboard is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a Bolt route");
    let config_key = record
        .persistent_config_key()
        .expect("a unit id makes the keyboard persistent")
        .to_string();

    let events = state.commit_fn_lock(true);

    assert_eq!(events, [StateEvent::FnLockChanged(key.clone())]);
    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(&config_key))
            .fn_lock,
        Some(true)
    );
    // Nothing has been read from the keyboard yet, so the toggle shows the
    // setting it just wrote rather than the pre-write default.
    assert!(state.current_fn_lock_shown());
    let commands = drain(&mut receiver);
    let [
        Command::ReloadConfig(_),
        Command::SetFnLock(SetFnLock {
            route: written_route,
            fn_lock,
            key: written_key,
            ..
        }),
    ] = commands.as_slice()
    else {
        panic!("expected a config reload followed by one Fn-lock write");
    };
    assert_eq!(*written_route, route);
    assert!(*fn_lock);
    assert_eq!(*written_key, key);
}

#[test]
fn fn_lock_toggle_is_inert_on_a_keyboard_without_the_control() {
    let (mut state, mut receiver) = keyboard_state(false);
    drain(&mut receiver);
    let config_key = state
        .current_record()
        .and_then(DeviceRecord::persistent_config_key)
        .expect("persistent")
        .to_string();

    let _ = state.commit_fn_lock(true);

    assert_eq!(
        state
            .config
            .device(&ConfigKey::legacy_model(&config_key))
            .fn_lock,
        None
    );
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn the_keyboards_answer_repaints_the_device_tab_either_way() {
    let (mut state, mut receiver) = keyboard_state(true);
    let key = state.current_record().expect("keyboard").device_key();
    let echoed = FnLockState {
        fn_lock: true,
        default_fn_lock: Some(false),
    };

    let _ = state.commit_fn_lock(true);
    let write = drain(&mut receiver)
        .into_iter()
        .find_map(|command| match command {
            Command::SetFnLock(write) => Some(write.write),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        state.apply_fn_lock_written(&key, write, Ok(echoed)),
        [StateEvent::FnLockChanged(key.clone())]
    );
    let _ = state.commit_fn_lock(false);
    let write = drain(&mut receiver)
        .into_iter()
        .find_map(|command| match command {
            Command::SetFnLock(write) => Some(write.write),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        state.apply_fn_lock_written(&key, write, Err(WriteError::AgentUnavailable)),
        [StateEvent::FnLockChanged(key)]
    );
}

#[test]
fn a_fn_lock_toggled_on_the_keyboard_marks_it_for_a_re_read() {
    use crate::state::inventory::settings_moved;

    let resolver = AssetResolver::new();
    let (mut state, _receiver) = keyboard_state(true);
    let before = state.devices().to_vec();
    let key = before[0].device_key();
    let mut toggled = keyboard_inventory(true);
    toggled.paired[0].settings_revision = 1;

    let events = state.refresh_inventories(&[toggled.clone()], &[], &resolver, &[]);

    // The revision alone is a change worth a refresh: the shown Fn lock is
    // no longer known to be the keyboard's.
    assert_eq!(events, [StateEvent::InventoryChanged]);
    assert_eq!(state.devices()[0].settings_revision, 1);
    assert_eq!(settings_moved(&before, state.devices()), [key]);
    assert!(
        state
            .refresh_inventories(&[toggled], &[], &resolver, &[])
            .is_empty()
    );
}

#[test]
fn only_a_device_still_on_its_route_is_re_read_for_a_moved_revision() {
    use crate::state::inventory::settings_moved;

    let (state, _receiver) = keyboard_state(true);
    let old = state.devices().to_vec();
    let moved = |edit: fn(&mut DeviceRecord)| {
        let mut new = old.clone();
        edit(&mut new[0]);
        settings_moved(&old, &new)
    };

    assert!(moved(|_| {}).is_empty(), "nothing changed");
    assert_eq!(
        moved(|record| record.settings_revision += 1),
        [old[0].device_key()]
    );
    assert!(
        moved(|record| {
            record.settings_revision += 1;
            record.route = None;
        })
        .is_empty()
    );
    // A device that was not in the previous snapshot has nothing to re-read.
    assert!(
        moved(|record| {
            record.settings_revision += 1;
            record.config_key =
                ConfigKey::transient_runtime(format!("{}-other", record.config_key));
        })
        .is_empty()
    );
}

pub(crate) fn take_read(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
) -> Option<ReadFnLock> {
    drain(receiver)
        .into_iter()
        .find_map(|command| match command {
            Command::ReadFnLock(read) => Some(read),
            _ => None,
        })
}

fn fail_fn_lock_reads(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    cx: &mut gpui::TestAppContext,
) {
    while let Some(read) = take_read(receiver) {
        let _ = read.reply.send(Err(WriteError::AgentUnavailable));
        cx.run_until_parked();
    }
    assert!(matches!(current_load(cx), FnLockLoad::Failed(_)));
}

/// Installed as the app's state, with the one keyboard selected.
pub(crate) fn keyboard_with_an_unread_fn_lock(
    cx: &mut gpui::TestAppContext,
) -> tokio::sync::mpsc::UnboundedReceiver<Command> {
    let (state, mut receiver) = keyboard_state(true);
    install(state, cx);
    fail_fn_lock_reads(&mut receiver, cx);
    receiver
}

fn current_load(cx: &gpui::TestAppContext) -> FnLockLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_fn_lock_load()
    })
}

#[gpui::test]
fn an_older_fn_lock_answer_cannot_replace_a_newer_choice(cx: &mut gpui::TestAppContext) {
    let mut receiver = keyboard_with_an_unread_fn_lock(cx);
    cx.update(|cx| {
        AppState::apply(cx, |state| state.commit_fn_lock(true));
        AppState::apply(cx, |state| state.commit_fn_lock(false));
    });
    let writes: Vec<_> = drain(&mut receiver)
        .into_iter()
        .filter_map(|command| {
            if let Command::SetFnLock(write) = command {
                Some(write)
            } else {
                None
            }
        })
        .collect();
    let [older, newer] = writes.as_slice() else {
        panic!("two writes")
    };
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.apply_fn_lock_written(
                &newer.key,
                newer.write,
                Ok(FnLockState {
                    fn_lock: false,
                    default_fn_lock: None,
                }),
            )
        });
        AppState::apply(cx, |state| {
            state.apply_fn_lock_written(
                &older.key,
                older.write,
                Ok(FnLockState {
                    fn_lock: true,
                    default_fn_lock: None,
                }),
            )
        });
    });
    assert!(matches!(current_load(cx), FnLockLoad::Ready(state) if !state.fn_lock));
}

#[gpui::test]
fn sleeping_keyboards_are_not_read_and_waking_retries_a_failed_read(cx: &mut gpui::TestAppContext) {
    let resolver = AssetResolver::new();
    let mut inventory = keyboard_inventory(true);
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[inventory.clone()],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    inventory.paired[0].online = false;
    let _ = state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[]);
    install(state, cx);
    assert!(
        take_read(&mut receiver).is_none(),
        "sleep keeps the route but cannot answer"
    );

    let mut refresh = |online, cx: &mut gpui::TestAppContext| {
        inventory.paired[0].online = online;
        cx.update(|cx| {
            AppState::apply(cx, |state| {
                state.refresh_inventories(&[inventory.clone()], &[], &resolver, &[])
            });
            AppState::load_current_device_reads(cx);
        });
        cx.run_until_parked();
    };
    refresh(true, cx);
    assert_eq!(current_load(cx), FnLockLoad::Loading);
    fail_fn_lock_reads(&mut receiver, cx);
    refresh(false, cx);
    refresh(true, cx);
    let read = take_read(&mut receiver).expect("wake grants another attempt on the same route");
    let reading = FnLockState {
        fn_lock: true,
        default_fn_lock: Some(false),
    };
    read.reply.send(Ok(reading)).unwrap();
    cx.run_until_parked();
    assert_eq!(current_load(cx), FnLockLoad::Ready(Arc::new(reading)));
}

#[gpui::test]
fn device_changes_fence_pending_fn_lock_reads_and_write_receipts(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = keyboard_state(true);
    let key = state.current_record().unwrap().device_key();
    install(state, cx);
    let old = take_read(&mut receiver).unwrap();
    let value = |fn_lock| FnLockState {
        fn_lock,
        default_fn_lock: None,
    };
    let mut inventory = keyboard_inventory(true);
    inventory.paired[0].settings_revision = 1;
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.refresh_inventories(&[inventory.clone()], &[], &AssetResolver::new(), &[])
        });
    });
    cx.run_until_parked();
    let fresh = take_read(&mut receiver).expect("a device change must not join the old read");
    fresh.reply.send(Ok(value(true))).unwrap();
    let _ = old.reply.send(Ok(value(false)));
    cx.run_until_parked();
    assert!(matches!(current_load(cx), Load::Ready(state) if state.fn_lock));

    cx.update(|cx| AppState::apply(cx, |state| state.commit_fn_lock(true)));
    let write = drain(&mut receiver)
        .into_iter()
        .find_map(|command| match command {
            Command::SetFnLock(write) => Some(write),
            _ => None,
        })
        .unwrap();
    inventory.paired[0].settings_revision = 2;
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.refresh_inventories(&[inventory], &[], &AssetResolver::new(), &[])
        });
    });
    cx.run_until_parked();
    take_read(&mut receiver)
        .unwrap()
        .reply
        .send(Ok(value(false)))
        .unwrap();
    cx.run_until_parked();
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.apply_fn_lock_written(&key, write.write, Ok(value(true)))
        });
    });
    cx.run_until_parked();
    take_read(&mut receiver)
        .expect("a late receipt must read after pending writes")
        .reply
        .send(Ok(value(false)))
        .unwrap();
    cx.run_until_parked();
    assert!(matches!(current_load(cx), Load::Ready(state) if !state.fn_lock));
}

#[gpui::test]
fn the_first_ready_snapshot_after_reconnect_retries_unavailable_reads(
    cx: &mut gpui::TestAppContext,
) {
    let mut receiver = keyboard_with_an_unread_fn_lock(cx);
    let mut snapshot = openlogi_ipc::testing::snapshot();
    snapshot.status.inventory = InventoryHealth::Scanning;
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            let _ = state.set_agent_link(super::super::AgentLink::Unreachable { retrying: true });
            state
                .apply_agent_snapshot(&snapshot, &AssetResolver::new(), &[])
                .events
        });
    });
    cx.run_until_parked();
    assert!(
        take_read(&mut receiver).is_none(),
        "scanning must preserve the refresh intent"
    );
    snapshot.status.inventory = InventoryHealth::Ready;
    snapshot.inventory = vec![keyboard_inventory(true)];
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state
                .apply_agent_snapshot(&snapshot, &AssetResolver::new(), &[])
                .events
        });
        AppState::load_current_device_reads(cx);
    });
    cx.run_until_parked();
    let value = FnLockState {
        fn_lock: true,
        default_fn_lock: None,
    };
    take_read(&mut receiver)
        .expect("the returned agent retries the same route and revision")
        .reply
        .send(Ok(value))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(value)));

    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.set_agent_link(super::super::AgentLink::Unreachable { retrying: true })
        });
    });
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state
                .apply_agent_snapshot(&snapshot, &AssetResolver::new(), &[])
                .events
        });
    });
    cx.run_until_parked();
    let value = FnLockState {
        fn_lock: false,
        default_fn_lock: None,
    };
    take_read(&mut receiver)
        .expect("an agent restart invalidates ready values even at the same revision")
        .reply
        .send(Ok(value))
        .unwrap();
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(value)));
}

#[gpui::test]
fn reselecting_a_keyboard_reads_again_a_fn_lock_it_failed_to_read(cx: &mut gpui::TestAppContext) {
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut other = keyboard_inventory(false);
    other.receiver.unique_id = Some("OL-BOLT-0002".into());
    other.paired[0]
        .model_info
        .as_mut()
        .expect("the fixture keyboard has a model")
        .unit_id = [1, 2, 3, 4].into();
    let mut state = AppState::new(Sources {
        inventories: &[keyboard_inventory(true), other],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    let index = |state: &AppState, fn_lock: bool| {
        state
            .devices()
            .iter()
            .position(|record| record.capabilities.is_some_and(|c| c.fn_lock) == fn_lock)
            .expect("one keyboard of each kind")
    };
    let (keyboard, other) = (index(&state, true), index(&state, false));
    let _ = state.select_device(keyboard);
    install(state, cx);
    fail_fn_lock_reads(&mut receiver, cx);

    for selected in [other, keyboard] {
        cx.update(|cx| {
            AppState::apply(cx, |state| state.select_device(selected));
            AppState::load_current_device_reads(cx);
        });
    }

    assert_eq!(current_load(cx), FnLockLoad::Loading);
    cx.run_until_parked();
    let read = take_read(&mut receiver).expect("the keyboard is asked again");
    let reading = FnLockState {
        fn_lock: true,
        default_fn_lock: None,
    };
    let _ = read.reply.send(Ok(reading));
    cx.run_until_parked();
    assert_eq!(current_load(cx), FnLockLoad::Ready(Arc::new(reading)));
}
