//! The fork's theme layer over the upstream ring (see `.ai/` in the repository
//! root for the fork's maintenance rules).
//!
//! `Classic` is the upstream ring exactly as `super` draws it: its geometry,
//! its direction-based aiming and its clicks. The other themes paint their own
//! panel through the modules beside this one, and keep the hit-tested slots
//! they were designed with: a slot is hovered while the pointer is over it,
//! and leaving it reports the ring unhovered, so a held trigger released
//! between slots chooses nothing. Everything a theme needs from the ring view
//! — its look, its exit, its hover and its sizing — is decided here, so the
//! upstream file only carries the hooks that call into this one.

use std::time::Instant;

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, InteractiveElement, IntoElement, MouseMoveEvent,
    ParentElement, Pixels, Point, SharedString, Size, StatefulInteractiveElement as _, Styled,
    Window, div, point, prelude::FluentBuilder as _, px,
};
use openlogi_core::binding::{Action, ActionRingSize, ActionRingSlot, ActionRingTheme};
use openlogi_ipc::{ActionRingInvocation, ActionRingPresentation};

use super::{
    Geometry, Placement, RingView, clamp_window_origin, motion, obsidian, obsidian_signal,
    porcelain, skin,
};
use crate::ipc::OverlayCommand;
use crate::session;

/// The ring's edge for `theme` at `size` on a display offering `available`:
/// the design size, or less when the theme can shrink and the display is
/// shorter. Every placement path and the panel itself size the ring through
/// this one decision.
///
/// `Classic` is the upstream ring, sized by its [`Geometry`] and never
/// shrunk. The other themes are their designed size, or the display's shorter
/// side when that is smaller: a 1280×720 display at 200% is 360 logical
/// pixels tall, and a 480 px ring anchored to its top would put the bottom
/// slot off screen, so those themes scale their layout to whatever edge this
/// returns. They do not follow the ring size yet.
pub(crate) fn panel_edge(
    theme: ActionRingTheme,
    size: ActionRingSize,
    available: Size<Pixels>,
) -> Pixels {
    WindowEdge::of(theme, size).fit(available)
}

/// How large a ring's window is, before any display is known, and whether it
/// may shrink to fit one. The placement paths take this instead of a bare
/// edge so the shrink rule stays here.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct WindowEdge {
    /// The window's designed edge.
    pub(crate) design: Pixels,
    /// Whether a display shorter than [`Self::design`] shrinks the window to
    /// its shorter side.
    pub(crate) shrinks: bool,
}

impl WindowEdge {
    /// The window `invocation` opens.
    pub(crate) const fn for_invocation(invocation: &ActionRingInvocation) -> Self {
        Self::of(invocation.theme, invocation.size)
    }

    pub(crate) const fn of(theme: ActionRingTheme, size: ActionRingSize) -> Self {
        let (design, shrinks) = match theme {
            ActionRingTheme::Classic => (Geometry::of(size).window, false),
            ActionRingTheme::InMotion => (skin::DESIGN_EDGE, true),
            ActionRingTheme::Obsidian => (obsidian::DESIGN_EDGE, true),
            ActionRingTheme::Porcelain => (porcelain::DESIGN_EDGE, true),
            ActionRingTheme::ObsidianSignal => (obsidian_signal::DESIGN_EDGE, true),
        };
        Self {
            design: px(design),
            shrinks,
        }
    }

    /// The edge on a display offering `available`.
    pub(crate) fn fit(self, available: Size<Pixels>) -> Pixels {
        if self.shrinks {
            self.design.min(available.width.min(available.height))
        } else {
            self.design
        }
    }
}

/// How a ring looks, with the state that look needs: nothing for the upstream
/// ring, the motion clocks for the animated themes. A classic ring cannot be
/// mid-exit, so the type says so instead of a flag that is always off.
pub(super) enum RingLook {
    Classic,
    InMotion(skin::Motion),
    Obsidian(obsidian::Motion),
    Porcelain(porcelain::Motion),
    ObsidianSignal(obsidian_signal::Motion),
}

