//! The Audio tab's equalizer row, rendered and clicked.

use gpui::{Modifiers, TestAppContext, VisualTestContext, px, size};
use openlogi_core::device::Capabilities;
use openlogi_core::hid::{Equalizer, EqualizerPreset};
use tokio::sync::mpsc::UnboundedReceiver;

use super::AudioPanel;
use crate::services::ipc::{Command, SetEqualizer};
use crate::state::tests::equalizer::{
    answer_equalizer_read, headset_state, headset_with, install, refuse_audio_reads,
};

/// The Audio tab over a G522-like headset whose equalizer read answered
/// `reading`.
fn panel<'a>(
    online: bool,
    reading: Option<&Equalizer>,
    cx: &'a mut TestAppContext,
) -> (&'a mut VisualTestContext, UnboundedReceiver<Command>) {
    cx.update(gpui_kit::init);
    let (state, mut receiver) = headset_state(online);
    install(state, cx);
    if let Some(reading) = reading {
        answer_equalizer_read(&mut receiver, reading);
    }
    cx.run_until_parked();
    let (_panel, cx) = cx.add_window_view(|_, cx| AudioPanel::new(cx));
    cx.simulate_resize(size(px(900.), px(800.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (cx, receiver)
}

fn preset_button(preset: EqualizerPreset) -> String {
    format!("equalizer-preset-{preset:?}")
}

fn click(cx: &mut VisualTestContext, preset: EqualizerPreset) {
    let bounds = cx
        .debug_bounds(Box::leak(preset_button(preset).into_boxed_str()))
        .expect("the preset button is drawn");
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
}

fn equalizer_writes(receiver: &mut UnboundedReceiver<Command>) -> Vec<Equalizer> {
    std::iter::from_fn(|| receiver.try_recv().ok())
        .filter_map(|command| match command {
            Command::SetEqualizer(SetEqualizer { equalizer, .. }) => Some(equalizer),
            _ => None,
        })
        .collect()
}

#[gpui::test]
fn clicking_a_preset_writes_its_curve_to_the_headset(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (cx, mut receiver) = panel(true, Some(&EqualizerPreset::BassBoost.equalizer()), cx);
    assert!(cx.debug_bounds("equalizer-row").is_some());
    for preset in EqualizerPreset::ALL {
        assert!(
            cx.debug_bounds(Box::leak(preset_button(preset).into_boxed_str()))
                .is_some(),
            "{preset:?} is offered"
        );
    }

    click(cx, EqualizerPreset::Vocal);

    assert_eq!(
        equalizer_writes(&mut receiver),
        [EqualizerPreset::Vocal.equalizer()]
    );
}

#[gpui::test]
fn clicking_the_preset_in_effect_writes_nothing(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (cx, mut receiver) = panel(true, Some(&EqualizerPreset::BassBoost.equalizer()), cx);

    click(cx, EqualizerPreset::BassBoost);

    assert!(equalizer_writes(&mut receiver).is_empty());
}

/// A curve set in G HUB is no preset: every preset is offered, and choosing
/// one replaces it.
#[gpui::test]
fn a_custom_curve_can_be_replaced_by_any_preset(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let mut custom = EqualizerPreset::Flat.equalizer();
    custom.bands[9].gain_x20 = 55;
    let (cx, mut receiver) = panel(true, Some(&custom), cx);

    click(cx, EqualizerPreset::Flat);

    assert_eq!(
        equalizer_writes(&mut receiver),
        [EqualizerPreset::Flat.equalizer()]
    );
}

#[gpui::test]
fn an_offline_headset_offers_no_presets(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (cx, _receiver) = panel(false, None, cx);

    assert!(cx.debug_bounds("equalizer-row").is_some());
    assert!(
        cx.debug_bounds(Box::leak(
            preset_button(EqualizerPreset::Flat).into_boxed_str()
        ))
        .is_none()
    );
}

#[gpui::test]
fn reads_the_headset_refuses_say_the_feature_is_missing(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    let (state, mut receiver) = headset_with(
        true,
        Capabilities {
            microphone: true,
            equalizer: true,
            ..Capabilities::default()
        },
    );
    install(state, cx);
    refuse_audio_reads(&mut receiver);
    cx.run_until_parked();
    let (_panel, cx) = cx.add_window_view(|_, cx| AudioPanel::new(cx));
    cx.simulate_resize(size(px(900.), px(800.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(cx.debug_bounds("equalizer-unsupported").is_some());
    assert!(cx.debug_bounds("microphone-unsupported").is_some());
}
