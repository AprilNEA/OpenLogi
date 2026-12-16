//! LOGI VOICE effects: a switch writes one effect through the agent, nothing
//! is saved, and only the newest switch of an effect changes what it shows.

use openlogi_core::hid::{LogiVoiceEffect, LogiVoiceEffects};

use super::equalizer::headset_with;
use super::fn_lock::drain;
use super::pointer_speed::install;
use super::*;
use crate::services::ipc::{Command, ReadLogiVoiceEffects, SetLogiVoiceEffect};
use crate::state::LogiVoiceEffectsLoad;
use crate::state::events::StateEvents;

const GATE: LogiVoiceEffect = LogiVoiceEffect::NoiseGate;
const FILTER: LogiVoiceEffect = LogiVoiceEffect::HighPassFilter;

fn effects(gate: bool, filter: bool) -> LogiVoiceEffects {
    LogiVoiceEffects {
        effects: vec![(GATE, gate), (FILTER, filter)],
    }
}

fn current_load(cx: &gpui::TestAppContext) -> LogiVoiceEffectsLoad {
    cx.read(|cx| {
        AppState::try_read(cx)
            .expect("state installed")
            .current_logi_voice_effects_load()
    })
}

/// A headset whose gate and high-pass filter are both off, read and shown.
fn headset_with_effects_off(
    cx: &mut gpui::TestAppContext,
) -> (DeviceKey, tokio::sync::mpsc::UnboundedReceiver<Command>) {
    let (state, mut receiver) = headset_with(
        true,
        Capabilities {
            logi_voice_effects: true,
            ..Capabilities::default()
        },
    );
    let key = state.current_record().expect("headset").device_key();
    install(state, cx);
    cx.run_until_parked();
    for command in drain(&mut receiver) {
        if let Command::ReadLogiVoiceEffects(ReadLogiVoiceEffects { reply, .. }) = command {
            let _ = reply.send(Ok(effects(false, false)));
        }
    }
    cx.run_until_parked();
    assert_eq!(
        current_load(cx),
        Load::Ready(Arc::new(effects(false, false)))
    );
    (key, receiver)
}

fn switch(cx: &mut gpui::TestAppContext, effect: LogiVoiceEffect, enabled: bool) {
    let _ = cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.commit_logi_voice_effect(effect, enabled)
        })
    });
}

fn writes(
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
) -> Vec<(LogiVoiceEffect, bool, u64)> {
    drain(receiver)
        .into_iter()
        .filter_map(|command| match command {
            Command::SetLogiVoiceEffect(SetLogiVoiceEffect {
                effect,
                enabled,
                write,
                ..
            }) => Some((effect, enabled, write)),
            _ => None,
        })
        .collect()
}

fn answer(
    cx: &mut gpui::TestAppContext,
    key: &DeviceKey,
    effect: LogiVoiceEffect,
    write: u64,
    enabled: bool,
) -> StateEvents {
    cx.update(|cx| {
        AppState::update(cx, |state, _| {
            state.apply_logi_voice_effect_written(key, effect, write, Ok(enabled))
        })
    })
}

/// On, then off before on is answered: on's answer must not switch the
/// shown filter back on.
#[gpui::test]
fn an_answer_to_a_replaced_switch_does_not_undo_the_newer_choice(cx: &mut gpui::TestAppContext) {
    let (key, mut receiver) = headset_with_effects_off(cx);

    switch(cx, FILTER, true);
    switch(cx, FILTER, false);
    let [(FILTER, true, on), (FILTER, false, off)] = writes(&mut receiver)[..] else {
        panic!("two filter writes");
    };

    let events = answer(cx, &key, FILTER, on, true);
    assert!(
        events.is_empty(),
        "the replaced write's answer changes nothing"
    );
    assert_eq!(
        current_load(cx),
        Load::Ready(Arc::new(effects(false, false)))
    );

    let events = answer(cx, &key, FILTER, off, false);
    assert_eq!(events, [StateEvent::LogiVoiceEffectsChanged(key)]);
    assert_eq!(
        current_load(cx),
        Load::Ready(Arc::new(effects(false, false)))
    );
}

/// The gate and the filter switched one after the other: the gate's answer
/// changes only the gate, so the filter still waiting for its answer keeps
/// showing on.
#[gpui::test]
fn an_answer_changes_only_its_own_effect(cx: &mut gpui::TestAppContext) {
    let (key, mut receiver) = headset_with_effects_off(cx);

    switch(cx, GATE, true);
    switch(cx, FILTER, true);
    let [(GATE, true, gate), (FILTER, true, filter)] = writes(&mut receiver)[..] else {
        panic!("a gate write and a filter write");
    };
    assert_eq!(current_load(cx), Load::Ready(Arc::new(effects(true, true))));

    let _ = answer(cx, &key, GATE, gate, true);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(effects(true, true))));

    let _ = answer(cx, &key, FILTER, filter, true);
    assert_eq!(current_load(cx), Load::Ready(Arc::new(effects(true, true))));
}
