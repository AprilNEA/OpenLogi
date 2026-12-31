//! Notices: one card per notice, stacked at the bottom of the screen, telling
//! the user something the agent saw — today, that a device's battery is low.
//!
//! The agent decides what is showing and for how long
//! ([`openlogi_ipc::NoticeObservation`]); this module only draws it. The window
//! opens when the first card arrives, is replaced whenever the cards change,
//! and closes when none are left. Clicking a card dismisses it here. The agent
//! still lists it until its time is up, so [`NoticeShelf`] remembers the
//! dismissal for exactly as long as the agent does.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::rc::Rc;

use gpui::{
    App, AppContext as _, AsyncApp, Context, FontWeight, Hsla, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, SharedString, Size, StatefulInteractiveElement as _, Styled,
    Task, Window, WindowBackgroundAppearance, WindowHandle, WindowKind, WindowOptions, div,
    prelude::FluentBuilder as _, px, size, svg,
};
use openlogi_ipc::{Notice, NoticeKind};
use openlogi_ui::action_icons::LOW_BATTERY_ICON;
use openlogi_ui::color::neutral;
use tracing::warn;

use crate::backlight::BacklightView;
use crate::lock_key::LockKeyView;
use crate::platform::NoticePlacement;

/// Older notices wait out their time unseen rather than push the stack up the
/// screen.
pub(crate) const MAX_CARDS: usize = 3;
pub(crate) const CARD_WIDTH: f32 = 320.0;
pub(crate) const CARD_HEIGHT: f32 = 64.0;
pub(crate) const CARD_GAP: f32 = 8.0;
/// Keeps the cards' shadow from being cut off at the window edge.
pub(crate) const STACK_INSET: f32 = 12.0;
pub(crate) const BOTTOM_MARGIN: f32 = 48.0;
/// Distinct from the ring's so a compositor or a window rule can tell them
/// apart.
pub(crate) const NOTICE_APP_ID: &str = "openlogi-notice";

/// Like the ring, a notice floats over whatever is on screen, so it commits to
/// a dark card instead of following the OS appearance.
const CARD: Hsla = neutral(0.10, 0.94);
/// A hairline: over a dark desktop the shadow alone does not separate the card
/// from what it floats on.
const EDGE: Hsla = neutral(1.0, 0.10);
const TITLE: Hsla = neutral(0.98, 1.0);
const DETAIL: Hsla = neutral(0.78, 1.0);
/// Amber, the colour of a warning that needs no action yet.
const WARNING: Hsla = Hsla {
    h: 38.0 / 360.0,
    s: 0.92,
    l: 0.56,
    a: 1.0,
};

#[derive(Default)]
pub(crate) struct NoticeShelf {
    dismissed: BTreeSet<u64>,
    /// Includes notices beyond [`MAX_CARDS`], so a dismissal can make room for one
    /// of them without a new list.
    current: Vec<Notice>,
    showing: Vec<Notice>,
    /// A newer list and a clicked card can both replace the cards before GPUI has
    /// opened the window; replacing the task cancels the window that would show the
    /// older ones.
    opening: Option<Task<()>>,
}

impl NoticeShelf {
    /// `None` when nothing visible changed.
    pub(crate) fn observe(&mut self, notices: Vec<Notice>) -> Option<Vec<Notice>> {
        // A dismissal only has to outlive the agent's own copy of the notice.
        self.dismissed
            .retain(|id| notices.iter().any(|notice| notice.id == *id));
        self.current = notices;
        let cards = visible(&self.current, &self.dismissed);
        (cards != self.showing).then(|| self.show(cards))
    }

    /// The cards include a waiting notice that moves into the freed place.
    pub(crate) fn dismiss(&mut self, id: u64) -> Vec<Notice> {
        self.dismissed.insert(id);
        let cards = visible(&self.current, &self.dismissed);
        self.show(cards)
    }

    fn show(&mut self, cards: Vec<Notice>) -> Vec<Notice> {
        self.showing.clone_from(&cards);
        cards
    }
}

/// Oldest first.
fn visible(notices: &[Notice], dismissed: &BTreeSet<u64>) -> Vec<Notice> {
    let mut cards: Vec<Notice> = notices
        .iter()
        .filter(|notice| !dismissed.contains(&notice.id))
        .cloned()
        .collect();
    let excess = cards.len().saturating_sub(MAX_CARDS);
    cards.drain(..excess);
    cards
}

