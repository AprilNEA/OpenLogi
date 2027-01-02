//! Microphone gain, mute, headphone volume, blend and polar pattern: a slider
//! release, a switch flip or a pattern pick writes the microphone through the
//! agent, nothing is saved, and the controls show the microphone's own
//! reading.

mod connection;

use super::fn_lock::drain;
use super::*;
use crate::services::ipc::{
    Command, ReadHeadphoneVolume, ReadMicBlend, ReadMicGain, ReadMicMute, ReadMicPattern,
    SetHeadphoneVolume, SetMicBlend, SetMicGain, SetMicMute, SetMicPattern,
};
use crate::state::{HeadphoneVolumeLoad, MicBlendLoad, MicGainLoad, MicMuteLoad, MicPatternLoad};
use crate::state::{StateEvents, WriteId};
use openlogi_core::hid::{DeviceRoute, HeadphoneVolume, MicBlend, MicGain, MicPattern};

fn gain(raw: u8) -> MicGain {
    MicGain::try_new(raw).expect("a gain in range")
}

fn volume(raw: u8) -> HeadphoneVolume {
    HeadphoneVolume::try_new(raw).expect("a volume in range")
}

/// A direct device with the headphone volume and polar pattern features of
/// a Yeti X, or a subset of them, and no gain or mute.
fn output_inventory(headphone_volume: bool, mic_pattern: bool) -> DeviceInventory {
    let mut inventory = direct_inventory([0x0a, 0xaf, 0x00, 0x01].into());
    inventory.paired[0].kind = DeviceKind::Unknown;
    inventory.paired[0].capabilities = Some(Capabilities {
        headphone_volume,
        mic_pattern,
        ..Capabilities::default()
    });
    inventory
}

/// A Yeti X with every setting it has, selected in an app over `config`.
pub(crate) fn yeti_x_state(
    config: Config,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    state_over(yeti_x_inventory(), config)
}

fn yeti_x_inventory() -> DeviceInventory {
    let mut inventory = direct_inventory([0x0a, 0xaf, 0x00, 0x01].into());
    inventory.paired[0].kind = DeviceKind::Unknown;
    inventory.paired[0].capabilities = Some(Capabilities {
        mic_gain: true,
        mic_mute: true,
        headphone_volume: true,
        mic_pattern: true,
        mic_blend: true,
        ..Capabilities::default()
    });
    inventory
}

/// What the microphone's own controls are set to.
#[derive(Clone, Copy)]
pub(crate) struct Knobs {
    pub(crate) gain: u8,
    pub(crate) muted: bool,
    pub(crate) volume: u8,
    pub(crate) blend: u8,
    pub(crate) pattern: MicPattern,
}

pub(crate) const KNOBS: Knobs = Knobs {
    gain: 62,
    muted: false,
    volume: 94,
    blend: 51,
    pattern: MicPattern::Bidirectional,
};

/// Answer the microphone reads among `commands` with `knobs`, and return how
/// many there were.
pub(crate) fn answer_every_read(commands: Vec<Command>, knobs: Knobs) -> usize {
    let mut answered = 0;
    for command in commands {
        match command {
            Command::ReadMicGain(ReadMicGain { reply, .. }) => {
                let _ = reply.send(Ok(MicGain::clamped(knobs.gain)));
            }
            Command::ReadMicMute(ReadMicMute { reply, .. }) => {
                let _ = reply.send(Ok(knobs.muted));
            }
            Command::ReadHeadphoneVolume(ReadHeadphoneVolume { reply, .. }) => {
                let _ = reply.send(Ok(HeadphoneVolume::clamped(knobs.volume)));
            }
            Command::ReadMicBlend(ReadMicBlend { reply, .. }) => {
                let _ = reply.send(Ok(MicBlend::clamped(knobs.blend)));
            }
            Command::ReadMicPattern(ReadMicPattern { reply, .. }) => {
                let _ = reply.send(Ok(knobs.pattern));
            }
            _ => continue,
        }
        answered += 1;
    }
    answered
}

/// The write number of the one microphone write `commands` holds; other
/// commands queued alongside it are ignored.
fn written_number(commands: &[Command]) -> WriteId {
    let writes: Vec<WriteId> = commands
        .iter()
        .filter_map(|command| match command {
            Command::SetMicGain(SetMicGain { write, .. })
            | Command::SetMicMute(SetMicMute { write, .. })
            | Command::SetHeadphoneVolume(SetHeadphoneVolume { write, .. })
            | Command::SetMicBlend(SetMicBlend { write, .. })
            | Command::SetMicPattern(SetMicPattern { write, .. }) => Some(*write),
            _ => None,
        })
        .collect();
    let [write] = writes.as_slice() else {
        panic!(
            "expected exactly one microphone write, got {}",
            writes.len()
        );
    };
    *write
}

