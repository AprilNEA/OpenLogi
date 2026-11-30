//! Drag-and-drop rearranging in the ring preview: the slot being dragged, the
//! invisible zone that reads which slot or gap the cursor points at, and the
//! preview of where a drop there lands.

use gpui::{
    App, Context, Div, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, Stateful, Styled as _, Window, div, px, svg,
};
use gpui_kit::component::ActiveTheme as _;
use openlogi_core::binding::{ActionRingDrop, ActionRingLayout, ActionRingSlot};

use super::{ActionRingPanel, HALF_TURN, PREVIEW_SIZE, PREVIEW_SLOT_SIZE, entry_caption};
use crate::state::{ActionRingSource, AppState};
use crate::ui::theme::{self, Palette, Typography as _};

/// Radius of the hub where nothing lands. Releasing there leaves the ring as
/// it was, as releasing over the real ring's hub cancels it; it reaches a
/// little past the cancel icon so the hint drawn there stays a safe place.
const HUB_RADIUS: f32 = 36.0;

/// Share of each eighth of a turn that drops onto its slot; the rest,
/// split either side, inserts into the gaps. Swaps are the common drop, so
/// they get the wider arc.
const SLOT_SHARE: f32 = 0.6;

/// How far past a boundary, in eighths of a turn, the cursor must go before
/// the hover leaves its target, so a cursor resting on a boundary does not
/// flicker the preview between two layouts.
const HYSTERESIS: f32 = 0.06;

/// Widest the drop hint grows before it wraps. Two lines of this width still
/// clear the slots around the hub it sits in.
const DROP_HINT_MAX_W: f32 = 148.0;

/// A populated slot being dragged across the preview.
#[derive(Clone)]
pub(super) struct DraggedRingSlot {
    pub(super) slot: ActionRingSlot,
    pub(super) icon_path: &'static str,
    pub(super) pal: Palette,
}

impl Render for DraggedRingSlot {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size(px(PREVIEW_SLOT_SIZE))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_2()
            .border_color(theme::accent())
            .bg(self.pal.control)
            .opacity(0.85)
            .shadow_md()
            .child(
                svg()
                    .path(self.icon_path)
                    .size(px(20.0))
                    .text_color(self.pal.text_primary),
            )
    }
}

/// The drag in progress: the slot it lifted, and the target under the cursor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RingDrag {
    pub(super) from: ActionRingSlot,
    pub(super) over: Option<ActionRingDrop>,
}

impl RingDrag {
    pub(super) const fn lifted(from: ActionRingSlot) -> Self {
        Self { from, over: None }
    }
}

/// A drag in flight: where it is, and the layout it lifted from, so a
/// drop cannot land on a layout saved elsewhere since.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LiftedRing {
    pub(super) source: ActionRingSource,
    pub(super) drag: RingDrag,
}

impl ActionRingPanel {
    /// Follow the cursor at `offset` from the ring's centre, or outside the
    /// ring preview altogether.
    fn track_drop(&mut self, offset: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let Some(lifted) = self.drag.as_mut() else {
            return;
        };
        let over = offset.and_then(|(x, y)| drop_at(x, y, lifted.drag.over));
        if over == lifted.drag.over {
            return;
        }
        lifted.drag.over = over;
        cx.notify();
    }
}

/// Where a drop with the cursor at `(x, y)` from the ring's centre lands,
/// down-pointing Y. Every direction out of the hub points at a slot or the
/// gap beside one, however far out, so a drop needs no aim. The hovered
/// target holds on a little past its boundary.
pub(super) fn drop_at(x: f32, y: f32, hovered: Option<ActionRingDrop>) -> Option<ActionRingDrop> {
    if x.hypot(y) < HUB_RADIUS {
        return None;
    }
    let turn = 2.0 * HALF_TURN;
    let eighths = (x.atan2(-y) / std::f32::consts::FRAC_PI_4).rem_euclid(turn);
    let reach = |target: ActionRingDrop| {
        let (centre, half_width) = match target {
            ActionRingDrop::Onto(slot) => (slot.eighths(), SLOT_SHARE / 2.0),
            ActionRingDrop::After(slot) => (slot.eighths() + 0.5, (1.0 - SLOT_SHARE) / 2.0),
        };
        ((eighths - centre + HALF_TURN).rem_euclid(turn) - HALF_TURN).abs() - half_width
    };
    if let Some(hovered) = hovered.filter(|&hovered| reach(hovered) <= HYSTERESIS) {
        return Some(hovered);
    }
    ActionRingSlot::ALL
        .into_iter()
        .flat_map(|slot| [ActionRingDrop::Onto(slot), ActionRingDrop::After(slot)])
        .find(|&target| reach(target) <= 0.0)
}

