//! Eight-slot Actions Ring editor for the active device.

mod action_icons;
mod arrange;
mod editor;
mod motion;

use std::time::Instant;

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, prelude::FluentBuilder as _, px, rgb, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, Selectable as _,
    button::{Button, ButtonGroup},
    h_flex,
    input::InputState,
    tooltip::Tooltip,
    v_flex,
};
use openlogi_core::binding::{
    ActionRingConfig, ActionRingEntry, ActionRingIcon, ActionRingLayout, ActionRingSize,
    ActionRingSlot,
};
use openlogi_ui::action_icons::RING_CANCEL_ICON;

use self::action_icons::action_icon_path;
use self::arrange::{DraggedRingSlot, DropPreview, LiftedRing, RingDrag, drop_hint, drop_zone};
use self::editor::{PowerUserInputs, action_library};
use self::motion::RingMotion;
use crate::features::keyboard::editors::{PowerUserKind, text_editor_placeholder};
use crate::state::{AppState, StateEvent};
use crate::ui::action::localized_action_label;
use crate::ui::components::{Toggle, stacked_row, toggle_row};
use crate::ui::theme::{self, Palette, PressableStyle as _, SelectableStyle as _, Typography as _};

/// Stateful Actions Ring editor. Ring configuration itself lives in
/// [`AppState`]; this entity owns selection and editor input state.
pub struct ActionRingPanel {
    focus_handle: FocusHandle,
    selected_slot: ActionRingSlot,
    /// The drag that last started here and the layout it lifted. Read only
    /// while GPUI reports a drag in flight, so one released outside every
    /// target goes stale harmlessly. A drag whose lifted layout no longer
    /// holds is dropped at the next frame.
    drag: Option<LiftedRing>,
    /// Where each slot's drawing is on its way to, keyed by the slot whose
    /// saved entry it draws.
    motion: RingMotion,
    application_input: Option<Entity<InputState>>,
    shortcut_input: Option<Entity<InputState>>,
    type_text_input: Option<Entity<InputState>>,
    applescript_input: Option<Entity<InputState>>,
    shell_command_input: Option<Entity<InputState>>,
    library_scroll: ScrollHandle,
    #[expect(dead_code, reason = "held to keep the AppState subscription alive")]
    state_obs: Subscription,
}

impl ActionRingPanel {
    /// Create the editor and repaint it after any config/device change.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs =
            AppState::repaint_on(cx, |event| matches!(event, StateEvent::BindingsChanged(_)));
        Self {
            focus_handle: cx.focus_handle(),
            selected_slot: ActionRingSlot::Top,
            drag: None,
            motion: RingMotion::resting(),
            application_input: None,
            shortcut_input: None,
            type_text_input: None,
            applescript_input: None,
            shell_command_input: None,
            library_scroll: ScrollHandle::new(),
            state_obs,
        }
    }

    /// Get-or-create the three Power User text inputs, split out of `render`
    /// to keep it under clippy's line budget.
    fn power_user_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PowerUserInputs {
        PowerUserInputs {
            type_text: editor_input(
                &mut self.type_text_input,
                text_editor_placeholder(PowerUserKind::TypeText),
                window,
                cx,
            ),
            applescript: editor_input(
                &mut self.applescript_input,
                text_editor_placeholder(PowerUserKind::RunAppleScript),
                window,
                cx,
            ),
            shell_command: editor_input(
                &mut self.shell_command_input,
                text_editor_placeholder(PowerUserKind::RunShellCommand),
                window,
                cx,
            ),
        }
    }

    /// What the ring preview draws this frame. A drag hovering a drop target
    /// sends every slot gliding toward where the drop would put it; the
    /// glides head home again once the cursor leaves or the drag ends.
    fn ring_frame(
        &mut self,
        layout: &ActionRingLayout,
        window: &mut Window,
        cx: &App,
    ) -> RingFrame {
        let state = AppState::try_read(cx);
        let holds = |lifted: &LiftedRing| {
            state.is_some_and(|state| state.action_ring_source_holds(&lifted.source))
        };
        if cx.has_active_drag() && self.drag.as_ref().is_some_and(|lifted| !holds(lifted)) {
            self.drag = None;
        }
        let drag = self
            .drag
            .as_ref()
            .filter(|_| cx.has_active_drag())
            .map(|lifted| lifted.drag);
        let preview = drag.and_then(|drag| DropPreview::new(layout, drag));
        let target = |slot| {
            preview
                .as_ref()
                .map_or(slot, |preview| preview.destination(slot))
        };
        let now = Instant::now();
        if cx.reduce_motion() {
            self.motion.place(target);
        } else {
            self.motion.aim(target, now);
        }
        if self.motion.is_moving(now) {
            window.request_animation_frame();
        }
        RingFrame {
            is_dragging: drag.is_some(),
            hint: preview.as_ref().map(|preview| preview.hint.clone()),
            slots: ActionRingSlot::ALL.map(|slot| SlotDrawing {
                look: SlotLook::of(slot, self.selected_slot, drag, preview.as_ref()),
                position: self.motion.position(slot, now),
            }),
        }
    }
}