/// Commit through `commit` on the installed state and return the write
/// number it sent.
fn commit_in(
    cx: &mut gpui::TestAppContext,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    commit: impl FnOnce(&mut AppState) -> StateEvents,
) -> WriteId {
    let _ = cx.update(|cx| AppState::update(cx, |state, _| commit(state)));
    written_number(&drain(receiver))
}

fn output_state(
    headphone_volume: bool,
    mic_pattern: bool,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    mic_state_from(output_inventory(headphone_volume, mic_pattern))
}

/// The headphone volume and pattern reads the state has queued, answered
/// with `reading`. Returns the routes each was asked on.
fn answer_output_reads(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    reading: (HeadphoneVolume, MicPattern),
) -> (Option<DeviceRoute>, Option<DeviceRoute>) {
    let (mut volume_route, mut pattern_route) = (None, None);
    for command in drain(receiver) {
        match command {
            Command::ReadHeadphoneVolume(ReadHeadphoneVolume { route, reply }) => {
                assert!(volume_route.is_none(), "one volume read at a time");
                let _ = reply.send(Ok(reading.0));
                volume_route = Some(route);
            }
            Command::ReadMicPattern(ReadMicPattern { route, reply }) => {
                assert!(pattern_route.is_none(), "one pattern read at a time");
                let _ = reply.send(Ok(reading.1));
                pattern_route = Some(route);
            }
            _ => {}
        }
    }
    (volume_route, pattern_route)
}

fn current_output_loads(cx: &gpui::TestAppContext) -> (HeadphoneVolumeLoad, MicPatternLoad) {
    cx.read(|cx| {
        let state = AppState::try_read(cx).expect("state installed");
        (
            state.current_headphone_volume_load(),
            state.current_mic_pattern_load(),
        )
    })
}

