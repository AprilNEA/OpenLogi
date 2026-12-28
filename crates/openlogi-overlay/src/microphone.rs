//! Persistent, non-interactive badge for the agent's default-input mute state.

use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Context, FontWeight, Hsla, IntoElement, ParentElement,
    Render, Size, Styled, Window, WindowBackgroundAppearance, WindowBounds, WindowHandle,
    WindowKind, WindowOptions, div, px, svg,
};
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use openlogi_ipc::MicrophoneMuteState;
use openlogi_ui::color::neutral;
use tracing::warn;

use crate::platform::{self, MacRingWindow};

const WIDTH: f32 = 200.0;
const HEIGHT: f32 = 36.0;
const INSET: f64 = 14.0;
const RED: Hsla = Hsla {
    h: 355.0 / 360.0,
    s: 0.71,
    l: 0.45,
    a: 1.0,
};

/// Follow agent state and reconcile its display windows on the GPUI thread.
pub(crate) fn spawn(
    cx: &mut App,
    mut microphone: tokio::sync::mpsc::UnboundedReceiver<(MicrophoneMuteState, Option<String>)>,
) {
    cx.spawn(async move |cx| {
        let mut badge = Badge::default();
        while let Some((muted, language)) = microphone.recv().await {
            openlogi_core::locale::activate(language.as_deref());
            if muted == MicrophoneMuteState::Muted
                && let Err(error) = cx.update(crate::windowing::connect).await
            {
                warn!(%error, "could not connect to the display for the microphone badge");
                continue;
            }
            let placements = badge.present(cx, muted, language).await;
            for (window, frame) in placements {
                window.show_microphone_badge(frame);
            }
        }
    })
    .detach();
}

struct BadgeView;

impl Render for BadgeView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap(px(8.0))
            .w(px(WIDTH))
            .h(px(HEIGHT))
            .px(px(12.0))
            .rounded_full()
            .bg(RED)
            .text_color(neutral(1.0, 1.0))
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                svg()
                    .path("action-icons/microphone-off.svg")
                    .size(px(18.0))
                    .flex_none(),
            )
            .child(
                div()
                    .truncate()
                    .child(rust_i18n::t!("overlay.microphone_muted").into_owned()),
            )
    }
}

/// Windows currently showing the badge, matched to each display's visible frame.
#[derive(Default)]
pub(crate) struct Badge {
    windows: Vec<WindowHandle<BadgeView>>,
    frames: Vec<NSRect>,
    language: Option<String>,
}

fn frame_for(visible: NSRect) -> NSRect {
    NSRect::new(
        NSPoint::new(
            visible.origin.x + visible.size.width - f64::from(WIDTH) - INSET,
            visible.origin.y + visible.size.height - f64::from(HEIGHT) - INSET,
        ),
        NSSize::new(f64::from(WIDTH), f64::from(HEIGHT)),
    )
}

impl Badge {
    /// Reconcile windows with mute state and displays. Native placement happens
    /// outside GPUI's app update to avoid reentrant AppKit callbacks. Await it
    /// before the next observation: until then a window it asked for is not
    /// open yet.
    pub(crate) async fn present(
        &mut self,
        cx: &mut AsyncApp,
        muted: MicrophoneMuteState,
        language: Option<String>,
    ) -> Vec<(MacRingWindow, NSRect)> {
        let frames = if muted == MicrophoneMuteState::Muted {
            MainThreadMarker::new().map_or_default(|marker| {
                NSScreen::screens(marker)
                    .to_vec()
                    .iter()
                    .map(|screen| frame_for(screen.visibleFrame()))
                    .collect()
            })
        } else {
            Vec::new()
        };
        if self.frames == frames && self.language == language && self.windows.len() == frames.len()
        {
            return Vec::new();
        }
        for handle in self.windows.drain(..) {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        self.frames.clear();
        self.language = language;
        let mut placements = Vec::new();
        for frame in frames {
            let bounds =
                cx.update(|cx| Bounds::centered(None, Size::new(px(WIDTH), px(HEIGHT)), cx));
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                app_id: Some("openlogi-microphone-muted".into()),
                ..WindowOptions::default()
            };
            let opened = cx
                .open_window(options, |window, cx| {
                    window.set_window_title(&rust_i18n::t!("overlay.microphone_muted"));
                    cx.new(|_| BadgeView)
                })
                .await;
            match opened {
                Ok(handle) => {
                    if let Some(window) = handle
                        .update(cx, |_, window, _| platform::mac_ring_window(window))
                        .ok()
                        .flatten()
                    {
                        self.frames.push(frame);
                        self.windows.push(handle);
                        placements.push((window, frame));
                    } else {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                }
                Err(error) => warn!(%error, "could not open microphone mute badge"),
            }
        }
        placements
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn badge_sits_inside_the_upper_right_visible_area() {
        let area = NSRect::new(NSPoint::new(-400.0, 23.0), NSSize::new(800.0, 600.0));
        let badge = frame_for(area);
        assert_eq!(
            badge.origin.x + badge.size.width,
            area.origin.x + area.size.width - INSET
        );
        assert_eq!(
            badge.origin.y + badge.size.height,
            area.origin.y + area.size.height - INSET
        );
    }
}
