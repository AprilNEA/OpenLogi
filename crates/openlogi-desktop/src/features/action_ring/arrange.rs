//! Drag-and-drop rearranging in the ring preview: the slot being dragged, and
//! the targets drawn on and between the slots while a drag runs.

use gpui::{
    Context, Div, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render,
    SharedString, Stateful, Styled as _, Window, div, prelude::FluentBuilder as _, px, svg,
};
use openlogi_core::binding::{ActionRingDrop, ActionRingSlot};

use super::{ActionRingPanel, PREVIEW_RADIUS, PREVIEW_SIZE, PREVIEW_SLOT_SIZE};
use crate::state::AppState;
use crate::ui::theme::{self, Palette};

/// Diameter of a gap's drop target. Neighbouring slots leave about 33 px
/// between their edges at the preview's radius, so this stays clear of both.
const GAP_TARGET_SIZE: f32 = 26.0;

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

/// Every place a dragged slot can land: on each slot to swap with it, and in
/// each gap to move in between.
pub(super) fn drop_targets(view: &Entity<ActionRingPanel>) -> Vec<Stateful<Div>> {
    ActionRingSlot::ALL
        .into_iter()
        .flat_map(|slot| [ActionRingDrop::Onto(slot), ActionRingDrop::After(slot)])
        .map(|target| drop_target(target, view))
        .collect()
}

fn drop_target(target: ActionRingDrop, view: &Entity<ActionRingPanel>) -> Stateful<Div> {
    let (size, (left, top), selector) = match target {
        ActionRingDrop::Onto(slot) => (
            PREVIEW_SLOT_SIZE,
            slot.placement(PREVIEW_SIZE, PREVIEW_RADIUS, PREVIEW_SLOT_SIZE),
            format!("ring-drop-onto-{slot:?}"),
        ),
        ActionRingDrop::After(slot) => (
            GAP_TARGET_SIZE,
            slot.gap_placement(PREVIEW_SIZE, PREVIEW_RADIUS, GAP_TARGET_SIZE),
            format!("ring-drop-after-{slot:?}"),
        ),
    };
    let view = view.clone();
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(move || selector.clone())
        .absolute()
        .left(px(left))
        .top(px(top))
        .size(px(size))
        .rounded_full()
        .when(matches!(target, ActionRingDrop::After(_)), |gap| {
            gap.border_2().border_color(theme::accent().opacity(0.35))
        })
        .drag_over::<DraggedRingSlot>(move |style, dragged, _, _| {
            if target.landing(dragged.slot) == dragged.slot {
                return style;
            }
            style
                .bg(theme::accent_tint())
                .border_2()
                .border_color(theme::accent())
        })
        .on_drop(move |dragged: &DraggedRingSlot, _, cx| {
            let from = dragged.slot;
            AppState::apply(cx, |state| state.commit_action_ring_move(from, target));
            view.update(cx, |panel, cx| {
                panel.selected_slot = target.landing(from);
                cx.notify();
            });
        })
}