#[test]
fn a_volume_release_writes_the_microphone_and_saves_nothing() {
    let (mut state, mut receiver) = output_state(true, true);
    drain(&mut receiver);
    let record = state.current_record().expect("the microphone is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_headphone_volume(volume(40));

    assert_eq!(events, [StateEvent::MicrophoneChanged(key.clone())]);
    let commands = drain(&mut receiver);
    let [
        Command::SetHeadphoneVolume(SetHeadphoneVolume {
            route: written_route,
            volume: written,
            key: written_key,
            ..
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one volume write and no config reload");
    };
    assert_eq!(*written_route, route);
    assert_eq!(*written, volume(40));
    assert_eq!(*written_key, key);
}

#[test]
fn a_pattern_pick_writes_the_microphone_and_saves_nothing() {
    let (mut state, mut receiver) = output_state(true, true);
    drain(&mut receiver);
    let record = state.current_record().expect("the microphone is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_mic_pattern(MicPattern::Omnidirectional);

    assert_eq!(events, [StateEvent::MicrophoneChanged(key.clone())]);
    let commands = drain(&mut receiver);
    let [
        Command::SetMicPattern(SetMicPattern {
            route: written_route,
            pattern,
            key: written_key,
            ..
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one pattern write and no config reload");
    };
    assert_eq!(*written_route, route);
    assert_eq!(*pattern, MicPattern::Omnidirectional);
    assert_eq!(*written_key, key);
}

/// Headphone volume and pattern are separate features from each other and
/// from gain and mute: a microphone without one is never written through it.
#[test]
fn volume_and_pattern_are_inert_without_their_feature() {
    let (mut state, mut receiver) = output_state(false, true);
    drain(&mut receiver);
    assert!(!state.current_headphone_volume_supported());
    assert!(state.current_mic_pattern_supported());
    assert!(!state.current_mic_gain_supported() && !state.current_mic_mute_supported());
    let _ = state.commit_headphone_volume(volume(40));
    let _ = state.commit_mic_gain(gain(60));
    assert!(drain(&mut receiver).is_empty());

    let (mut state, mut receiver) = output_state(true, false);
    drain(&mut receiver);
    assert!(state.current_headphone_volume_supported());
    assert!(!state.current_mic_pattern_supported());
    let _ = state.commit_mic_pattern(MicPattern::Stereo);
    let _ = state.commit_mic_mute(true);
    assert!(drain(&mut receiver).is_empty());

    let (mut state, mut receiver) = mic_state(true, true);
    drain(&mut receiver);
    assert!(!state.current_headphone_volume_supported());
    assert!(!state.current_mic_pattern_supported());
    let _ = state.commit_headphone_volume(volume(40));
    let _ = state.commit_mic_pattern(MicPattern::Stereo);
    assert!(drain(&mut receiver).is_empty());
}

#[test]
fn an_offline_microphone_gets_no_volume_or_pattern_write() {
    let mut inventory = output_inventory(true, true);
    inventory.paired[0].online = false;
    let (mut state, mut receiver) = mic_state_from(inventory);
    drain(&mut receiver);
    assert!(state.current_headphone_volume_supported() && state.current_mic_pattern_supported());
    assert_eq!(state.current_headphone_volume_route(), None);
    assert_eq!(state.current_mic_pattern_route(), None);

    let _ = state.commit_headphone_volume(volume(40));
    let _ = state.commit_mic_pattern(MicPattern::Cardioid);

    assert!(drain(&mut receiver).is_empty());
}

#[gpui::test]
fn volume_and_pattern_land_and_a_refusal_reads_them_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = output_state(true, true);
    let key = state.current_record().expect("microphone").device_key();
    install(state, cx);
    let (volume_route, pattern_route) =
        answer_output_reads(&mut receiver, (volume(30), MicPattern::Cardioid));
    let volume_route = volume_route.expect("the state asked for the volume");
    let pattern_route = pattern_route.expect("the state asked for the pattern");
    cx.run_until_parked();
    assert_eq!(
        current_output_loads(cx),
        (
            Load::Ready(Arc::new(volume(30))),
            Load::Ready(Arc::new(MicPattern::Cardioid))
        )
    );

    let volume_write = commit_in(cx, &mut receiver, |state| {
        state.commit_headphone_volume(volume(55))
    });
    let pattern_write = commit_in(cx, &mut receiver, |state| {
        state.commit_mic_pattern(MicPattern::Stereo)
    });
    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let events = state.apply_headphone_volume_written(&key, volume_write, Ok(volume(55)));
            events.and(state.apply_mic_pattern_written(&key, pattern_write, Ok(MicPattern::Stereo)))
        })
    });
    assert_eq!(events, [StateEvent::MicrophoneChanged(key.clone())]);
    assert_eq!(
        current_output_loads(cx),
        (
            Load::Ready(Arc::new(volume(55))),
            Load::Ready(Arc::new(MicPattern::Stereo))
        )
    );

    let volume_write = commit_in(cx, &mut receiver, |state| {
        state.commit_headphone_volume(volume(60))
    });
    let pattern_write = commit_in(cx, &mut receiver, |state| {
        state.commit_mic_pattern(MicPattern::Omnidirectional)
    });
    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let events = state.apply_headphone_volume_written(
                &key,
                volume_write,
                Err(WriteError::AgentUnavailable),
            );
            events.and(state.apply_mic_pattern_written(
                &key,
                pattern_write,
                Err(WriteError::AgentUnavailable),
            ))
        })
    });
    cx.run_until_parked();
    assert_eq!(
        answer_output_reads(&mut receiver, (volume(35), MicPattern::Bidirectional)),
        (Some(volume_route), Some(pattern_route)),
        "each refusal sends its read back to the microphone"
    );
    cx.run_until_parked();
    assert_eq!(
        current_output_loads(cx),
        (
            Load::Ready(Arc::new(volume(35))),
            Load::Ready(Arc::new(MicPattern::Bidirectional))
        )
    );
}

