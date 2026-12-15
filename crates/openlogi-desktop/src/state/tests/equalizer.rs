//! Equalizer and mute light: a choice writes the headset through the agent,
//! nothing is saved, and the selection shows the headset's own reading.

use super::fn_lock::drain;
use super::*;
use crate::services::ipc::{Command, ReadEqualizer, ReadMicrophone, SetEqualizer, SetMuteLed};
use crate::state::EqualizerLoad;
use crate::state::MicrophoneLoad;
use openlogi_core::hid::{
    DeviceRoute, Equalizer, EqualizerPreset, MicrophoneState, MicrophoneStatus,
};

pub(crate) use super::pointer_speed::install;

/// A direct headset with the G522's equalizer, online or switched off.
pub(crate) fn headset_state(
    online: bool,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    headset_with(
        online,
        Capabilities {
            equalizer: true,
            ..Capabilities::default()
        },
    )
}

/// A direct headset with `capabilities`, online or switched off.
pub(crate) fn headset_with(
    online: bool,
    capabilities: Capabilities,
) -> (AppState, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let mut inventory = direct_inventory([0x0b, 0x18, 0x00, 0x01]);
    inventory.paired[0].kind = DeviceKind::Headset;
    inventory.paired[0].online = online;
    inventory.paired[0].capabilities = Some(capabilities);
    let resolver = AssetResolver::new();
    let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources {
        inventories: &[inventory],
        ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
    });
    (state, receiver)
}

/// Answer the equalizer read the state has queued with `reading`, returning
/// the route it was asked on. Every other command is dropped.
pub(crate) fn answer_equalizer_read(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    reading: &Equalizer,
) -> DeviceRoute {
    let mut answered = None;
    for command in drain(receiver) {
        if let Command::ReadEqualizer(ReadEqualizer { route, reply }) = command {
            assert!(answered.is_none(), "one equalizer read at a time");
            let _ = reply.send(Ok(reading.clone()));
            answered = Some(route);
        }
    }
    answered.expect("the state asked the headset for its equalizer")
}

/// Answer every queued equalizer and microphone read as a feature the
/// headset does not have. Every other command is dropped.
pub(crate) fn refuse_audio_reads(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) {
    for command in drain(receiver) {
        match command {
            Command::ReadEqualizer(ReadEqualizer { reply, .. }) => {
                let _ = reply.send(Err(WriteError::FeatureUnsupported {
                    feature_hex: 0x020d,
                }));
            }
            Command::ReadMicrophone(ReadMicrophone { reply, .. }) => {
                let _ = reply.send(Err(WriteError::FeatureUnsupported {
                    feature_hex: 0x0601,
                }));
            }
            _ => {}
        }
    }
}

fn current_load(cx: &gpui::TestAppContext) -> EqualizerLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_equalizer_load()
    })
}

#[test]
fn a_preset_writes_the_headset_and_saves_nothing() {
    let (mut state, mut receiver) = headset_state(true);
    drain(&mut receiver);
    let record = state.current_record().expect("the headset is selected");
    let key = record.device_key();
    let route = record.route.clone().expect("a direct route");

    let events = state.commit_equalizer_preset(EqualizerPreset::Vocal);

    assert_eq!(events, [StateEvent::EqualizerChanged(key.clone())]);
    let commands = drain(&mut receiver);
    let [
        Command::SetEqualizer(SetEqualizer {
            route: written_route,
            equalizer,
            key: written_key,
            ..
        }),
    ] = commands.as_slice()
    else {
        panic!("expected one equalizer write and no config reload: the headset keeps it");
    };
    assert_eq!(*written_route, route);
    assert_eq!(*equalizer, EqualizerPreset::Vocal.equalizer());
    assert_eq!(*written_key, key);
}

/// A switched-off headset keeps its dongle's route; a preset writes nothing.
#[test]
fn an_offline_headset_is_not_written() {
    let (mut state, mut receiver) = headset_state(false);
    drain(&mut receiver);
    assert!(state.current_equalizer_supported());
    assert_eq!(state.current_equalizer_route(), None);

    let _ = state.commit_equalizer_preset(EqualizerPreset::Vocal);

    assert!(drain(&mut receiver).is_empty());
}

