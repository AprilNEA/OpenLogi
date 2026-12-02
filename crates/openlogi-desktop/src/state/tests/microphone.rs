//! Microphone gain and mute: a slider release or a switch flip writes the
//! microphone through the agent, nothing is saved, and the controls show the
//! microphone's own reading.

use super::fn_lock::drain;
use super::pointer_speed::install;
use super::*;
use crate::services::ipc::{Command, ReadMicGain, ReadMicMute, SetMicGain, SetMicMute};
use crate::state::{MicGainLoad, MicMuteLoad};
use openlogi_core::hid::{DeviceRoute, MicGain};

fn gain(raw: u8) -> MicGain {
    MicGain::try_new(raw).expect("a gain in range")
}

/// A direct device with the Yeti X's capabilities, or a subset of them.
fn mic_inventory(mic_gain: bool, mic_mute: bool) -> DeviceInventory {
    let mut inventory = direct_inventory([0x0a, 0xaf, 0x00, 0x01]);
    inventory.paired[0].kind = DeviceKind::Unknown;
    inventory.paired[0].capabilities = Some(Capabilities {
        mic_gain,
        mic_mute,
        ..Capabilities::default()
    });
    inventory
}

fn mic_state_from(
    inventory: DeviceInventory,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    (state, receiver)
}

fn mic_state(
    mic_gain: bool,
    mic_mute: bool,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    mic_state_from(mic_inventory(mic_gain, mic_mute))
}

/// The gain and mute reads the state has queued, answered with `reading`.
/// Returns the routes each was asked on.
fn answer_reads(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    reading: (MicGain, bool),
) -> (Option<DeviceRoute>, Option<DeviceRoute>) {
    let (mut gain_route, mut mute_route) = (None, None);
    for command in drain(receiver) {
        match command {
            Command::ReadMicGain(ReadMicGain { route, reply }) => {
                assert!(gain_route.is_none(), "one gain read at a time");
                let _ = reply.send(Ok(reading.0));
                gain_route = Some(route);
            }
            Command::ReadMicMute(ReadMicMute { route, reply }) => {
                assert!(mute_route.is_none(), "one mute read at a time");
                let _ = reply.send(Ok(reading.1));
                mute_route = Some(route);
            }
            _ => {}
        }
    }
    (gain_route, mute_route)
}

fn current_loads(cx: &gpui::TestAppContext) -> (MicGainLoad, MicMuteLoad) {
    cx.read(|cx| {
        let state = AppState::try_read(cx).expect("state installed");
        (state.current_mic_gain_load(), state.current_mic_mute_load())
    })
}

