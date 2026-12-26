//! Controls for a USB microphone: mic gain and mute, headphone volume and
//! mute, and mic monitoring — the hardware settings of G HUB's Yeti page.
//!
//! Every control is shown only when the agent reported it, and every value is
//! the microphone's own reading: a write goes to the agent, and the slider
//! follows what the microphone read back.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Window, div, rgb,
};
use gpui_kit::component::{Selectable as _, h_flex, slider::Slider, v_flex};
use openlogi_core::microphone::{
    GainStage, Microphone, MicrophoneChange, MicrophoneError, MilliDecibels,
};

use crate::state::{AppState, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange, SliderUnit};
use crate::ui::components::{Toggle, toggle_row};
use crate::ui::slider_row::SliderRow;
use crate::ui::theme::{self, Palette, Typography as _};

/// How finely the level sliders move, in dB. The microphone settles the
/// value on its own grid (1.5 dB for the Yeti's gain) and the slider follows
/// what it read back.
const SLIDER_STEP_DB: f32 = 0.5;

impl SliderUnit for MilliDecibels {
    #[expect(
        clippy::cast_possible_truncation,
        reason = "a gain in dB fits f32 with room to spare"
    )]
    fn to_slider(self) -> f32 {
        self.decibels() as f32
    }

    fn from_slider(raw: f32) -> Self {
        Self::from_decibels(f64::from(raw)).unwrap_or_default()
    }
}

/// The three level controls, each a slider shaped by the range the
/// microphone reported.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Level {
    Gain,
    Headphones,
    Monitoring,
}

impl Level {
    fn stage(self, microphone: &Microphone) -> Option<GainStage> {
        let controls = &microphone.controls;
        match self {
            Self::Gain => controls.gain,
            Self::Headphones => controls.headphone_volume,
            Self::Monitoring => controls.monitoring_level,
        }
    }

    fn change(self, level: MilliDecibels) -> MicrophoneChange {
        match self {
            Self::Gain => MicrophoneChange::Gain(level),
            Self::Headphones => MicrophoneChange::HeadphoneVolume(level),
            Self::Monitoring => MicrophoneChange::MonitoringLevel(level),
        }
    }
}

/// One level slider and the microphone and range it was shaped for.
struct LevelSlider {
    id: String,
    min: MilliDecibels,
    max: MilliDecibels,
    slider: CommitSlider<MilliDecibels>,
}

/// The microphone panel of the device-detail screen.
pub struct MicrophonePanel {
    gain: Option<LevelSlider>,
    headphones: Option<LevelSlider>,
    monitoring: Option<LevelSlider>,
    _state_obs: Subscription,
}

impl MicrophonePanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(event, StateEvent::HostMicrophonesChanged)
        });
        Self {
            gain: None,
            headphones: None,
            monitoring: None,
            _state_obs: state_obs,
        }
    }

    fn slot(&mut self, level: Level) -> &mut Option<LevelSlider> {
        match level {
            Level::Gain => &mut self.gain,
            Level::Headphones => &mut self.headphones,
            Level::Monitoring => &mut self.monitoring,
        }
    }

    /// Shape `level`'s slider for `microphone`, keeping the one already built
    /// for the same microphone and range, then seat it on the reading.
    fn sync_slider(
        &mut self,
        level: Level,
        microphone: &Microphone,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(stage) = level.stage(microphone) else {
            *self.slot(level) = None;
            return;
        };
        let current = self.slot(level).as_ref().is_some_and(|slider| {
            slider.id == microphone.id && slider.min == stage.min && slider.max == stage.max
        });
        if !current {
            let id = microphone.id.clone();
            let range = SliderRange::new(stage.min, stage.max).step(SLIDER_STEP_DB);
            let slider = CommitSlider::new(range, stage.level, cx, move |_, value, cx| {
                AppState::apply(cx, |state| {
                    state.change_microphone(&id, level.change(value))
                });
            });
            *self.slot(level) = Some(LevelSlider {
                id: microphone.id.clone(),
                min: stage.min,
                max: stage.max,
                slider,
            });
        }
        if let Some(slider) = self.slot(level) {
            slider.slider.sync(stage.level, window, cx);
        }
    }
}

