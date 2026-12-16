//! The Audio tab of a headset: its sidetone level, its microphone and its
//! playback equalizer.
//!
//! Sidetone plays the microphone back into the earcups, so the wearer hears
//! their own voice. The slider runs from 0 % (off) to 100 %, as HID++
//! `0x8300` documents. A release goes through [`AppState::commit_sidetone`],
//! which writes the headset; the headset keeps the level across power
//! cycles, so nothing is saved. When the headset refuses the write, the
//! slider returns to the level the headset reads back.
//!
//! The microphone row shows whether it is live, muted or detached — only the
//! headset's own control mutes it — and switches the mute LED, which the
//! headset also keeps. The microphone-gain row sets the gain in dB within the
//! range the headset reports, written on release like sidetone.
//!
//! The equalizer row picks one of OpenLogi's presets; a curve set elsewhere
//! (G HUB) shows as custom until a preset replaces it.
//!
//! The auto-sleep row picks how long the idle headset stays on; a timeout set
//! elsewhere that is not one of the choices shows in the header only. The
//! tones row switches the headset's own status tones, the eco-mode row
//! G HUB's battery protection, which restarts the headset, and the LOGI VOICE
//! row the headset's microphone voice processing as a whole. The LOGI VOICE
//! effects row switches each stage of that processing; the stages' own
//! settings stay as G HUB set them.

use gpui::{
    AnyElement, App, Context, InteractiveElement as _, IntoElement, ParentElement, Render,
    SharedString, Styled, Subscription, Window, div,
};
use gpui_kit::component::{
    Selectable as _, Sizable as _,
    button::{Button, ButtonGroup},
    h_flex,
    slider::Slider,
    switch::Switch,
    v_flex,
};
use openlogi_core::hid::{
    AutoSleep, EqualizerPreset, LogiVoiceEffect, MicGain, MicrophoneState, SidetoneLevel,
};

use crate::state::{
    AppState, AutoSleepLoad, DeviceKey, EcoModeLoad, EqualizerLoad, HeadsetTonesLoad,
    LogiVoiceEffectsLoad, LogiVoiceLoad, MicGainLoad, MicrophoneLoad, SidetoneLoad, StateEvent,
};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{self, Palette, SelectableStyle as _, Typography as _};

/// The Audio tab's icon, from the shared action-icon set.
pub const AUDIO_ICON: &str = "action-icons/volume-2.svg";

/// The Audio tab's body, kept across frames for its slider.
pub struct AudioPanel {
    sidetone: Option<SidetoneSlider>,
    mic_gain: Option<MicGainSlider>,
    _state_obs: Subscription,
}

impl AudioPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::SidetoneChanged(_)
                    | StateEvent::MicrophoneChanged(_)
                    | StateEvent::EqualizerChanged(_)
                    | StateEvent::MicGainChanged(_)
                    | StateEvent::AutoSleepChanged(_)
                    | StateEvent::HeadsetTonesChanged(_)
                    | StateEvent::EcoModeChanged(_)
                    | StateEvent::LogiVoiceChanged(_)
                    | StateEvent::LogiVoiceEffectsChanged(_)
            )
        });
        Self {
            sidetone: None,
            mic_gain: None,
            _state_obs: state_obs,
        }
    }
}

impl Render for AudioPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let sidetone = SidetoneFacts::current(cx);
        match &sidetone {
            Some(facts) => SidetoneSlider::sync(&mut self.sidetone, facts, window, cx),
            None => self.sidetone = None,
        }
        let mic_gain = MicGainFacts::current(cx);
        match &mic_gain {
            Some(facts) => MicGainSlider::sync(&mut self.mic_gain, facts, window, cx),
            None => self.mic_gain = None,
        }
        let sections: Vec<AnyElement> = [
            sidetone.map(|facts| sidetone_section(facts, self.sidetone.as_ref(), pal)),
            MicrophoneFacts::current(cx).map(|facts| microphone_section(facts, pal)),
            mic_gain.map(|facts| mic_gain_section(facts, self.mic_gain.as_ref(), pal)),
            EqualizerFacts::current(cx).map(|facts| equalizer_section(facts, pal, cx)),
            AutoSleepFacts::current(cx).map(|facts| auto_sleep_section(facts, pal, cx)),
            HeadsetTonesFacts::current(cx).map(|facts| headset_tones_section(facts, pal)),
            EcoModeFacts::current(cx).map(|facts| eco_mode_section(facts, pal)),
            LogiVoiceFacts::current(cx).map(|facts| logi_voice_section(facts, pal)),
            LogiVoiceEffectsFacts::current(cx).map(|facts| logi_voice_effects_section(facts, pal)),
        ]
        .into_iter()
        .flatten()
        .collect();
        let mut column = v_flex().w_full().gap_6();
        for (position, section) in sections.into_iter().enumerate() {
            if position > 0 {
                column = column.child(div().h_px().w_full().bg(pal.border));
            }
            column = column.child(section);
        }
        column
    }
}

