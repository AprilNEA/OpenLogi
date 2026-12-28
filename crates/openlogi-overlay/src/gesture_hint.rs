//! Gesture hint: while a gesture button is held, what each of its gestures
//! does, laid out around the pointer, and what a plain release does.
//!
//! The agent decides when the hint shows and ends
//! ([`openlogi_ipc::GestureHintObservation`]); this module only draws it. It
//! never takes input: the hint names the gestures, and the button runs them.

use gpui::{
    AnyElement, AnyWindowHandle, App, AppContext as _, Context, FontWeight, Hsla, IntoElement,
    ParentElement, Render, SharedString, Size, Styled, Window, WindowBackgroundAppearance,
    WindowHandle, WindowKind, WindowOptions, div, prelude::FluentBuilder as _, px, svg,
};
use openlogi_core::binding::GestureDirection;
use openlogi_ipc::{ActionRingPresentation, GestureHint, GestureHintObservation};
use openlogi_ui::color::{self, neutral};
use tokio::sync::mpsc;
use tracing::warn;

use crate::action_feedback::text;
use crate::platform::{PointerAnchor, PointerPlacement};
use crate::windowing;

/// Room for a 64-character name on each side of the pointer before it
/// truncates.
const WIDTH: f32 = 600.0;
const HEIGHT: f32 = 204.0;
/// Height of one gesture's chip.
const CHIP: f32 = 36.0;
/// Height of the click chip under the pointer.
const CLICK_CHIP: f32 = 28.0;
/// Widest a side chip grows: half the window, less the pointer's marker.
const SIDE_CHIP: f32 = 270.0;
/// The marker at the pointer, between the side chips.
const MARKER: f32 = 14.0;
/// Window identity, distinct from the other indicators'.
const APP_ID: &str = "openlogi-gesture-hint";

/// The chips' colours, as the action indicator's: a dark pill floats over
/// whatever is on screen.
const PILL: Hsla = neutral(0.08, 0.92);
const QUIET_PILL: Hsla = neutral(0.08, 0.78);
const EDGE: Hsla = neutral(1.0, 0.10);
const TEXT: Hsla = neutral(0.96, 1.0);
const QUIET_TEXT: Hsla = neutral(0.96, 0.66);

/// The arrow that leads each swipe's text, so a chip reads as its direction
/// even where the layout is cramped. A click has none.
pub(crate) fn arrow(direction: GestureDirection) -> Option<&'static str> {
    match direction {
        GestureDirection::Up => Some("↑"),
        GestureDirection::Down => Some("↓"),
        GestureDirection::Left => Some("←"),
        GestureDirection::Right => Some("→"),
        GestureDirection::Click => None,
    }
}

/// The hint window's view: the gestures of the button being held.
pub(crate) struct GestureHintView {
    hint: GestureHint,
}

impl GestureHintView {
    fn shown(&self, direction: GestureDirection) -> Option<&ActionRingPresentation> {
        self.hint.gestures.get(&direction)
    }
}

/// One swipe's chip: its arrow, its action's icon and text.
fn chip(direction: GestureDirection, shown: &ActionRingPresentation) -> AnyElement {
    let arrow = arrow(direction).unwrap_or_default();
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(8.0))
        .max_w(px(SIDE_CHIP))
        .h(px(CHIP))
        .px(px(12.0))
        .rounded_full()
        .border_1()
        .border_color(EDGE)
        .bg(PILL)
        .text_color(TEXT)
        .child(
            div()
                .flex_none()
                .text_sm()
                .text_color(color::accent())
                .child(arrow),
        )
        .child(
            svg()
                .path(shown.icon.asset_path())
                .size(px(16.0))
                .flex_none()
                .text_color(color::accent()),
        )
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(text(shown)),
        )
        .into_any_element()
}

