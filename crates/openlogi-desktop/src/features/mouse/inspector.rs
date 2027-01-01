use crate::ui::theme::FocusRingStyle as _;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui::{
    Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _, px, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, Selectable as _, Sizable as _, button::Button, h_flex, input::InputState,
    scroll::ScrollableElement as _, v_flex,
};
use openlogi_core::binding::{
    Action, ButtonId, GamingLayout, GestureDirection, HeldDrag, default_binding, default_binding_on,
};

use super::editor_mode::Selection;
use super::force_sensing::{PressForce, force_sensing_row};
use super::thumbwheel::{ThumbwheelDirection, ThumbwheelPreset, custom_pair_label};
use super::view::MouseModelView;
use crate::features::binding_editor::{
    ActionOffer, GESTURE_BUTTON_ICON, PickFn, WorkflowScope, action_icon_path, action_rows_with,
    application_editor, command_editor, editor_section, gesture_direction_icon, workflow_button,
};
use crate::state::{AppState, FlashStatus, FlashView, SlotNote};
use crate::ui::action::localized_action_label;
use crate::ui::components::{MenuRow, control_button, control_input};
use crate::ui::theme::{self, Palette, PressableStyle as _, SelectableStyle as _, Typography as _};

mod modes;

pub(super) const INSPECTOR_W: f32 = 328.;

#[derive(Clone, Copy)]
pub(super) struct BindingInspectorData<'a> {
    pub selected: Option<&'a Selection>,
    pub bindings: &'a BTreeMap<ButtonId, Action>,
    /// Names the stock functions of the G buttons; `None` for a device without a
    /// G-series layout.
    pub layout: Option<&'a GamingLayout>,
    pub gesture_maps: &'a BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    pub dpi_gestures: bool,
    /// The device reports raw wheel on Back/Forward, so holding one can
    /// scroll sideways (`Capabilities::virtual_thumbwheel`).
    pub virtual_thumbwheel: bool,
    /// The device reports raw XY on Back/Forward, so holding one can play a
    /// trackpad swipe (`Capabilities::drag_hold`).
    pub drag_hold_capable: bool,
    /// From the global profile.
    pub wheel_hold: &'a BTreeSet<ButtonId>,
    /// Buttons whose hold and drag plays a trackpad swipe, and which one,
    /// from the global profile.
    pub drag_hold: &'a BTreeMap<ButtonId, HeldDrag>,
    pub editing_app: Option<&'a str>,
    pub overridden: Option<&'a BTreeMap<ButtonId, Action>>,
    /// The haptic panel's press-force row, present only while
    /// [`ForceSensingFacts::current`](super::force_sensing::ForceSensingFacts::current)
    /// says it shows.
    pub press_force: Option<PressForce<'a>>,
    pub extra_actions: &'a [Action],
    /// Catalog actions the picker leaves out.
    pub hidden_actions: &'a [Action],
    /// What a mouse whose flash holds its bindings holds and who runs what.
    pub flash: Option<&'a FlashView>,
}