impl From<ActionRingTheme> for RingLook {
    fn from(theme: ActionRingTheme) -> Self {
        match theme {
            ActionRingTheme::Classic => Self::Classic,
            ActionRingTheme::InMotion => Self::InMotion(skin::Motion::default()),
            ActionRingTheme::Obsidian => Self::Obsidian(obsidian::Motion::default()),
            ActionRingTheme::Porcelain => Self::Porcelain(porcelain::Motion::default()),
            ActionRingTheme::ObsidianSignal => {
                Self::ObsidianSignal(obsidian_signal::Motion::default())
            }
        }
    }
}

impl RingLook {
    /// Whether this is the upstream ring, which `super` draws itself.
    pub(super) const fn is_classic(&self) -> bool {
        matches!(self, Self::Classic)
    }

    /// Whether the exit animation is already playing.
    const fn is_closing(&self) -> bool {
        match self {
            Self::Classic => false,
            Self::InMotion(motion) => motion.is_closing(),
            Self::Obsidian(motion) => motion.is_closing(),
            Self::Porcelain(motion) => motion.is_closing(),
            Self::ObsidianSignal(motion) => motion.is_closing(),
        }
    }

    /// Take a click on `slot` as the ring's choice: false once the exit is
    /// playing, so neither a second click nor one after a cancel changes
    /// what the ring shows, since its command would not be sent.
    fn choose(&mut self, slot: ActionRingSlot, now: Instant) -> bool {
        if self.is_closing() {
            return false;
        }
        match self {
            Self::Classic | Self::InMotion(_) => {}
            Self::Obsidian(motion) => motion.commit(slot, now),
            Self::Porcelain(motion) => motion.commit(slot, now),
            Self::ObsidianSignal(motion) => motion.commit(slot, now),
        }
        true
    }

    /// Start the exit of a look that has one: `None` for a look that goes at
    /// once, `Some(false)` when the exit is already playing.
    fn begin_close(&mut self, now: Instant) -> Option<bool> {
        match self {
            Self::Classic => None,
            Self::InMotion(motion) => Some(motion.begin_close(now)),
            Self::Obsidian(motion) => Some(motion.begin_close(now)),
            Self::Porcelain(motion) => Some(motion.begin_close(now)),
            Self::ObsidianSignal(motion) => Some(motion.begin_close(now)),
        }
    }
}

/// The caption a slot shows for `presentation`.
///
/// User-authored labels render verbatim: passing them through the
/// localization table would translate any label that happens to collide
/// with a known key ("Copy" would become "Copier" under fr).
pub(super) fn slot_caption(presentation: &ActionRingPresentation) -> SharedString {
    let label = if presentation.literal {
        presentation.label.clone()
    } else if let Some(key) = Action::translation_key_for_label(&presentation.label) {
        rust_i18n::t!(key).into_owned()
    } else {
        presentation.label.clone()
    };
    SharedString::from(label)
}

impl RingView {
    /// Whether the exit animation is already playing.
    pub(crate) const fn is_closing(&self) -> bool {
        self.look.is_closing()
    }