pub(crate) fn stack_size(count: usize) -> Size<Pixels> {
    let count = count.clamp(1, MAX_CARDS);
    // `count` is at most `MAX_CARDS`, so the conversion is exact.
    let cards = f32::from(u8::try_from(count).unwrap_or(u8::MAX));
    let stack_height = CARD_HEIGHT * cards + CARD_GAP * (cards - 1.0);
    size(
        px(CARD_WIDTH + 2.0 * STACK_INSET),
        px(stack_height + 2.0 * STACK_INSET),
    )
}

/// How far an indicator sits above the bottom of the usable area: level with the
/// notices, or on top of the stack while one shows on the same display. Both
/// cards are translucent, so an indicator over a notice would leave neither
/// readable.
pub(crate) fn indicator_margin(cx: &mut App) -> Pixels {
    // Notices follow the pointer; indicators open on the primary display. Wayland
    // names no primary display, and there the compositor places both.
    let primary = cx.primary_display().map(|display| display.id());
    let stack = cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<NoticeView>())
        .find_map(|notice| {
            notice
                .update(cx, |notice, window, cx| {
                    let display = window.display(cx).map(|display| display.id());
                    (primary.is_none() || display == primary)
                        .then(|| stack_size(notice.cards.len()).height)
                })
                .ok()
                .flatten()
        });
    px(BOTTOM_MARGIN) + stack.unwrap_or_default()
}

/// Where the lock-key and backlight indicators open on the primary display.
pub(crate) fn indicator_bounds(cx: &mut App, size: Size<Pixels>) -> gpui::Bounds<Pixels> {
    let margin = indicator_margin(cx);
    let origin = cx
        .primary_display()
        .map_or_else(gpui::Point::default, |display| {
            bottom_centre(display.visible_bounds(), size, margin)
        });
    gpui::Bounds::new(origin, size)
}

/// Windows places the notice in physical pixels instead (see
/// `platform/windows.rs`).
pub(crate) fn bottom_centre(
    area: gpui::Bounds<Pixels>,
    window: Size<Pixels>,
    margin: Pixels,
) -> gpui::Point<Pixels> {
    let desired = gpui::point(
        area.origin.x + (area.size.width - window.width) / 2.0,
        area.bottom() - window.height - margin,
    );
    let max = gpui::point(
        (area.right() - window.width).max(area.origin.x),
        (area.bottom() - window.height).max(area.origin.y),
    );
    desired.clamp(&area.origin, &max)
}

pub(crate) fn notice_window_options() -> WindowOptions {
    WindowOptions {
        titlebar: None,
        focus: false,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        app_id: Some(NOTICE_APP_ID.to_string()),
        ..WindowOptions::default()
    }
}

/// The charge stays apart from the name so a long name truncates without taking
/// the number — the part worth reading — with it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct NoticeText {
    pub(crate) title: SharedString,
    pub(crate) device: SharedString,
    /// Such as "15%"; `None` when the device reports only a coarse level.
    pub(crate) charge: Option<SharedString>,
}

pub(crate) fn notice_text(kind: &NoticeKind) -> NoticeText {
    match kind {
        NoticeKind::LowBattery {
            name,
            kind,
            battery,
        } => {
            let device = name
                .clone()
                .unwrap_or_else(|| rust_i18n::t!(kind.translation_key()).into_owned());
            NoticeText {
                title: rust_i18n::t!("device.low_battery").into_owned().into(),
                device: device.into(),
                charge: battery
                    .percentage
                    .map(|percentage| format!("{percentage}%").into()),
            }
        }
    }
}

pub(crate) fn window_title() -> String {
    rust_i18n::t!("overlay.notice_window_title").into_owned()
}