#[derive(Clone, Copy)]
pub(super) struct ActionPickerContext<'a> {
    pub open: bool,
    pub search: &'a Entity<InputState>,
    pub shortcut_input: &'a Entity<InputState>,
    pub application_input: &'a Entity<InputState>,
    pub command_input: &'a Entity<InputState>,
    pub shortcut_mode: ShortcutMode,
    /// The thumb-wheel direction the custom thumb-wheel editor binds.
    pub wheel_direction: ThumbwheelDirection,
    /// Whether Record is waiting for the next key press.
    pub shortcut_recording: bool,
    /// Holds focus while recording.
    pub shortcut_record_focus: &'a FocusHandle,
    pub invalid: InvalidDrafts,
    pub view: &'a Entity<MouseModelView>,
    /// The thumb wheel's rotation preset and its tap each pass their own, so
    /// opening one leaves the other alone.
    pub toggle: fn(&mut MouseModelView, &mut Window, &mut Context<MouseModelView>, bool),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct InvalidDrafts {
    pub shortcut: Option<ShortcutError>,
    pub application: bool,
    pub command: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShortcutError {
    Unrecognized,
    /// Record cannot record Shift with a digit or symbol key (see
    /// [`Recording::ShiftedSymbol`]). Typing the chord still works.
    ///
    /// [`Recording::ShiftedSymbol`]: crate::features::binding_editor::Recording::ShiftedSymbol
    ShiftedSymbol,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ShortcutMode {
    #[default]
    Tap,
    Hold,
}

impl ShortcutMode {
    fn action(self, combo: openlogi_core::binding::KeyCombo) -> Action {
        match self {
            Self::Tap => Action::CustomShortcut(combo),
            Self::Hold => Action::HoldShortcut(combo),
        }
    }
}

pub(super) fn binding_inspector(
    data: BindingInspectorData<'_>,
    picker: ActionPickerContext<'_>,
    cx: &Context<MouseModelView>,
) -> gpui::Div {
    let pal = theme::palette(cx);
    let body = match data.selected {
        None => empty_inspector(
            data.editing_app,
            data.overridden.map_or(0, BTreeMap::len),
            pal,
        )
        .children(flash_status_row(data.flash, pal)),
        Some(selection) => match selection.button() {
            Some((button, direction)) => {
                button_inspector(button, direction, &data, picker, pal, cx)
            }
            None => thumbwheel_body(&data, picker, pal, cx),
        },
    };

    v_flex()
        .w(px(INSPECTOR_W))
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .debug_selector(|| "binding-inspector".into())
        .border_l_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .child(
            div()
                .id("button-inspector-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scrollbar()
                .p_4()
                .child(body),
        )
}

fn empty_inspector(app: Option<&str>, override_count: usize, pal: Palette) -> gpui::Div {
    let summary = app.map_or_else(
        || tr!("profiles.select_device_button_description"),
        |app| crate::features::profiles::app_profile_summary(app, override_count),
    );
    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!("actions.button_inspector"),
            None,
            pal,
        ))
        .child(div().text_body().text_color(pal.text_muted).child(summary))
}

fn button_inspector(
    button: ButtonId,
    direction: GestureDirection,
    data: &BindingInspectorData<'_>,
    picker: ActionPickerContext<'_>,
    pal: Palette,
    cx: &Context<MouseModelView>,
) -> gpui::Div {
    let gesture_map = data.gesture_maps.get(&button);
    let overridden = data
        .overridden
        .is_some_and(|overrides| overrides.contains_key(&button));
    if data.editing_app.is_none()
        && let Some(gesture_map) = gesture_map
    {
        return gesture_inspector(button, gesture_map, direction, data, picker, pal, cx);
    }
    if let Some(app) = data.editing_app
        && !overridden
        && gesture_map.is_some()
    {
        return inherited_gesture_inspector(button, app, data, picker, pal, cx);
    }

    let action = data
        .bindings
        .get(&button)
        .cloned()
        .unwrap_or_else(|| default_binding_on(data.layout, button));
    // Drag-hold mode, like gesture mode, lives in the global profile only.
    let drag = data
        .editing_app
        .is_none()
        .then(|| data.drag_hold.get(&button).copied())
        .flatten();
    let sideways = data.editing_app.is_none() && data.wheel_hold.contains(&button);
    let observer = picker.view.clone();
    let on_pick: PickFn = Rc::new(move |action, _window, cx| {
        AppState::apply(cx, |state| state.commit_binding(button, action));
        AppState::refresh_flash_bindings_later(cx);
        observer.update(cx, |view, cx| {
            view.close_action_picker();
            cx.notify();
        });
    });

    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!(button.translation_key()),
            Some(button_status(button, &action, data, overridden)),
            pal,
        ))
        .children(modes::mode_list(button, data, picker.view, pal))
        .when_some(drag, |panel, drag| {
            panel
                .children(modes::drag_swipe_choice(button, drag, data, pal))
                .child(click_caption(tr!("actions.drag_hold_click"), pal))
        })
        .when(sideways, |panel| {
            panel.child(click_caption(tr!("actions.wheel_hold_click"), pal))
        })
        .child(current_action_card(&action, picker, pal))
        .children(flash_note_row(button, data.flash, pal))
        .children(flash_reset_row(button, &action, data, picker.view))
        .children(flash_status_row(data.flash, pal))
        .children(wheel_hold_app_note(button, data, overridden, pal))
        .children(drag_hold_app_note(button, data, overridden, pal))
        .children(overridden.then(|| use_default_profile_row(button, picker.view)))
        .when(
            data.editing_app.is_none() && button == ButtonId::DpiToggle && !data.dpi_gestures,
            |panel| {
                panel.child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("actions.dpi_gestures_unavailable")),
                )
            },
        )
        .children(
            data.press_force
                .map(|press_force| force_sensing_row(press_force, pal)),
        )
        .when(picker.open, |panel| {
            panel.child(action_library(
                "inspector-action",
                Some(&action),
                picker,
                ActionOffer {
                    extra: data.extra_actions,
                    hidden: data.hidden_actions,
                    ..ActionOffer::default()
                },
                Release::Delivered,
                &on_pick,
                pal,
                cx,
            ))
        })
}

/// Drops the edited app profile's override of `button`.
fn use_default_profile_row(button: ButtonId, view: &Entity<MouseModelView>) -> impl IntoElement {
    let observer = view.clone();
    control_button("inspector-use-default")
        .w_full()
        .icon(IconName::Undo)
        .label(tr!("profiles.use_the_default_profile"))
        .on_click(move |_, _, cx| {
            AppState::apply(cx, |state| state.clear_app_binding(button));
            AppState::refresh_flash_bindings_later(cx);
            observer.update(cx, |view, cx| {
                view.close_action_picker();
                cx.notify();
            });
        })
}

/// Who runs `button`'s action on a mouse whose flash holds its bindings.
fn flash_note_row(button: ButtonId, flash: Option<&FlashView>, pal: Palette) -> Option<gpui::Div> {
    let text = match flash?.notes.get(&button)? {
        SlotNote::OnMouse => tr!("actions.flash_on_mouse"),
        SlotNote::ByOpenLogi(Some(number)) => {
            tr!("actions.flash_by_openlogi", number => number.to_string())
        }
        SlotNote::ByOpenLogi(None) => tr!("actions.flash_by_openlogi_pending"),
        SlotNote::NoFreeButton => tr!("actions.flash_no_free_button"),
        SlotNote::Macro => tr!("actions.flash_macro"),
        SlotNote::Unknown => tr!("actions.flash_unknown"),
        SlotNote::PrimaryKept => tr!("actions.flash_primary_kept"),
        SlotNote::Unavailable => tr!("actions.flash_unavailable_here"),
        SlotNote::DeviceAction => tr!("actions.flash_device_action"),
    };
    Some(
        div()
            .debug_selector(|| "inspector-flash-note".into())
            .text_body()
            .text_color(pal.text_muted)
            .child(text),
    )
}

