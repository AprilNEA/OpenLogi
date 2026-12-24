//! Eight-slot Actions Ring editor for the active device.

mod action_icons;
mod editor;

use std::rc::Rc;

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Toggled, Window, div, prelude::FluentBuilder as _, px, rems, rgb, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, Selectable as _, h_flex,
    input::{InputEvent, InputState},
    tooltip::Tooltip,
    v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingConfig, ActionRingEntry, ActionRingIcon, ActionRingLayout, ActionRingSize,
    ActionRingSlot,
};
use openlogi_ui::action_icons::RING_CANCEL_ICON;

use self::action_icons::action_icon_path;
use self::editor::{PowerUserInputs, SlotEditor, commit_action};
use crate::features::binding_editor::{ShortcutField, ShortcutFieldState};
use crate::features::keyboard::editors::PowerUserKind;
use crate::state::{AppState, DeviceKey, DeviceRecord, StateEvent};
use crate::ui::action::localized_action_label;
use crate::ui::components::{Toggle, segment, segment_track, stacked_row, toggle_row};
use crate::ui::theme::{self, Palette, PressableStyle as _, Typography as _};

/// The layout the panel edits: a device and, for an application layout, the
/// application it is for.
type Scope = (Option<DeviceKey>, Option<String>);

/// Stateful Actions Ring editor. Ring configuration itself lives in
/// [`AppState`]; this entity owns selection and editor input state.
pub struct ActionRingPanel {
    focus_handle: FocusHandle,
    selected_slot: ActionRingSlot,
    /// The device and profile whose layout the drafts below belong to.
    scope: Option<Scope>,
    search_input: Option<Entity<InputState>>,
    application_input: Option<Entity<InputState>>,
    shortcut: Option<Entity<ShortcutFieldState>>,
    type_text_input: Option<Entity<InputState>>,
    applescript_input: Option<Entity<InputState>>,
    shell_command_input: Option<Entity<InputState>>,
    /// The custom-action field whose last Add had nothing to commit.
    invalid: Option<PowerUserKind>,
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
            scope: None,
            search_input: None,
            application_input: None,
            shortcut: None,
            type_text_input: None,
            applescript_input: None,
            shell_command_input: None,
            invalid: None,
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
            type_text: well_input_state(&mut self.type_text_input, window, cx),
            applescript: well_input_state(&mut self.applescript_input, window, cx),
            shell_command: well_input_state(&mut self.shell_command_input, window, cx),
        }
    }
}

impl ActionRingPanel {
    /// Get-or-create the custom shortcut field's state.
    fn shortcut(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ShortcutFieldState> {
        self.shortcut
            .get_or_insert_with(|| cx.new(|cx| ShortcutFieldState::new(window, cx)))
            .clone()
    }

    /// Edit `slot`.
    fn select_slot(&mut self, slot: ActionRingSlot, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_slot == slot {
            return;
        }
        self.selected_slot = slot;
        self.drop_drafts(window, cx);
        cx.notify();
    }

    /// Drop the drafts when the panel starts editing another layout. Runs
    /// before `render` reads them.
    fn sync_scope(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let scope = AppState::try_read(cx).map(|state| {
            (
                state.current_record().map(DeviceRecord::device_key),
                state.editing_action_ring_app().map(str::to_owned),
            )
        });
        if self.scope != scope {
            self.scope = scope;
            self.drop_drafts(window, cx);
        }
    }

    /// Clear what was entered and not committed, so Use or Add never commits
    /// to one slot what was entered for another.
    fn drop_drafts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.invalid = None;
        if let Some(shortcut) = &self.shortcut {
            shortcut.update(cx, |shortcut, cx| shortcut.reset(window, cx));
        }
        for input in [
            &self.application_input,
            &self.type_text_input,
            &self.applescript_input,
            &self.shell_command_input,
        ]
        .into_iter()
        .flatten()
        {
            input.update(cx, |input, cx| input.set_value("", window, cx));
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
        self.sync_scope(window, cx);
        let pal = theme::palette(cx);
        let (ring, layout) = action_ring_editor_state(cx);
        let haptics_supported = current_device_supports_haptics(cx);
        let search_input = editor_input(
            &mut self.search_input,
            tr!("actions.search_actions"),
            window,
            cx,
        );
        let application_input = well_input_state(&mut self.application_input, window, cx);
        let shortcut = self.shortcut(window, cx);
        let slot = self.selected_slot;
        let current_chord = match layout.slots.get(&slot).map(ActionRingEntry::action) {
            Some(Action::CustomShortcut(combo)) => Some(combo.clone()),
            _ => None,
        };
        let shortcut = ShortcutField::new("ring", &shortcut, move |combo, _, cx| {
            commit_action(slot, Action::CustomShortcut(combo), cx);
        })
        .current(current_chord);
        let power_user = self.power_user_inputs(window, cx);
        let view = cx.entity();
        let invalid_view = view.clone();

        v_flex()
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
                            .child(ring_preview(&layout, self.selected_slot, &view, pal))
                            .child(ring_switches(&ring, haptics_supported, pal)),
                    )
                    .child(
                        SlotEditor {
                            slot,
                            entry: layout.slots.get(&slot),
                            shortcut,
                            search: &search_input,
                            application: &application_input,
                            power_user: &power_user,
                            invalid: self.invalid,
                            on_invalid: Rc::new(move |kind, cx| {
                                invalid_view.update(cx, |panel, cx| {
                                    panel.invalid = Some(kind);
                                    cx.notify();
                                });
                            }),
                            library_scroll: &self.library_scroll,
                            pal,
                        }
                        .render(cx),
                    ),
            )
    }
}

