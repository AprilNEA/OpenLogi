//! The cursor fade-in, shown rather than described: its speed over time, and
//! a cursor that eases in beside one that does not.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, IntoElement, ParentElement, PathBuilder, SharedString, Styled,
    canvas, div, point, px, relative, rgb,
};
use gpui_kit::component::{h_flex, v_flex};
use openlogi_core::config::CursorFade;

use crate::ui::theme::{ACCENT_BLUE, Palette, Typography as _};

/// How long the demo hand keeps moving after the fade ends.
const TAIL_MS: u32 = 300;
/// How long the demo rests at the end before it starts again.
const REST_MS: u32 = 600;
const CHART_H: f32 = 64.;
const DOT: f32 = 10.;

pub(super) fn fade_preview(fade: CursorFade, pal: Palette) -> impl IntoElement {
    let fade = fade.clamped();
    v_flex()
        .gap_3()
        .child(speed_chart(fade, pal))
        .child(race_row(
            tr!("animations.fade_demo_normal"),
            fade,
            false,
            pal,
        ))
        .child(race_row(tr!("animations.fade_demo_faded"), fade, true, pal))
}

/// How long the demo hand moves: through the fade and a little past it.
fn run_ms(fade: CursorFade) -> u32 {
    u32::from(fade.duration_ms) + TAIL_MS
}

/// Speed over time: rising from the start speed to normal across the fade,
/// then flat at normal, with normal speed drawn as a faint guide.
fn speed_chart(fade: CursorFade, pal: Palette) -> impl IntoElement {
    let guide = pal.border;
    canvas(
        |_, _, _| (),
        move |bounds, (), window, _| {
            let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            let at = |x: f32, speed: f64| {
                #[expect(clippy::cast_possible_truncation, reason = "a speed from 0 to 1")]
                let y = h - 2. - (h - 4.) * speed as f32;
                bounds.origin + point(px(x), px(y))
            };
            let mut normal = PathBuilder::stroke(px(1.));
            normal.move_to(at(0., 1.));
            normal.line_to(at(w, 1.));
            if let Ok(path) = normal.build() {
                window.paint_path(path, guide);
            }
            let run = run_ms(fade);
            let mut curve = PathBuilder::stroke(px(2.));
            for step in 0..=96_u16 {
                let x = w * f32::from(step) / 96.;
                let ms = u64::from(run) * u64::from(step) / 96;
                let point = at(x, fade.speed_at(ms));
                if step == 0 {
                    curve.move_to(point);
                } else {
                    curve.line_to(point);
                }
            }
            if let Ok(path) = curve.build() {
                window.paint_path(path, rgb(ACCENT_BLUE));
            }
        },
    )
    .w_full()
    .h(px(CHART_H))
}

/// One lane of the demo: a dot carried by a hand moving at a steady speed,
/// either at full speed (`faded` false) or through the fade.
fn race_row(label: SharedString, fade: CursorFade, faded: bool, pal: Palette) -> impl IntoElement {
    let run = run_ms(fade);
    let cycle = run + REST_MS;
    // Restart the loop whenever the settings change.
    let id = SharedString::from(format!(
        "fade-demo-{faded}-{}-{}-{:?}",
        fade.duration_ms, fade.start_percent, fade.easing
    ));
    let dot = div()
        .absolute()
        .top_0()
        .size(px(DOT))
        .rounded_full()
        .bg(if faded {
            rgb(ACCENT_BLUE).into()
        } else {
            pal.text_muted
        })
        .with_animation(
            id,
            Animation::new(Duration::from_millis(u64::from(cycle))).repeat(),
            move |dot, delta| {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "a fraction of a cycle under two seconds"
                )]
                let ms = (f64::from(delta) * f64::from(cycle)) as u32;
                let share = travelled(fade, ms.min(run), faded) / f64::from(run);
                #[expect(clippy::cast_possible_truncation, reason = "a share from 0 to 1")]
                dot.left(relative(share as f32 * 0.97))
            },
        );
    h_flex()
        .gap_3()
        .items_center()
        .child(
            div()
                .w(px(96.))
                .flex_shrink_0()
                .text_caption()
                .text_color(pal.text_muted)
                .child(label),
        )
        .child(
            div()
                .relative()
                .flex_1()
                .h(px(DOT))
                .child(
                    div()
                        .absolute()
                        .top(px(DOT / 2. - 1.))
                        .w_full()
                        .h(px(2.))
                        .bg(pal.border),
                )
                .child(dot),
        )
}

/// How far, in milliseconds at full speed, the cursor has gone `ms` into
/// the demo: the hand's travel, cut by the fade when `faded`.
fn travelled(fade: CursorFade, ms: u32, faded: bool) -> f64 {
    if !faded {
        return f64::from(ms);
    }
    (0..ms).map(|tick| fade.speed_at(u64::from(tick))).sum()
}

#[cfg(test)]
mod tests {
    use openlogi_core::config::FadeEasing;

    use super::*;

    #[test]
    fn the_faded_cursor_falls_behind_only_during_the_fade() {
        let fade = CursorFade {
            duration_ms: 200,
            start_percent: 0,
            easing: FadeEasing::Linear,
        };
        let normal = travelled(fade, 400, false);
        let faded = travelled(fade, 400, true);
        assert!((normal - 400.).abs() < 1e-9);
        // A linear rise from 0 over 200 ms loses half of it: 100 ms.
        assert!(
            (normal - faded - 100.).abs() < 1.5,
            "lost {}",
            normal - faded
        );
        // Off: no difference.
        let off = CursorFade {
            duration_ms: 0,
            ..fade
        };
        assert!((travelled(off, 400, true) - 400.).abs() < 1e-9);
    }
}
