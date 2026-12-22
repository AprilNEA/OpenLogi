//! The Audio tab: a headset's sidetone level, and a USB microphone's gain,
//! mute, polar pattern, headphone volume and headphone blend.
//!
//! Sidetone plays the microphone back into the earcups, so the wearer hears
//! their own voice. Its slider runs from 0 % (off) to 100 %, as HID++
//! `0x8300` documents. A microphone's gain slider (field 1 of `0x8370`) and
//! headphone volume slider (`0x8360`) run from 0 % to 100 % too. Its blend
//! slider (`0x8350`) runs from the microphone alone to the computer's sound
//! alone. Its mute (field 0 of `0x8370`) is a switch, and its polar pattern
//! (`0x8330`) is a segmented control. A release of a slider, a flip of the switch or a pick
//! of a pattern goes through [`AppState`], which writes the device; the
//! device keeps the value itself, so nothing is saved. When the device
//! refuses the write, the control returns to the value the device reads back.

use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Task, Window, prelude::FluentBuilder as _,
};
use gpui_kit::component::{
    Selectable as _,
    button::{Button, ButtonGroup},
    h_flex,
    slider::Slider,
    v_flex,
};
use openlogi_core::hid::{HeadphoneVolume, MicBlend, MicGain, MicPattern, SidetoneLevel};

use crate::state::{AppState, DeviceKey, Load, StateEvent, StateEvents};
use crate::ui::commit_slider::{CommitSlider, SliderRange, SliderUnit};
use crate::ui::components::{Toggle, stacked_row, toggle_row};
use crate::ui::slider_row::SliderRow;
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{self, Palette, SelectableStyle as _};

/// The Audio tab's icon, from the shared action-icon set.
pub const AUDIO_ICON: &str = "action-icons/volume-2.svg";

/// How often the open tab re-reads a microphone.
const FOLLOW_PERIOD: Duration = Duration::from_secs(2);

/// The Audio tab's body, kept across frames for its sliders.
pub struct AudioPanel {
    sidetone: Option<KeyedSlider<SidetoneLevel>>,
    mic_gain: Option<KeyedSlider<MicGain>>,
    headphone_volume: Option<KeyedSlider<HeadphoneVolume>>,
    mic_blend: Option<KeyedSlider<MicBlend>>,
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
            headphone_volume: None,
            mic_blend: None,
            _state_obs: state_obs,
        }
    }
}

impl Render for AudioPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        window.use_keyed_state("microphone-follower", cx, |window, cx| {
            MicrophoneFollower::new(window, cx)
        });
        let pal = theme::palette(cx);
        let sidetone = ReadFacts::sidetone(cx);
        let mic_gain = ReadFacts::mic_gain(cx);
        let mic_mute = ReadFacts::mic_mute(cx);
        let headphone_volume = ReadFacts::headphone_volume(cx);
        let mic_blend = ReadFacts::mic_blend(cx);
        let mic_pattern = ReadFacts::mic_pattern(cx);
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
        KeyedSlider::sync(
            &mut self.headphone_volume,
            headphone_volume.as_ref(),
            SliderRange::new(HeadphoneVolume::MIN, HeadphoneVolume::MAX),
            AppState::commit_headphone_volume,
            window,
            cx,
        );
        KeyedSlider::sync(
            &mut self.mic_blend,
            mic_blend.as_ref(),
            SliderRange::new(MicBlend::MICROPHONE_ONLY, MicBlend::COMPUTER_ONLY),
            AppState::commit_mic_blend,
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
            .children(mic_pattern.map(|facts| pattern_section(facts, pal, cx)))
            .children(headphone_volume.map(|facts| {
                level_section(
                    &facts,
                    self.headphone_volume.as_ref(),
                    &LevelCopy::headphone_volume(),
                    HeadphoneVolume::percent,
                    AppState::retry_headphone_volume_read,
                    pal,
                )
            }))
            .children(mic_blend.map(|facts| {
                level_section(
                    &facts,
                    self.mic_blend.as_ref(),
                    &LevelCopy::mic_blend(),
                    MicBlend::percent,
                    AppState::retry_mic_blend_read,
                    pal,
                )
            }))
    }
}

/// Re-reads the microphone while the tab that owns this is on screen.
///
/// The microphone's knobs and buttons change its settings without a report to
/// the host, so there is no event to wait for. Element state lives exactly as
/// long as its element is drawn, so the reads stop with the tab.
struct MicrophoneFollower {
    _task: Task<()>,
}