    /// Send the ring's final command once and close every window of the
    /// session. An animated ring with motion on plays its exit first and
    /// closes itself when that ends; the others go at once, so no invisible
    /// window stays to swallow a click.
    pub(super) fn close(
        &mut self,
        command: OverlayCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.invocation.session_id;
        let exit = if cx.reduce_motion() {
            None
        } else {
            self.look.begin_close(Instant::now())
        };
        match exit {
            Some(false) => {}
            Some(true) => {
                let _ = self.commands.send(command);
                session::close_ring_windows(cx, session_id);
                cx.notify();
                cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(motion::EXIT).await;
                    let _ = this.update(cx, |_, cx| {
                        let id = cx.entity_id();
                        cx.with_window(id, |window, cx| {
                            session::dismiss_from_window(cx, window, session_id);
                        });
                    });
                })
                .detach();
            }
            None => {
                let _ = self.commands.send(command);
                session::dismiss_from_window(cx, window, session_id);
            }
        }
    }

    /// A theme's slot clicked: activate it and play the exit, unless the
    /// ring is already closing.
    pub(super) fn choose(
        &mut self,
        slot: ActionRingSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.look.choose(slot, Instant::now()) {
            let session_id = self.invocation.session_id;
            self.close(OverlayCommand::Activate { session_id, slot }, window, cx);
        }
    }

    /// A theme's slot reporting the pointer entering (`hovered`) or leaving
    /// it. Leaving the hovered slot reports the ring unhovered, so a held
    /// trigger released there chooses nothing. A ring that is closing keeps
    /// the slot it had.
    pub(super) fn hover_slot(
        &mut self,
        slot: ActionRingSlot,
        hovered: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_closing() {
            return;
        }
        let next = if hovered {
            Some(slot)
        } else if self.hovered == Some(slot) {
            None
        } else {
            return;
        };
        if self.hover(next) {
            cx.notify();
        }
    }

    /// The hovered slot's caption, if any slot is hovered.
    pub(super) fn hovered_caption(&self) -> Option<SharedString> {
        self.hovered
            .and_then(|slot| self.invocation.slots.get(&slot))
            .map(slot_caption)
    }

    /// Render a themed ring: the theme's panel at the pointer, a background
    /// click that cancels through the theme's exit, and the upstream ring's
    /// right click that closes without an action.
    pub(super) fn render_themed(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session_id = self.invocation.session_id;
        let placement = self.placement;
        let center = self
            .pointer
            .read(cx)
            .center_in(window.window_handle().window_id());
        let viewport = window.viewport_size();
        let edge = panel_edge(self.invocation.theme, self.invocation.size, viewport);
        // An animated look advances its clocks in the one arm that holds it
        // and hands back the frame its panel draws from, so no panel has to
        // match the look again.
        let now = Instant::now();
        let reduce = cx.reduce_motion();
        let hovered = self.hovered;
        let panel = themed_panel_origin(edge, placement, center, viewport).map(|origin| {
            let panel = match &mut self.look {
                RingLook::Classic => unreachable!("the upstream ring draws Classic"),
                RingLook::InMotion(motion) => {
                    let frame = motion.frame(hovered, now, reduce);
                    self.skinned_panel(frame, edge, cx).into_any_element()
                }
                RingLook::Obsidian(motion) => {
                    let pointer = window.mouse_position() - origin;
                    let frame = motion.frame(hovered, pointer, edge, now, reduce);
                    self.obsidian_panel(&frame, edge, cx).into_any_element()
                }
                RingLook::Porcelain(motion) => {
                    let frame = motion.frame(hovered, now, reduce);
                    self.porcelain_panel(frame, edge, cx).into_any_element()
                }
                RingLook::ObsidianSignal(motion) => {
                    let frame = motion.frame(hovered, now, reduce);
                    self.obsidian_signal_panel(frame, edge, cx)
                        .into_any_element()
                }
            };
            div().absolute().left(origin.x).top(origin.y).child(panel)
        });
        let cancel_commands = self.commands.clone();

        div()
            .id("ring-root")
            .relative()
            .size_full()
            .when(matches!(placement, Placement::AtPointer), |root| {
                root.on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                    let heard_in = window.window_handle().window_id();
                    this.pointer.update(cx, |pointer, cx| {
                        if pointer.hear(heard_in, event.position) {
                            cx.notify();
                        }
                    });
                }))
            })
            .children(panel)
            .on_click(cx.listener(move |this, _, window, cx| {
                this.close(OverlayCommand::Cancel { session_id }, window, cx);
            }))
            .on_aux_click(move |event: &ClickEvent, window, cx| {
                if !event.is_right_click() {
                    return;
                }
                let _ = cancel_commands.send(OverlayCommand::Cancel { session_id });
                session::dismiss_from_window(cx, window, session_id);
            })
            .into_any_element()
    }
}