/// The click's chip, quieter than a swipe's: what a release without a
/// swipe runs.
fn click_chip(shown: &ActionRingPresentation) -> AnyElement {
    div()
        .flex()
        .flex_row()
        .items_center()
        .gap(px(6.0))
        .max_w(px(SIDE_CHIP))
        .h(px(CLICK_CHIP))
        .px(px(10.0))
        .rounded_full()
        .border_1()
        .border_color(EDGE)
        .bg(QUIET_PILL)
        .text_color(QUIET_TEXT)
        .text_xs()
        .child(div().flex_none().child(click_caption()))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(TEXT)
                .font_weight(FontWeight::SEMIBOLD)
                .child(text(shown)),
        )
        .into_any_element()
}

/// The caption that marks the click chip.
pub(crate) fn click_caption() -> SharedString {
    rust_i18n::t!("overlay.gesture_hint_click")
        .into_owned()
        .into()
}

/// A full-width row at `top`, its child centred.
fn row(top: f32, height: f32) -> gpui::Div {
    div()
        .absolute()
        .left_0()
        .top(px(top))
        .w(px(WIDTH))
        .h(px(height))
        .flex()
        .flex_row()
        .items_center()
        .justify_center()
}

impl Render for GestureHintView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // The window's centre is the pointer: Up above it, Down below, Left
        // and Right to either side, and the click just under it.
        let middle = (HEIGHT - CHIP) / 2.0;
        let side = |direction| {
            div()
                .flex_1()
                .flex()
                .flex_row()
                .when_some(self.shown(direction), move |side, shown| {
                    side.child(chip(direction, shown))
                })
        };
        div()
            .size_full()
            .relative()
            .when_some(self.shown(GestureDirection::Up), |hint, shown| {
                hint.child(row(0.0, CHIP).child(chip(GestureDirection::Up, shown)))
            })
            .child(
                row(middle, CHIP)
                    .gap(px(10.0))
                    .child(side(GestureDirection::Left).justify_end())
                    .child(
                        div()
                            .flex_none()
                            .size(px(MARKER))
                            .rounded_full()
                            .border_2()
                            .border_color(color::accent())
                            .bg(PILL),
                    )
                    .child(side(GestureDirection::Right).justify_start()),
            )
            .when_some(self.shown(GestureDirection::Click), |hint, shown| {
                hint.child(row(middle + CHIP + 4.0, CLICK_CHIP).child(click_chip(shown)))
            })
            .when_some(self.shown(GestureDirection::Down), |hint, shown| {
                hint.child(row(HEIGHT - CHIP, CHIP).child(chip(GestureDirection::Down, shown)))
            })
    }
}

/// Localized OS window title for the gesture hint window.
pub(crate) fn window_title() -> String {
    rust_i18n::t!("overlay.gesture_hint_window_title").into_owned()
}

/// Show each hint the agent reports, for as long as it reports it.
pub(crate) fn follow(cx: &mut App, mut observed: mpsc::UnboundedReceiver<GestureHintObservation>) {
    cx.spawn(async move |cx| {
        while let Some(observed) = observed.recv().await {
            openlogi_core::locale::activate(observed.language.as_deref());
            if observed.shown.is_some()
                && let Err(error) = cx.update(windowing::connect).await
            {
                warn!(%error, "could not connect to the display for the gesture hint");
                continue;
            }
            cx.update(|cx| present(cx, observed.shown));
        }
    })
    .detach();
}

