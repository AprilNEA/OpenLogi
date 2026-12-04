//! Sidetone: a release writes the headset through the agent, nothing is
//! saved, and the slider shows the headset's own reading.

use super::fn_lock::drain;
use super::pointer_speed::install;
use super::*;
use crate::services::ipc::{Command, ReadSidetone, SetSidetone};
use crate::state::{SidetoneLoad, StateEvents};
use openlogi_core::hid::{DeviceRoute, SidetoneLevel};

fn level(raw: u8) -> SidetoneLevel {
    SidetoneLevel::try_new(raw).expect("a level in range")
}

/// A direct device with the G535's capabilities: sidetone only, or none.
fn headset_inventory(sidetone: bool) -> DeviceInventory {
    let mut inventory = direct_inventory([0x0a, 0xc4, 0x00, 0x01]);
    inventory.paired[0].kind = DeviceKind::Headset;
    inventory.paired[0].capabilities = Some(Capabilities {
        sidetone,
        ..Capabilities::default()
    });
    inventory
}

fn headset_state(sidetone: bool) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[headset_inventory(sidetone)],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    (state, receiver)
}

/// Answer the sidetone read the state has queued, returning the route it was
/// asked on. Every other read is left unanswered.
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

/// Release the slider at `raw` in the installed state and return the number
/// the state gave that write.
fn commit_in(
    cx: &mut gpui::TestAppContext,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    raw: u8,
) -> u64 {
    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.commit_sidetone(level(raw))));
    let writes: Vec<u64> = drain(receiver)
        .into_iter()
        .filter_map(|command| match command {
            Command::SetSidetone(SetSidetone { write, .. }) => Some(write),
            _ => None,
        })
        .collect();
    let [write] = writes.as_slice() else {
        panic!("expected one sidetone write, got {writes:?}");
    };
    *write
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

/// A wireless headset that is switched off keeps its dongle's route: the
/// slider hides and a release writes nothing.
#[test]
fn an_offline_headset_is_not_written() {
    let mut inventory = direct_inventory([0x0a, 0xc4, 0x00, 0x01]);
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
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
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

    let write = commit_in(cx, &mut receiver, 30);
    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_sidetone_written(&key, write, Ok(level(25)))
        })
    });
    assert_eq!(events, [StateEvent::SidetoneChanged(key.clone())]);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(25))));

    let write = commit_in(cx, &mut receiver, 60);
    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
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

/// Two quick releases: the headset's answer to the first arrives after the
/// second was sent. It must not pull the slider back, and neither must a
/// refusal of it; the second write's answer still lands.
#[gpui::test]
fn an_older_answer_does_not_replace_a_newer_release(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = headset_state(true);
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    let _ = answer_read(&mut receiver, level(40));
    cx.run_until_parked();

    let older = commit_in(cx, &mut receiver, 20);
    let newer = commit_in(cx, &mut receiver, 80);
    assert_ne!(older, newer);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(80))));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_sidetone_written(&key, older, Ok(level(20)))
        })
    });
    assert_eq!(
        events,
        StateEvents::none(),
        "reverting apply_sidetone_written's stale-write guard emits SidetoneChanged for the older write"
    );
    assert_eq!(
        current_load(cx),
        Load::Ready(Arc::new(level(80))),
        "reverting the guard would show level 20 after Ok(level(20)) lands second"
    );

    cx.run_until_parked();
    drain(&mut receiver);
    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_sidetone_written(&key, older, Err(WriteError::AgentUnavailable))
        })
    });
    assert_eq!(events, StateEvents::none());
    cx.run_until_parked();
    assert!(
        drain(&mut receiver).is_empty(),
        "a stale refusal reads nothing"
    );

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_sidetone_written(&key, newer, Ok(level(80)))
        })
    });
    assert_eq!(events, [StateEvent::SidetoneChanged(key)]);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(80))));
}

/// The newest write's answer lands before an older one. Without the
/// `pending_sidetone_writes` guard in [`AppState::apply_sidetone_written`],
/// the late `Ok(level(20))` would replace level 80 on screen.
#[gpui::test]
fn older_answer_after_newest_completion_is_ignored(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = headset_state(true);
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    let _ = answer_read(&mut receiver, level(40));
    cx.run_until_parked();

    let older = commit_in(cx, &mut receiver, 20);
    let newer = commit_in(cx, &mut receiver, 80);
    assert_ne!(older, newer);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(80))));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_sidetone_written(&key, newer, Ok(level(80)))
        })
    });
    assert_eq!(events, [StateEvent::SidetoneChanged(key.clone())]);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(level(80))));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_sidetone_written(&key, older, Ok(level(20)))
        })
    });
    assert_eq!(events, StateEvents::none());
    assert_eq!(
        current_load(cx),
        Load::Ready(Arc::new(level(80))),
        "reverting apply_sidetone_written's stale-write guard would show level 20 here"
    );
}

/// The agent changed the sidetone itself — from the menu-bar menu — and
/// moved the headset's settings revision, so the slider reads it again.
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