#[test]
fn a_gain_release_writes_the_microphone_and_saves_nothing() {
    let (mut state, mut receiver) = mic_state(true, true);
    drain(&mut receiver);
    let record = state.current_record().expect("the microphone is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_mic_gain(gain(60));

    assert_eq!(events, [StateEvent::MicrophoneChanged(key.clone())]);
    let commands = drain(&mut receiver);
    let [
        Command::SetMicGain(SetMicGain {
            route: written_route,
            gain: written,
            key: written_key,
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one gain write and no config reload: the microphone keeps the gain");
    };
    assert_eq!(*written_route, route);
    assert_eq!(*written, gain(60));
    assert_eq!(*written_key, key);
}

#[test]
fn a_mute_flip_writes_the_microphone_and_saves_nothing() {
    let (mut state, mut receiver) = mic_state(true, true);
    drain(&mut receiver);
    let record = state.current_record().expect("the microphone is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_mic_mute(true);

    assert_eq!(events, [StateEvent::MicrophoneChanged(key.clone())]);
    let commands = drain(&mut receiver);
    let [
        Command::SetMicMute(SetMicMute {
            route: written_route,
            mute,
            key: written_key,
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one mute write and no config reload: the microphone keeps it");
    };
    assert_eq!(*written_route, route);
    assert!(*mute);
    assert_eq!(*written_key, key);
}

/// Gain and mute are separate features: a microphone with only one of them
/// is never written through the other.
#[test]
fn each_control_is_inert_without_its_feature() {
    let (mut state, mut receiver) = mic_state(false, true);
    drain(&mut receiver);
    assert!(!state.current_mic_gain_supported());
    assert!(state.current_mic_mute_supported());
    let _ = state.commit_mic_gain(gain(60));
    assert!(drain(&mut receiver).is_empty());

    let (mut state, mut receiver) = mic_state(true, false);
    drain(&mut receiver);
    assert!(state.current_mic_gain_supported());
    assert!(!state.current_mic_mute_supported());
    let _ = state.commit_mic_mute(true);
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn an_offline_microphone_is_not_written() {
    let mut inventory = mic_inventory(true, true);
    inventory.paired[0].online = false;
    let (mut state, mut receiver) = mic_state_from(inventory);
    drain(&mut receiver);
    assert!(state.current_mic_gain_supported() && state.current_mic_mute_supported());
    assert_eq!(state.current_mic_gain_route(), None);
    assert_eq!(state.current_mic_mute_route(), None);

    let _ = state.commit_mic_gain(gain(60));
    let _ = state.commit_mic_mute(true);

    assert!(drain(&mut receiver).is_empty());
}

#[gpui::test]
fn the_readings_land_and_a_refusal_reads_the_microphone_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    let key = state.current_record().expect("microphone").device_key();
    install(state, cx);
    let (gain_route, mute_route) = answer_reads(&mut receiver, (gain(50), false));
    let gain_route = gain_route.expect("the state asked for the gain");
    let mute_route = mute_route.expect("the state asked for the mute");
    cx.run_until_parked();
    assert_eq!(
        current_loads(cx),
        (
            Load::Ready(Arc::new(gain(50))),
            Load::Ready(Arc::new(false))
        )
    );

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let events = state.apply_mic_gain_written(&key, Ok(gain(70)));
            events.and(state.apply_mic_mute_written(&key, Ok(true)))
        })
    });
    assert_eq!(events, [StateEvent::MicrophoneChanged(key.clone())]);
    assert_eq!(
        current_loads(cx),
        (Load::Ready(Arc::new(gain(70))), Load::Ready(Arc::new(true)))
    );

    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let events = state.apply_mic_gain_written(&key, Err(WriteError::AgentUnavailable));
            events.and(state.apply_mic_mute_written(&key, Err(WriteError::AgentUnavailable)))
        })
    });
    cx.run_until_parked();
    assert_eq!(
        answer_reads(&mut receiver, (gain(65), false)),
        (Some(gain_route), Some(mute_route)),
        "each refusal sends its read back to the microphone"
    );
    cx.run_until_parked();
    assert_eq!(
        current_loads(cx),
        (
            Load::Ready(Arc::new(gain(65))),
            Load::Ready(Arc::new(false))
        )
    );
}

/// The microphone went away and came back: another host may have changed
/// it meanwhile, so both readings are asked for again.
#[gpui::test]
fn a_reconnect_reads_the_microphone_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    install(state, cx);
    let (gain_route, mute_route) = answer_reads(&mut receiver, (gain(50), false));
    cx.run_until_parked();

    let mut offline = mic_inventory(true, true);
    offline.paired[0].online = false;
    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.refresh_inventories(&[offline], &[], &AssetResolver::new(), &[])
        })
    });
    cx.run_until_parked();
    drain(&mut receiver);
    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.refresh_inventories(
                &[mic_inventory(true, true)],
                &[],
                &AssetResolver::new(),
                &[],
            )
        })
    });
    cx.run_until_parked();
    assert_eq!(
        answer_reads(&mut receiver, (gain(80), true)),
        (gain_route, mute_route)
    );
    cx.run_until_parked();
    assert_eq!(
        current_loads(cx),
        (Load::Ready(Arc::new(gain(80))), Load::Ready(Arc::new(true)))
    );
}