/// Show `hint` around the pointer, or close the hint when it is `None`.
///
/// Every hold opens its hint where the pointer is then, so a hint still open
/// is closed first rather than updated where an earlier hold left it.
pub(crate) fn present(cx: &mut App, hint: Option<GestureHint>) {
    let open: Vec<WindowHandle<GestureHintView>> = cx
        .windows()
        .iter()
        .filter_map(AnyWindowHandle::downcast::<GestureHintView>)
        .collect();
    for view in open {
        let _ = view.update(cx, |_, window, _| window.remove_window());
    }
    let Some(hint) = hint else {
        return;
    };
    let size = Size::new(px(WIDTH), px(HEIGHT));
    let mut placement =
        match PointerPlacement::capture(cx, size, PointerAnchor::Centred, window_options()) {
            Ok(placement) => placement,
            Err(error) => {
                warn!(%error, "could not locate the pointer for the gesture hint");
                return;
            }
        };
    let title = window_title();
    // The shared opener remembers a compositor that refuses layer-shell, so
    // later hints go straight to the fallback surface.
    let alternatives = placement
        .openings()
        .into_iter()
        .map(|options| vec![options]);
    let opened = crate::platform::open_first(alternatives.collect(), |options| {
        let hint = hint.clone();
        let title = title.clone();
        cx.open_window(options, move |window, cx| {
            window.set_window_title(&title);
            cx.new(|_| GestureHintView { hint })
        })
    });
    let Some(handle) = opened else {
        return;
    };
    let placed = handle
        .update(cx, |_, window, cx| {
            // As for the ring: native placement resizes the window inside
            // this update, so resync GPUI's viewport and scale.
            placement.show(window).map(|()| window.bounds_changed(cx))
        })
        .and_then(std::convert::identity);
    if let Err(error) = placed {
        warn!(%error, "could not position the gesture hint window");
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
}

fn window_options() -> WindowOptions {
    WindowOptions {
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some(APP_ID.to_string()),
        ..WindowOptions::default()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use openlogi_core::binding::ActionRingIcon;

    use super::*;

    fn presentation(label: &str, literal: bool) -> ActionRingPresentation {
        ActionRingPresentation {
            label: label.into(),
            literal,
            icon: ActionRingIcon::Keyboard,
            template: None,
        }
    }

    fn hint(up: &str) -> GestureHint {
        GestureHint {
            gestures: BTreeMap::from([
                (GestureDirection::Up, presentation(up, true)),
                (
                    GestureDirection::Click,
                    presentation("Ctrl+Shift+Space", false),
                ),
            ]),
        }
    }

    #[test]
    fn each_swipe_leads_with_its_arrow_and_a_click_with_none() {
        assert_eq!(arrow(GestureDirection::Up), Some("↑"));
        assert_eq!(arrow(GestureDirection::Down), Some("↓"));
        assert_eq!(arrow(GestureDirection::Left), Some("←"));
        assert_eq!(arrow(GestureDirection::Right), Some("→"));
        assert_eq!(arrow(GestureDirection::Click), None);
    }

    /// The window title and the click caption are in the catalog; the other
    /// locales are held to the same keys by `catalog_parity`.
    #[test]
    fn the_hints_words_are_in_the_catalog() {
        for key in [
            "overlay.gesture_hint_window_title",
            "overlay.gesture_hint_click",
        ] {
            assert_ne!(rust_i18n::t!(key, locale = "en"), key);
        }
    }

    /// The hint each open window shows, by its Up label.
    fn shown(cx: &mut gpui::TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            cx.windows()
                .iter()
                .filter_map(AnyWindowHandle::downcast::<GestureHintView>)
                .filter_map(|window| {
                    window.read(cx).ok().map(|view| {
                        view.shown(GestureDirection::Up)
                            .map_or_else(String::new, |up| up.label.clone())
                    })
                })
                .collect()
        })
    }

    /// Placement needs a real display, so the window under test is opened
    /// directly; `present` then owns closing it.
    #[gpui::test]
    fn a_hint_closes_when_nothing_shows(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| present(cx, None));
        assert!(shown(cx).is_empty(), "nothing showing opens nothing");

        cx.update(|cx| {
            cx.open_window(window_options(), |_, cx| {
                cx.new(|_| GestureHintView {
                    hint: hint("Voice input"),
                })
            })
            .expect("a test window opens");
        });
        cx.run_until_parked();
        assert_eq!(shown(cx), ["Voice input"]);

        cx.update(|cx| present(cx, None));
        cx.run_until_parked();
        assert!(shown(cx).is_empty(), "nothing showing closes the window");
    }
}
