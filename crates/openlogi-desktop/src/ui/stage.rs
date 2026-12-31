//! The backdrop a device render stands on: the app icon's grid, lit by the
//! icon's ice and violet light.

use gpui::{
    Bounds, BoxShadow, Corners, Hsla, IntoElement, Pixels, Styled as _, Window, canvas, fill,
    linear_color_stop, linear_gradient, point, px, size,
};

use super::theme::{Palette, STAGE_ICE, STAGE_VIOLET, brand_light};

const CELL: f32 = 28.;
const GRID_OPACITY: f32 = 0.12;

/// The workspace backdrop. Fills its parent, which must be positioned and must
/// clip its overflow.
pub(crate) fn stage(pal: Palette) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            paint_light(bounds, brand_hues(pal), window);
            paint_grid(bounds, pal.text_primary, window);
        },
    )
    .absolute()
    .inset_0()
}

/// The stage's light without its grid, for a small photo or behind text.
pub(crate) fn stage_light(pal: Palette) -> impl IntoElement {
    lit_by(brand_hues(pal))
}

/// Light in one color: what a lit device casts on its surroundings.
pub(crate) fn stage_glow(color: Hsla) -> impl IntoElement {
    lit_by([color; 2])
}

fn brand_hues(pal: Palette) -> [Hsla; 2] {
    [STAGE_ICE, STAGE_VIOLET].map(|hue| brand_light(hue, pal))
}

fn lit_by(hues: [Hsla; 2]) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| paint_light(bounds, hues, window),
    )
    .absolute()
    .inset_0()
}

/// Two soft pools, ice at the upper left and violet at the lower right, as the
/// light falls across the icon.
fn paint_light(bounds: Bounds<Pixels>, hues: [Hsla; 2], window: &mut Window) {
    let Bounds { size: room, .. } = bounds;
    // A tall pane keeps its light around the device instead of filling with it.
    let height = room.height.min(room.width * 0.75);
    let pool = size(room.width * 0.3, height * 0.36);
    for (color, side) in hues.into_iter().zip([-1., 1.]) {
        let center = bounds.center() + point(room.width * 0.13 * side, height * 0.06 * side);
        window.paint_drop_shadows(
            Bounds::centered_at(center, pool),
            Corners::all(pool.height / 2.),
            &[BoxShadow {
                color,
                offset: point(px(0.), px(0.)),
                blur_radius: height * 0.24,
                spread_radius: px(0.),
                inset: false,
            }],
        );
    }
}

/// Lines run through the center and fade toward the edges, so the grid never
/// ends in a visible frame.
fn paint_grid(bounds: Bounds<Pixels>, ink: Hsla, window: &mut Window) {
    let center = bounds.center();
    let half_w = bounds.size.width / 2.;
    let half_h = bounds.size.height / 2.;
    let hairline = px(1.);

    for (offset, strength) in line_offsets(f32::from(half_w)) {
        let x = center.x + px(offset);
        let color = ink.opacity(GRID_OPACITY * strength);
        for (top, angle) in [(bounds.top(), 0.), (center.y, 180.)] {
            let run = Bounds::new(point(x, top), size(hairline, half_h));
            window.paint_quad(fill(run, fading(angle, color)));
        }
    }
    for (offset, strength) in line_offsets(f32::from(half_h)) {
        let y = center.y + px(offset);
        let color = ink.opacity(GRID_OPACITY * strength);
        for (left, angle) in [(bounds.left(), 270.), (center.x, 90.)] {
            let run = Bounds::new(point(left, y), size(half_w, hairline));
            window.paint_quad(fill(run, fading(angle, color)));
        }
    }
}

fn fading(angle: f32, color: Hsla) -> gpui::Background {
    linear_gradient(
        angle,
        linear_color_stop(color, 0.),
        linear_color_stop(color.opacity(0.), 1.),
    )
}

/// Distances from the center line, each with how strongly its line shows.
fn line_offsets(half: f32) -> impl Iterator<Item = (f32, f32)> {
    std::iter::successors(Some(CELL / 2.), |offset| Some(offset + CELL))
        .take_while(move |offset| *offset < half)
        .flat_map(move |offset| {
            let strength = 1. - offset / half;
            [(-offset, strength), (offset, strength)]
        })
}