/// "Reset to default" for a flash slot that does something else than its
/// layout default: it binds the default, which the agent writes back to the
/// mouse — clearing the slot would leave the mouse as it is.
fn flash_reset_row(
    button: ButtonId,
    action: &Action,
    data: &BindingInspectorData<'_>,
    view: &Entity<MouseModelView>,
) -> Option<impl IntoElement> {
    if data.editing_app.is_some() {
        return None;
    }
    let default = data.flash?.defaults.get(&button)?.clone();
    if *action == default {
        return None;
    }
    let observer = view.clone();
    Some(
        control_button("inspector-flash-reset")
            .w_full()
            .icon(IconName::Undo)
            .label(tr!("actions.flash_reset_to_default"))
            .on_click(move |_, _, cx| {
                AppState::apply(cx, |state| state.commit_binding(button, default.clone()));
                AppState::refresh_flash_bindings_later(cx);
                observer.update(cx, |view, cx| {
                    view.close_action_picker();
                    cx.notify();
                });
            }),
    )
}

/// Where a write of the mouse's flash stands, while there is something to
/// say: one is queued or running, the last failed, or the mouse plays its
/// factory profile, whose bindings cannot change.
fn flash_status_row(flash: Option<&FlashView>, pal: Palette) -> Option<gpui::Div> {
    let (text, color) = match flash?.status.as_ref()? {
        FlashStatus::Writing => (tr!("actions.flash_writing"), pal.text_muted),
        FlashStatus::Failed(error) => (
            tr!("actions.flash_write_failed", error => error.clone()),
            gpui::Hsla::from(gpui::rgb(theme::STATUS_DISABLED)),
        ),
        FlashStatus::FactoryProfile => (tr!("actions.flash_factory_profile"), pal.text_muted),
    };
    Some(
        div()
            .debug_selector(|| "inspector-flash-status".into())
            .text_body()
            .text_color(color)
            .child(text),
    )
}

/// A button that holds the wheel is customized even while its press keeps the
/// default action.
fn button_status(
    button: ButtonId,
    action: &Action,
    data: &BindingInspectorData<'_>,
    overridden: bool,
) -> gpui::SharedString {
    let default = *action == default_binding_on(data.layout, button)
        && !data.wheel_hold.contains(&button)
        && !data.drag_hold.contains_key(&button);
    match (data.editing_app, overridden, default) {
        (Some(app), true, _) => tr!("actions.overridden_in_app", app => app.to_string()),
        (Some(_), false, _) => tr!("profiles.inherited_from_default"),
        (None, _, true) => tr!("pointer.device_default"),
        (None, _, false) => tr!("profiles.customized"),
    }
}

fn wheel_hold_app_note(
    button: ButtonId,
    data: &BindingInspectorData<'_>,
    overridden: bool,
    pal: Palette,
) -> Option<gpui::AnyElement> {
    let app = data.editing_app?;
    (data.wheel_hold.contains(&button) && !overridden).then(|| {
        div()
            .debug_selector(|| "inspector-wheel-hold-app-note".into())
            .text_caption()
            .text_color(pal.text_muted)
            .child(tr!(
                "actions.app_profile_action_replaces_wheel_hold",
                app => app.to_string()
            ))
            .into_any_element()
    })
}

/// Says when a held mode's action runs.
fn click_caption(text: gpui::SharedString, pal: Palette) -> impl IntoElement {
    div().text_caption().text_color(pal.text_muted).child(text)
}

/// Whether a held button's drag can play a trackpad swipe here: Back/Forward
/// on a device that measured raw-XY support for them, on macOS, where the
/// agent synthesises trackpad gestures.
fn offers_drag_hold(button: ButtonId, data: &BindingInspectorData<'_>) -> bool {
    cfg!(target_os = "macos") && button.supports_drag_hold() && data.drag_hold_capable
}

/// In an app profile that has not overridden a drag-hold button, a note that
/// an action picked there replaces the drag.
fn drag_hold_app_note(
    button: ButtonId,
    data: &BindingInspectorData<'_>,
    overridden: bool,
    pal: Palette,
) -> Option<gpui::AnyElement> {
    let app = data.editing_app?;
    (data.drag_hold.contains_key(&button) && !overridden).then(|| {
        div()
            .debug_selector(|| "inspector-drag-hold-app-note".into())
            .text_caption()
            .text_color(pal.text_muted)
            .child(tr!(
                "actions.app_profile_action_replaces_drag_hold",
                app => app.to_string()
            ))
            .into_any_element()
    })
}

fn inherited_gesture_inspector(
    button: ButtonId,
    app: &str,
    data: &BindingInspectorData<'_>,
    picker: ActionPickerContext<'_>,
    pal: Palette,
    cx: &Context<MouseModelView>,
) -> gpui::Div {
    let observer = picker.view.clone();
    let on_pick: PickFn = Rc::new(move |action, _window, cx| {
        AppState::apply(cx, |state| state.commit_binding(button, action));
        AppState::refresh_flash_bindings_later(cx);
        observer.update(cx, |view, cx| {
            view.close_action_picker();
            cx.notify();
        });
    });
    let edit_default = picker.view.clone();
    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!(button.translation_key()),
            Some(tr!("profiles.inherited_from_default")),
            pal,
        ))
        .child(gesture_summary_card(picker, pal))
        .child(div().text_caption().text_color(pal.text_muted).child(tr!(
            "actions.app_profile_action_replaces_gestures",
            app => app.to_string()
        )))
        .child(
            Button::new("inspector-edit-default-gestures")
                .small()
                .w_full()
                .label(tr!("actions.edit_default_gestures"))
                .on_click(move |_, _, cx| {
                    AppState::apply(cx, |state| state.set_editing_app(None));
                    edit_default.update(cx, |view, cx| {
                        view.select_gesture_direction(GestureDirection::Click);
                        cx.notify();
                    });
                }),
        )
        .when(picker.open, |panel| {
            panel.child(action_library(
                "inspector-gesture-override",
                None,
                picker,
                // The pick replaces the gestures with a button binding,
                // which gets a release, so held actions fit here.
                ActionOffer {
                    extra: data.extra_actions,
                    hidden: data.hidden_actions,
                    ..ActionOffer::default()
                },
                Release::Delivered,
                &on_pick,
                pal,
                cx,
            ))
        })
}