/// What the equalizer row needs about the selected headset.
struct EqualizerFacts {
    key: DeviceKey,
    load: EqualizerLoad,
    reachable: bool,
}

impl EqualizerFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no `0x020d`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_equalizer_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_equalizer_load(),
            reachable: state.current_equalizer_route().is_some(),
        })
    }
}

fn preset_label(preset: EqualizerPreset) -> SharedString {
    match preset {
        EqualizerPreset::Flat => tr!("audio.equalizer_flat"),
        EqualizerPreset::BassBoost => tr!("audio.equalizer_bass_boost"),
        EqualizerPreset::Vocal => tr!("audio.equalizer_vocal"),
        EqualizerPreset::TrebleBoost => tr!("audio.equalizer_treble_boost"),
    }
}

/// The row: a header with the preset in effect, the preset buttons or a
/// status line, and what the setting does.
fn equalizer_section(facts: EqualizerFacts, pal: Palette, cx: &App) -> AnyElement {
    let EqualizerFacts {
        key,
        load,
        reachable,
    } = facts;
    let current = match &load {
        EqualizerLoad::Ready(equalizer) if reachable => Some(EqualizerPreset::matching(equalizer)),
        _ => None,
    };
    let body: AnyElement = match (current, load) {
        _ if !reachable => status_line(tr!("audio.device_offline_equalizer_is_unavailable"), pal)
            .into_any_element(),
        (Some(selected), _) => ButtonGroup::new("equalizer-preset")
            .outline()
            .small()
            .children(EqualizerPreset::ALL.map(|preset| {
                Button::new(("equalizer-preset", preset as usize))
                    .label(preset_label(preset))
                    .debug_selector(move || format!("equalizer-preset-{preset:?}"))
                    .selected(selected == Some(preset))
                    .selected_segment(selected == Some(preset), cx)
            }))
            .on_click(move |clicks, _, cx| {
                let Some(&preset) = clicks
                    .first()
                    .and_then(|&index| EqualizerPreset::ALL.get(index))
                else {
                    return;
                };
                if selected == Some(preset) {
                    return;
                }
                AppState::apply(cx, |state| state.commit_equalizer_preset(preset));
            })
            .into_any_element(),
        (None, EqualizerLoad::Failed(_)) => retry_line(
            "equalizer-retry",
            tr!("audio.couldnt_read_equalizer_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_equalizer_read(&key)),
        )
        .into_any_element(),
        (None, EqualizerLoad::Unsupported(_)) => {
            status_line(tr!("audio.equalizer_unsupported"), pal)
                .debug_selector(|| "equalizer-unsupported".into())
                .into_any_element()
        }
        (None, _) => status_line(tr!("audio.reading_equalizer"), pal).into_any_element(),
    };
    let current_label =
        current.map(|preset| preset.map_or_else(|| tr!("audio.equalizer_custom"), preset_label));
    v_flex()
        .gap_3()
        .w_full()
        .debug_selector(|| "equalizer-row".into())
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.equalizer")),
                )
                .children(
                    current_label
                        .map(|label| div().text_body().text_color(pal.text_primary).child(label)),
                ),
        )
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.equalizer_description")),
        )
        .into_any_element()
}

/// What the microphone row needs about the selected headset.
struct MicrophoneFacts {
    key: DeviceKey,
    load: MicrophoneLoad,
    reachable: bool,
}

impl MicrophoneFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no `0x0601`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_microphone_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_microphone_load(),
            reachable: state.current_microphone_route().is_some(),
        })
    }
}