/// What the preview shows while the cursor is over a target that would
/// change the layout: where each slot's entry would go, the dragged action
/// included, and a line saying which kind of drop it is.
pub(super) struct DropPreview {
    from: ActionRingSlot,
    target: ActionRingDrop,
    pub(super) hint: SharedString,
}

impl DropPreview {
    pub(super) fn new(layout: &ActionRingLayout, drag: RingDrag) -> Option<Self> {
        let target = drag.over?;
        layout.moved(drag.from, target)?;
        let swapped_with = match target {
            ActionRingDrop::Onto(slot) => layout.slots.get(&slot),
            ActionRingDrop::After(_) => None,
        };
        let hint = swapped_with.map_or_else(
            || tr!("action_ring.drop_move_here"),
            |entry| tr!("action_ring.drop_swap_with", name => entry_caption(entry).to_string()),
        );
        Some(Self {
            from: drag.from,
            target,
            hint,
        })
    }

    /// The slot that `slot`'s entry moves to if the drop lands.
    pub(super) fn destination(&self, slot: ActionRingSlot) -> ActionRingSlot {
        self.target.destination(self.from, slot)
    }
}

/// The drop hint, centred in the ring's hub in place of the cancel icon, so
/// it never sits under the cursor or the dragged action, nor runs off the
/// preview beside an edge slot.
pub(super) fn drop_hint(hint: SharedString, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    div()
        .absolute()
        .left_0()
        .top_0()
        .size(px(PREVIEW_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .debug_selector(|| "ring-drop-hint".to_owned())
                .max_w(px(DROP_HINT_MAX_W))
                .px_2()
                .py_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.tokens.popover)
                .shadow_md()
                .text_caption()
                .text_center()
                .text_color(theme.popover_foreground)
                .line_clamp(2)
                .child(hint),
        )
}

/// The whole preview as one drop target. It draws nothing itself: it reads
/// which slot or gap the cursor points at, and the preview shows where a
/// drop there lands.
pub(super) fn drop_zone(view: &Entity<ActionRingPanel>) -> Stateful<Div> {
    let hover_view = view.clone();
    let drop_view = view.clone();
    div()
        .id("ring-drop-zone")
        .debug_selector(|| "ring-drop-zone".to_owned())
        .absolute()
        .left_0()
        .top_0()
        .size(px(PREVIEW_SIZE))
        .on_drag_move::<DraggedRingSlot>(move |event, _, cx| {
            let (bounds, position) = (event.bounds, event.event.position);
            let offset = bounds.contains(&position).then(|| {
                let offset = position - bounds.center();
                (f32::from(offset.x), f32::from(offset.y))
            });
            hover_view.update(cx, |panel, cx| panel.track_drop(offset, cx));
        })
        .on_drop(move |_: &DraggedRingSlot, _, cx| {
            let lifted = drop_view.update(cx, |panel, cx| {
                cx.notify();
                panel.drag.take()
            });
            let Some(LiftedRing { source, drag }) = lifted else {
                return;
            };
            let Some(target) = drag.over else { return };
            let holds =
                AppState::try_read(cx).is_some_and(|state| state.action_ring_source_holds(&source));
            if !holds {
                return;
            }
            AppState::apply(cx, |state| {
                state.commit_action_ring_move(&source, drag.from, target)
            });
            drop_view.update(cx, |panel, _| {
                panel
                    .motion
                    .rearranged(|slot| target.destination(drag.from, slot));
                panel.selected_slot = target.landing(drag.from);
            });
        })
}