fn gesture_inspector(
    button: ButtonId,
    gesture_map: &BTreeMap<GestureDirection, Action>,
    direction: GestureDirection,
    data: &BindingInspectorData<'_>,
    picker: ActionPickerContext<'_>,
    pal: Palette,
    cx: &Context<MouseModelView>,
) -> gpui::Div {
    let current = gesture_action(gesture_map, button, direction);
    let observer = picker.view.clone();
    let on_pick: PickFn = Rc::new(move |action, _window, cx| {
        AppState::apply(cx, |state| {
            state.commit_gesture_binding(button, direction, action)
        });
        observer.update(cx, |view, cx| {
            view.close_action_picker();
            cx.notify();
        });
    });

    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!(button.translation_key()),
            Some(tr!("actions.five_directions")),
            pal,
        ))
        .children(modes::mode_list(button, data, picker.view, pal))
        .child(gesture_directions(
            direction,
            gesture_map,
            button,
            picker.view,
            pal,
        ))
        .child(current_action_card(&current, picker, pal))
        .children(
            data.press_force
                .map(|press_force| force_sensing_row(press_force, pal)),
        )
        .when(picker.open, |panel| {
            panel.child(action_library(
                "inspector-gesture-action",
                Some(&current),
                picker,
                ActionOffer {
                    extra: &[],
                    hidden: data.hidden_actions,
                    ..ActionOffer::default()
                },
                Release::Delivered,
                &on_pick,
                pal,
                cx,
            ))
        })
}

fn gesture_directions(
    active: GestureDirection,
    gesture_map: &BTreeMap<GestureDirection, Action>,
    button: ButtonId,
    view: &Entity<MouseModelView>,
    pal: Palette,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(editor_section(tr!("actions.direction"), pal))
        .children(
            GestureDirection::ALL
                .into_iter()
                .enumerate()
                .map(|(index, direction)| {
                    let selected = direction == active;
                    let action = gesture_action(gesture_map, button, direction);
                    let view = view.clone();
                    let aria_label = format!(
                        "{}: {}",
                        tr!(direction.translation_key()),
                        localized_action_label(&action)
                    );
                    MenuRow::choice(
                        ("inspector-direction", index),
                        gesture_direction_icon(direction),
                        v_flex()
                            .min_w_0()
                            .child(div().text_body().child(tr!(direction.translation_key())))
                            .child(
                                div()
                                    .truncate()
                                    .text_caption()
                                    .text_color(pal.text_muted)
                                    .child(localized_action_label(&action)),
                            ),
                    )
                    .selected(selected)
                    .role(Role::Button)
                    .aria_label(aria_label)
                    .on_click(move |_, _, cx| {
                        view.update(cx, |view, cx| {
                            view.select_gesture_direction(direction);
                            cx.notify();
                        });
                    })
                }),
        )
}

/// Per-app bindings are single-action overrides, so they cannot carry a
/// direction map.
fn can_enable_gestures(button: ButtonId, editing_app: Option<&str>) -> bool {
    editing_app.is_none() && button.supports_gesture_mode()
}

fn thumbwheel_body(
    data: &BindingInspectorData<'_>,
    picker: ActionPickerContext<'_>,
    pal: Palette,
    cx: &Context<MouseModelView>,
) -> gpui::Div {
    let wheel_direction = data
        .selected
        .and_then(Selection::thumbwheel_custom_direction)
        .unwrap_or(picker.wheel_direction);
    let preset_picker = ActionPickerContext {
        open: data
            .selected
            .is_some_and(Selection::thumbwheel_presets_open),
        toggle: MouseModelView::toggle_thumbwheel_preset_picker,
        wheel_direction,
        ..picker
    };
    v_flex()
        .gap_3()
        .child(thumbwheel_inspector(data, preset_picker, pal, cx))
        .child(thumbwheel_tap_section(data, picker, pal, cx))
}

