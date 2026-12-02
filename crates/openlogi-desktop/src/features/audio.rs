//! The Audio tab: a headset's sidetone level, and a USB microphone's gain
//! and mute.
//!
//! Sidetone plays the microphone back into the earcups, so the wearer hears
//! their own voice. Its slider runs from 0 % (off) to 100 %, as HID++
//! `0x8300` documents. A microphone's gain slider runs from 0 % to 100 % too
//! (`0x8360`), and its mute (`0x8370`) is a switch. A release of a slider or
//! a flip of the switch goes through [`AppState`], which writes the device;
//! the device keeps the value itself, so nothing is saved. When the device
//! refuses the write, the control returns to the value the device reads back.

use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Window, div,
};
use gpui_kit::component::{Selectable as _, h_flex, slider::Slider, v_flex};
use openlogi_core::hid::{MicGain, SidetoneLevel};

use crate::state::{AppState, DeviceKey, Load, StateEvent, StateEvents};
use crate::ui::commit_slider::{CommitSlider, SliderRange, SliderUnit};
use crate::ui::components::{Toggle, toggle_row};
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{self, Palette, Typography as _};

/// The Audio tab's icon, from the shared action-icon set.
pub const AUDIO_ICON: &str = "action-icons/volume-2.svg";

/// The Audio tab's body, kept across frames for its sliders.
pub struct AudioPanel {
    sidetone: Option<KeyedSlider<SidetoneLevel>>,
    mic_gain: Option<KeyedSlider<MicGain>>,
    _state_obs: Subscription,
}

impl AudioPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::SidetoneChanged(_) | StateEvent::MicrophoneChanged(_)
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
        let sidetone = ReadFacts::sidetone(cx);
        let mic_gain = ReadFacts::mic_gain(cx);
        let mic_mute = ReadFacts::mic_mute(cx);
        KeyedSlider::sync(
            &mut self.sidetone,
            sidetone.as_ref(),
            SliderRange::new(SidetoneLevel::OFF, SidetoneLevel::MAX),
            // `commit_sidetone` resolves the headset when the thumb is
            // released, so a device switch mid-drag writes the headset now
            // on screen.
            AppState::commit_sidetone,
            window,
            cx,
        );
        KeyedSlider::sync(
            &mut self.mic_gain,
            mic_gain.as_ref(),
            SliderRange::new(MicGain::MIN, MicGain::MAX),
            AppState::commit_mic_gain,
            window,
            cx,
        );
        v_flex()
            .w_full()
            .gap_6()
            .children(sidetone.map(|facts| {
                level_section(
                    &facts,
                    self.sidetone.as_ref(),
                    &LevelCopy::sidetone(),
                    SidetoneLevel::percent,
                    AppState::retry_sidetone_read,
                    pal,
                )
            }))
            .children(mic_gain.map(|facts| {
                level_section(
                    &facts,
                    self.mic_gain.as_ref(),
                    &LevelCopy::mic_gain(),
                    MicGain::percent,
                    AppState::retry_mic_gain_read,
                    pal,
                )
            }))
            .children(mic_mute.map(|facts| mute_section(facts, pal)))
    }
}

/// What a row needs about one reading of the selected device.
struct ReadFacts<T> {
    key: DeviceKey,
    load: Load<Arc<T>>,
    reachable: bool,
}

impl<T: Copy> ReadFacts<T> {
    /// The value to show the control at, or `None` while the control must
    /// not show: the device is offline, or its reading has not landed.
    fn value(&self) -> Option<T> {
        match &self.load {
            Load::Ready(value) if self.reachable => Some(**value),
            _ => None,
        }
    }
}

impl ReadFacts<SidetoneLevel> {
    /// The selected headset's sidetone facts, or `None` when nothing is
    /// selected or the device has no `0x8300`.
    fn sidetone(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_sidetone_supported() {
            return None;
        }
        Some(Self {
            key: state.current_record()?.device_key(),
            load: state.current_sidetone_load(),
            reachable: state.current_sidetone_route().is_some(),
        })
    }
}

impl ReadFacts<MicGain> {
    /// The selected microphone's gain facts, or `None` when nothing is
    /// selected or the device has no `0x8360`.
    fn mic_gain(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_mic_gain_supported() {
            return None;
        }
        Some(Self {
            key: state.current_record()?.device_key(),
            load: state.current_mic_gain_load(),
            reachable: state.current_mic_gain_route().is_some(),
        })
    }
}

impl ReadFacts<bool> {
    /// The selected microphone's mute facts, or `None` when nothing is
    /// selected or the device has no `0x8370`.
    fn mic_mute(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_mic_mute_supported() {
            return None;
        }
        Some(Self {
            key: state.current_record()?.device_key(),
            load: state.current_mic_mute_load(),
            reachable: state.current_mic_mute_route().is_some(),
        })
    }
}

/// A slider, kept across frames, with the device it was built for.
struct KeyedSlider<V: SliderUnit> {
    key: DeviceKey,
    slider: CommitSlider<V>,
}

