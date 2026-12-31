//! The list is the mouse's own (HID++ `0x8061` lists rates per connection type,
//! `0x8060` lists intervals), so the row never offers a rate the mouse would
//! refuse.

use gpui::{AnyElement, App, IntoElement, ParentElement, Styled, div};
use gpui_kit::component::{Disableable as _, Selectable as _, h_flex, v_flex};
use openlogi_core::hid::ReportRate;

use crate::state::{AppState, ConfigKey, ReportRateLoad};
use crate::ui::components::Pill;
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{Palette, Typography as _};

pub(super) struct ReportRateFacts {
    key: ConfigKey,
    load: ReportRateLoad,
    reachable: bool,
    /// A G-series mouse's stored profile owns the rate.
    locked: bool,
}

impl ReportRateFacts {
    pub(super) fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_report_rate_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_report_rate_load(),
            reachable: record.route.is_some(),
            locked: state.current_report_rate_locked(),
        })
    }
}

/// Hidden for an offline mouse: the DPI row above already says it is offline,
/// and a rate list read over another connection would mislead.
pub(super) fn report_rate_section(
    facts: Option<ReportRateFacts>,
    pal: Palette,
) -> Option<AnyElement> {
    let ReportRateFacts {
        key,
        load,
        reachable,
        locked,
    } = facts?;
    let body: AnyElement = match load {
        ReportRateLoad::Ready(info) => h_flex()
            .gap_2()
            .flex_wrap()
            .children(
                info.supported
                    .iter()
                    .map(|&rate| rate_pill(rate, rate == info.current, locked)),
            )
            .into_any_element(),
        ReportRateLoad::Unknown | ReportRateLoad::Loading if !reachable => return None,
        ReportRateLoad::Unknown | ReportRateLoad::Loading => {
            status_line(tr!("pointer.reading_report_rate"), pal).into_any_element()
        }
        // Clickable in place, like the DPI retry: reselecting is a no-op for a
        // single-device gallery.
        ReportRateLoad::Failed(_) => retry_line(
            "report-rate-retry",
            tr!("pointer.couldnt_read_report_rate_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_report_rate_read(&key)),
        )
        .into_any_element(),
        ReportRateLoad::Unsupported(_) => return None,
    };
    Some(
        v_flex()
            .gap_2()
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("pointer.report_rate")),
            )
            .child(body)
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(if locked {
                        tr!("pointer.report_rate_onboard")
                    } else {
                        tr!("pointer.report_rate_description")
                    }),
            )
            .into_any_element(),
    )
}

fn rate_pill(rate: ReportRate, selected: bool, locked: bool) -> impl IntoElement {
    Pill::new(
        ("report-rate", usize::from(rate.into_inner())),
        tr!("pointer.report_rate_hz", rate => rate),
    )
    .selected(selected)
    .disabled(locked)
    .on_click(move |_event, _window, cx| {
        AppState::apply(cx, |state| state.commit_report_rate(rate));
    })
}