pub(crate) async fn open_window(
    cx: &mut AsyncApp,
    attempts: Vec<WindowOptions>,
    shelf: &Rc<RefCell<NoticeShelf>>,
    cards: &[Notice],
) -> Option<WindowHandle<NoticeView>> {
    let title = window_title();
    let alternatives = attempts.into_iter().map(|options| vec![options]);
    crate::platform::open_first(alternatives.collect(), async |options| {
        let view = NoticeView {
            cards: cards.to_vec(),
            shelf: Rc::clone(shelf),
        };
        let title = title.clone();
        cx.open_window(options, move |window, cx| {
            window.set_window_title(&title);
            cx.new(|_| view)
        })
        .await
    })
    .await
}

pub(crate) fn present(cx: &mut App, shelf: &Rc<RefCell<NoticeShelf>>, cards: Vec<Notice>) {
    close_windows::<NoticeView>(cx);
    let opening = (!cards.is_empty()).then(|| {
        let shelf = Rc::clone(shelf);
        cx.spawn(async move |cx| open_and_place(cx, &shelf, &cards).await)
    });
    shelf.borrow_mut().opening = opening;
}

async fn open_and_place(cx: &mut AsyncApp, shelf: &Rc<RefCell<NoticeShelf>>, cards: &[Notice]) {
    #[cfg_attr(
        windows,
        expect(
            unused_mut,
            reason = "only the macOS and Linux placements drain their openings"
        )
    )]
    let mut placement = match cx.update(|cx| NoticePlacement::capture(cx, stack_size(cards.len())))
    {
        Ok(placement) => placement,
        Err(error) => {
            warn!(%error, "could not locate the notice display");
            return;
        }
    };
    let Some(handle) = open_window(cx, placement.openings(), shelf, cards).await else {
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
        warn!(%error, "could not position the notice window");
        let _ = handle.update(cx, |_, window, _| window.remove_window());
    }
    // An indicator that was already up is now under the notice. Its time is
    // nearly over, and the next key press opens it above.
    cx.update(|cx| {
        if indicator_margin(cx) > px(BOTTOM_MARGIN) {
            close_windows::<LockKeyView>(cx);
            close_windows::<BacklightView>(cx);
        }
    });
}

fn close_windows<V: Render>(cx: &mut App) {
    for handle in cx.windows() {
        if let Some(window) = handle.downcast::<V>() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    }
}

pub(crate) struct NoticeView {
    cards: Vec<Notice>,
    shelf: Rc<RefCell<NoticeShelf>>,
}

impl NoticeView {
    fn card(&self, notice: &Notice) -> impl IntoElement + use<> {
        let NoticeText {
            title,
            device,
            charge,
        } = notice_text(&notice.kind);
        let id = notice.id;
        let notice_shelf = Rc::clone(&self.shelf);
        div()
            .id(("notice", id))
            .debug_selector(move || format!("notice-{id}"))
            .w(px(CARD_WIDTH))
            .h(px(CARD_HEIGHT))
            .flex()
            .flex_row()
            .items_center()
            .gap(px(12.0))
            .px(px(16.0))
            .rounded(px(14.0))
            .bg(CARD)
            .border_1()
            .border_color(EDGE)
            .shadow_lg()
            .cursor_pointer()
            .child(
                svg()
                    .path(LOW_BATTERY_ICON)
                    .size(px(24.0))
                    .flex_none()
                    .text_color(WARNING),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(TITLE)
                            .child(title),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_row()
                            .gap(px(6.0))
                            .text_xs()
                            .text_color(DETAIL)
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .debug_selector(move || format!("notice-{id}-device"))
                                    .child(device),
                            )
                            .when_some(charge, |line, charge| {
                                line.child(
                                    div()
                                        .flex_none()
                                        .debug_selector(move || format!("notice-{id}-charge"))
                                        .child(format!("· {charge}")),
                                )
                            }),
                    ),
            )
            .on_click(move |_, window, cx| {
                // This window is checked out of the app while its handler
                // runs, so close it here and redraw what is left afterwards.
                window.remove_window();
                let notice_shelf = Rc::clone(&notice_shelf);
                cx.defer(move |cx| {
                    let cards = notice_shelf.borrow_mut().dismiss(id);
                    present(cx, &notice_shelf, cards);
                });
            })
    }
}

impl Render for NoticeView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_end()
            .items_center()
            .gap(px(CARD_GAP))
            .p(px(STACK_INSET))
            .children(self.cards.iter().map(|notice| self.card(notice)))
    }
}

#[cfg(test)]
mod tests;