/// Top-left of a themed panel `edge` across within its window, or nothing
/// while this window does not draw it.
///
/// `center` is where this window heard the pointer, if it draws the panel.
/// `viewport` is the pointer's space. Display bounds are logical pixels and
/// disagree with it under fractional scaling, so the clamp cannot use them.
fn themed_panel_origin(
    edge: Pixels,
    placement: Placement,
    center: Option<Point<Pixels>>,
    viewport: Size<Pixels>,
) -> Option<Point<Pixels>> {
    let center = match placement {
        Placement::Window => return Some(Point::default()),
        Placement::AtPointer => center?,
    };
    let size = Size::new(edge, edge);
    Some(clamp_window_origin(
        point(center.x - size.width / 2.0, center.y - size.height / 2.0),
        size,
        Bounds::new(Point::default(), viewport),
    ))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::Arc;

    use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext, WindowHandle};
    use openlogi_core::binding::ActionRingIcon;
    use tokio::sync::mpsc;

    use super::super::RingPointer;
    use super::*;
    use crate::session::ClickAwaySession;

    /// Every theme the fork adds over the upstream ring.
    const THEMED: [ActionRingTheme; 4] = [
        ActionRingTheme::InMotion,
        ActionRingTheme::Obsidian,
        ActionRingTheme::Porcelain,
        ActionRingTheme::ObsidianSignal,
    ];

    fn panel(theme: ActionRingTheme, available: Size<Pixels>) -> Pixels {
        panel_edge(theme, ActionRingSize::Medium, available)
    }

    #[test]
    fn a_window_sized_ring_fills_its_window() {
        for theme in THEMED {
            let edge = WindowEdge::of(theme, ActionRingSize::Medium).design;
            assert_eq!(
                themed_panel_origin(edge, Placement::Window, None, Size::new(edge, edge)),
                Some(Point::default())
            );
        }
    }

    #[test]
    fn classic_is_the_upstream_ring_at_every_size() {
        for size in ActionRingSize::ALL {
            let tiny = Size::new(px(200.0), px(100.0));
            assert_eq!(
                panel_edge(ActionRingTheme::Classic, size, tiny),
                px(Geometry::of(size).window),
                "{size:?}: Classic never shrinks"
            );
        }
    }

    #[test]
    fn each_theme_sizes_the_ring_its_own_way() {
        let wide = Size::new(px(1920.0), px(1080.0));
        assert_eq!(panel(ActionRingTheme::Classic, wide), px(360.0));
        assert_eq!(panel(ActionRingTheme::InMotion, wide), px(480.0));
        assert_eq!(panel(ActionRingTheme::Obsidian, wide), px(440.0));
        assert_eq!(panel(ActionRingTheme::Porcelain, wide), px(400.0));
        assert_eq!(panel(ActionRingTheme::ObsidianSignal, wide), px(400.0));
        // 1280×720 at 200%: the themes shrink to the 360 px display.
        let short = Size::new(px(640.0), px(360.0));
        for theme in THEMED {
            assert_eq!(panel(theme, short), px(360.0), "{theme:?}");
        }
        let tiny = Size::new(px(200.0), px(100.0));
        for theme in THEMED {
            assert_eq!(panel(theme, tiny), px(100.0), "{theme:?}");
        }
        assert_eq!(panel(ActionRingTheme::Classic, tiny), px(360.0));
    }

    #[test]
    fn a_display_sized_ring_draws_nothing_until_the_pointer_is_known() {
        assert_eq!(
            themed_panel_origin(
                px(480.0),
                Placement::AtPointer,
                None,
                Size::new(px(1920.0), px(1080.0))
            ),
            None
        );
    }

    #[test]
    fn a_display_sized_ring_centers_on_the_pointer() {
        assert_eq!(
            themed_panel_origin(
                px(480.0),
                Placement::AtPointer,
                Some(point(px(900.0), px(500.0))),
                Size::new(px(1920.0), px(1080.0))
            ),
            Some(point(px(660.0), px(260.0)))
        );
    }

    #[test]
    fn a_display_sized_ring_stays_whole_against_an_edge() {
        assert_eq!(
            themed_panel_origin(
                px(480.0),
                Placement::AtPointer,
                Some(point(px(4.0), px(1076.0))),
                Size::new(px(1920.0), px(1080.0))
            ),
            Some(point(px(0.0), px(600.0)))
        );
    }

    #[test]
    fn a_display_shorter_than_the_ring_shrinks_the_panel_to_its_short_side() {
        // 1280×720 at 200%: 640×360 logical. The panel becomes 360 px and
        // sits flush with the top and bottom edges instead of overhanging.
        let viewport = Size::new(px(640.0), px(360.0));
        let edge = panel(ActionRingTheme::InMotion, viewport);
        assert_eq!(edge, px(360.0));
        assert_eq!(
            themed_panel_origin(
                edge,
                Placement::AtPointer,
                Some(point(px(320.0), px(180.0))),
                viewport
            ),
            Some(point(px(140.0), px(0.0)))
        );
        assert_eq!(
            panel(ActionRingTheme::InMotion, Size::new(px(1920.0), px(1080.0))),
            px(skin::DESIGN_EDGE),
            "a display taller than the ring leaves it at full size"
        );
    }

    #[test]
    fn every_look_decides_its_own_closing_once() {
        let now = Instant::now();
        for theme in THEMED {
            let mut look = RingLook::from(theme);
            assert!(!look.is_closing(), "{theme:?} opens with no exit playing");
            assert_eq!(
                look.begin_close(now),
                Some(true),
                "{theme:?} plays its exit"
            );
            assert!(look.is_closing());
            assert_eq!(
                look.begin_close(now),
                Some(false),
                "{theme:?} does not restart an exit that is playing"
            );
        }
        let mut classic = RingLook::from(ActionRingTheme::Classic);
        assert_eq!(
            classic.begin_close(now),
            None,
            "the upstream ring goes at once"
        );
        assert!(!classic.is_closing());
    }

    #[test]
    fn a_closing_look_refuses_another_choice() {
        let now = Instant::now();
        for theme in THEMED {
            let mut chosen = RingLook::from(theme);
            assert!(chosen.choose(ActionRingSlot::Top, now), "{theme:?}");
            chosen.begin_close(now);
            assert!(
                !chosen.choose(ActionRingSlot::Left, now),
                "{theme:?}: a second click during the exit changes nothing"
            );
            let mut cancelled = RingLook::from(theme);
            cancelled.begin_close(now);
            assert!(
                !cancelled.choose(ActionRingSlot::Top, now),
                "{theme:?}: a click after a cancel changes nothing"
            );
        }
    }

    fn invocation(theme: ActionRingTheme) -> ActionRingInvocation {
        ActionRingInvocation {
            session_id: 7,
            slots: [(
                ActionRingSlot::Top,
                ActionRingPresentation {
                    label: "Copy".to_string(),
                    literal: true,
                    icon: ActionRingIcon::Copy,
                },
            )]
            .into(),
            language: None,
            size: ActionRingSize::Medium,
            theme,
        }
    }

    /// Where the `Top` slot's centre lands when the panel centres on `center`
    /// well away from every edge.
    fn top_slot_at(theme: ActionRingTheme, center: Point<Pixels>) -> Point<Pixels> {
        let (x, y) = match theme {
            ActionRingTheme::Classic => unreachable!("the upstream tests cover Classic"),
            ActionRingTheme::InMotion => skin::slot_center(ActionRingSlot::Top),
            ActionRingTheme::Obsidian => obsidian::slot_center(ActionRingSlot::Top),
            ActionRingTheme::Porcelain => porcelain::slot_center(ActionRingSlot::Top),
            ActionRingTheme::ObsidianSignal => obsidian_signal::slot_center(ActionRingSlot::Top),
        };
        let half = WindowEdge::of(theme, ActionRingSize::Medium).design / 2.0;
        point(center.x - half + px(x), center.y - half + px(y))
    }

    #[gpui::test]
    fn an_in_motion_ring_window_that_loses_the_pointer_stops_drawing_and_hovering(
        cx: &mut TestAppContext,
    ) {
        loses_the_pointer(ActionRingTheme::InMotion, cx);
    }

    #[gpui::test]
    fn an_obsidian_ring_hovers_like_the_in_motion_one(cx: &mut TestAppContext) {
        loses_the_pointer(ActionRingTheme::Obsidian, cx);
    }

    #[gpui::test]
    fn a_porcelain_ring_hovers_like_the_in_motion_one(cx: &mut TestAppContext) {
        loses_the_pointer(ActionRingTheme::Porcelain, cx);
    }

    #[gpui::test]
    fn an_obsidian_signal_ring_hovers_like_the_in_motion_one(cx: &mut TestAppContext) {
        loses_the_pointer(ActionRingTheme::ObsidianSignal, cx);
    }

    fn loses_the_pointer(theme: ActionRingTheme, cx: &mut TestAppContext) {
        let live = Arc::new(ClickAwaySession::new());
        let (commands, mut sent) = mpsc::unbounded_channel();
        let pointer = cx.new(|_| RingPointer::default());
        let open = |cx: &mut TestAppContext| -> WindowHandle<RingView> {
            let (commands, pointer, live) = (commands.clone(), pointer.clone(), Arc::clone(&live));
            cx.add_window(move |window, cx| {
                RingView::new(
                    invocation(theme),
                    commands,
                    &live,
                    Placement::AtPointer,
                    pointer,
                    window,
                    cx,
                )
            })
        };
        let below = open(cx);
        let above = open(cx);
        let center = point(px(600.0), px(500.0));
        let below_view = below.update(cx, |_, _, cx| cx.entity()).unwrap();
        let below_redraws = Rc::new(Cell::new(0_u32));
        cx.update(|cx| {
            let redraws = Rc::clone(&below_redraws);
            cx.observe(&below_view, move |_, _| redraws.set(redraws.get() + 1))
                .detach();
        });

        let mut below_cx = VisualTestContext::from_window(below.into(), cx);
        below_cx.simulate_mouse_move(center, None, Modifiers::default());
        below_cx.simulate_mouse_move(top_slot_at(theme, center), None, Modifiers::default());
        assert_eq!(
            below.read_with(cx, |view, _| view.hovered).unwrap(),
            Some(ActionRingSlot::Top),
            "the window that heard the pointer draws the panel"
        );
        assert!(matches!(
            sent.try_recv(),
            Ok(OverlayCommand::Hover {
                session_id: 7,
                slot: Some(ActionRingSlot::Top)
            })
        ));

        let mut above_cx = VisualTestContext::from_window(above.into(), cx);
        let redraws_before = below_redraws.get();
        above_cx.simulate_mouse_move(center, None, Modifiers::default());
        let below_id = below.window_id();
        let above_id = above.window_id();
        assert_eq!(
            pointer.read_with(cx, |pointer, _| pointer.center_in(below_id)),
            None
        );
        assert_eq!(
            pointer.read_with(cx, |pointer, _| pointer.center_in(above_id)),
            Some(center)
        );
        assert_eq!(
            below.read_with(cx, |view, _| view.hovered).unwrap(),
            None,
            "the covered window no longer has a slot under the pointer"
        );
        assert!(
            below_redraws.get() > redraws_before,
            "the covered window redraws without its panel"
        );

        above_cx.simulate_mouse_move(top_slot_at(theme, center), None, Modifiers::default());
        assert_eq!(
            above.read_with(cx, |view, _| view.hovered).unwrap(),
            Some(ActionRingSlot::Top),
            "the window on top draws a working panel"
        );
    }

    #[gpui::test]
    fn leaving_a_themed_slot_reports_the_ring_unhovered(cx: &mut TestAppContext) {
        let live = Arc::new(ClickAwaySession::new());
        let (commands, mut sent) = mpsc::unbounded_channel();
        let pointer = cx.new(|_| RingPointer::default());
        let ring = cx.add_window(move |window, cx| {
            RingView::new(
                invocation(ActionRingTheme::InMotion),
                commands,
                &live,
                Placement::AtPointer,
                pointer,
                window,
                cx,
            )
        });
        let center = point(px(600.0), px(500.0));
        let mut ring_cx = VisualTestContext::from_window(ring.into(), cx);
        ring_cx.simulate_mouse_move(center, None, Modifiers::default());
        ring_cx.simulate_mouse_move(
            top_slot_at(ActionRingTheme::InMotion, center),
            None,
            Modifiers::default(),
        );
        ring_cx.simulate_mouse_move(center, None, Modifiers::default());
        let hovers: Vec<_> = std::iter::from_fn(|| sent.try_recv().ok())
            .filter_map(|command| match command {
                OverlayCommand::Hover { slot, .. } => Some(slot),
                _ => None,
            })
            .collect();
        assert_eq!(hovers, [Some(ActionRingSlot::Top), None]);
    }
}