/// A microphone can come back with other settings than it left with, so a
/// reconnect reads its volume and pattern again.
#[gpui::test]
fn a_reconnect_reads_volume_and_pattern_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = output_state(true, true);
    install(state, cx);
    let (volume_route, pattern_route) =
        answer_output_reads(&mut receiver, (volume(30), MicPattern::Cardioid));
    cx.run_until_parked();

    let mut offline = output_inventory(true, true);
    offline.paired[0].online = false;
    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.refresh_inventories(&[offline], &[], &AssetResolver::new(), &[])
        })
    });
    cx.run_until_parked();
    drain(&mut receiver);
    cx.update(|cx| {
        let _ = AppState::update(cx, |state, _| {
            state.refresh_inventories(
                &[output_inventory(true, true)],
                &[],
                &AssetResolver::new(),
                &[],
            )
        });
        AppState::load_current_device_reads(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        answer_output_reads(&mut receiver, (volume(90), MicPattern::Omnidirectional)),
        (volume_route, pattern_route)
    );
    cx.run_until_parked();
    assert_eq!(
        current_output_loads(cx),
        (
            Load::Ready(Arc::new(volume(90))),
            Load::Ready(Arc::new(MicPattern::Omnidirectional))
        )
    );
}

/// A direct device with the Yeti X's capabilities, or a subset of them.
fn mic_inventory(mic_gain: bool, mic_mute: bool) -> DeviceInventory {
    let mut inventory = direct_inventory([0x0a, 0xaf, 0x00, 0x01].into());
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
    state_over(inventory, Config::default())
}

fn state_over(
    inventory: DeviceInventory,
    config: Config,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    state_with_inventory(config, &[inventory])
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
            ..
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one gain write and no config reload");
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
            ..
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one mute write and no config reload");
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

    let gain_write = commit_in(cx, &mut receiver, |state| state.commit_mic_gain(gain(70)));
    let mute_write = commit_in(cx, &mut receiver, |state| state.commit_mic_mute(true));
    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let events = state.apply_mic_gain_written(&key, gain_write, Ok(gain(70)));
            events.and(state.apply_mic_mute_written(&key, mute_write, Ok(true)))
        })
    });
    assert_eq!(events, [StateEvent::MicrophoneChanged(key.clone())]);
    assert_eq!(
        current_loads(cx),
        (Load::Ready(Arc::new(gain(70))), Load::Ready(Arc::new(true)))
    );

    let gain_write = commit_in(cx, &mut receiver, |state| state.commit_mic_gain(gain(75)));
    let mute_write = commit_in(cx, &mut receiver, |state| state.commit_mic_mute(false));
    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let events =
                state.apply_mic_gain_written(&key, gain_write, Err(WriteError::AgentUnavailable));
            events.and(state.apply_mic_mute_written(
                &key,
                mute_write,
                Err(WriteError::AgentUnavailable),
            ))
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
    cx.update(|cx| {
        let _ = AppState::update(cx, |state, _| {
            state.refresh_inventories(
                &[mic_inventory(true, true)],
                &[],
                &AssetResolver::new(),
                &[],
            )
        });
        AppState::load_current_device_reads(cx);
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

/// Two quick choices: the microphone's answer to the first arrives after the
/// second was sent. It must not pull the control back to the first value,
/// and the second answer still lands.
#[gpui::test]
fn an_older_answer_does_not_replace_a_newer_choice(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    let key = state.current_record().expect("microphone").device_key();
    install(state, cx);
    let _ = answer_reads(&mut receiver, (gain(50), false));
    cx.run_until_parked();

    let first = commit_in(cx, &mut receiver, |state| state.commit_mic_gain(gain(40)));
    let second = commit_in(cx, &mut receiver, |state| state.commit_mic_gain(gain(70)));
    assert_ne!(first, second);

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mic_gain_written(&key, first, Ok(gain(40)))
        })
    });
    assert!(events.is_empty(), "an older answer changes nothing");
    assert_eq!(current_loads(cx).0, Load::Ready(Arc::new(gain(70))));

    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mic_gain_written(&key, second, Ok(gain(70)))
        })
    });
    assert_eq!(current_loads(cx).0, Load::Ready(Arc::new(gain(70))));

    // A second answer to the same write is stale too.
    cx.run_until_parked();
    drain(&mut receiver);
    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mic_gain_written(&key, second, Err(WriteError::AgentUnavailable))
        })
    });
    assert!(events.is_empty());
    cx.run_until_parked();
    assert!(
        drain(&mut receiver).is_empty(),
        "a stale refusal sends no read"
    );
}

/// Each setting is numbered on its own: a pending gain write does not make
/// a mute answer stale.
#[gpui::test]
fn writes_of_different_settings_do_not_supersede_each_other(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    let key = state.current_record().expect("microphone").device_key();
    install(state, cx);
    let _ = answer_reads(&mut receiver, (gain(50), false));
    cx.run_until_parked();

    let mute_write = commit_in(cx, &mut receiver, |state| state.commit_mic_mute(true));
    let _gain_write = commit_in(cx, &mut receiver, |state| state.commit_mic_gain(gain(60)));
    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mic_mute_written(&key, mute_write, Ok(true))
        })
    });
    assert_eq!(events, [StateEvent::MicrophoneChanged(key)]);
    assert_eq!(current_loads(cx).1, Load::Ready(Arc::new(true)));
}