fn thumbwheel_inspector(
    data: &BindingInspectorData<'_>,
    picker: ActionPickerContext<'_>,
    pal: Palette,
    cx: &Context<MouseModelView>,
) -> gpui::Div {
    let bindings = data.bindings;
    let editing_app = data.editing_app;
    let overridden = data.overridden;
    let backward = bindings
        .get(&ButtonId::ThumbwheelScrollDown)
        .cloned()
        .unwrap_or_else(|| default_binding(ButtonId::ThumbwheelScrollDown));
    let forward = bindings
        .get(&ButtonId::ThumbwheelScrollUp)
        .cloned()
        .unwrap_or_else(|| default_binding(ButtonId::ThumbwheelScrollUp));
    let current = ThumbwheelPreset::recognize(&backward, &forward);
    let is_overridden = overridden.is_some_and(|overrides| {
        overrides.contains_key(&ButtonId::ThumbwheelScrollDown)
            || overrides.contains_key(&ButtonId::ThumbwheelScrollUp)
    });
    let status = match (editing_app, is_overridden) {
        (Some(app), true) => tr!("actions.overridden_in_app", app => app.to_string()),
        (Some(_), false) => tr!("profiles.inherited_from_default"),
        (None, _) => tr!("profiles.default_profile"),
    };
    let current_label = current.map_or_else(
        || custom_pair_label(&backward, &forward),
        |p| tr!(p.translation_key()),
    );
    let current_icon = current.map_or("action-icons/chevrons-right.svg", ThumbwheelPreset::icon);
    let observer = picker.view.clone();

    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!("pointer.thumb_wheel"),
            Some(status),
            pal,
        ))
        .child(selection_card(
            "inspector-current-thumbwheel-preset",
            tr!("common.preset"),
            current_icon,
            current_label,
            picker,
            pal,
        ))
        .when(picker.open, |panel| {
            panel.child(
                v_flex()
                    .gap_1()
                    .debug_selector(|| "inspector-thumbwheel-presets".into())
                    .child(editor_section(tr!("common.preset"), pal))
                    .children(ThumbwheelPreset::ALL.into_iter().enumerate().map(
                        |(index, preset)| {
                            let selected = current == Some(preset);
                            let observer = observer.clone();
                            MenuRow::choice(
                                ("inspector-thumbwheel", index),
                                Icon::empty().path(preset.icon()).text_color(pal.text_muted),
                                tr!(preset.translation_key()),
                            )
                            .selected(selected)
                            .role(Role::Button)
                            .aria_label(tr!(preset.translation_key()))
                            .on_click(move |_, _, cx| {
                                AppState::apply(cx, |state| state.commit_thumbwheel_preset(preset));
                                observer.update(cx, |view, cx| {
                                    view.close_thumbwheel_preset_picker();
                                    cx.notify();
                                });
                            })
                        },
                    ))
                    .child(thumbwheel_custom_editor(
                        [
                            (ThumbwheelDirection::Up, &forward),
                            (ThumbwheelDirection::Down, &backward),
                        ],
                        data,
                        picker,
                        pal,
                        cx,
                    )),
            )
        })
        .when(is_overridden, |panel| {
            let observer = picker.view.clone();
            panel.child(
                Button::new("inspector-thumbwheel-use-default")
                    .small()
                    .w_full()
                    .icon(IconName::Undo)
                    .label(tr!("profiles.use_the_default_profile"))
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, AppState::clear_app_thumbwheel);
                        observer.update(cx, |view, cx| {
                            view.close_thumbwheel_preset_picker();
                            cx.notify();
                        });
                    }),
            )
        })
}

fn thumbwheel_tap_section(
    data: &BindingInspectorData<'_>,
    picker: ActionPickerContext<'_>,
    pal: Palette,
    cx: &Context<MouseModelView>,
) -> gpui::Div {
    let tap_action = data
        .bindings
        .get(&ButtonId::Thumbwheel)
        .cloned()
        .unwrap_or_else(|| default_binding(ButtonId::Thumbwheel));
    let tap_overridden = data
        .overridden
        .is_some_and(|overrides| overrides.contains_key(&ButtonId::Thumbwheel));
    let tap_status = match (data.editing_app, tap_overridden) {
        (Some(app), true) => tr!("actions.overridden_in_app", app => app.to_string()),
        (Some(_), false) => tr!("profiles.inherited_from_default"),
        (None, _) => tr!("pointer.device_default"),
    };
    let tap_observer = picker.view.clone();
    let on_pick_tap: PickFn = Rc::new(move |action, _window, cx| {
        AppState::apply(cx, |state| {
            state.commit_binding(ButtonId::Thumbwheel, action)
        });
        tap_observer.update(cx, |view, cx| {
            view.close_action_picker();
            cx.notify();
        });
    });

    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!("pointer.thumb_wheel_tap"),
            Some(tap_status),
            pal,
        ))
        .child(current_action_card(&tap_action, picker, pal))
        .when(picker.open, |panel| {
            panel.child(action_library(
                "inspector-thumbwheel-tap",
                Some(&tap_action),
                picker,
                ActionOffer {
                    // Held actions last for a press. A tap releases immediately,
                    // so the button-only extras (DPI Shift, G Shift) stay off
                    // this list. The catalog already leaves them out.
                    extra: &[],
                    hidden: data.hidden_actions,
                    ..ActionOffer::default()
                },
                Release::None,
                &on_pick_tap,
                pal,
                cx,
            ))
        })
        .when(tap_overridden, |panel| {
            let observer = picker.view.clone();
            panel.child(
                control_button("inspector-thumbwheel-tap-use-default")
                    .w_full()
                    .icon(IconName::Undo)
                    .label(tr!("profiles.use_the_default_profile"))
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, |state| state.clear_app_binding(ButtonId::Thumbwheel));
                        observer.update(cx, |view, cx| {
                            view.close_action_picker();
                            cx.notify();
                        });
                    }),
            )
        })
}