/// The row: a header with the microphone's state, the mute-LED switch or a
/// status line, and what the switch does.
fn microphone_section(facts: MicrophoneFacts, pal: Palette) -> AnyElement {
    let MicrophoneFacts {
        key,
        load,
        reachable,
    } = facts;
    let ready = match &load {
        MicrophoneLoad::Ready(status) if reachable => Some(**status),
        _ => None,
    };
    let state_label = ready.map(|status| match status.state {
        MicrophoneState::Live => tr!("audio.microphone_live"),
        MicrophoneState::Muted => tr!("audio.microphone_muted"),
        MicrophoneState::Detached => tr!("audio.microphone_detached"),
    });
    let body: AnyElement = match (ready, load) {
        _ if !reachable => status_line(tr!("audio.device_offline_microphone_is_unavailable"), pal)
            .into_any_element(),
        (Some(status), _) => h_flex()
            .justify_between()
            .items_center()
            .gap_4()
            .child(div().text_body().child(tr!("audio.mute_led")))
            .child(
                Switch::new("mute-led")
                    .accessibility_label(tr!("audio.mute_led"))
                    .checked(status.mute_led)
                    .on_click(|enabled: &bool, _, cx| {
                        let enabled = *enabled;
                        AppState::apply(cx, |state| state.commit_mute_led(enabled));
                    }),
            )
            .into_any_element(),
        (None, MicrophoneLoad::Failed(_)) => retry_line(
            "microphone-retry",
            tr!("audio.couldnt_read_microphone_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_microphone_read(&key)),
        )
        .into_any_element(),
        (None, MicrophoneLoad::Unsupported(_)) => {
            status_line(tr!("audio.microphone_unsupported"), pal)
                .debug_selector(|| "microphone-unsupported".into())
                .into_any_element()
        }
        (None, _) => status_line(tr!("audio.reading_microphone"), pal).into_any_element(),
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.microphone")),
                )
                .children(
                    state_label
                        .map(|label| div().text_body().text_color(pal.text_primary).child(label)),
                ),
        )
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.mute_led_description")),
        )
        .into_any_element()
}

/// What the sidetone row needs about the selected headset.
struct SidetoneFacts {
    key: DeviceKey,
    load: SidetoneLoad,
    reachable: bool,
}

impl SidetoneFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no `0x8300`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_sidetone_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_sidetone_load(),
            reachable: state.current_sidetone_route().is_some(),
        })
    }

    /// The level to put the slider on, or `None` while the slider must not
    /// show: the headset is offline, or its reading has not landed.
    fn slider_level(&self) -> Option<SidetoneLevel> {
        match &self.load {
            SidetoneLoad::Ready(level) if self.reachable => Some(**level),
            _ => None,
        }
    }
}

/// The slider, kept across frames, with the headset it was built for.
struct SidetoneSlider {
    key: DeviceKey,
    slider: CommitSlider<SidetoneLevel>,
}

impl SidetoneSlider {
    /// Keep `current` in step with `facts`: drop the slider when it must not
    /// show, build one for a newly selected headset, or move the thumb when
    /// the level changed underneath it.
    fn sync<V: 'static>(
        current: &mut Option<Self>,
        facts: &SidetoneFacts,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let Some(level) = facts.slider_level() else {
            *current = None;
            return;
        };
        if let Some(existing) = current
            .as_ref()
            .filter(|existing| existing.key == facts.key)
        {
            existing.slider.sync(level, window, cx);
            return;
        }
        let slider = CommitSlider::new(
            SliderRange::new(SidetoneLevel::OFF, SidetoneLevel::MAX),
            level,
            cx,
            // `commit_sidetone` resolves the headset when the thumb is
            // released, so a device switch mid-drag writes the headset now
            // on screen.
            |_, level, cx| AppState::apply(cx, |state| state.commit_sidetone(level)),
        );
        *current = Some(Self {
            key: facts.key.clone(),
            slider,
        });
    }
}