/// The microphone's own knobs change it without telling the host, so the
/// window coming to the front reads every setting again.
#[gpui::test]
fn bringing_the_window_forward_reads_the_microphone_again(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    install(state, cx);
    let (gain_route, mute_route) = answer_reads(&mut receiver, (gain(50), false));
    cx.run_until_parked();

    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.refresh_current_microphone()));
    cx.run_until_parked();
    assert_eq!(
        answer_reads(&mut receiver, (gain(20), true)),
        (gain_route, mute_route)
    );
    cx.run_until_parked();
    assert_eq!(
        current_loads(cx),
        (Load::Ready(Arc::new(gain(20))), Load::Ready(Arc::new(true)))
    );
}

#[test]
fn bringing_the_window_forward_reads_nothing_without_a_microphone() {
    let mut inventory = mic_inventory(false, false);
    inventory.paired[0].capabilities = Some(Capabilities::default());
    let (mut state, mut receiver) = mic_state_from(inventory);
    drain(&mut receiver);
    assert!(state.refresh_current_microphone().is_empty());
    assert!(drain(&mut receiver).is_empty());
}

/// The mute button on the microphone turned while the Audio tab stays open:
/// no reconnect and no window change announces it, so the tab's own re-read
/// has to bring it in.
#[gpui::test]
fn a_change_on_the_microphone_itself_shows_without_a_reconnect(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    install(state, cx);
    let routes = answer_reads(&mut receiver, (gain(50), false));
    cx.run_until_parked();

    let events = cx.update(|cx| AppState::update(cx, |state, _| state.follow_current_microphone()));
    assert!(events.is_empty(), "asking again changes nothing on screen");
    cx.run_until_parked();
    assert_eq!(answer_reads(&mut receiver, (gain(20), true)), routes);
    cx.run_until_parked();

    assert_eq!(
        current_loads(cx),
        (Load::Ready(Arc::new(gain(20))), Load::Ready(Arc::new(true)))
    );
}

/// A re-read that overtakes a write would show the value the user just
/// replaced, so a setting with an unanswered write is left out. The others
/// are still followed.
#[gpui::test]
fn following_leaves_out_a_setting_with_an_unanswered_write(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    let key = state.current_record().expect("microphone").device_key();
    install(state, cx);
    let (gain_route, mute_route) = answer_reads(&mut receiver, (gain(50), false));
    cx.run_until_parked();
    let write = commit_in(cx, &mut receiver, |state| state.commit_mic_gain(gain(70)));

    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.follow_current_microphone()));
    cx.run_until_parked();
    assert_eq!(
        answer_reads(&mut receiver, (gain(50), true)),
        (None, mute_route)
    );
    cx.run_until_parked();
    assert_eq!(
        current_loads(cx),
        (Load::Ready(Arc::new(gain(70))), Load::Ready(Arc::new(true)))
    );

    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let _ = state.apply_mic_gain_written(&key, write, Ok(gain(70)));
            state.follow_current_microphone()
        })
    });
    cx.run_until_parked();
    assert_eq!(answer_reads(&mut receiver, (gain(70), true)).0, gain_route);
}

/// A read that gave up waits for the user's click. Following it as well
/// would send a silent device request after request.
#[gpui::test]
fn following_leaves_an_exhausted_read_to_the_retry_line(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    install(state, cx);
    refuse_gain_reads(cx, &mut receiver);
    assert!(matches!(current_loads(cx).0, Load::Failed(_)));

    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.follow_current_microphone()));
    cx.run_until_parked();

    let (gain_route, mute_route) = answer_reads(&mut receiver, (gain(50), false));
    assert_eq!(gain_route, None);
    assert!(mute_route.is_some());
}

