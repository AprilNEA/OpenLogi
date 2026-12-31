use gpui::{
    App, AsyncApp, Context, IntoElement, ParentElement, Render, Size, Styled, Window,
    WindowBackgroundAppearance, WindowBounds, WindowKind, WindowOptions, div, px,
};
use openlogi_core::hid::backlight::max_backlight_level;
use openlogi_ipc::BacklightObservation;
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
        let max_level = max_backlight_level(self.observation.levels);
        // The settings app's own "Backlight" label, already translated in every
        // catalog.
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

fn relative_level(level: u8, max_level: u8) -> f32 {
    if max_level == 0 {
        0.0
    } else {
        f32::from(level.min(max_level)) / f32::from(max_level)
    }
}

pub(crate) fn window_options(cx: &mut App) -> WindowOptions {
    let bounds = crate::notice::indicator_bounds(cx, Size::new(px(280.0), px(88.0)));
    WindowOptions {
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some("openlogi-backlight-osd".to_string()),
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        ..WindowOptions::default()
    }
}

pub(crate) fn window_title() -> String {
    rust_i18n::t!("overlay.backlight_window_title").into_owned()
}

/// Await it before presenting the next observation: until it resolves, a
/// window it asked for is not open yet, so the next call could neither update
/// nor close it.
pub(crate) async fn present(cx: &mut AsyncApp, observation: &BacklightObservation) {
    crate::platform::present_indicator(
        cx,
        observation
            .visible
            .then(|| BacklightView::new(observation.clone())),
        window_options,
        window_title(),
    )
    .await;
}

#[cfg(test)]
mod tests {
    use crate::platform::IndicatorBackend;
    use futures_lite::future::block_on;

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
        assert_eq!(relative_level(7, max_backlight_level(8)), 1.0);
        assert_eq!(relative_level(0, max_backlight_level(8)), 0.0);
    }
}
