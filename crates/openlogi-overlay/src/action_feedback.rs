//! Compact transient action indicator: what a mouse button or gesture just
//! ran, shown beside the pointer.
//!
//! The agent decides what shows and for how long
//! ([`openlogi_ipc::ActionFeedbackObservation`]); this module only draws it.
//! The window opens with the first action, shows each later action in place,
//! and closes when the agent reports nothing showing.

use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, FontWeight, Hsla, IntoElement, ParentElement,
    Render, SharedString, Size, Styled, Window, WindowBackgroundAppearance, WindowHandle,
    WindowKind, WindowOptions, div, px, svg,
};
use openlogi_ipc::ActionFeedbackObservation;
use openlogi_ipc::ActionRingPresentation;
use openlogi_ui::color::{self, neutral};
use tokio::sync::mpsc;
use tracing::warn;

use crate::platform::{PointerAnchor, PointerPlacement};
use crate::windowing;

/// Wide enough for a 64-character name to read before it truncates.
const WIDTH: f32 = 280.0;
const HEIGHT: f32 = 40.0;
/// Window identity, distinct from the other indicators' so a compositor or a
/// window rule can tell them apart.
const APP_ID: &str = "openlogi-action-feedback";

/// The pill's colours. Like the ring, it floats over whatever is on screen,
/// so it commits to a dark pill instead of following the OS appearance.
const PILL: Hsla = neutral(0.08, 0.92);
const EDGE: Hsla = neutral(1.0, 0.10);
const TEXT: Hsla = neutral(0.96, 1.0);

/// The text the overlay paints for `shown`, wherever it names an action: in
/// the ring, the action indicator and the gesture hint
/// ([`ActionRingPresentation::text`] against this binary's catalog).
pub(crate) fn text(shown: &ActionRingPresentation) -> SharedString {
    shown.text(|key| rust_i18n::t!(key).into_owned()).into()
}

/// The indicator window's view: the latest action the agent is showing.
pub(crate) struct ActionFeedbackView {
    shown: ActionRingPresentation,
}

impl Render for ActionFeedbackView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        // The window is as wide as the longest pill; a short one sits centred
        // in it, so the pill stays over the pointer whatever its length.
        div()
            .size_full()
            .flex()
            .justify_center()
            .items_center()
            .child(
                div()
                    .flex()
                    .flex_row()
                    .items_center()
                    .gap(px(8.0))
                    .max_w(px(WIDTH))
                    .h(px(HEIGHT - 4.0))
                    .px(px(14.0))
                    .rounded_full()
                    .border_1()
                    .border_color(EDGE)
                    .bg(PILL)
                    .text_color(TEXT)
                    .child(
                        svg()
                            .path(self.shown.icon.asset_path())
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
                            .child(text(&self.shown)),
                    ),
            )
    }
}

/// Localized OS window title for the action indicator window.
pub(crate) fn window_title() -> String {
    rust_i18n::t!("overlay.action_feedback_window_title").into_owned()
}

/// Show each action the agent reports, for as long as it reports it. The
/// agent's timer is the indicator's only clock, as for the lock-key indicator.
pub(crate) fn follow(
    cx: &mut App,
    mut observed: mpsc::UnboundedReceiver<ActionFeedbackObservation>,
) {
    cx.spawn(async move |cx| {
        while let Some(observed) = observed.recv().await {
            openlogi_core::locale::activate(observed.language.as_deref());
            if observed.shown.is_some()
                && let Err(error) = cx.update(windowing::connect).await
            {
                warn!(%error, "could not connect to the display for the action indicator");
                continue;
            }
            cx.update(|cx| present(cx, observed.shown));
        }
    })
    .detach();
}