/// The row: a header with the level as a percent, the slider or a status
/// line, and what the setting does.
fn sidetone_section(
    facts: SidetoneFacts,
    slider: Option<&SidetoneSlider>,
    pal: Palette,
) -> AnyElement {
    let shown = facts
        .slider_level()
        .map(|level| slider.map_or(level, |slider| slider.slider.shown(level)));
    let SidetoneFacts {
        key,
        load,
        reachable,
    } = facts;
    let body: AnyElement = match (load, slider) {
        _ if !reachable => {
            status_line(tr!("audio.device_offline_sidetone_is_unavailable"), pal).into_any_element()
        }
        (SidetoneLoad::Ready(_), Some(slider)) => Slider::new(slider.slider.slider())
            .horizontal()
            .into_any_element(),
        (SidetoneLoad::Ready(_), None) | (SidetoneLoad::Unknown | SidetoneLoad::Loading, _) => {
            status_line(tr!("audio.reading_sidetone"), pal).into_any_element()
        }
        (SidetoneLoad::Failed(_), _) => retry_line(
            "sidetone-retry",
            tr!("audio.couldnt_read_sidetone_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_sidetone_read(&key)),
        )
        .into_any_element(),
        (SidetoneLoad::Unsupported(_), _) => {
            status_line(tr!("audio.sidetone_unsupported"), pal).into_any_element()
        }
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.sidetone")),
                )
                .children(shown.map(|level| {
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("audio.sidetone_percent", percent => level.percent()))
                })),
        )
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.sidetone_description")),
        )
        .into_any_element()
}

/// What the tones row needs about the selected headset.
struct HeadsetTonesFacts {
    key: DeviceKey,
    load: HeadsetTonesLoad,
    reachable: bool,
}

impl HeadsetTonesFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no `0x060B`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_headset_tones_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_headset_tones_load(),
            reachable: state.current_headset_tones_route().is_some(),
        })
    }
}

/// The row: the tones switch or a status line, and what it does.
fn headset_tones_section(facts: HeadsetTonesFacts, pal: Palette) -> AnyElement {
    let HeadsetTonesFacts {
        key,
        load,
        reachable,
    } = facts;
    let ready = match &load {
        HeadsetTonesLoad::Ready(enabled) if reachable => Some(**enabled),
        _ => None,
    };
    let body: AnyElement = match (ready, load) {
        _ if !reachable => status_line(
            tr!("audio.device_offline_headset_tones_are_unavailable"),
            pal,
        )
        .into_any_element(),
        (Some(enabled), _) => h_flex()
            .justify_between()
            .items_center()
            .gap_4()
            .child(div().text_body().child(tr!("audio.headset_tones")))
            .child(
                Switch::new("headset-tones")
                    .accessibility_label(tr!("audio.headset_tones"))
                    .checked(enabled)
                    .on_click(|enabled: &bool, _, cx| {
                        let enabled = *enabled;
                        AppState::apply(cx, |state| state.commit_headset_tones(enabled));
                    }),
            )
            .into_any_element(),
        (None, HeadsetTonesLoad::Failed(_)) => retry_line(
            "headset-tones-retry",
            tr!("audio.couldnt_read_headset_tones_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_headset_tones_read(&key)),
        )
        .into_any_element(),
        (None, HeadsetTonesLoad::Unsupported(_)) => {
            status_line(tr!("audio.headset_tones_unsupported"), pal).into_any_element()
        }
        (None, _) => status_line(tr!("audio.reading_headset_tones"), pal).into_any_element(),
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.headset_tones_description")),
        )
        .into_any_element()
}

/// What the eco-mode row needs about the selected headset.
struct EcoModeFacts {
    key: DeviceKey,
    load: EcoModeLoad,
    reachable: bool,
}

impl EcoModeFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no `0x0618`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_eco_mode_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_eco_mode_load(),
            reachable: state.current_eco_mode_route().is_some(),
        })
    }
}