/// The settings that apply to the whole ring: whether a button press opens
/// it, its size, and its haptics on a device that has them.
fn ring_switches(
    ring: &ActionRingConfig,
    haptics_supported: bool,
    pal: Palette,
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
            size_segment(ring.size, pal),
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

fn well_input_state(
    state: &mut Option<Entity<InputState>>,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    state
        .get_or_insert_with(|| {
            let input = cx.new(|cx| InputState::new(window, cx));
            cx.subscribe(&input, |panel, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    panel.invalid = None;
                    cx.notify();
                }
            })
            .detach();
            input
        })
        .clone()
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
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.clone()));
            cx.subscribe(&input, |panel, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    panel.invalid = None;
                    cx.notify();
                }
            })
            .detach();
            input
        })
        .clone();
    // Callers pass a per-render `tr!` string, so a cached input follows a live
    // language switch instead of keeping the placeholder it was built with.
    crate::ui::components::localize_placeholder(&state, placeholder, window, cx);
    state
}

/// Small / Medium / Large in the shared neutral segmented track.
fn size_segment(current: ActionRingSize, pal: Palette) -> gpui::Div {
    segment_track(pal).children(ActionRingSize::ALL.map(|size| {
        let (id, label) = match size {
            ActionRingSize::Small => ("ring-size-small", tr!("action_ring.size_small")),
            ActionRingSize::Medium => ("ring-size-medium", tr!("action_ring.size_medium")),
            ActionRingSize::Large => ("ring-size-large", tr!("action_ring.size_large")),
        };
        let selected = current == size;
        segment(id, selected, pal)
            .debug_selector(move || id.into())
            .role(Role::RadioButton)
            .accessibility_label(label.clone())
            .aria_toggled(if selected {
                Toggled::True
            } else {
                Toggled::False
            })
            .aria_selected(selected)
            .h(rems(1.75))
            .px_3()
            .text_body()
            .child(label)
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

fn ring_preview(
    layout: &ActionRingLayout,
    selected_slot: ActionRingSlot,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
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
        .child(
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
                ),
        )
        .children(ActionRingSlot::ALL.into_iter().map(|slot| {
            slot_button(
                slot,
                layout.slots.get(&slot),
                selected_slot == slot,
                view,
                pal,
            )
        }))
}

fn slot_button(
    slot: ActionRingSlot,
    entry: Option<&ActionRingEntry>,
    selected: bool,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let index = slot.index();
    let (left, top) = slot.placement(PREVIEW_SIZE, PREVIEW_RADIUS, PREVIEW_SLOT_SIZE);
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

    BaseButton::new(("action-ring-slot", index))
        .debug_selector(move || format!("ring-preview-slot-{slot:?}"))
        .selected(selected)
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
        .when_some(icon_path, |button, path| {
            button.child(svg().path(path).size(px(20.0)).text_color(if selected {
                pal.text_primary
            } else {
                pal.text_muted
            }))
        })
        .when(icon_path.is_none(), |button| {
            button.child(Icon::new(IconName::Plus).size_4())
        })
        .pressable_fill(selected, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .on_click(move |_, window, cx| {
            selected_view.update(cx, |panel, cx| panel.select_slot(slot, window, cx));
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