#[gpui::test]
fn reselecting_a_yeti_x_reads_again_every_setting_it_failed_to_read(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = yeti_x_beside_a_mouse();
    install(state, cx);
    refuse_every_read(cx, &mut receiver);
    assert!(matches!(
        every_load(cx),
        (
            Load::Failed(_),
            Load::Failed(_),
            Load::Failed(_),
            Load::Failed(_),
            Load::Failed(_)
        )
    ));

    for yeti_x in [false, true] {
        cx.update(|cx| {
            AppState::apply(cx, |state| select(state, yeti_x));
            AppState::load_current_device_reads(cx);
        });
    }
    cx.run_until_parked();

    assert_eq!(answer_every_read(drain(&mut receiver), KNOBS), 5);
    cx.run_until_parked();
    assert_eq!(every_load(cx), ready(KNOBS));
}

/// While it is away, its own keys and dial can change every setting.
#[gpui::test]
fn a_yeti_x_that_was_away_is_read_again_before_it_shows_a_setting(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = yeti_x_beside_a_mouse();
    install(state, cx);
    assert_eq!(answer_every_read(drain(&mut receiver), KNOBS), 5);
    cx.run_until_parked();
    assert_eq!(every_load(cx), ready(KNOBS));

    for inventories in [vec![mouse()], vec![yeti_x_inventory(), mouse()]] {
        let _ = cx.update(|cx| {
            AppState::update(cx, |state, _| {
                state.refresh_inventories(&inventories, &[], &AssetResolver::new(), &[])
            })
        });
        cx.run_until_parked();
    }
    cx.update(|cx| {
        AppState::apply(cx, |state| select(state, true));
        AppState::load_current_device_reads(cx);
    });

    assert_eq!(
        every_load(cx),
        (
            Load::Loading,
            Load::Loading,
            Load::Loading,
            Load::Loading,
            Load::Loading
        )
    );
    cx.run_until_parked();
    let turned = Knobs { gain: 20, ..KNOBS };
    assert_eq!(answer_every_read(drain(&mut receiver), turned), 5);
    cx.run_until_parked();
    assert_eq!(every_load(cx), ready(turned));
}

/// A Yeti X, selected, in an app that shows a mouse too.
fn yeti_x_beside_a_mouse() -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources {
        inventories: &[yeti_x_inventory(), mouse()],
        ..Sources::in_memory(Config::default(), &resolver, commands)
    });
    let _ = select(&mut state, true);
    (state, receiver)
}

/// Select the Yeti X or the mouse beside it.
fn select(state: &mut AppState, yeti_x: bool) -> StateEvents {
    let device = state
        .devices()
        .iter()
        .position(|record| record.capabilities.is_some_and(|c| c.mic_gain) == yeti_x)
        .expect("both devices are listed");
    state.select_device(device)
}

fn mouse() -> DeviceInventory {
    direct_inventory([1, 2, 3, 4].into())
}

type EveryLoad = (
    MicGainLoad,
    MicMuteLoad,
    HeadphoneVolumeLoad,
    MicBlendLoad,
    MicPatternLoad,
);

fn every_load(cx: &gpui::TestAppContext) -> EveryLoad {
    let (gain, mute) = current_loads(cx);
    let (volume, pattern) = current_output_loads(cx);
    (gain, mute, volume, current_blend(cx), pattern)
}

fn ready(knobs: Knobs) -> EveryLoad {
    (
        Load::Ready(Arc::new(gain(knobs.gain))),
        Load::Ready(Arc::new(knobs.muted)),
        Load::Ready(Arc::new(volume(knobs.volume))),
        Load::Ready(Arc::new(blend(knobs.blend))),
        Load::Ready(Arc::new(knobs.pattern)),
    )
}

/// Answer every microphone read with an error until its retries run out.
fn refuse_every_read(
    cx: &mut gpui::TestAppContext,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
) {
    let refusal = WriteError::AgentUnavailable;
    loop {
        let commands = drain(receiver);
        if commands.is_empty() {
            return;
        }
        for command in commands {
            match command {
                Command::ReadMicGain(read) => drop(read.reply.send(Err(refusal.clone()))),
                Command::ReadMicMute(read) => drop(read.reply.send(Err(refusal.clone()))),
                Command::ReadHeadphoneVolume(read) => drop(read.reply.send(Err(refusal.clone()))),
                Command::ReadMicBlend(read) => drop(read.reply.send(Err(refusal.clone()))),
                Command::ReadMicPattern(read) => drop(read.reply.send(Err(refusal.clone()))),
                _ => {}
            }
        }
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        cx.run_until_parked();
    }
}