/// The row: the eco-mode switch or a status line, and what it does.
fn eco_mode_section(facts: EcoModeFacts, pal: Palette) -> AnyElement {
    let EcoModeFacts {
        key,
        load,
        reachable,
    } = facts;
    let ready = match &load {
        EcoModeLoad::Ready(enabled) if reachable => Some(**enabled),
        _ => None,
    };
    let body: AnyElement = match (ready, load) {
        _ if !reachable => {
            status_line(tr!("audio.device_offline_eco_mode_is_unavailable"), pal).into_any_element()
        }
        (Some(enabled), _) => h_flex()
            .justify_between()
            .items_center()
            .gap_4()
            .child(div().text_body().child(tr!("audio.eco_mode")))
            .child(
                Switch::new("eco-mode")
                    .accessibility_label(tr!("audio.eco_mode"))
                    .checked(enabled)
                    .on_click(|enabled: &bool, _, cx| {
                        let enabled = *enabled;
                        AppState::apply(cx, |state| state.commit_eco_mode(enabled));
                    }),
            )
            .into_any_element(),
        (None, EcoModeLoad::Failed(_)) => retry_line(
            "eco-mode-retry",
            tr!("audio.couldnt_read_eco_mode_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_eco_mode_read(&key)),
        )
        .into_any_element(),
        (None, EcoModeLoad::Unsupported(_)) => {
            status_line(tr!("audio.eco_mode_unsupported"), pal).into_any_element()
        }
        (None, _) => status_line(tr!("audio.reading_eco_mode"), pal).into_any_element(),
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.eco_mode_description")),
        )
        .into_any_element()
}

/// What the logi-voice row needs about the selected headset.
struct LogiVoiceFacts {
    key: DeviceKey,
    load: LogiVoiceLoad,
    reachable: bool,
}

impl LogiVoiceFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no `0x0900`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_logi_voice_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_logi_voice_load(),
            reachable: state.current_logi_voice_route().is_some(),
        })
    }
}

/// The row: the logi-voice switch or a status line, and what it does.
fn logi_voice_section(facts: LogiVoiceFacts, pal: Palette) -> AnyElement {
    let LogiVoiceFacts {
        key,
        load,
        reachable,
    } = facts;
    let ready = match &load {
        LogiVoiceLoad::Ready(enabled) if reachable => Some(**enabled),
        _ => None,
    };
    let body: AnyElement = match (ready, load) {
        _ if !reachable => status_line(tr!("audio.device_offline_logi_voice_is_unavailable"), pal)
            .into_any_element(),
        (Some(enabled), _) => h_flex()
            .justify_between()
            .items_center()
            .gap_4()
            .child(div().text_body().child(tr!("audio.logi_voice")))
            .child(
                Switch::new("logi-voice")
                    .accessibility_label(tr!("audio.logi_voice"))
                    .checked(enabled)
                    .on_click(|enabled: &bool, _, cx| {
                        let enabled = *enabled;
                        AppState::apply(cx, |state| state.commit_logi_voice(enabled));
                    }),
            )
            .into_any_element(),
        (None, LogiVoiceLoad::Failed(_)) => retry_line(
            "logi-voice-retry",
            tr!("audio.couldnt_read_logi_voice_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_logi_voice_read(&key)),
        )
        .into_any_element(),
        (None, LogiVoiceLoad::Unsupported(_)) => {
            status_line(tr!("audio.logi_voice_unsupported"), pal).into_any_element()
        }
        (None, _) => status_line(tr!("audio.reading_logi_voice"), pal).into_any_element(),
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.logi_voice_description")),
        )
        .into_any_element()
}

/// What the LOGI VOICE effects row needs about the selected headset.
struct LogiVoiceEffectsFacts {
    key: DeviceKey,
    load: LogiVoiceEffectsLoad,
    reachable: bool,
}

impl LogiVoiceEffectsFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has none of `0x0901`–`0x0907`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_logi_voice_effects_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_logi_voice_effects_load(),
            reachable: state.current_logi_voice_effects_route().is_some(),
        })
    }
}

fn logi_voice_effect_label(effect: LogiVoiceEffect) -> SharedString {
    match effect {
        LogiVoiceEffect::NoiseReduction => tr!("audio.logi_voice_noise_reduction"),
        LogiVoiceEffect::NoiseGate => tr!("audio.logi_voice_noise_gate"),
        LogiVoiceEffect::Compressor => tr!("audio.logi_voice_compressor"),
        LogiVoiceEffect::DeEsser => tr!("audio.logi_voice_de_esser"),
        LogiVoiceEffect::DePopper => tr!("audio.logi_voice_de_popper"),
        LogiVoiceEffect::Limiter => tr!("audio.logi_voice_limiter"),
        LogiVoiceEffect::HighPassFilter => tr!("audio.logi_voice_high_pass_filter"),
    }
}

