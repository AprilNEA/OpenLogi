//! The Audio tab of a headset: its sidetone level and its microphone.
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
//! headset also keeps.

use gpui::{
    AnyElement, App, Context, IntoElement, ParentElement, Render, Styled, Subscription, Window,
    div, prelude::FluentBuilder as _,
};
use gpui_kit::component::{h_flex, slider::Slider, switch::Switch, v_flex};
use openlogi_core::hid::{MicrophoneState, SidetoneLevel};

use crate::state::{AppState, DeviceKey, MicrophoneLoad, SidetoneLoad, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{self, Palette, Typography as _};

/// The Audio tab's icon, from the shared action-icon set.
pub const AUDIO_ICON: &str = "action-icons/volume-2.svg";

/// The Audio tab's body, kept across frames for its slider.
pub struct AudioPanel {
    sidetone: Option<SidetoneSlider>,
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
        let microphone = MicrophoneFacts::current(cx);
        let separated = sidetone.is_some() && microphone.is_some();
        v_flex()
            .w_full()
            .gap_6()
            .children(sidetone.map(|facts| sidetone_section(facts, self.sidetone.as_ref(), pal)))
            .when(separated, |this| {
                this.child(div().h_px().w_full().bg(pal.border))
            })
            .children(microphone.map(|facts| microphone_section(facts, pal)))
    }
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