impl Focusable for ActionRingPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ActionRingPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let (ring, layout) = action_ring_editor_state(cx);
        let haptics_supported = current_device_supports_haptics(cx);
        let application_input = editor_input(
            &mut self.application_input,
            tr!("action_ring.application_folder_path_or_url"),
            window,
            cx,
        );
        let shortcut_input = editor_input(
            &mut self.shortcut_input,
            tr!("action_ring.shortcut_e_g_cmd_plus_shift_plus_p"),
            window,
            cx,
        );
        let power_user = self.power_user_inputs(window, cx);
        let view = cx.entity();
        let frame = self.ring_frame(&layout, window, cx);

        v_flex()
            .debug_selector(|| "action-ring-panel".into())
            .w_full()
            .gap_4()
            .tab_group()
            .track_focus(&self.focus_handle)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_subheading()
                            .child(tr!("action_ring.actions_ring")),
                    )
                    .child(
                        div()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(tr!("action_ring.action_ring_description")),
                    )
                    .child(
                        div()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(tr!("action_ring.arrange_hint")),
                    ),
            )
            .child(
                // The editor wraps below the ring when the window is too narrow
                // for both, rather than clipping them. The ring's own switches
                // sit under it, beside the taller editor, so the page fits one
                // screen at the larger interface scales.
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .justify_center()
                    .gap_4()
                    .child(
                        v_flex()
                            .flex_none()
                            .w(px(PREVIEW_SIZE))
                            .gap_4()
                            .child(ring_preview(&layout, frame, &view, pal, cx))
                            .child(ring_switches(&ring, haptics_supported, pal, cx)),
                    )
                    .child(action_library(
                        self.selected_slot,
                        layout.slots.get(&self.selected_slot),
                        &application_input,
                        &shortcut_input,
                        &power_user,
                        &self.library_scroll,
                        pal,
                    )),
            )
    }
}

/// The settings that apply to the whole ring: whether a button press opens
/// it, its size, and its haptics on a device that has them.
fn ring_switches(
    ring: &ActionRingConfig,
    haptics_supported: bool,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .gap_3()
        .child(toggle_row(
            "ring-enabled-row",
            pal,
            tr!("action_ring.enable_ring"),
            tr!("action_ring.open_at_the_current_cursor_position"),
            Toggle::new("ring-enabled-toggle")
                .selected(ring.enabled)
                .on_change(|enabled, _, cx| {
                    AppState::apply(cx, |state| state.commit_action_ring_enabled(*enabled));
                }),
        ))
        // Three segments beside the caption leave it a few words per line in
        // this column, so the segment goes under the text instead.
        .child(stacked_row(
            "ring-size-row",
            pal,
            tr!("action_ring.ring_size"),
            tr!("action_ring.ring_size_description"),
            size_segment(ring.size, cx),
        ))
        .when(haptics_supported, |switches| {
            switches.child(toggle_row(
                "ring-haptics-row",
                pal,
                tr!("action_ring.haptic_feedback"),
                tr!("action_ring.action_ring_haptic_description"),
                Toggle::new("ring-haptics-toggle")
                    .selected(ring.haptics)
                    .on_change(|haptics, _, cx| {
                        AppState::apply(cx, |state| state.commit_action_ring_haptics(*haptics));
                    }),
            ))
        })
}

fn action_ring_editor_state(cx: &Context<ActionRingPanel>) -> (ActionRingConfig, ActionRingLayout) {
    AppState::try_read(cx).map_or_else(
        || {
            let ring = ActionRingConfig::default();
            let layout = ring.default.clone();
            (ring, layout)
        },
        |state| {
            let ring = state.current_action_ring();
            let layout = state.current_action_ring_layout();
            (ring, layout)
        },
    )
}

