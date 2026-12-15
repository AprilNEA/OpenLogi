//! Auto sleep: a choice writes the headset through the agent, nothing is
//! saved, and only the newest write's answer changes what shows.

use super::equalizer::headset_with;
use super::fn_lock::drain;
use super::pointer_speed::install;
use super::*;
use crate::services::ipc::{Command, ReadAutoSleep, SetAutoSleep};
use crate::state::AutoSleepLoad;
use openlogi_core::hid::AutoSleep;

fn current_load(cx: &gpui::TestAppContext) -> AutoSleepLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_auto_sleep_load()
    })
}

fn commit(timeout: AutoSleep, cx: &mut gpui::TestAppContext) {
    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.commit_auto_sleep(timeout)));
}

/// 5 minutes, then never before 5 is answered: 5's answer must not put 5
/// back over the newer choice, and a refusal of the newest write reads the
/// headset again.
#[gpui::test]
fn an_answer_to_a_replaced_timeout_does_not_undo_the_newer_choice(cx: &mut gpui::TestAppContext) {
    let thirty = AutoSleep::from_minutes(30);
    let five = AutoSleep::from_minutes(5);
    let (state, mut receiver) = headset_with(
        true,
        Capabilities {
            auto_sleep: true,
            ..Capabilities::default()
        },
    );
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    cx.run_until_parked();
    let answer_read = |receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>| {
        let mut answered = false;
        for command in drain(receiver) {
            if let Command::ReadAutoSleep(ReadAutoSleep { reply, .. }) = command {
                answered = true;
                let _ = reply.send(Ok(thirty));
            }
        }
        answered
    };
    assert!(answer_read(&mut receiver));
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(thirty)));

    commit(five, cx);
    commit(AutoSleep::Never, cx);
    let writes: Vec<(AutoSleep, u64)> = drain(&mut receiver)
        .into_iter()
        .filter_map(|command| match command {
            Command::SetAutoSleep(SetAutoSleep { timeout, write, .. }) => Some((timeout, write)),
            _ => None,
        })
        .collect();
    let [(first_timeout, first), (AutoSleep::Never, second)] = writes[..] else {
        panic!("two auto-sleep writes");
    };
    assert_eq!(first_timeout, five);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(AutoSleep::Never)));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_auto_sleep_written(&key, first, Ok(five))
        })
    });
    assert!(
        events.is_empty(),
        "the replaced write's answer changes nothing"
    );
    assert_eq!(current_load(cx), Load::Ready(Arc::new(AutoSleep::Never)));

    let events = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_auto_sleep_written(&key, second, Err(WriteError::AgentUnavailable))
        })
    });
    assert_eq!(events, [StateEvent::AutoSleepChanged(key)]);
    cx.run_until_parked();
    assert!(
        answer_read(&mut receiver),
        "the refusal reads the headset again"
    );
    cx.run_until_parked();
    assert_eq!(current_load(cx), Load::Ready(Arc::new(thirty)));
}
