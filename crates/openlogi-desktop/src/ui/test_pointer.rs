//! Pointer input for tests that drive a drawn window by its debug selectors.

use gpui::{Bounds, Modifiers, MouseButton, Pixels, VisualTestContext, point};

/// Draw the window as its state is now.
pub(crate) fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn bounds(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} is not drawn"))
}

/// Click the middle of `selector`.
pub(crate) fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let at = bounds(cx, selector).center();
    cx.simulate_click(at, Modifiers::default());
    draw(cx);
}

/// Press the slider filling `selector` a `share` of the way along its track,
/// and let go.
pub(crate) fn slide(cx: &mut VisualTestContext, selector: &'static str, share: f32) {
    let track = bounds(cx, selector);
    let at = point(track.left() + track.size.width * share, track.center().y);
    cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
    draw(cx);
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
    draw(cx);
}