fn editor_input(
    state: &mut Option<Entity<InputState>>,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    let state = state
        .get_or_insert_with(|| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.clone()))
        })
        .clone();
    // Callers pass a per-render `tr!` string, so a cached input follows a live
    // language switch instead of keeping the placeholder it was built with.
    crate::ui::components::localize_placeholder(&state, placeholder, window, cx);
    state
}

/// Small / Medium / Large. Each button commits its own size: the group's own
/// `on_click` hears only pointer clicks, so Enter and Space on a focused
/// segment would not reach it.
fn size_segment(current: ActionRingSize, cx: &App) -> ButtonGroup {
    ButtonGroup::new("ring-size")
        .outline()
        .children(ActionRingSize::ALL.map(|size| {
            let (id, label) = match size {
                ActionRingSize::Small => ("ring-size-small", tr!("action_ring.size_small")),
                ActionRingSize::Medium => ("ring-size-medium", tr!("action_ring.size_medium")),
                ActionRingSize::Large => ("ring-size-large", tr!("action_ring.size_large")),
            };
            Button::new(id)
                .label(label)
                .selected(current == size)
                .selected_segment(current == size, cx)
                .on_click(move |_, _, cx| {
                    AppState::apply(cx, |state| state.commit_action_ring_size(size));
                })
        }))
}

fn current_device_supports_haptics(cx: &Context<ActionRingPanel>) -> bool {
    AppState::try_read(cx).is_some_and(|state| {
        state
            .current_record()
            .is_some_and(|record| record.capabilities_or_presumed().haptic_feedback)
    })
}

const PREVIEW_SIZE: f32 = 320.0;
const PREVIEW_RADIUS: f32 = 106.0;
const PREVIEW_SLOT_SIZE: f32 = 50.0;

/// Half the ring in eighths of a turn, the scale of
/// [`ActionRingSlot::eighths`]: no glide travels further, and no cursor is
/// further than this from any slot.
#[expect(
    clippy::cast_precision_loss,
    reason = "the slot count is 8, exact in f32"
)]
const HALF_TURN: f32 = ActionRingSlot::ALL.len() as f32 / 2.0;

/// How one slot of the preview draws.
#[derive(Clone, Copy, PartialEq, Eq)]
enum SlotLook {
    Resting {
        selected: bool,
    },
    /// The slot a drag lifted, faded while no drop target is hovered.
    Lifted,
    /// Where the dragged action snaps if released now.
    Snap,
}

impl SlotLook {
    fn of(
        slot: ActionRingSlot,
        selected_slot: ActionRingSlot,
        drag: Option<RingDrag>,
        preview: Option<&DropPreview>,
    ) -> Self {
        match drag {
            None => Self::Resting {
                selected: slot == selected_slot,
            },
            Some(drag) if drag.from != slot => Self::Resting { selected: false },
            Some(_) if preview.is_some() => Self::Snap,
            Some(_) => Self::Lifted,
        }
    }
}

/// One saved slot's drawing: how it looks, and where along the ring it is,
/// in eighths of a turn clockwise from the top.
#[derive(Clone, Copy)]
struct SlotDrawing {
    look: SlotLook,
    position: f32,
}

/// Everything the ring preview draws in one frame, slots in
/// [`ActionRingSlot::ALL`] order.
struct RingFrame {
    is_dragging: bool,
    hint: Option<SharedString>,
    slots: [SlotDrawing; 8],
}

/// The ring itself. Each slot draws its saved entry wherever its glide has
/// carried it, so a previewed drop shows the entries moving rather than
/// trading places; the drop zone reads the cursor against the ring's fixed
/// positions, not where the glides have carried the slots.
fn ring_preview(
    layout: &ActionRingLayout,
    frame: RingFrame,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let RingFrame {
        is_dragging,
        hint,
        slots,
    } = frame;
    div()
        .relative()
        .flex_none()
        .size(px(PREVIEW_SIZE))
        .child(
            div()
                .absolute()
                .left(px(24.0))
                .top(px(24.0))
                .size(px(PREVIEW_SIZE - 48.0))
                .rounded_full()
                .border_1()
                .border_color(pal.border)
                .bg(pal.panel),
        )
        .when(hint.is_none(), |ring| ring.child(cancel_hub(pal)))
        .when_some(hint, |ring, hint| ring.child(drop_hint(hint, cx)))
        .children(
            ActionRingSlot::ALL
                .into_iter()
                .zip(slots)
                .map(|(slot, drawing)| {
                    slot_button(slot, layout.slots.get(&slot), drawing, view, pal)
                }),
        )
        .when(is_dragging, |ring| ring.child(drop_zone(view)))
}

