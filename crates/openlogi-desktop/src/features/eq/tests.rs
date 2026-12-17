use gpui::prelude::FluentBuilder as _;
use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement, Render, Styled, TestAppContext,
    Window, div, px,
};

use super::band_label;

#[test]
fn labels_follow_conventional_eq_formatting() {
    for (index, expected) in [
        (0, "20 Hz"),
        (1, "50 Hz"),
        (2, "125 Hz"),
        (3, "250 Hz"),
        (4, "500 Hz"),
        (5, "1 kHz"),
        (6, "2.5 kHz"),
        (7, "5 kHz"),
        (8, "10 kHz"),
        (9, "20 kHz"),
    ] {
        assert_eq!(band_label(index), expected, "band {index}");
    }
}

/// `eq_band_fader` wraps its `Slider` in a sized box so `flex_1` (flex-basis
/// 0) can replace the vertical `Slider`'s own hardcoded height with one that
/// fills the box — but only when that box is itself a *column* flex
/// container: a plain block box (the original, buggy wrapper) never asks its
/// child to grow at all, so the child is stuck at its hardcoded height
/// regardless of the box around it. This reproduces the mechanism directly on
/// plain `div`s, standing in for the `Slider`'s hardcoded height, rather than
/// reaching into the vendored component's internals.
#[derive(Clone, Copy)]
enum WrapperLayout {
    /// The original wrapper: no `.flex()` at all, so the child never
    /// participates in flex sizing and keeps its own explicit height.
    Block,
    /// The fix: `v_flex()`'s `.flex().flex_col()`.
    Column,
}

struct FlexFillHarness {
    wrapper: WrapperLayout,
}

impl Render for FlexFillHarness {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .when(matches!(self.wrapper, WrapperLayout::Column), |this| {
                this.flex().flex_col()
            })
            .h(px(340.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .h(px(120.))
                    .debug_selector(|| "flex-fill-child".into()),
            )
    }
}

fn child_height(wrapper: WrapperLayout, cx: &mut TestAppContext) -> gpui::Pixels {
    let (_, cx) = cx.add_window_view(move |_, _| FlexFillHarness { wrapper });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.debug_bounds("flex-fill-child")
        .expect("the child is drawn")
        .size
        .height
}

#[gpui::test]
fn flex_1_fills_a_column_flex_parent_past_the_childs_own_height(cx: &mut TestAppContext) {
    assert_eq!(child_height(WrapperLayout::Column, cx), px(340.));
}

#[gpui::test]
fn a_block_wrapper_leaves_the_child_at_its_own_height(cx: &mut TestAppContext) {
    assert_eq!(child_height(WrapperLayout::Block, cx), px(120.));
}