/// A pick binds only the chosen direction, so the pair can mix any actions.
fn thumbwheel_custom_editor(
    current: [(ThumbwheelDirection, &Action); 2],
    data: &BindingInspectorData<'_>,
    picker: ActionPickerContext<'_>,
    pal: Palette,
    cx: &Context<MouseModelView>,
) -> impl IntoElement {
    let direction = picker.wheel_direction;
    // A wheel turn fires its action once, so an action that lasts as long as
    // its press (DPI Shift, G-Shift, a held chord) would do nothing or tap.
    let extra: Vec<Action> = data
        .extra_actions
        .iter()
        .filter(|action| !action.is_held())
        .cloned()
        .collect();
    let current_action = current
        .into_iter()
        .find_map(|(side, action)| (side == direction).then_some(action));
    let observer = picker.view.clone();
    let on_pick: PickFn = Rc::new(move |action, _window, cx| {
        AppState::apply(cx, |state| state.commit_binding(direction.button(), action));
        observer.update(cx, |view, cx| {
            view.close_thumbwheel_preset_picker();
            cx.notify();
        });
    });
    v_flex()
        .gap_2()
        .pt_2()
        .child(editor_section(tr!("common.custom"), pal))
        .child(
            h_flex()
                .gap_2()
                .children(ThumbwheelDirection::ALL.into_iter().map(|option| {
                    let (id, label) = match option {
                        ThumbwheelDirection::Up => ("up", tr!("pointer.thumb_wheel_up")),
                        ThumbwheelDirection::Down => ("down", tr!("pointer.thumb_wheel_down")),
                    };
                    let selected = option == direction;
                    let view = picker.view.clone();
                    control_button(format!("inspector-thumbwheel-direction-{id}"))
                        .debug_selector(move || format!("inspector-thumbwheel-direction-{id}"))
                        .selected(selected)
                        .when(selected, |button| {
                            button.selected_border(true, pal).selected_fill(true)
                        })
                        .label(label)
                        .on_click(move |_, _, cx| {
                            view.update(cx, |view, cx| {
                                view.set_thumbwheel_custom_direction(option);
                                cx.notify();
                            });
                        })
                })),
        )
        .child(action_library(
            "inspector-thumbwheel-action",
            current_action,
            picker,
            ActionOffer {
                extra: &extra,
                hidden: data.hidden_actions,
                ..ActionOffer::default()
            },
            Release::None,
            &on_pick,
            pal,
            cx,
        ))
}

fn inspector_heading(
    title: gpui::SharedString,
    status: Option<gpui::SharedString>,
    pal: Palette,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(div().text_heading().child(title))
        .children(status.map(|status| {
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(status)
        }))
}

fn current_action_card(
    action: &Action,
    picker: ActionPickerContext<'_>,
    pal: Palette,
) -> impl IntoElement {
    selection_card(
        "inspector-current-action",
        tr!("actions.current_action"),
        action_icon_path(action),
        localized_action_label(action),
        picker,
        pal,
    )
}

fn gesture_summary_card(picker: ActionPickerContext<'_>, pal: Palette) -> impl IntoElement {
    selection_card(
        "inspector-current-gesture-summary",
        tr!("actions.current_action"),
        GESTURE_BUTTON_ICON,
        tr!("actions.five_directions"),
        picker,
        pal,
    )
}

fn selection_card(
    id: &'static str,
    caption: gpui::SharedString,
    icon: &'static str,
    value: gpui::SharedString,
    picker: ActionPickerContext<'_>,
    pal: Palette,
) -> impl IntoElement {
    let view = picker.view.clone();
    let toggle = picker.toggle;
    let opening = !picker.open;
    let accessible_label = value.clone();
    BaseButton::new(id)
        .debug_selector(move || id.to_string())
        .accessibility_label(accessible_label)
        .aria_expanded(picker.open)
        .flex()
        .flex_col()
        .items_stretch()
        .gap_2()
        .rounded(pal.control_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.control)
        .p_3()
        .cursor_pointer()
        .pressable_fill(false, pal)
        .focus_visible(move |card| card.focus_ring(pal))
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(caption),
        )
        .child(
            h_flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    h_flex()
                        .min_w_0()
                        .items_center()
                        .gap_2()
                        .child(
                            svg()
                                .path(icon)
                                .size_4()
                                .flex_none()
                                .text_color(pal.text_muted),
                        )
                        .child(div().min_w_0().truncate().text_body().child(value)),
                )
                .child(
                    svg()
                        .path(if picker.open {
                            "action-icons/chevrons-up.svg"
                        } else {
                            "action-icons/chevrons-down.svg"
                        })
                        .size_3()
                        .flex_none()
                        .text_color(pal.text_muted),
                ),
        )
        .on_click(move |_, window, cx| {
            view.update(cx, |model, cx| {
                toggle(model, window, cx, opening);
                cx.notify();
            });
        })
}

/// With a release a held action can last as long as its press. Thumb-wheel
/// turns fire once and have none.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Release {
    Delivered,
    None,
}

#[expect(
    clippy::too_many_arguments,
    reason = "the library takes the picker's whole context plus what the control offers"
)]
fn action_library(
    id_prefix: &'static str,
    current: Option<&Action>,
    picker: ActionPickerContext<'_>,
    offer: ActionOffer<'_>,
    release: Release,
    on_pick: &PickFn,
    pal: Palette,
    cx: &Context<MouseModelView>,
) -> impl IntoElement {
    let query = picker.search.read(cx).value();
    let rows = action_rows_with(id_prefix, current, &query, offer, on_pick, pal);
    v_flex()
        .gap_2()
        .pt_1()
        .child(custom_shortcut_editor(
            id_prefix, &picker, release, on_pick, pal,
        ))
        .child(application_editor(
            id_prefix,
            picker.application_input,
            picker.invalid.application,
            Rc::new({
                let view = picker.view.clone();
                move |cx| {
                    view.update(cx, |view, cx| {
                        view.edit_picker_drafts(|drafts| drafts.invalid.application = true);
                        cx.notify();
                    });
                }
            }),
            on_pick,
            pal,
        ))
        .child(command_editor(
            id_prefix,
            picker.command_input,
            picker.invalid.command,
            Rc::new({
                let view = picker.view.clone();
                move |cx| {
                    view.update(cx, |view, cx| {
                        view.edit_picker_drafts(|drafts| drafts.invalid.command = true);
                        cx.notify();
                    });
                }
            }),
            on_pick,
            pal,
        ))
        .child(workflow_button(current, on_pick, WorkflowScope::Bindings))
        .child(editor_section(tr!("actions.actions"), pal))
        .child(control_input(picker.search).cleanable(true))
        .child(
            v_flex()
                .gap_0p5()
                .when(rows.is_empty(), |list| {
                    list.child(
                        div()
                            .py_3()
                            .text_body()
                            .text_color(pal.text_muted)
                            .child(tr!("actions.no_actions_found")),
                    )
                })
                .children(rows),
        )
}

