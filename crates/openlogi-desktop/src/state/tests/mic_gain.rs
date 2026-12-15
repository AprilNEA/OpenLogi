//! Microphone gain: a choice writes the headset through the agent, nothing is
//! saved, a gain outside the headset's range is not sent, and only the newest
//! write's answer changes what shows.

use super::equalizer::headset_with;
use super::fn_lock::drain;
use super::*;
use crate::services::ipc::{Command, ReadMicGain, SetMicGain};
use crate::state::MicGainLoad;
use openlogi_core::hid::MicGain;

use super::pointer_speed::install;

fn gain(gain: i8) -> MicGain {
    MicGain {
        gain,
        min: -12,
        max: 15,
    }
}

fn current_load(cx: &gpui::TestAppContext) -> MicGainLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_mic_gain_load()
    })
}

/// An online G522-like headset whose gain read answered 8 dB.
fn read_headset(
    cx: &mut gpui::TestAppContext,
) -> (DeviceKey, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (state, mut receiver) = headset_with(
        true,
        Capabilities {
            mic_gain: true,
            ..Capabilities::default()
        },
    );
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    cx.run_until_parked();
    for command in drain(&mut receiver) {
        if let Command::ReadMicGain(ReadMicGain { reply, .. }) = command {
            let _ = reply.send(Ok(gain(8)));
        }
    }
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(gain(8))));
    (key, receiver)
}

fn commit(value: i8, cx: &mut gpui::TestAppContext) {
    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.commit_mic_gain(value)));
}

/// The gain each queued write asks for, with its number.
fn gain_writes(receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>) -> Vec<(i8, u64)> {
    drain(receiver)
        .into_iter()
        .filter_map(|command| match command {
            Command::SetMicGain(SetMicGain { gain, write, .. }) => Some((gain, write)),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn a_gain_shows_at_once_and_writes_only_inside_the_range(cx: &mut gpui::TestAppContext) {
    let (_, mut receiver) = read_headset(cx);

    commit(16, cx);
    assert!(
        gain_writes(&mut receiver).is_empty(),
        "16 dB is past the headset's 15"
    );
    assert_eq!(current_load(cx), Load::Ready(Arc::new(gain(8))));

    commit(-3, cx);
    assert_eq!(gain_writes(&mut receiver).len(), 1);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(gain(-3))));
}

/// 3 dB, then 5 dB before 3 is answered: 3's answer must not put 3 back over
/// the newer choice, and a refusal of the newest write reads the headset.
#[gpui::test]
fn an_answer_to_a_replaced_gain_does_not_undo_the_newer_choice(cx: &mut gpui::TestAppContext) {
    let (key, mut receiver) = read_headset(cx);
    commit(3, cx);
    commit(5, cx);
    let [(3, first), (5, second)] = gain_writes(&mut receiver)[..] else {
        panic!("two gain writes");
    };

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mic_gain_written(&key, first, Ok(gain(3)))
        })
    });
    assert!(
        events.is_empty(),
        "the replaced write's answer changes nothing"
    );
    assert_eq!(current_load(cx), Load::Ready(Arc::new(gain(5))));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_mic_gain_written(&key, second, Err(WriteError::AgentUnavailable))
        })
    });
    assert_eq!(events, [StateEvent::MicGainChanged(key)]);
    cx.run_until_parked();
    let mut reread = false;
    for command in drain(&mut receiver) {
        if let Command::ReadMicGain(ReadMicGain { reply, .. }) = command {
            reread = true;
            let _ = reply.send(Ok(gain(8)));
        }
    }
    assert!(reread, "the refusal sends the read back to the headset");
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(gain(8))));
}
