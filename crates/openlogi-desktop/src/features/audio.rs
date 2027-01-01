//! Sidetone plays the microphone back into the earcups, so the wearer hears
//! their own voice. The slider runs from 0 % (off) to 100 %, as HID++ `0x8300`
//! documents. The headset keeps the level across power cycles, so nothing is
//! saved.

use gpui::prelude::FluentBuilder as _;
use gpui::{
    AnyElement, App, Context, IntoElement, ParentElement, Render, Styled, Subscription, Window,
};
use gpui_kit::component::{slider::Slider, v_flex};
use openlogi_core::hid::SidetoneLevel;

use crate::state::{AppState, ConfigKey, SidetoneLoad, StateEvent};
use crate::ui::commit_slider::{DeviceSlider, SliderRange};
use crate::ui::slider_row::SliderRow;
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{self, Palette};

/// The Audio tab's icon, from the shared action-icon set.
pub const AUDIO_ICON: &str = "action-icons/volume-2.svg";

/// The Audio tab's body, kept across frames for its slider.
pub struct AudioPanel {
    sidetone: Option<SidetoneSlider>,
    _state_obs: Subscription,
}

impl AudioPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs =
            AppState::repaint_on(cx, |event| matches!(event, StateEvent::SidetoneChanged(_)));
        Self {
            sidetone: None,
            _state_obs: state_obs,
        }
    }
}

impl Render for AudioPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let Some(facts) = SidetoneFacts::current(cx) else {
            self.sidetone = None;
            return v_flex().w_full();
        };
        SidetoneSlider::sync(&mut self.sidetone, &facts, window, cx);
        v_flex()
            .w_full()
            .child(sidetone_section(facts, self.sidetone.as_ref(), pal))
    }
}

struct SidetoneFacts {
    key: ConfigKey,
    load: SidetoneLoad,
    reachable: bool,
}

impl SidetoneFacts {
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

    fn slider_level(&self) -> Option<SidetoneLevel> {
        match &self.load {
            SidetoneLoad::Ready(level) if self.reachable => Some(**level),
            _ => None,
        }
    }
}

type SidetoneSlider = DeviceSlider<SidetoneLevel>;

impl SidetoneSlider {
    fn sync<V: 'static>(
        current: &mut Option<Self>,
        facts: &SidetoneFacts,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        Self::sync_for_device(
            current,
            facts.slider_level().map(|level| {
                (
                    &facts.key,
                    SliderRange::new(SidetoneLevel::OFF, SidetoneLevel::MAX),
                    level,
                )
            }),
            window,
            cx,
            |_, level, cx| AppState::apply(cx, |state| state.commit_sidetone(level)),
        );
    }
}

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
    SliderRow::new(tr!("audio.sidetone"), body)
        .description(tr!("audio.sidetone_description"))
        .when_some(shown, |row, level| {
            row.value(
                tr!("audio.sidetone_percent", percent => level.percent()),
                [tr!("audio.sidetone_percent", percent => SidetoneLevel::MAX.percent())],
            )
        })
        .into_any_element()
}