/// Makes the ring's custom action reachable from the plain per-button picker,
/// not just the ring.
#[expect(
    clippy::too_many_lines,
    reason = "the editor lays out its mode, field and error rows inline"
)]
fn custom_shortcut_editor(
    id_prefix: &'static str,
    picker: &ActionPickerContext<'_>,
    release: Release,
    on_pick: &PickFn,
    pal: Palette,
) -> impl IntoElement {
    let input = picker.shortcut_input;
    // Without a release a held chord could only be tapped, so only Tap is offered.
    let mode = match release {
        Release::Delivered => picker.shortcut_mode,
        Release::None => ShortcutMode::Tap,
    };
    let recording = picker.shortcut_recording;
    let view = picker.view;
    let submit_input = input.clone();
    let on_pick = on_pick.clone();
    let record_view = view.clone();
    let view = view.clone();
    v_flex()
        .gap_1()
        .child(editor_section(tr!("action_ring.custom_shortcut"), pal))
        .when(release == Release::Delivered, |editor| {
            editor.child(
                h_flex()
                    .gap_2()
                    .child(shortcut_mode_button(
                        id_prefix,
                        picker,
                        ShortcutMode::Tap,
                        pal,
                    ))
                    .child(shortcut_mode_button(
                        id_prefix,
                        picker,
                        ShortcutMode::Hold,
                        pal,
                    )),
            )
        })
        .child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(move || format!("{id_prefix}-custom-shortcut-input"))
                        .child(control_input(input).cleanable(true)),
                )
                .child(
                    div().track_focus(picker.shortcut_record_focus).child(
                        Button::new(format!("{id_prefix}-custom-shortcut-record"))
                            .debug_selector(move || format!("{id_prefix}-custom-shortcut-record"))
                            .compact()
                            .selected(recording)
                            .label(if recording {
                                tr!("common.cancel")
                            } else {
                                tr!("actions.record_shortcut")
                            })
                            .on_click(move |_, window, cx| {
                                record_view.update(cx, |view, cx| {
                                    view.toggle_shortcut_recording(window, cx);
                                });
                            }),
                    ),
                )
                .child(
                    Button::new(format!("{id_prefix}-custom-shortcut-add"))
                        .debug_selector(move || format!("{id_prefix}-custom-shortcut-add"))
                        .compact()
                        .label(tr!("common.add"))
                        .on_click(move |_, window, cx| {
                            let shortcut = submit_input.read(cx).value().to_string();
                            match shortcut.parse::<openlogi_core::binding::KeyCombo>() {
                                Ok(combo) => (on_pick)(mode.action(combo), window, cx),
                                Err(_) => view.update(cx, |view, cx| {
                                    view.edit_picker_drafts(|drafts| {
                                        drafts.invalid.shortcut = Some(ShortcutError::Unrecognized);
                                    });
                                    cx.notify();
                                }),
                            }
                        }),
                ),
        )
        .when(recording, |editor| {
            editor.child(
                div()
                    .debug_selector(move || format!("{id_prefix}-custom-shortcut-recording"))
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("actions.press_the_shortcut_to_record")),
            )
        })
        .when_some(picker.invalid.shortcut, |editor, error| {
            editor.child(
                div()
                    .debug_selector(move || format!("{id_prefix}-custom-shortcut-error"))
                    .text_caption()
                    .text_color(pal.text_danger)
                    .child(match error {
                        ShortcutError::Unrecognized => {
                            tr!("action_ring.custom_action_invalid_input")
                        }
                        ShortcutError::ShiftedSymbol => tr!("actions.shifted_symbol_unrecordable"),
                    }),
            )
        })
}

fn shortcut_mode_button(
    id_prefix: &'static str,
    picker: &ActionPickerContext<'_>,
    option: ShortcutMode,
    pal: Palette,
) -> impl IntoElement {
    let (id, label) = match option {
        ShortcutMode::Tap => ("tap", tr!("actions.shortcut_tap")),
        ShortcutMode::Hold => ("hold", tr!("actions.shortcut_hold")),
    };
    let selected = picker.shortcut_mode == option;
    let view = picker.view.clone();
    control_button(format!("{id_prefix}-shortcut-{id}"))
        .debug_selector(move || format!("{id_prefix}-shortcut-{id}"))
        .selected(selected)
        .when(selected, |button| {
            button.selected_border(true, pal).selected_fill(true)
        })
        .label(label)
        .on_click(move |_, _, cx| {
            view.update(cx, |view, cx| {
                view.edit_picker_drafts(|drafts| drafts.shortcut_mode = option);
                cx.notify();
            });
        })
}