/// Answer every gain read with an error until its retries run out, and every
/// mute read with "not muted".
fn refuse_gain_reads(
    cx: &mut gpui::TestAppContext,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
) {
    loop {
        let commands = drain(receiver);
        if commands.is_empty() {
            return;
        }
        for command in commands {
            match command {
                Command::ReadMicGain(ReadMicGain { reply, .. }) => {
                    let _ = reply.send(Err(WriteError::AgentUnavailable));
                }
                Command::ReadMicMute(ReadMicMute { reply, .. }) => {
                    let _ = reply.send(Ok(false));
                }
                _ => {}
            }
        }
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(30));
        cx.run_until_parked();
    }
}

fn blend(raw: u8) -> MicBlend {
    MicBlend::try_new(raw).expect("a blend in range")
}

/// A direct device whose only microphone setting is the blend, or none.
fn blend_inventory(mic_blend: bool) -> DeviceInventory {
    let mut inventory = mic_inventory(false, false);
    inventory.paired[0].capabilities = Some(Capabilities {
        mic_blend,
        ..Capabilities::default()
    });
    inventory
}

/// Answer the one blend read the state has queued with `reading`, and return
/// the route it was asked on.
fn answer_blend_read(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    reading: MicBlend,
) -> Option<DeviceRoute> {
    let mut route = None;
    for command in drain(receiver) {
        if let Command::ReadMicBlend(read) = command {
            assert!(route.is_none(), "one blend read at a time");
            let _ = read.reply.send(Ok(reading));
            route = Some(read.route);
        }
    }
    route
}

fn current_blend(cx: &gpui::TestAppContext) -> MicBlendLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_mic_blend_load()
    })
}

#[test]
fn a_blend_release_writes_the_microphone_and_saves_nothing() {
    let (mut state, mut receiver) = mic_state_from(blend_inventory(true));
    drain(&mut receiver);
    let record = state.current_record().expect("the microphone is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_mic_blend(blend(80));

    assert_eq!(events, [StateEvent::MicrophoneChanged(key.clone())]);
    let commands = drain(&mut receiver);
    let [Command::SetMicBlend(write)] = commands.as_slice() else {
        panic!("expected one blend write and no config reload");
    };
    assert_eq!(
        (&write.route, write.blend, &write.key),
        (&route, blend(80), &key)
    );
}

#[test]
fn a_microphone_without_a_blend_or_offline_gets_no_blend_write() {
    let mut offline = blend_inventory(true);
    offline.paired[0].online = false;
    for (inventory, supported) in [(blend_inventory(false), false), (offline, true)] {
        let (mut state, mut receiver) = mic_state_from(inventory);
        drain(&mut receiver);
        assert_eq!(state.current_mic_blend_supported(), supported);
        assert_eq!(state.current_mic_blend_route(), None);

        let _ = state.commit_mic_blend(blend(80));

        assert!(drain(&mut receiver).is_empty());
    }
}

/// The blend follows the same rules as the gain: the newest write's answer
/// lands, an older one is ignored, a refusal and the open tab read it again.
#[gpui::test]
fn the_blend_shows_the_newest_choice_and_the_microphones_own_value(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state_from(blend_inventory(true));
    let key = state.current_record().expect("microphone").device_key();
    install(state, cx);
    let route = answer_blend_read(&mut receiver, blend(51));
    assert!(route.is_some(), "the state asked for the blend");
    cx.run_until_parked();
    assert_eq!(current_blend(cx), Load::Ready(Arc::new(blend(51))));

    let older = commit_in(cx, &mut receiver, |state| state.commit_mic_blend(blend(10)));
    let newest = commit_in(cx, &mut receiver, |state| state.commit_mic_blend(blend(90)));
    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mic_blend_written(&key, older, Ok(blend(10)))
        })
    });
    assert!(events.is_empty(), "an older answer changes nothing");
    assert_eq!(current_blend(cx), Load::Ready(Arc::new(blend(90))));

    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mic_blend_written(&key, newest, Err(WriteError::AgentUnavailable))
        })
    });
    cx.run_until_parked();
    assert_eq!(
        answer_blend_read(&mut receiver, blend(51)),
        route,
        "the refusal sends the read back to the microphone"
    );
    cx.run_until_parked();
    assert_eq!(current_blend(cx), Load::Ready(Arc::new(blend(51))));

    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.follow_current_microphone()));
    cx.run_until_parked();
    assert_eq!(answer_blend_read(&mut receiver, blend(20)), route);
    cx.run_until_parked();
    assert_eq!(current_blend(cx), Load::Ready(Arc::new(blend(20))));
}
