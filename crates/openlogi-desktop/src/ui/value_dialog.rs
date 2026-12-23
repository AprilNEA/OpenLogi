//! The exact-value dialog behind a [`SliderRow`](super::slider_row::SliderRow)
//! value entry, for a slider too coarse to land on a precise number.

use std::rc::Rc;

use gpui::{App, AppContext as _, ParentElement as _, SharedString, Styled as _, Window, div, px};
use gpui_kit::component::{WindowExt as _, input::InputState, v_flex};

use super::components::{control_input, save_cancel_footer};
use super::theme::{self, Typography as _};

/// Ask for a value, starting from `current`, with `hint` (the supported
/// range) under the field. Save and Enter hand the trimmed text to `commit`,
/// whose answer decides whether the dialog closes: a value the device does
/// not take leaves it open.
pub(crate) fn open_value_dialog(
    window: &mut Window,
    cx: &mut App,
    title: SharedString,
    hint: SharedString,
    current: String,
    commit: impl Fn(&str, &mut Window, &mut App) -> bool + 'static,
) {
    let input = cx.new(|cx| {
        let mut input = InputState::new(window, cx);
        input.set_value(current, window, cx);
        input
    });
    let commit = Rc::new(commit);
    window.open_dialog(cx, move |dialog, window, cx| {
        input.update(cx, |input, cx| input.focus(window, cx));
        dialog
            .w(px(320.))
            .title(title.clone())
            .child(
                v_flex().gap_2().child(control_input(&input)).child(
                    div()
                        .text_caption()
                        .text_color(theme::palette(cx).text_muted)
                        .child(hint.clone()),
                ),
            )
            .footer(save_cancel_footer())
            .on_ok({
                let input = input.clone();
                let commit = Rc::clone(&commit);
                move |_, window, cx| {
                    let text = input.read(cx).value().trim().to_string();
                    commit(&text, window, cx)
                }
            })
    });
}