impl<V: SliderUnit> KeyedSlider<V> {
    /// Keep `current` in step with `facts`: drop the slider when it must not
    /// show, build one for a newly selected device, or move the thumb when
    /// the value changed underneath it. `commit` resolves the device when
    /// the thumb is released, so a device switch mid-drag writes the device
    /// now on screen.
    fn sync<P: 'static>(
        current: &mut Option<Self>,
        facts: Option<&ReadFacts<V>>,
        range: SliderRange<V>,
        commit: fn(&mut AppState, V) -> StateEvents,
        window: &mut Window,
        cx: &mut Context<P>,
    ) {
        let Some((facts, value)) = facts.and_then(|facts| Some((facts, facts.value()?))) else {
            *current = None;
            return;
        };
        if let Some(existing) = current
            .as_ref()
            .filter(|existing| existing.key == facts.key)
        {
            existing.slider.sync(value, window, cx);
            return;
        }
        let slider = CommitSlider::new(range, value, cx, move |_, value, cx| {
            AppState::apply(cx, |state| commit(state, value));
        });
        *current = Some(Self {
            key: facts.key.clone(),
            slider,
        });
    }
}

/// The text of one percent row.
struct LevelCopy {
    retry_id: &'static str,
    title: SharedString,
    description: SharedString,
    offline: SharedString,
    reading: SharedString,
    failed: SharedString,
    unsupported: SharedString,
    percent: fn(u8) -> SharedString,
}

impl LevelCopy {
    fn sidetone() -> Self {
        Self {
            retry_id: "sidetone-retry",
            title: tr!("audio.sidetone"),
            description: tr!("audio.sidetone_description"),
            offline: tr!("audio.device_offline_sidetone_is_unavailable"),
            reading: tr!("audio.reading_sidetone"),
            failed: tr!("audio.couldnt_read_sidetone_click_to_retry"),
            unsupported: tr!("audio.sidetone_unsupported"),
            percent: |percent| tr!("audio.sidetone_percent", percent => percent),
        }
    }

    fn mic_gain() -> Self {
        Self {
            retry_id: "mic-gain-retry",
            title: tr!("audio.mic_gain"),
            description: tr!("audio.mic_gain_description"),
            offline: tr!("audio.device_offline_mic_gain_is_unavailable"),
            reading: tr!("audio.reading_mic_gain"),
            failed: tr!("audio.couldnt_read_mic_gain_click_to_retry"),
            unsupported: tr!("audio.mic_gain_unsupported"),
            percent: |percent| tr!("audio.mic_gain_percent", percent => percent),
        }
    }
}

/// A percent row: a header with the value as a percent, the slider or a
/// status line, and what the setting does.
fn level_section<V: SliderUnit>(
    facts: &ReadFacts<V>,
    slider: Option<&KeyedSlider<V>>,
    copy: &LevelCopy,
    percent: fn(V) -> u8,
    retry: fn(&mut AppState, &DeviceKey) -> StateEvents,
    pal: Palette,
) -> AnyElement {
    let shown = facts
        .value()
        .map(|value| slider.map_or(value, |slider| slider.slider.shown(value)));
    let body: AnyElement = match (&facts.load, slider) {
        _ if !facts.reachable => status_line(copy.offline.clone(), pal).into_any_element(),
        (Load::Ready(_), Some(slider)) => Slider::new(slider.slider.slider())
            .horizontal()
            .into_any_element(),
        (Load::Ready(_), None) | (Load::Unknown | Load::Loading, _) => {
            status_line(copy.reading.clone(), pal).into_any_element()
        }
        (Load::Failed(_), _) => {
            let key = facts.key.clone();
            retry_line(copy.retry_id, copy.failed.clone(), move |cx| {
                AppState::apply(cx, |state| retry(state, &key));
            })
            .into_any_element()
        }
        (Load::Unsupported(_), _) => status_line(copy.unsupported.clone(), pal).into_any_element(),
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
                        .child(copy.title.clone()),
                )
                .children(shown.map(|value| {
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child((copy.percent)(percent(value)))
                })),
        )
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(copy.description.clone()),
        )
        .into_any_element()
}

/// The mute row: the switch once the microphone's state is read, or the
/// title over a status line until then.
fn mute_section(facts: ReadFacts<bool>, pal: Palette) -> AnyElement {
    if let Some(muted) = facts.value() {
        return toggle_row(
            "mic-mute-row",
            pal,
            tr!("audio.mic_mute"),
            tr!("audio.mic_mute_description"),
            Toggle::new("mic-mute-toggle")
                .selected(muted)
                .on_change(|mute, _window, cx| {
                    AppState::apply(cx, |state| state.commit_mic_mute(*mute));
                }),
        )
        .into_any_element();
    }
    let ReadFacts {
        key,
        load,
        reachable,
    } = facts;
    let body: AnyElement = match load {
        _ if !reachable => {
            status_line(tr!("audio.device_offline_mic_mute_is_unavailable"), pal).into_any_element()
        }
        Load::Ready(_) | Load::Unknown | Load::Loading => {
            status_line(tr!("audio.reading_mic_mute"), pal).into_any_element()
        }
        Load::Failed(_) => retry_line(
            "mic-mute-retry",
            tr!("audio.couldnt_read_mic_mute_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_mic_mute_read(&key)),
        )
        .into_any_element(),
        Load::Unsupported(_) => {
            status_line(tr!("audio.mic_mute_unsupported"), pal).into_any_element()
        }
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            div()
                .text_body()
                .text_color(pal.text_muted)
                .child(tr!("audio.mic_mute")),
        )
        .child(body)
        .into_any_element()
}