/// The ring's centre, where releasing the real ring cancels it.
fn cancel_hub(pal: Palette) -> impl IntoElement {
    div()
                .absolute()
                .left(px(PREVIEW_SIZE / 2.0 - 24.0))
                .top(px(PREVIEW_SIZE / 2.0 - 24.0))
                .size(px(48.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(pal.muted)
                // An `svg` paints only with its own text colour.
                .child(
                    svg()
                        .path(RING_CANCEL_ICON)
                        .size(px(20.0))
                        .flex_none()
                        .text_color(pal.text_muted),
                )
}

fn slot_button(
    slot: ActionRingSlot,
    entry: Option<&ActionRingEntry>,
    SlotDrawing { look, position }: SlotDrawing,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let index = slot.index();
    let selected = look == SlotLook::Resting { selected: true };
    let is_snap = look == SlotLook::Snap;
    let (left, top) =
        ActionRingSlot::placement_along(position, PREVIEW_SIZE, PREVIEW_RADIUS, PREVIEW_SLOT_SIZE);
    let label = entry.map_or_else(
        || tr!("action_ring.empty_slot").to_string(),
        |entry| entry_caption(entry).to_string(),
    );
    let icon_path = entry.map(|entry| {
        entry.custom_icon().map_or_else(
            || action_icon_path(entry.action()),
            ActionRingIcon::asset_path,
        )
    });
    let accessible_label = label.clone();
    let selected_view = view.clone();
    let drag_view = view.clone();
    let dragged = icon_path.map(|icon_path| DraggedRingSlot {
        slot,
        icon_path,
        pal,
    });

    BaseButton::new(("action-ring-slot", index))
        .selected(selected)
        .debug_selector(move || format!("ring-slot-{slot:?}"))
        .when_some(dragged, |button, dragged| {
            button.on_drag(dragged, move |dragged, _, _, cx| {
                let source = AppState::try_read(cx).and_then(AppState::action_ring_source);
                drag_view.update(cx, |panel, _| {
                    panel.drag = source.map(|source| LiftedRing {
                        source,
                        drag: RingDrag::lifted(dragged.slot),
                    });
                });
                cx.new(|_| dragged.clone())
            })
        })
        .absolute()
        .left(px(left))
        .top(px(top))
        .size(px(PREVIEW_SLOT_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(if selected {
            rgb(theme::ACCENT_BLUE).into()
        } else {
            pal.border
        })
        .bg(if selected {
            theme::accent_tint()
        } else {
            pal.control
        })
        .text_color(if selected {
            pal.text_primary
        } else {
            pal.text_muted
        })
        .cursor_pointer()
        .accessibility_label(accessible_label)
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .when(look == SlotLook::Lifted, |button| button.opacity(0.4))
        .when(is_snap, |button| {
            button
                .border_dashed()
                .border_color(theme::accent())
                .bg(theme::accent_tint_hover())
        })
        .when_some(icon_path.filter(|_| !is_snap), |button, path| {
            button.child(svg().path(path).size(px(20.0)).text_color(if selected {
                pal.text_primary
            } else {
                pal.text_muted
            }))
        })
        .when(icon_path.is_none() && !is_snap, |button| {
            button.child(Icon::new(IconName::Plus).size_4())
        })
        .pressable_fill(selected, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .on_click(move |_, _, cx| {
            selected_view.update(cx, |panel, cx| {
                panel.selected_slot = slot;
                cx.notify();
            });
        })
}

/// The name a populated slot shows in the preview: the label the user gave it,
/// verbatim, or its action's localized name. The agent makes the same choice
/// for the ring itself, so the preview and the ring name a slot alike.
fn entry_caption(entry: &ActionRingEntry) -> SharedString {
    entry.custom_label().map_or_else(
        || localized_action_label(entry.action()),
        |label| SharedString::from(label.to_owned()),
    )
}

#[cfg(test)]
mod tests;
