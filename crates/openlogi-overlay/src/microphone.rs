//! Persistent, non-interactive badge for the agent's default-input mute state.

use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Context, FontWeight, Hsla, IntoElement, ParentElement,
    Pixels, Render, SharedString, Size, Styled, TextStyle, Window, WindowBackgroundAppearance,
    WindowBounds, WindowHandle, WindowKind, WindowOptions, WindowTextSystem, div, px, svg,
};
use objc2::MainThreadMarker;
use objc2_app_kit::NSScreen;
use objc2_foundation::{NSPoint, NSRect, NSSize};
use openlogi_core::config::{MicrophoneIndicatorAppearance, MicrophoneIndicatorPosition};
use openlogi_ipc::{MicrophoneIndicatorObservation, MicrophoneMuteState};
use openlogi_ui::color::neutral;
use tracing::warn;

use crate::platform::{self, MacRingWindow};

const ICON_SIZE: f32 = 18.0;
const HORIZONTAL_PADDING: f32 = 12.0;
const CONTENT_GAP: f32 = 8.0;
const FONT_SIZE: f32 = 12.0;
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
    mut microphone: tokio::sync::mpsc::UnboundedReceiver<MicrophoneIndicatorObservation>,
) {
    cx.spawn(async move |cx| {
        let mut badge = Badge::default();
        while let Some(observed) = microphone.recv().await {
            openlogi_core::locale::activate(observed.language.as_deref());
            if observed.state == MicrophoneMuteState::Muted
                && let Err(error) = cx.update(crate::windowing::connect).await
            {
                warn!(%error, "could not connect to the display for the microphone badge");
                continue;
            }
            let placements = badge.present(cx, observed.state, observed.appearance).await;
            for (window, frame) in placements {
                window.show_microphone_badge(frame);
            }
        }
    })
    .detach();
}

fn badge_text_style() -> TextStyle {
    TextStyle {
        font_size: px(FONT_SIZE).into(),
        font_weight: FontWeight::SEMIBOLD,
        ..TextStyle::default()
    }
}

fn badge_width(
    label: &SharedString,
    appearance: MicrophoneIndicatorAppearance,
    cx: &App,
) -> Pixels {
    if !appearance.show_text {
        return px(HEIGHT);
    }
    let style = badge_text_style();
    let text_system = WindowTextSystem::new(cx.text_system().clone());
    let text = text_system.shape_line(
        label.clone(),
        px(FONT_SIZE),
        &[style.to_run(label.len())],
        None,
    );
    text.width.ceil() + px(HORIZONTAL_PADDING * 2.0 + ICON_SIZE + CONTENT_GAP)
}

fn badge_icon() -> gpui::Svg {
    svg()
        .path("action-icons/microphone-off.svg")
        .size(px(ICON_SIZE))
        .flex_none()
        .text_color(neutral(1.0, 1.0))
}

struct BadgeView {
    label: Option<SharedString>,
    width: Pixels,
}

impl Render for BadgeView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap(px(CONTENT_GAP))
            .justify_center()
            .w(self.width)
            .h(px(HEIGHT))
            .rounded_full()
            .bg(RED)
            .text_color(neutral(1.0, 1.0))
            .font(badge_text_style().font())
            .text_size(px(FONT_SIZE))
            .child(badge_icon())
            .when_some(self.label.clone(), |badge, label| {
                badge.child(div().whitespace_nowrap().child(label))
            })
    }
}

/// A visible display owns its native placement and GPUI window together.
struct BadgeDisplay {
    frame: NSRect,
    window: WindowHandle<BadgeView>,
}

#[derive(Default)]
enum Badge {
    #[default]
    Hidden,
    Muted {
        label: SharedString,
        appearance: MicrophoneIndicatorAppearance,
        displays: Vec<BadgeDisplay>,
    },
}

