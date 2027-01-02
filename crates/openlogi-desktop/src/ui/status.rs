//! The single rendering of the status and retry rows, so they read identically
//! across panels.

use gpui::{App, ElementId, ParentElement, SharedString, Styled, div, px};
use gpui_kit::component::button::{Button, ButtonVariants as _};

use crate::ui::theme::{Palette, Typography as _};

/// Fixed, so swapping a slider out for a status message (or back) doesn't make
/// the panel jump.
const ROW_H: f32 = 28.;

/// The text is pre-localized by the caller (panels hold their own `tr!` keys).
pub fn status_line(text: impl Into<SharedString>, pal: Palette) -> gpui::Div {
    div()
        .h(px(ROW_H))
        .text_body()
        .text_color(pal.text_muted)
        .child(text.into())
}

/// Leave the foreground to Button so its disabled style is not overridden.
pub fn retry_line(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    on_retry: impl Fn(&mut App) + 'static,
) -> Button {
    Button::new(id)
        .text()
        .h(px(ROW_H))
        .text_body()
        .label(text)
        .on_click(move |_event, _window, cx| on_retry(cx))
}

#[cfg(test)]
mod tests;