/// The row: a switch per effect the headset has, or a status line, and what
/// they do.
fn logi_voice_effects_section(facts: LogiVoiceEffectsFacts, pal: Palette) -> AnyElement {
    let LogiVoiceEffectsFacts {
        key,
        load,
        reachable,
    } = facts;
    let body: AnyElement =
        match load {
            _ if !reachable => status_line(
                tr!("audio.device_offline_logi_voice_effects_are_unavailable"),
                pal,
            )
            .into_any_element(),
            LogiVoiceEffectsLoad::Ready(effects) => {
                v_flex()
                    .gap_2()
                    .child(div().text_body().child(tr!("audio.logi_voice_effects")))
                    .children(effects.effects.iter().enumerate().map(
                        |(slot, &(effect, enabled))| {
                            h_flex()
                                .justify_between()
                                .items_center()
                                .gap_4()
                                .child(
                                    div()
                                        .text_body()
                                        .text_color(pal.text_muted)
                                        .child(logi_voice_effect_label(effect)),
                                )
                                .child(
                                    Switch::new(("logi-voice-effect", slot))
                                        .accessibility_label(logi_voice_effect_label(effect))
                                        .checked(enabled)
                                        .on_click(move |enabled: &bool, _, cx| {
                                            let enabled = *enabled;
                                            AppState::apply(cx, |state| {
                                                state.commit_logi_voice_effect(effect, enabled)
                                            });
                                        }),
                                )
                        },
                    ))
                    .into_any_element()
            }
            LogiVoiceEffectsLoad::Failed(_) => retry_line(
                "logi-voice-effects-retry",
                tr!("audio.couldnt_read_logi_voice_effects_click_to_retry"),
                move |cx| AppState::apply(cx, |state| state.retry_logi_voice_effects_read(&key)),
            )
            .into_any_element(),
            LogiVoiceEffectsLoad::Unsupported(_) => {
                status_line(tr!("audio.logi_voice_effects_unsupported"), pal).into_any_element()
            }
            LogiVoiceEffectsLoad::Unknown | LogiVoiceEffectsLoad::Loading => {
                status_line(tr!("audio.reading_logi_voice_effects"), pal).into_any_element()
            }
        };
    v_flex()
        .gap_3()
        .w_full()
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.logi_voice_effects_description")),
        )
        .into_any_element()
}

/// What the auto-sleep row needs about the selected headset.
struct AutoSleepFacts {
    key: DeviceKey,
    load: AutoSleepLoad,
    reachable: bool,
}

impl AutoSleepFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no `0x0108`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_auto_sleep_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_auto_sleep_load(),
            reachable: state.current_auto_sleep_route().is_some(),
        })
    }
}

fn auto_sleep_label(timeout: AutoSleep) -> SharedString {
    match timeout {
        AutoSleep::Never => tr!("audio.auto_sleep_never"),
        AutoSleep::After(minutes) => tr!("audio.auto_sleep_minutes", minutes => minutes),
    }
}

/// The row: a header with the timeout, the choices or a status line, and
/// what the setting does.
fn auto_sleep_section(facts: AutoSleepFacts, pal: Palette, cx: &App) -> AnyElement {
    let AutoSleepFacts {
        key,
        load,
        reachable,
    } = facts;
    let shown = match &load {
        AutoSleepLoad::Ready(timeout) if reachable => Some(**timeout),
        _ => None,
    };
    let body: AnyElement = match (shown, load) {
        _ if !reachable => status_line(tr!("audio.device_offline_auto_sleep_is_unavailable"), pal)
            .into_any_element(),
        (Some(selected), _) => ButtonGroup::new("auto-sleep")
            .outline()
            .small()
            .children(
                AutoSleep::CHOICES
                    .iter()
                    .enumerate()
                    .map(|(index, &choice)| {
                        Button::new(("auto-sleep", index))
                            .label(auto_sleep_label(choice))
                            .debug_selector(move || format!("auto-sleep-{}", choice.minutes()))
                            .selected(selected == choice)
                            .selected_segment(selected == choice, cx)
                    }),
            )
            .on_click(move |clicks, _, cx| {
                let Some(&choice) = clicks
                    .first()
                    .and_then(|&index| AutoSleep::CHOICES.get(index))
                else {
                    return;
                };
                if selected == choice {
                    return;
                }
                AppState::apply(cx, |state| state.commit_auto_sleep(choice));
            })
            .into_any_element(),
        (None, AutoSleepLoad::Failed(_)) => retry_line(
            "auto-sleep-retry",
            tr!("audio.couldnt_read_auto_sleep_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_auto_sleep_read(&key)),
        )
        .into_any_element(),
        (None, AutoSleepLoad::Unsupported(_)) => {
            status_line(tr!("audio.auto_sleep_unsupported"), pal).into_any_element()
        }
        (None, _) => status_line(tr!("audio.reading_auto_sleep"), pal).into_any_element(),
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.auto_sleep")),
                )
                .children(shown.map(|timeout| {
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(auto_sleep_label(timeout))
                })),
        )
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.auto_sleep_description")),
        )
        .into_any_element()
}

