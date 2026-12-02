use super::fn_lock::drain;
use super::*;
use crate::services::ipc::{Command, ReadSidetone, SetSidetone};
use crate::state::load::SidetoneLoad;
use openlogi_core::hid::{DeviceRoute, SidetoneLevel};

fn level(raw: u8) -> SidetoneLevel {
    SidetoneLevel::try_new(raw).expect("a level in range")
}

/// The G535's capabilities: sidetone only.
fn headset_inventory(sidetone: bool) -> DeviceInventory {
    let mut inventory = direct_inventory([0x0a, 0xc4, 0x00, 0x01].into());
    inventory.paired[0].kind = DeviceKind::Headset;
    inventory.paired[0].capabilities = Some(Capabilities {
        sidetone,
        ..Capabilities::default()
    });
    inventory
}

fn headset_state(sidetone: bool) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    state_with_inventory(Config::default(), &[headset_inventory(sidetone)])
}

fn answer_read(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    reading: SidetoneLevel,
) -> DeviceRoute {
    let mut answered = None;
    for command in drain(receiver) {
        if let Command::ReadSidetone(ReadSidetone { route, reply }) = command {
            assert!(answered.is_none(), "one sidetone read at a time");
            let _ = reply.send(Ok(reading));
            answered = Some(route);
        }
    }
    answered.expect("the state asked the headset for its sidetone")
}

fn current_load(cx: &gpui::TestAppContext) -> SidetoneLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_sidetone_load()
    })
}

#[test]
fn a_release_writes_the_headset_and_saves_nothing() {
    let (mut state, mut receiver) = headset_state(true);
    drain(&mut receiver);
    let record = state.current_record().expect("the headset is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_sidetone(level(40));

    assert_eq!(events, [StateEvent::SidetoneChanged(key.clone())]);
    let commands = drain(&mut receiver);
    let [
        Command::SetSidetone(SetSidetone {
            route: written_route,
            level: written,
            key: written_key,
            ..
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one sidetone write and no config reload: the headset keeps the level");
    };
    assert_eq!(*written_route, route);
    assert_eq!(*written, level(40));
    assert_eq!(*written_key, key);
}

#[test]
fn a_release_is_inert_on_a_device_without_sidetone() {
    let (mut state, mut receiver) = headset_state(false);
    drain(&mut receiver);
    assert!(!state.current_sidetone_supported());

    let _ = state.commit_sidetone(level(40));

    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn an_offline_headset_is_not_written() {
    let mut inventory = direct_inventory([0x0a, 0xc4, 0x00, 0x01].into());
    inventory.paired[0].kind = DeviceKind::Headset;
    inventory.paired[0].online = false;
    inventory.paired[0].capabilities = Some(Capabilities {
        sidetone: true,
        ..Capabilities::default()
    });
    let resolver = AssetResolver::new();
    let (commands, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    drain(&mut receiver);
    let record = state.current_record().expect("the headset is selected");
    assert!(!record.is_online() && record.route.is_some());
    assert!(state.current_sidetone_supported());
    assert_eq!(state.current_sidetone_route(), None);

    let _ = state.commit_sidetone(level(40));

    assert!(drain(&mut receiver).is_empty());
}

#[gpui::test]
fn the_reading_lands_and_a_refusal_reads_the_headset_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = headset_state(true);
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    let route = answer_read(&mut receiver, level(40));
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(40))));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let write = state.begin_device_write::<SidetoneLevel>(&key);
            state.apply_sidetone_written(&key, write, Ok(level(25)))
        })
    });
    assert_eq!(events, [StateEvent::SidetoneChanged(key.clone())]);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(25))));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let write = state.begin_device_write::<SidetoneLevel>(&key);
            state.apply_sidetone_written(&key, write, Err(WriteError::AgentUnavailable))
        })
    });
    assert_eq!(events, [StateEvent::SidetoneChanged(key)]);
    cx.run_until_parked();
    assert_eq!(
        answer_read(&mut receiver, level(25)),
        route,
        "the refusal sends the read back to the headset"
    );
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(25))));
}

/// The agent changed the sidetone itself — from the menu-bar menu — and moved
/// the headset's settings revision.
#[gpui::test]
fn a_moved_settings_revision_reads_the_headset_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = headset_state(true);
    install(state, cx);
    let route = answer_read(&mut receiver, level(40));
    cx.run_until_parked();

    let mut moved = headset_inventory(true);
    moved.paired[0].settings_revision = 1;
    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.refresh_inventories(&[moved], &[], &AssetResolver::new(), &[])
        })
    });
    cx.run_until_parked();
    assert_eq!(answer_read(&mut receiver, level(75)), route);
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(75))));
}

#[gpui::test]
fn device_changes_fence_pending_sidetone_reads_and_write_receipts(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = headset_state(true);
    let key = state.current_record().unwrap().device_key();
    install(state, cx);
    let old = drain(&mut receiver)
        .into_iter()
        .find_map(|command| match command {
            Command::ReadSidetone(read) => Some(read),
            _ => None,
        })
        .unwrap();
    let mut inventory = headset_inventory(true);
    inventory.paired[0].settings_revision = 1;
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.refresh_inventories(&[inventory.clone()], &[], &AssetResolver::new(), &[])
        });
    });
    cx.run_until_parked();
    answer_read(&mut receiver, level(75));
    let _ = old.reply.send(Ok(level(10)));
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(75))));

    cx.update(|cx| AppState::apply(cx, |state| state.commit_sidetone(level(40))));
    let write = drain(&mut receiver)
        .into_iter()
        .find_map(|command| match command {
            Command::SetSidetone(write) => Some(write),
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
    answer_read(&mut receiver, level(60));
    cx.run_until_parked();
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            state.apply_sidetone_written(&key, write.write, Ok(level(40)))
        });
    });
    cx.run_until_parked();
    answer_read(&mut receiver, level(60));
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(60))));
}
