use gpui::{
    App, AsyncApp, Context, IntoElement, ParentElement, Render, Size, Styled, Window, WindowBounds,
    WindowOptions, div, px,
};
use openlogi_core::hid::BacklightLevel;
use openlogi_core::hid::backlight::max_backlight_level;
use openlogi_ipc::{BacklightDisplay, BacklightObservation};
use openlogi_ui::color::{self, neutral};

#[derive(Clone)]
pub(crate) struct BacklightView {
    pub(crate) observation: BacklightObservation,
}

impl BacklightView {
    pub(crate) fn new(observation: BacklightObservation) -> Self {
        Self { observation }
    }
}

impl Render for BacklightView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // An effect cycle reports the mode the firmware just switched to, the
        // way the keyboard's own F6 does under Logi Options+; a level report
        // keeps the brightness bar. A hidden report draws nothing — the window
        // is on its way out.
        match self.observation.display {
            BacklightDisplay::Hidden => div(),
            BacklightDisplay::Effect(effect) => div()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .w(px(280.0))
                .h(px(88.0))
                .rounded(px(12.0))
                .bg(neutral(0.08, 0.94))
                .text_color(neutral(0.96, 1.0))
                .child(effect_caption(effect)),
            BacklightDisplay::Level => {
                let max_level = max_backlight_level(self.observation.levels);
                // The settings app's own "Backlight" label, already translated in
                // every catalog.
                let level = format!(
                    "{} {} / {}",
                    rust_i18n::t!("device.backlight"),
                    self.observation.current_level,
                    max_level
                );
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .w(px(280.0))
                    .h(px(88.0))
                    .rounded(px(12.0))
                    .bg(neutral(0.08, 0.94))
                    .text_color(neutral(0.96, 1.0))
                    .child(level)
                    .child(
                        div()
                            .w(px(220.0))
                            .h(px(8.0))
                            .rounded(px(4.0))
                            .bg(neutral(0.25, 1.0))
                            .child(
                                div()
                                    .h_full()
                                    .w(px(220.0
                                        * relative_level(
                                            self.observation.current_level,
                                            max_level,
                                        )))
                                    .rounded(px(4.0))
                                    .bg(color::accent()),
                            ),
                    )
            }
        }
    }
}

/// The predefined-effect byte (HID++ `0x1982` `setBacklightEffect`), named like
/// Logi Options+ does. An unmodelled byte falls back to the bare label.
fn effect_caption(effect: u8) -> String {
    let label = rust_i18n::t!("overlay.backlight_effect");
    let name = match effect {
        0 => "overlay.backlight_effect_static",
        2 => "overlay.backlight_effect_breathing",
        3 => "overlay.backlight_effect_contrast",
        4 => "overlay.backlight_effect_reaction",
        5 => "overlay.backlight_effect_random",
        6 => "overlay.backlight_effect_waves",
        _ => return format!("{label} {effect}"),
    };
    format!("{label}: {}", rust_i18n::t!(name))
}

fn relative_level(level: BacklightLevel, max_level: BacklightLevel) -> f32 {
    if max_level == BacklightLevel::OFF {
        0.0
    } else {
        f32::from(level.min(max_level).into_inner()) / f32::from(max_level.into_inner())
    }
}

pub(crate) fn window_options(cx: &mut App) -> WindowOptions {
    let bounds = crate::notice::indicator_bounds(cx, Size::new(px(280.0), px(88.0)));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..crate::platform::window_options("openlogi-backlight-osd")
    }
}

pub(crate) fn window_title() -> String {
    rust_i18n::t!("overlay.backlight_window_title").into_owned()
}

/// Whether an observation asks for the indicator window to be open at all.
fn opens_indicator(observation: &BacklightObservation) -> bool {
    !matches!(observation.display, BacklightDisplay::Hidden)
}

/// Await it before presenting the next observation: until it resolves, a
/// window it asked for is not open yet, so the next call could neither update
/// nor close it.
pub(crate) async fn present(cx: &mut AsyncApp, observation: &BacklightObservation) {
    crate::platform::present_indicator(
        cx,
        opens_indicator(observation).then(|| BacklightView::new(observation.clone())),
        window_options,
        window_title(),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use crate::platform::IndicatorBackend;
    use futures_lite::future::block_on;
    use gpui::WindowKind;

    use super::*;

    #[gpui::test]
    fn indicator_window_selection(cx: &mut gpui::TestAppContext) {
        let cases = [(IndicatorBackend::Plain, false, &["popup"][..])];
        #[cfg(target_os = "linux")]
        let bottom_margin = px(136.0);
        #[cfg(target_os = "linux")]
        let cases = cases.into_iter().chain([
            (
                IndicatorBackend::WaylandLayerShell { bottom_margin },
                false,
                &["layer"][..],
            ),
            (
                IndicatorBackend::WaylandLayerShell { bottom_margin },
                true,
                &["layer", "popup"][..],
            ),
        ]);

        for (backend, reject_layer, expected) in cases {
            for (window_options, app_id) in [
                (
                    window_options as fn(&mut App) -> WindowOptions,
                    "openlogi-backlight-osd",
                ),
                (crate::lock_key::window_options, "openlogi-lock-key-osd"),
            ] {
                let options = cx.update(window_options);
                let bounds = options.window_bounds;
                let mut attempted = Vec::new();
                let opened = block_on(backend.open(options, async |options| {
                    assert_eq!(options.app_id.as_deref(), Some(app_id));
                    assert_eq!(options.window_bounds, bounds);
                    assert!(!options.focus);
                    assert!(!options.is_movable);
                    assert!(!options.is_resizable);
                    let kind = match options.kind {
                        #[cfg(target_os = "linux")]
                        WindowKind::LayerShell(layer) => {
                            use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer};

                            assert_eq!(layer.namespace, app_id);
                            assert_eq!(layer.layer, Layer::Overlay);
                            assert_eq!(layer.anchor, Anchor::BOTTOM);
                            assert_eq!(layer.exclusive_zone, None);
                            assert_eq!(layer.keyboard_interactivity, KeyboardInteractivity::None);
                            assert_eq!(
                                layer.margin,
                                Some((px(0.0), px(0.0), bottom_margin, px(0.0)))
                            );
                            "layer"
                        }
                        WindowKind::PopUp => "popup",
                        other => panic!("unexpected backlight window kind: {other:?}"),
                    };
                    attempted.push(kind);
                    if reject_layer && kind == "layer" {
                        anyhow::bail!("compositor refused the preferred layer surface");
                    }
                    Ok(attempted.len())
                }));
                assert_eq!(attempted, expected, "{app_id} opening order");
                assert_eq!(opened, Some(expected.len()), "{app_id} window opened");
            }
        }
    }

    #[test]
    fn highest_reported_level_fills_the_bar() {
        assert_eq!(relative_level(7.into(), max_backlight_level(8)), 1.0);
        assert_eq!(relative_level(0.into(), max_backlight_level(8)), 0.0);
    }

    #[test]
    fn only_a_hidden_display_closes_the_indicator() {
        let observation = |display| BacklightObservation {
            generation: 1,
            current_level: 3.into(),
            levels: 8,
            display,
        };
        assert!(!opens_indicator(&observation(BacklightDisplay::Hidden)));
        assert!(opens_indicator(&observation(BacklightDisplay::Level)));
        assert!(opens_indicator(&observation(BacklightDisplay::Effect(2))));
    }
}
