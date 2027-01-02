//! LOGI VOICE: the switch writes the headset through the agent, nothing is
//! saved, and only the newest write's answer changes what shows.

use super::equalizer::headset_with;
use super::fn_lock::drain;
use super::pointer_speed::install;
use super::*;
use crate::services::ipc::{Command, ReadLogiVoice, SetLogiVoice};
use crate::state::{LogiVoice, LogiVoiceLoad};

fn current_load(cx: &gpui::TestAppContext) -> LogiVoiceLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_logi_voice_load()
    })
}

/// Off, then on before off is answered: off's answer must not switch the
/// shown LOGI VOICE back off.
#[gpui::test]
fn an_answer_to_a_replaced_switch_does_not_undo_the_newer_choice(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = headset_with(
        true,
        Capabilities {
            logi_voice: true,
            ..Capabilities::default()
        },
    );
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    cx.run_until_parked();
    for command in drain(&mut receiver) {
        if let Command::ReadLogiVoice(ReadLogiVoice { reply, .. }) = command {
            let _ = reply.send(Ok(LogiVoice(true)));
        }
    }
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(LogiVoice(true))));

    for enabled in [false, true] {
        let _ = cx.update(|cx| AppState::update(cx, |state, _| state.commit_logi_voice(enabled)));
    }
    let writes: Vec<(bool, u64)> = drain(&mut receiver)
        .into_iter()
        .filter_map(|command| match command {
            Command::SetLogiVoice(SetLogiVoice { enabled, write, .. }) => Some((enabled, write)),
            _ => None,
        })
        .collect();
    let [(false, off), (true, on)] = writes[..] else {
        panic!("two logi-voice writes");
    };

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_logi_voice_written(&key, off, Ok(false))
        })
    });
    assert!(
        events.is_empty(),
        "the replaced write's answer changes nothing"
    );
    assert_eq!(current_load(cx), Load::Ready(Arc::new(LogiVoice(true))));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_logi_voice_written(&key, on, Ok(true))
        })
    });
    assert_eq!(events, [StateEvent::LogiVoiceChanged(key)]);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(LogiVoice(true))));
}