impl Render for MicrophonePanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let state = AppState::try_read(cx);
        let microphone = state.and_then(|state| {
            state
                .current_record()
                .and_then(|record| state.microphone_for(record))
        });
        let failure = microphone.as_ref().and_then(|microphone| {
            state.and_then(|state| state.microphone_failure(&microphone.id))
        });
        let Some(microphone) = microphone else {
            self.gain = None;
            self.headphones = None;
            self.monitoring = None;
            return v_flex().child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("device.offline")),
            );
        };
        for level in [Level::Gain, Level::Headphones, Level::Monitoring] {
            self.sync_slider(level, &microphone, window, cx);
        }
        self.column(&microphone, failure, pal)
    }
}

impl MicrophonePanel {
    /// The controls `microphone` reported: what it records first, then what
    /// its headphones play.
    fn column(
        &self,
        microphone: &Microphone,
        failure: Option<MicrophoneError>,
        pal: Palette,
    ) -> gpui::Div {
        let controls = microphone.controls;
        let switch = |selector, title, description: Option<SharedString>, on, change| {
            switch_row(
                &microphone.id,
                selector,
                title,
                description,
                on,
                change,
                pal,
            )
        };
        v_flex()
            .gap_6()
            .w_full()
            .children(level_row(
                "mic-gain",
                tr!("microphone.gain"),
                self.gain.as_ref(),
                controls.gain,
            ))
            .children(controls.muted.map(|muted| {
                switch(
                    "mic-mute",
                    tr!("microphone.mute"),
                    Some(tr!("microphone.mute_description")),
                    muted,
                    MicrophoneChange::Muted,
                )
            }))
            .children(level_row(
                "headphone-volume",
                tr!("microphone.headphone_volume"),
                self.headphones.as_ref(),
                controls.headphone_volume,
            ))
            .children(controls.headphones_muted.map(|muted| {
                switch(
                    "headphones-mute",
                    tr!("microphone.mute_headphones"),
                    None,
                    muted,
                    MicrophoneChange::HeadphonesMuted,
                )
            }))
            .children(controls.monitoring.map(|monitoring| {
                switch(
                    "monitoring",
                    tr!("microphone.monitoring"),
                    Some(tr!("microphone.monitoring_description")),
                    monitoring,
                    MicrophoneChange::Monitoring,
                )
            }))
            .children(level_row(
                "monitoring-level",
                tr!("microphone.monitoring_level"),
                self.monitoring.as_ref(),
                controls.monitoring_level,
            ))
            .when_some(failure, |panel, error| {
                panel.child(
                    h_flex()
                        .debug_selector(|| "microphone-write-failed".into())
                        .gap_1p5()
                        .items_center()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(
                            div()
                                .size_1p5()
                                .rounded_full()
                                .bg(rgb(theme::STATUS_OFFLINE)),
                        )
                        .child(tr!("microphone.write_failed", error => error.to_string())),
                )
            })
    }
}

/// An on/off control of microphone `id`. `change` turns the new state into
/// the write.
fn switch_row(
    id: &str,
    selector: &'static str,
    title: SharedString,
    description: Option<SharedString>,
    on: bool,
    change: fn(bool) -> MicrophoneChange,
    pal: Palette,
) -> impl IntoElement {
    let id = id.to_owned();
    let toggle = Toggle::new(selector)
        .selected(on)
        .on_change(move |on, _window, cx| {
            AppState::apply(cx, |state| state.change_microphone(&id, change(*on)));
        });
    toggle_row(selector, pal, title, description, toggle)
}

/// A level slider with its reading and the range the microphone accepts, or
/// nothing for a level the microphone does not have.
fn level_row(
    selector: &'static str,
    title: SharedString,
    slider: Option<&LevelSlider>,
    stage: Option<GainStage>,
) -> Option<SliderRow> {
    let (slider, stage) = (slider?, stage?);
    let track = Slider::new(slider.slider.slider())
        .horizontal()
        .accessibility_label(title.clone());
    let [min, max] = [stage.min, stage.max].map(format_decibels);
    Some(
        SliderRow::new(title, track)
            .selector(selector)
            .value(
                format_decibels(slider.slider.shown(stage.level)),
                [min.clone(), max.clone()],
            )
            .hint(h_flex().justify_between().child(min).child(max)),
    )
}

/// A level as the panel prints it: one decimal and an explicit sign.
fn format_decibels(level: MilliDecibels) -> String {
    format!("{:+.1} dB", level.decibels())
}

#[cfg(test)]
mod tests;