fn gesture_action(
    gesture_map: &BTreeMap<GestureDirection, Action>,
    button: ButtonId,
    direction: GestureDirection,
) -> Action {
    gesture_map.get(&direction).cloned().unwrap_or_else(|| {
        if direction == GestureDirection::Click {
            default_binding(button)
        } else {
            Action::None
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profile_offers_gestures_for_every_supported_button() {
        let supported: Vec<_> = ButtonId::ALL
            .into_iter()
            .filter(|button| can_enable_gestures(*button, None))
            .collect();

        assert_eq!(
            supported,
            vec![
                ButtonId::MiddleClick,
                ButtonId::Back,
                ButtonId::Forward,
                ButtonId::DpiToggle,
                ButtonId::GestureButton,
                ButtonId::HapticPanel,
            ]
        );
    }

    #[test]
    fn per_app_profile_does_not_offer_forward_gesture_mode() {
        assert!(!can_enable_gestures(
            ButtonId::Forward,
            Some("com.apple.Safari")
        ));
    }

    static NO_DRAG_HOLD: BTreeMap<ButtonId, HeldDrag> = BTreeMap::new();

    fn global_profile<'a>(
        bindings: &'a BTreeMap<ButtonId, Action>,
        gesture_maps: &'a BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
        wheel_hold: &'a BTreeSet<ButtonId>,
        drag_hold: &'a BTreeMap<ButtonId, HeldDrag>,
    ) -> BindingInspectorData<'a> {
        BindingInspectorData {
            selected: None,
            bindings,
            layout: None,
            gesture_maps,
            dpi_gestures: false,
            extra_actions: &[],
            hidden_actions: &[],
            flash: None,
            virtual_thumbwheel: true,
            drag_hold_capable: true,
            wheel_hold,
            drag_hold,
            editing_app: None,
            overridden: None,
            press_force: None,
        }
    }

    #[test]
    fn a_g_button_on_its_stock_function_reads_as_the_device_default() {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        let (bindings, gesture_maps, held) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        let mut data = global_profile(&bindings, &gesture_maps, &held, &NO_DRAG_HOLD);
        data.layout = Some(&openlogi_core::binding::G502_LIGHTSPEED);
        assert_eq!(
            button_status(ButtonId::G6, &Action::DpiShift, &data, false),
            tr!("pointer.device_default")
        );
        data.layout = None;
        assert_eq!(
            button_status(ButtonId::G6, &Action::DpiShift, &data, false),
            tr!("profiles.customized")
        );
    }

    #[test]
    fn a_button_holding_the_wheel_reads_customized_even_with_its_default_click() {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        let (bindings, gesture_maps) = (BTreeMap::new(), BTreeMap::new());
        let action = default_binding(ButtonId::Back);
        let plain = BTreeSet::new();
        let data = global_profile(&bindings, &gesture_maps, &plain, &NO_DRAG_HOLD);
        assert_eq!(
            button_status(ButtonId::Back, &action, &data, false),
            tr!("pointer.device_default")
        );
        let held = BTreeSet::from([ButtonId::Back]);
        let data = global_profile(&bindings, &gesture_maps, &held, &NO_DRAG_HOLD);
        assert_eq!(
            button_status(ButtonId::Back, &action, &data, false),
            tr!("profiles.customized")
        );
    }

    #[test]
    fn back_lists_every_mode_its_mouse_can_run() {
        use super::modes::{ButtonMode, offered_modes};

        let (bindings, gesture_maps, plain) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        let mut data = global_profile(&bindings, &gesture_maps, &plain, &NO_DRAG_HOLD);
        let all = if cfg!(target_os = "macos") {
            vec![
                ButtonMode::Single,
                ButtonMode::Gestures,
                ButtonMode::ScrollSideways,
                ButtonMode::HoldAndDrag,
            ]
        } else {
            vec![
                ButtonMode::Single,
                ButtonMode::Gestures,
                ButtonMode::ScrollSideways,
            ]
        };
        assert_eq!(offered_modes(ButtonId::Back, &data), all);

        data.virtual_thumbwheel = false;
        data.drag_hold_capable = false;
        assert_eq!(
            offered_modes(ButtonId::Back, &data),
            vec![ButtonMode::Single, ButtonMode::Gestures]
        );
        assert_eq!(
            offered_modes(ButtonId::MiddleClick, &data),
            vec![ButtonMode::Single, ButtonMode::Gestures]
        );
        assert_eq!(
            offered_modes(ButtonId::DpiToggle, &data),
            vec![ButtonMode::Single],
            "DPI gestures need the device to report them"
        );
    }

    #[test]
    fn a_mode_the_mouse_cannot_run_stays_listed_while_the_button_is_in_it() {
        use super::modes::{ButtonMode, offered_modes};

        let (bindings, gesture_maps) = (BTreeMap::new(), BTreeMap::new());
        let held = BTreeSet::from([ButtonId::Forward]);
        let drags = BTreeMap::from([(ButtonId::Back, HeldDrag::TwoFingerSwipe)]);
        let mut data = global_profile(&bindings, &gesture_maps, &held, &drags);
        data.virtual_thumbwheel = false;
        data.drag_hold_capable = false;

        assert_eq!(
            ButtonMode::of(ButtonId::Forward, &data),
            ButtonMode::ScrollSideways
        );
        assert!(offered_modes(ButtonId::Forward, &data).contains(&ButtonMode::ScrollSideways));
        assert_eq!(
            ButtonMode::of(ButtonId::Back, &data),
            ButtonMode::HoldAndDrag
        );
        assert!(offered_modes(ButtonId::Back, &data).contains(&ButtonMode::HoldAndDrag));
    }
}