#[gpui::test]
fn the_choice_shows_at_once_and_a_refusal_reads_the_headset_again(cx: &mut gpui::TestAppContext) {
    let flat = EqualizerPreset::Flat.equalizer();
    let bass = EqualizerPreset::BassBoost.equalizer();
    let (state, mut receiver) = headset_state(true);
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    let route = answer_equalizer_read(&mut receiver, &flat);
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(flat.clone())));

    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.commit_equalizer_preset(EqualizerPreset::BassBoost)
        })
    });
    let [write] = equalizer_writes(&mut receiver)[..] else {
        panic!("one equalizer write");
    };
    assert_eq!(
        current_load(cx),
        Load::Ready(Arc::new(bass.clone())),
        "the chosen preset shows before the headset answers"
    );

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_equalizer_written(&key, write, Err(WriteError::AgentUnavailable))
        })
    });
    assert_eq!(events, [StateEvent::EqualizerChanged(key)]);
    cx.run_until_parked();
    assert_eq!(
        answer_equalizer_read(&mut receiver, &flat),
        route,
        "the refusal sends the read back to the headset"
    );
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(flat)));
}

/// The numbers of the equalizer writes queued since the last drain.
fn equalizer_writes(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<u64> {
    drain(receiver)
        .into_iter()
        .filter_map(|command| match command {
            Command::SetEqualizer(SetEqualizer { write, .. }) => Some(write),
            _ => None,
        })
        .collect()
}

/// Bass, then Vocal before Bass is answered: Bass's answer must not put
/// Bass back over the newer choice, and Vocal's answer still shows.
#[gpui::test]
fn an_answer_to_a_replaced_preset_does_not_undo_the_newer_choice(cx: &mut gpui::TestAppContext) {
    let flat = EqualizerPreset::Flat.equalizer();
    let bass = EqualizerPreset::BassBoost.equalizer();
    let vocal = EqualizerPreset::Vocal.equalizer();
    let (state, mut receiver) = headset_state(true);
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    let _ = answer_equalizer_read(&mut receiver, &flat);
    cx.run_until_parked();

    let commit = |preset, cx: &mut gpui::TestAppContext| {
        let _ =
            cx.update(|cx| AppState::update(cx, |state, _| state.commit_equalizer_preset(preset)));
    };
    commit(EqualizerPreset::BassBoost, cx);
    commit(EqualizerPreset::Vocal, cx);
    let [bass_write, vocal_write] = equalizer_writes(&mut receiver)[..] else {
        panic!("two equalizer writes");
    };

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_equalizer_written(&key, bass_write, Ok(bass.clone()))
        })
    });
    assert!(
        events.is_empty(),
        "the replaced write's answer changes nothing"
    );
    assert_eq!(current_load(cx), Load::Ready(Arc::new(vocal.clone())));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_equalizer_written(&key, vocal_write, Ok(vocal.clone()))
        })
    });
    assert_eq!(events, [StateEvent::EqualizerChanged(key)]);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(vocal)));
}

fn current_microphone(cx: &gpui::TestAppContext) -> MicrophoneLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_microphone_load()
    })
}

/// Off, then on before off is answered: off's answer must not switch the
/// shown mute light back off.
#[gpui::test]
fn an_answer_to_a_replaced_mute_led_write_does_not_undo_the_newer_choice(
    cx: &mut gpui::TestAppContext,
) {
    let status = |mute_led| MicrophoneStatus {
        state: MicrophoneState::Live,
        mute_led,
    };
    let (state, mut receiver) = headset_with(
        true,
        Capabilities {
            microphone: true,
            ..Capabilities::default()
        },
    );
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    cx.run_until_parked();
    for command in drain(&mut receiver) {
        if let Command::ReadMicrophone(ReadMicrophone { reply, .. }) = command {
            let _ = reply.send(Ok(status(true)));
        }
    }
    cx.run_until_parked();
    assert_eq!(current_microphone(cx), Load::Ready(Arc::new(status(true))));

    let commit = |enabled, cx: &mut gpui::TestAppContext| {
        let _ = cx.update(|cx| AppState::update(cx, |state, _| state.commit_mute_led(enabled)));
    };
    commit(false, cx);
    commit(true, cx);
    let writes: Vec<u64> = drain(&mut receiver)
        .into_iter()
        .filter_map(|command| match command {
            Command::SetMuteLed(SetMuteLed { write, .. }) => Some(write),
            _ => None,
        })
        .collect();
    let [off_write, on_write] = writes[..] else {
        panic!("two mute-LED writes");
    };

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mute_led_written(&key, off_write, Ok(status(false)))
        })
    });
    assert!(
        events.is_empty(),
        "the replaced write's answer changes nothing"
    );
    assert_eq!(current_microphone(cx), Load::Ready(Arc::new(status(true))));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mute_led_written(&key, on_write, Ok(status(true)))
        })
    });
    assert_eq!(events, [StateEvent::MicrophoneChanged(key)]);
    assert_eq!(current_microphone(cx), Load::Ready(Arc::new(status(true))));
}
