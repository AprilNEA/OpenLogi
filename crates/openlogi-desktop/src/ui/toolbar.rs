//! The unified macOS toolbar: the main window's header fills the titlebar, so
//! it makes room for the traffic lights and moves the window itself.

use gpui::{
    App, Div, InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Point,
    Rems, RenderOnce, Styled, Window, div, px, rems,
};
use gpui_kit::component::InteractiveElementExt as _;

use crate::ui::theme::{HEADER_H, Palette};
use crate::windows::UNIFIED_TOOLBAR;

const TRAFFIC_LIGHT_SIZE: f32 = 14.;
const TRAFFIC_LIGHT_LEFT: Pixels = px(20.);
/// The traffic lights' leading margin, their three buttons, and a gap to the
/// first control.
const TRAFFIC_LIGHTS_W: Pixels = px(96.);

/// As tall as the labelled buttons beside it.
pub(crate) const ICON_BUTTON: Rems = rems(2.);

/// macOS draws toolbar controls as capsules; elsewhere they keep the theme's
/// control radius.
pub(crate) trait ToolbarShape: Styled + Sized {
    #[must_use]
    fn toolbar_shape(self, pal: Palette) -> Self {
        if UNIFIED_TOOLBAR {
            self.rounded_full()
        } else {
            self.rounded(pal.control_radius)
        }
    }
}

impl<E: Styled> ToolbarShape for E {}

/// Centred on the toolbar's own center line.
pub(crate) const TRAFFIC_LIGHT_POSITION: Point<Pixels> = Point {
    x: TRAFFIC_LIGHT_LEFT,
    y: px((HEADER_H - TRAFFIC_LIGHT_SIZE) / 2.),
};

/// Full screen hides the traffic lights, so the toolbar takes their room back.
pub(crate) fn leading_inset(window: &Window) -> Pixels {
    if window.is_fullscreen() {
        TRAFFIC_LIGHT_LEFT
    } else {
        TRAFFIC_LIGHTS_W
    }
}

/// Lies behind a toolbar's controls. AppKit would otherwise delay their clicks
/// while it waits for a double click on the titlebar.
pub(crate) fn drag_area() -> impl IntoElement {
    DragArea
}

/// For frames without a header of their own. Out of the layout, so the frame's
/// content stays centred in the window.
pub(crate) fn bare_toolbar() -> Div {
    div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(px(HEADER_H))
        .child(drag_area())
}

#[derive(IntoElement)]
struct DragArea;

struct DragState {
    pressed: bool,
}

impl RenderOnce for DragArea {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let state = window.use_state(cx, |_, _| DragState { pressed: false });
        div()
            .id("toolbar-drag-area")
            .absolute()
            .inset_0()
            .on_double_click(|_, window, _| window.titlebar_double_click())
            .on_mouse_down(
                MouseButton::Left,
                window.listener_for(&state, |state, _, _, _| state.pressed = true),
            )
            .on_mouse_up(
                MouseButton::Left,
                window.listener_for(&state, |state, _, _, _| state.pressed = false),
            )
            .on_mouse_down_out(window.listener_for(&state, |state, _, _, _| state.pressed = false))
            // Moving on the press itself would swallow the double click.
            .on_mouse_move(window.listener_for(&state, |state, _, window, _| {
                if std::mem::take(&mut state.pressed) {
                    window.start_window_move();
                }
            }))
    }
}
