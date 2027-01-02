//! The one layout every slider setting shares.
//!
//! A slider setting reads as one control: its label and live value on one
//! line at the body step, what it does in a caption under the label, the
//! slider across its container, and an optional caption under the slider for
//! its range and step or a note about it. The device pages and Settings had
//! drifted into three dialects — a muted label over a primary value, a caption
//! label over an accent value that read as a link, and a narrow slider with
//! the value beside it — so [`SliderRow`] is the single rendering of that row.
//! The slider is still a [`CommitSlider`](super::commit_slider::CommitSlider)
//! the caller owns and renders; the row only lays it out.

use std::sync::Arc;

use gpui::{
    AnyElement, App, Div, FontFeatures, InteractiveElement as _, IntoElement, ParentElement,
    RenderOnce, SharedString, Styled, Window, div, prelude::FluentBuilder as _, px, rems,
};
use gpui_kit::component::{h_flex, v_flex};

use super::theme::{self, Palette, Typography as _};

const VALUE_SELECTOR: &str = "slider-row-value";

#[derive(IntoElement)]
pub(crate) struct SliderRow {
    label: SharedString,
    control: AnyElement,
    value: Option<SharedString>,
    widest: Vec<SharedString>,
    marker: Option<AnyElement>,
    description: Option<SharedString>,
    hint: Option<AnyElement>,
    disabled: bool,
    compact: bool,
    selector: Option<&'static str>,
}

impl SliderRow {
    /// `control` is the `Slider`, or what stands in for it while it cannot be used,
    /// such as a status or retry line or a [`disabled_track`].
    pub(crate) fn new(label: impl Into<SharedString>, control: impl IntoElement) -> Self {
        Self {
            label: label.into(),
            control: control.into_any_element(),
            value: None,
            widest: Vec::new(),
            marker: None,
            description: None,
            hint: None,
            disabled: false,
            compact: false,
            selector: None,
        }
    }

    /// `widest` holds the value's longest renderings, usually its formatted
    /// maximum. The column is as wide as the widest of them, so neither the number
    /// nor the label moves while the thumb is dragged.
    #[must_use]
    pub(crate) fn value(
        mut self,
        value: impl Into<SharedString>,
        widest: impl IntoIterator<Item = impl Into<SharedString>>,
    ) -> Self {
        self.value = Some(value.into());
        self.widest = widest.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub(crate) fn marker(mut self, marker: impl IntoElement) -> Self {
        self.marker = Some(marker.into_any_element());
        self
    }

    #[must_use]
    pub(crate) fn description(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }

    #[must_use]
    pub(crate) fn hint(mut self, hint: impl IntoElement) -> Self {
        self.hint = Some(hint.into_any_element());
        self
    }

    #[must_use]
    pub(crate) fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Name the row for layout tests, and `{selector}-control` the slot of
    /// its slider, as [`toggle_row`](super::components::toggle_row) does.
    #[must_use]
    pub(crate) fn selector(mut self, selector: &'static str) -> Self {
        self.selector = Some(selector);
        self
    }

    /// The step gpui-component's `SettingItem` gives its title and description, so
    /// a row in a Settings `SettingGroup` matches the kit items beside it. The kit
    /// does not let its items take the house type scale, so the row follows the kit
    /// there; device pages keep the body step.
    #[must_use]
    pub(crate) fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
}

impl RenderOnce for SliderRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        let text = if self.disabled {
            pal.text_muted
        } else {
            pal.text_primary
        };
        let compact = self.compact;
        let caption = |content: AnyElement| {
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(content)
        };
        let description = self.description.map(|description| {
            if compact {
                // The kit's description: its title's size, muted, at the
                // line height the page gives it.
                div()
                    .text_sm()
                    .text_color(pal.text_muted)
                    .child(description)
            } else {
                div()
                    .text_description()
                    .text_color(pal.text_muted)
                    .child(description)
            }
        });
        let value = self.value.map(|value| {
            let number = number(value, self.widest);
            h_flex()
                .debug_selector(|| VALUE_SELECTOR.into())
                .flex_shrink_0()
                .gap_1p5()
                .children(
                    self.marker
                        .map(|marker| div().text_color(pal.text_muted).child(marker)),
                )
                .child(number)
        });
        v_flex()
            .when_some(self.selector, |row, selector| {
                row.debug_selector(move || selector.into())
            })
            .w_full()
            .gap_2()
            .child(
                v_flex()
                    .when(!compact, Styled::gap_0p5)
                    .child(
                        // Top-aligned rather than on the baseline: a label that
                        // wraps keeps the value on its first line.
                        h_flex()
                            .items_start()
                            .gap_4()
                            .map(|line| {
                                if compact {
                                    // The kit's title: its `Label` at `text_sm`.
                                    line.text_sm().line_height(rems(1.25))
                                } else {
                                    line.text_body()
                                }
                            })
                            .text_color(text)
                            .child(div().flex_1().min_w_0().child(self.label))
                            .children(value),
                    )
                    .children(description),
            )
            .child(
                div()
                    .w_full()
                    .when_some(self.selector, |slot, selector| {
                        slot.debug_selector(move || format!("{selector}-control"))
                    })
                    .child(self.control),
            )
            .children(self.hint.map(caption))
    }
}

/// The invisible zero-height copies of the widest values hold it at their width
/// without adding a line.
fn number(value: SharedString, widest: Vec<SharedString>) -> Div {
    v_flex()
        .items_end()
        .whitespace_nowrap()
        .font_features(FontFeatures(Arc::new(vec![("tnum".into(), 1)])))
        .child(value)
        .children(
            widest
                .into_iter()
                .map(|text| div().h_0().overflow_hidden().invisible().child(text)),
        )
}

/// The bare track, so the row keeps its shape.
pub(crate) fn disabled_track(pal: Palette) -> Div {
    div().w_full().h(px(6.)).rounded_full().bg(pal.border)
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, Context, Pixels, Render, TestAppContext, VisualTestContext};

    use super::*;

    struct Row {
        value: &'static str,
        widest: &'static [&'static str],
    }

    impl Render for Row {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(320.)).child(
                SliderRow::new("Speed", div().h(px(6.)))
                    .description("How fast the pointer moves.")
                    .value(self.value, self.widest.iter().copied()),
            )
        }
    }

    fn value_bounds(row: Row, cx: &mut TestAppContext) -> (Bounds<Pixels>, &mut VisualTestContext) {
        let (_, cx) = cx.add_window_view(|_, _| row);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let bounds = cx
            .debug_bounds(VALUE_SELECTOR)
            .expect("the value column is drawn");
        (bounds, cx)
    }

    #[gpui::test]
    fn the_value_column_keeps_the_widest_values_width_on_one_line(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (widest, _) = value_bounds(
            Row {
                value: "100",
                widest: &[],
            },
            cx,
        );
        let (short, _) = value_bounds(
            Row {
                value: "5",
                widest: &["1", "100"],
            },
            cx,
        );

        assert!(widest.size.width > Pixels::ZERO);
        assert_eq!(short.size, widest.size);
        assert_eq!(short.right(), widest.right());
    }
}