impl MicrophoneFollower {
    fn new(window: &Window, cx: &mut Context<Self>) -> Self {
        let task = cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(FOLLOW_PERIOD).await;
                let shown = this.update_in(cx, |_, window, cx| {
                    if window.is_window_active() {
                        AppState::apply(cx, AppState::follow_current_microphone);
                    }
                });
                if shown.is_err() {
                    return;
                }
            }
        });
        Self { _task: task }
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

impl ReadFacts<HeadphoneVolume> {
    /// The selected microphone's headphone volume facts, or `None` when
    /// nothing is selected or the device has no `0x8360`.
    fn headphone_volume(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_headphone_volume_supported() {
            return None;
        }
        Some(Self {
            key: state.current_record()?.device_key(),
            load: state.current_headphone_volume_load(),
            reachable: state.current_headphone_volume_route().is_some(),
        })
    }
}

impl ReadFacts<MicBlend> {
    /// The selected microphone's blend facts, or `None` when nothing
    /// is selected or the device has no `0x8350`.
    fn mic_blend(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_mic_blend_supported() {
            return None;
        }
        Some(Self {
            key: state.current_record()?.device_key(),
            load: state.current_mic_blend_load(),
            reachable: state.current_mic_blend_route().is_some(),
        })
    }
}

impl ReadFacts<MicPattern> {
    /// The selected microphone's polar pattern facts, or `None` when nothing
    /// is selected or the device has no `0x8330`.
    fn mic_pattern(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_mic_pattern_supported() {
            return None;
        }
        Some(Self {
            key: state.current_record()?.device_key(),
            load: state.current_mic_pattern_load(),
            reachable: state.current_mic_pattern_route().is_some(),
        })
    }
}

impl ReadFacts<MicGain> {
    /// The selected microphone's gain facts, or `None` when nothing is
    /// selected or the device has no gain (field 1 of `0x8370`).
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
    selector: &'static str,
    retry_id: &'static str,
    title: SharedString,
    description: SharedString,
    offline: SharedString,
    reading: SharedString,
    failed: SharedString,
    unsupported: SharedString,
    percent: fn(u8) -> SharedString,
    /// What the two ends of the slider stand for, when the percentage alone
    /// does not say.
    ends: Option<[SharedString; 2]>,
}

impl LevelCopy {
    fn sidetone() -> Self {
        Self {
            selector: "sidetone",
            retry_id: "sidetone-retry",
            title: tr!("audio.sidetone"),
            description: tr!("audio.sidetone_description"),
            offline: tr!("audio.device_offline_sidetone_is_unavailable"),
            reading: tr!("audio.reading_sidetone"),
            failed: tr!("audio.couldnt_read_sidetone_click_to_retry"),
            unsupported: tr!("audio.sidetone_unsupported"),
            percent: |percent| tr!("audio.sidetone_percent", percent => percent),
            ends: None,
        }
    }

    fn mic_gain() -> Self {
        Self {
            selector: "mic-gain",
            retry_id: "mic-gain-retry",
            title: tr!("microphone.gain"),
            description: tr!("audio.mic_gain_description"),
            offline: tr!("audio.device_offline_mic_gain_is_unavailable"),
            reading: tr!("audio.reading_mic_gain"),
            failed: tr!("audio.couldnt_read_mic_gain_click_to_retry"),
            unsupported: tr!("audio.mic_gain_unsupported"),
            percent: |percent| tr!("audio.mic_gain_percent", percent => percent),
            ends: None,
        }
    }

    fn headphone_volume() -> Self {
        Self {
            selector: "headphone-volume",
            retry_id: "headphone-volume-retry",
            title: tr!("microphone.headphone_volume"),
            description: tr!("audio.headphone_volume_description"),
            offline: tr!("audio.device_offline_headphone_volume_is_unavailable"),
            reading: tr!("audio.reading_headphone_volume"),
            failed: tr!("audio.couldnt_read_headphone_volume_click_to_retry"),
            unsupported: tr!("audio.headphone_volume_unsupported"),
            percent: |percent| tr!("audio.headphone_volume_percent", percent => percent),
            ends: None,
        }
    }