/// Show `shown` beside the pointer, or close the indicator when it is `None`.
///
/// An action while the window is open replaces its text in place, so presses
/// in quick succession do not flash the window closed and open again; the
/// window stays where the first one put it.
pub(crate) fn present(cx: &mut App, shown: Option<ActionRingPresentation>) {
    let open: Vec<WindowHandle<ActionFeedbackView>> = cx
        .windows()
        .iter()
        .filter_map(AnyWindowHandle::downcast::<ActionFeedbackView>)
        .collect();
    let Some(shown) = shown else {
        for view in open {
            let _ = view.update(cx, |_, window, _| window.remove_window());
        }
        return;
    };
    let title = window_title();
    if !open.is_empty() {
        for view in open {
            let _ = view.update(cx, |view, window, cx| {
                window.set_window_title(&title);
                view.shown = shown.clone();
                cx.notify();
            });
        }
        return;
    }
    let size = Size::new(px(WIDTH), px(HEIGHT));
    let mut placement =
        match PointerPlacement::capture(cx, size, PointerAnchor::Above, window_options()) {
            Ok(placement) => placement,
            Err(error) => {
                warn!(%error, "could not locate the pointer for the action indicator");
                return;
            }
        };
    // The shared opener remembers a compositor that refuses layer-shell, so
    // later actions go straight to the fallback surface.
    let alternatives = placement
        .openings()
        .into_iter()
        .map(|options| vec![options]);
    let opened = crate::platform::open_first(alternatives.collect(), |options| {
        let shown = shown.clone();
        let title = title.clone();
        cx.open_window(options, move |window, cx| {
            window.set_window_title(&title);
            cx.new(|_| ActionFeedbackView { shown })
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
        warn!(%error, "could not position the action indicator window");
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
    use openlogi_core::binding::{Action, ActionRingIcon};

    use super::*;

    fn presentation(label: &str, literal: bool) -> ActionRingPresentation {
        ActionRingPresentation {
            label: label.into(),
            literal,
            icon: ActionRingIcon::Keyboard,
            template: None,
        }
    }

    #[test]
    fn a_name_shows_verbatim_a_catalog_label_translated_and_a_chord_as_is() {
        // A user's name never goes through the catalog, even one that
        // matches a catalog label.
        let copy = Action::Copy.label();
        assert_eq!(text(&presentation(&copy, true)).as_ref(), copy);
        assert_eq!(
            text(&presentation("Ctrl+Shift+Space", false)).as_ref(),
            "Ctrl+Shift+Space"
        );
        // A catalog label is looked up, and the catalog translates it. Read
        // with an explicit locale: the process-wide one is shared by tests.
        let key = Action::translation_key_for_label(&copy).expect("Copy is in the catalog");
        assert_ne!(rust_i18n::t!(key, locale = "fr"), copy);
    }

    /// A label with an argument reads in the overlay's language too, its
    /// argument filled in, in every window that names an action.
    #[test]
    fn a_label_with_an_argument_reads_in_the_overlays_language() {
        use openlogi_core::binding::{ApplicationTarget, WorkflowStep};

        let ukrainian = |action: &Action| {
            ActionRingPresentation {
                label: action.label(),
                literal: false,
                icon: ActionRingIcon::Keyboard,
                template: action.label_template(),
            }
            .text(|key| rust_i18n::t!(key, locale = "uk").into_owned())
        };
        assert_eq!(ukrainian(&Action::SetDpiPreset(0)), "Пресет DPI 1");
        assert_eq!(
            ukrainian(&Action::TypeText("hello".into())),
            "Ввести «hello»"
        );
        assert_eq!(
            ukrainian(&Action::OpenApplication(
                ApplicationTarget::new("/Applications/Downloads", "Downloads").expect("a target")
            )),
            "Відкрити Downloads"
        );
        assert_eq!(
            ukrainian(&Action::Workflow(vec![
                WorkflowStep::Delay { millis: 1 },
                WorkflowStep::Delay { millis: 2 },
            ])),
            "Сценарій (кроків: 2)"
        );
    }

    /// The window title is in the catalog; the other locales are held to the
    /// same keys by `catalog_parity`.
    #[test]
    fn the_window_title_is_in_the_catalog() {
        let key = "overlay.action_feedback_window_title";
        assert_ne!(rust_i18n::t!(key, locale = "en"), key);
    }

    /// The label each open indicator window shows.
    fn shown(cx: &mut gpui::TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            cx.windows()
                .iter()
                .filter_map(AnyWindowHandle::downcast::<ActionFeedbackView>)
                .filter_map(|window| window.read(cx).ok().map(|view| view.shown.label.clone()))
                .collect()
        })
    }

    /// Placement needs a real display, so the window under test is opened
    /// directly; `present` then owns showing in place and closing.
    #[gpui::test]
    fn an_open_window_shows_each_action_in_place_until_nothing_shows(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| present(cx, None));
        assert!(shown(cx).is_empty(), "nothing showing opens nothing");

        cx.update(|cx| {
            cx.open_window(window_options(), |_, cx| {
                cx.new(|_| ActionFeedbackView {
                    shown: presentation("Voice input", true),
                })
            })
            .expect("a test window opens");
        });
        assert_eq!(shown(cx), ["Voice input"]);

        cx.update(|cx| present(cx, Some(presentation("Ctrl+Shift+Space", false))));
        cx.run_until_parked();
        assert_eq!(
            shown(cx),
            ["Ctrl+Shift+Space"],
            "the open window shows the newer action, without a second window"
        );

        cx.update(|cx| present(cx, None));
        cx.run_until_parked();
        assert!(shown(cx).is_empty(), "nothing showing closes the window");
    }
}