/// What the microphone-gain row needs about the selected headset.
struct MicGainFacts {
    key: DeviceKey,
    load: MicGainLoad,
    reachable: bool,
}

impl MicGainFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no `0x0611`.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_mic_gain_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_mic_gain_load(),
            reachable: state.current_mic_gain_route().is_some(),
        })
    }

    /// The gain and range to put the slider on, or `None` while the slider
    /// must not show: the headset is offline, or its reading has not landed.
    fn slider_gain(&self) -> Option<MicGain> {
        match &self.load {
            MicGainLoad::Ready(gain) if self.reachable => Some(**gain),
            _ => None,
        }
    }
}

/// The microphone-gain slider, kept across frames, with the headset and the
/// range it was built for.
struct MicGainSlider {
    key: DeviceKey,
    range: (i8, i8),
    slider: CommitSlider<i8>,
}

impl MicGainSlider {
    /// Keep `current` in step with `facts`, as [`SidetoneSlider::sync`] does.
    fn sync<V: 'static>(
        current: &mut Option<Self>,
        facts: &MicGainFacts,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let Some(gain) = facts.slider_gain() else {
            *current = None;
            return;
        };
        let range = (gain.min, gain.max);
        if let Some(existing) = current
            .as_ref()
            .filter(|existing| existing.key == facts.key && existing.range == range)
        {
            existing.slider.sync(gain.gain, window, cx);
            return;
        }
        let slider = CommitSlider::new(
            SliderRange::new(gain.min, gain.max),
            gain.gain,
            cx,
            |_, gain, cx| AppState::apply(cx, |state| state.commit_mic_gain(gain)),
        );
        *current = Some(Self {
            key: facts.key.clone(),
            range,
            slider,
        });
    }
}

/// The row: a header with the gain in dB, the slider or a status line, and
/// what the setting does.
fn mic_gain_section(
    facts: MicGainFacts,
    slider: Option<&MicGainSlider>,
    pal: Palette,
) -> AnyElement {
    let shown = facts
        .slider_gain()
        .map(|gain| slider.map_or(gain.gain, |slider| slider.slider.shown(gain.gain)));
    let MicGainFacts {
        key,
        load,
        reachable,
    } = facts;
    let body: AnyElement = match (load, slider) {
        _ if !reachable => {
            status_line(tr!("audio.device_offline_mic_gain_is_unavailable"), pal).into_any_element()
        }
        (MicGainLoad::Ready(_), Some(slider)) => Slider::new(slider.slider.slider())
            .horizontal()
            .into_any_element(),
        (MicGainLoad::Ready(_), None) | (MicGainLoad::Unknown | MicGainLoad::Loading, _) => {
            status_line(tr!("audio.reading_mic_gain"), pal).into_any_element()
        }
        (MicGainLoad::Failed(_), _) => retry_line(
            "mic-gain-retry",
            tr!("audio.couldnt_read_mic_gain_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_mic_gain_read(&key)),
        )
        .into_any_element(),
        (MicGainLoad::Unsupported(_), _) => {
            status_line(tr!("audio.mic_gain_unsupported"), pal).into_any_element()
        }
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.mic_gain")),
                )
                .children(shown.map(|gain| {
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("audio.mic_gain_db", db => gain))
                })),
        )
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.mic_gain_description")),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests;