    fn mic_blend() -> Self {
        Self {
            selector: "mic-blend",
            retry_id: "mic-blend-retry",
            title: tr!("audio.mic_blend"),
            description: tr!("audio.mic_blend_description"),
            offline: tr!("audio.device_offline_mic_blend_is_unavailable"),
            reading: tr!("audio.reading_mic_blend"),
            failed: tr!("audio.couldnt_read_mic_blend_click_to_retry"),
            unsupported: tr!("audio.mic_blend_unsupported"),
            percent: |percent| tr!("audio.mic_blend_percent", percent => percent),
            ends: Some([
                tr!("audio.mic_blend_microphone"),
                tr!("audio.mic_blend_computer"),
            ]),
        }
    }
}

/// A percent row: the slider, or a status line until its value is read.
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
            .accessibility_label(copy.title.clone())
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
    SliderRow::new(copy.title.clone(), body)
        .selector(copy.selector)
        .description(copy.description.clone())
        .when_some(shown, |row, value| {
            row.value((copy.percent)(percent(value)), [(copy.percent)(100)])
                .when_some(copy.ends.clone(), |row, [low, high]| {
                    row.hint(h_flex().justify_between().child(low).child(high))
                })
        })
        .into_any_element()
}

/// The mute row: the switch once the microphone's state is read, or a status
/// line under the caption until then.
fn mute_section(facts: ReadFacts<bool>, pal: Palette) -> AnyElement {
    if let Some(muted) = facts.value() {
        return toggle_row(
            "mic-mute",
            pal,
            tr!("microphone.mute"),
            tr!("microphone.mute_description"),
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
    stacked_row(
        "mic-mute",
        pal,
        tr!("microphone.mute"),
        tr!("microphone.mute_description"),
        body,
    )
    .into_any_element()
}

/// The polar pattern row: the patterns as a segmented control once the
/// microphone's pattern is read, or a status line until then.
fn pattern_section(facts: ReadFacts<MicPattern>, pal: Palette, cx: &App) -> AnyElement {
    let body: AnyElement = if let Some(current) = facts.value() {
        pattern_segment(current, cx).into_any_element()
    } else {
        let ReadFacts {
            key,
            load,
            reachable,
        } = facts;
        match load {
            _ if !reachable => {
                status_line(tr!("audio.device_offline_mic_pattern_is_unavailable"), pal)
                    .into_any_element()
            }
            Load::Ready(_) | Load::Unknown | Load::Loading => {
                status_line(tr!("audio.reading_mic_pattern"), pal).into_any_element()
            }
            Load::Failed(_) => retry_line(
                "mic-pattern-retry",
                tr!("audio.couldnt_read_mic_pattern_click_to_retry"),
                move |cx| AppState::apply(cx, |state| state.retry_mic_pattern_read(&key)),
            )
            .into_any_element(),
            Load::Unsupported(_) => {
                status_line(tr!("audio.mic_pattern_unsupported"), pal).into_any_element()
            }
        }
    };
    stacked_row(
        "mic-pattern",
        pal,
        tr!("audio.mic_pattern"),
        tr!("audio.mic_pattern_description"),
        body,
    )
    .into_any_element()
}

/// Every pattern, in [`MicPattern::ALL`] order. Each button commits its own
/// pattern: the group's own `on_click` hears only pointer clicks, so Enter
/// and Space on a focused segment would not reach it.
fn pattern_segment(current: MicPattern, cx: &App) -> ButtonGroup {
    ButtonGroup::new("mic-pattern")
        .outline()
        .children(MicPattern::ALL.map(|pattern| {
            let (id, label) = match pattern {
                MicPattern::Cardioid => ("mic-pattern-cardioid", tr!("audio.mic_pattern_cardioid")),
                MicPattern::Omnidirectional => (
                    "mic-pattern-omnidirectional",
                    tr!("audio.mic_pattern_omnidirectional"),
                ),
                MicPattern::Bidirectional => (
                    "mic-pattern-bidirectional",
                    tr!("audio.mic_pattern_bidirectional"),
                ),
                MicPattern::Stereo => ("mic-pattern-stereo", tr!("audio.mic_pattern_stereo")),
            };
            Button::new(id)
                .label(label)
                .selected(current == pattern)
                .selected_segment(current == pattern, cx)
                .on_click(move |_, _, cx| {
                    AppState::apply(cx, |state| state.commit_mic_pattern(pattern));
                })
        }))
}

#[cfg(test)]
mod tests;