fn frame_for(visible: NSRect, width: Pixels, position: MicrophoneIndicatorPosition) -> NSRect {
    let width = f64::from(f32::from(width));
    let height = f64::from(HEIGHT);
    let left = visible.origin.x + INSET;
    let center_x = visible.origin.x + (visible.size.width - width) / 2.0;
    let right = visible.origin.x + visible.size.width - width - INSET;
    let bottom = visible.origin.y + INSET;
    let center_y = visible.origin.y + (visible.size.height - height) / 2.0;
    let top = visible.origin.y + visible.size.height - height - INSET;
    let (x, y) = match position {
        MicrophoneIndicatorPosition::TopLeft => (left, top),
        MicrophoneIndicatorPosition::TopCenter => (center_x, top),
        MicrophoneIndicatorPosition::TopRight => (right, top),
        MicrophoneIndicatorPosition::MiddleLeft => (left, center_y),
        MicrophoneIndicatorPosition::MiddleRight => (right, center_y),
        MicrophoneIndicatorPosition::BottomLeft => (left, bottom),
        MicrophoneIndicatorPosition::BottomCenter => (center_x, bottom),
        MicrophoneIndicatorPosition::BottomRight => (right, bottom),
    };
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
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
        appearance: MicrophoneIndicatorAppearance,
    ) -> Vec<(MacRingWindow, NSRect)> {
        let label = (muted == MicrophoneMuteState::Muted)
            .then(|| SharedString::from(rust_i18n::t!("overlay.microphone_muted").into_owned()));
        let width = label
            .as_ref()
            .map(|label| cx.update(|cx| badge_width(label, appearance, cx)));
        let frames = if let Some(width) = width {
            MainThreadMarker::new().map_or_default(|marker| {
                NSScreen::screens(marker)
                    .to_vec()
                    .iter()
                    .map(|screen| frame_for(screen.visibleFrame(), width, appearance.position))
                    .collect()
            })
        } else {
            Vec::new()
        };
        if let (
            Self::Muted {
                label: current_label,
                appearance: current_appearance,
                displays,
            },
            Some(label),
        ) = (&*self, &label)
            && current_label == label
            && *current_appearance == appearance
            && displays
                .iter()
                .map(|display| display.frame)
                .eq(frames.iter().copied())
        {
            return Vec::new();
        }
        if let Self::Muted { displays, .. } = std::mem::take(self) {
            for display in displays {
                let _ = display
                    .window
                    .update(cx, |_, window, _| window.remove_window());
            }
        }
        let (Some(label), Some(width)) = (label, width) else {
            return Vec::new();
        };
        let mut displays = Vec::new();
        let mut placements = Vec::new();
        for frame in frames {
            let bounds = cx.update(|cx| Bounds::centered(None, Size::new(width, px(HEIGHT)), cx));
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
            let title = label.clone();
            let opened = cx
                .open_window(options, move |window, cx| {
                    window.set_window_title(&title);
                    cx.new(|_| BadgeView {
                        label: appearance.show_text.then_some(title),
                        width,
                    })
                })
                .await;
            match opened {
                Ok(handle) => {
                    if let Some(window) = handle
                        .update(cx, |_, window, _| platform::mac_ring_window(window))
                        .ok()
                        .flatten()
                    {
                        displays.push(BadgeDisplay {
                            frame,
                            window: handle,
                        });
                        placements.push((window, frame));
                    } else {
                        let _ = handle.update(cx, |_, window, _| window.remove_window());
                    }
                }
                Err(error) => warn!(%error, "could not open microphone mute badge"),
            }
        }
        *self = Self::Muted {
            label,
            appearance,
            displays,
        };
        placements
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    fn badge_width_tracks_the_localized_label(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let english = SharedString::from(
                rust_i18n::t!("overlay.microphone_muted", locale = "en").into_owned(),
            );
            let german = SharedString::from(
                rust_i18n::t!("overlay.microphone_muted", locale = "de").into_owned(),
            );
            let english_width = badge_width(&english, MicrophoneIndicatorAppearance::default(), cx);
            let german_width = badge_width(&german, MicrophoneIndicatorAppearance::default(), cx);
            assert!(
                english_width < px(160.0),
                "English badge should fit its short label"
            );
            let icon_only = MicrophoneIndicatorAppearance {
                show_text: false,
                ..Default::default()
            };
            assert_eq!(badge_width(&english, icon_only, cx), px(HEIGHT));
            assert_eq!(badge_width(&german, icon_only, cx), px(HEIGHT));
            assert!(
                german_width > english_width,
                "a longer translation needs a wider window"
            );
            let area = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(1920.0, 1080.0));
            for width in [english_width, german_width] {
                let frame = frame_for(area, width, MicrophoneIndicatorPosition::TopRight);
                assert_eq!(frame.size.width, f64::from(f32::from(width)));
                assert_eq!(frame.origin.x + frame.size.width, area.size.width - INSET);
            }
        });
    }

    #[test]
    fn microphone_icon_has_a_paint_color() {
        let mut icon = badge_icon();
        assert_eq!(icon.text_style().color, Some(neutral(1.0, 1.0)));
    }

    #[test]
    fn microphone_svg_has_visible_pixels() {
        let renderer =
            gpui::SvgRenderer::new(std::sync::Arc::new(openlogi_ui::action_icons::ActionIcons));
        let bytes = openlogi_ui::action_icons::embedded_icon("action-icons/microphone-off.svg")
            .expect("embedded microphone icon");
        let image = renderer
            .render_single_frame(bytes, 1.0)
            .expect("microphone icon renders");
        assert!(
            image
                .as_bytes(0)
                .expect("icon frame")
                .as_chunks::<4>()
                .0
                .iter()
                .any(|pixel| pixel[3] != 0),
            "microphone icon must have visible pixels"
        );
    }

    #[test]
    fn each_position_uses_the_display_visible_area() {
        use MicrophoneIndicatorPosition as Position;
        let area = NSRect::new(NSPoint::new(-400.0, 23.0), NSSize::new(800.0, 600.0));
        let cases = [
            (Position::TopLeft, -386.0, 573.0),
            (Position::TopCenter, -62.5, 573.0),
            (Position::TopRight, 261.0, 573.0),
            (Position::MiddleLeft, -386.0, 305.0),
            (Position::MiddleRight, 261.0, 305.0),
            (Position::BottomLeft, -386.0, 37.0),
            (Position::BottomCenter, -62.5, 37.0),
            (Position::BottomRight, 261.0, 37.0),
        ];
        for (position, x, y) in cases {
            let frame = frame_for(area, px(125.0), position);
            assert_eq!((frame.origin.x, frame.origin.y), (x, y), "{position:?}");
            assert_eq!(
                (frame.size.width, frame.size.height),
                (125.0, f64::from(HEIGHT))
            );
        }
    }
}
