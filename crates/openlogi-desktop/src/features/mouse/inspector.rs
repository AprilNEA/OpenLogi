//! Fixed binding inspector for the Buttons workspace.

use crate::ui::theme::FocusRingStyle as _;
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui::{
    Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement, Role,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _, px, rgb,
    svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _, button::Button, h_flex,
    input::InputState, scroll::ScrollableElement as _, v_flex,
};
use openlogi_core::binding::{
    Action, ButtonId, GamingLayout, GestureDirection, LONG_PRESS_THRESHOLD, LongPressBinding,
    default_binding, default_binding_on,
};

use super::editor_mode::{PickerTarget, Selection};
use super::force_sensing::{PressForce, force_sensing_row};
use super::thumbwheel::{ThumbwheelDirection, ThumbwheelPreset, custom_pair_label};
use super::view::MouseModelView;
use crate::features::binding_editor::{
    ActionOffer, GESTURE_BUTTON_ICON, PickFn, action_icon_path, action_rows_with,
    application_editor, command_editor, editor_section, gesture_direction_icon,
};
use crate::state::AppState;
use crate::ui::action::localized_action_label;
use crate::ui::components::{MenuRow, Toggle, control_button, control_input, toggle_row};
use crate::ui::theme::{
    self, ACCENT_BLUE, Palette, PressableStyle as _, SelectableStyle as _, Typography as _,
};

pub(super) const INSPECTOR_W: f32 = 328.;

#[derive(Clone, Copy)]
pub(super) struct BindingInspectorData<'a> {
    pub selected: Option<&'a Selection>,
    pub bindings: &'a BTreeMap<ButtonId, Action>,
    /// The device's G-series layout, which names the stock functions of its
    /// G buttons. `None` for a device without one.
    pub layout: Option<&'a GamingLayout>,
    pub gesture_maps: &'a BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
    pub dpi_gestures: bool,
    /// The device reports raw wheel on Back/Forward, so holding one can
    /// scroll sideways (`Capabilities::virtual_thumbwheel`).
    pub virtual_thumbwheel: bool,
    /// Buttons that hold the wheel to scroll sideways, from the global profile.
    pub wheel_hold: &'a BTreeSet<ButtonId>,
    /// The action holding each long-press button runs, from the global
    /// profile.
    pub long_press: &'a BTreeMap<ButtonId, Action>,
    pub editing_app: Option<&'a str>,
    pub overridden: Option<&'a BTreeMap<ButtonId, Action>>,
    /// The haptic panel's press-force row, present only while
    /// [`ForceSensingFacts::current`](super::force_sensing::ForceSensingFacts::current)
    /// says it shows.
    pub press_force: Option<PressForce<'a>>,
    pub extra_actions: &'a [Action],
    /// Catalog actions the picker leaves out.
    pub hidden_actions: &'a [Action],
}

#[derive(Clone, Copy)]
pub(super) struct ActionPickerContext<'a> {
    /// Whether this card's picker is expanded.
    pub open: bool,
    /// What the open picker binds, or `None` while it is closed.
    pub target: Option<PickerTarget>,
    pub search: &'a Entity<InputState>,
    pub shortcut_input: &'a Entity<InputState>,
    pub application_input: &'a Entity<InputState>,
    pub command_input: &'a Entity<InputState>,
    pub shortcut_mode: ShortcutMode,
    /// The thumb-wheel direction the custom thumb-wheel editor binds.
    pub wheel_direction: ThumbwheelDirection,
    /// Whether Record is waiting for the next key press.
    pub shortcut_recording: bool,
    /// The Record button's area, which holds focus while recording.
    pub shortcut_record_focus: &'a FocusHandle,
    pub invalid: InvalidDrafts,
    pub view: &'a Entity<MouseModelView>,
    /// Flips this card's own disclosure. The thumb wheel's rotation preset
    /// and its tap each pass their own, so opening one leaves the other alone.
    pub toggle: fn(&mut MouseModelView, &mut Window, &mut Context<MouseModelView>, bool),
}

/// Which custom-action editors rejected their last Add, so each shows an
/// inline error until its text changes or the picker reopens.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct InvalidDrafts {
    pub shortcut: Option<ShortcutError>,
    pub application: bool,
    pub command: bool,
}

/// Why the custom shortcut editor shows an error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShortcutError {
    /// The typed text, or the recorded key, is not a chord a shortcut can
    /// send.
    Unrecognized,
    /// Record saw Shift with a digit or symbol key, which it cannot record
    /// (see [`Recording::ShiftedSymbol`]). Typing the chord still works.
    ///
    /// [`Recording::ShiftedSymbol`]: crate::features::binding_editor::Recording::ShiftedSymbol
    ShiftedSymbol,
}

/// Whether the custom shortcut editor records a tapped or a held chord.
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
        ),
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
    let summary = match (app, override_count) {
        (Some(app), 0) => tr!(
            "profiles.app_profile_no_overrides",
            app => app.to_string()
        ),
        (Some(app), 1) => tr!(
            "profiles.app_profile_single_override",
            app => app.to_string()
        ),
        (Some(app), count) => tr!(
            "profiles.app_profile_override_count",
            app => app.to_string(),
            count => count.to_string()
        ),
        (None, _) => tr!("profiles.select_device_button_description"),
    };
    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!("actions.button_inspector"),
            None,
            pal,
        ))
        .child(div().text_body().text_color(pal.text_muted).child(summary))
}

#[expect(
    clippy::too_many_lines,
    reason = "the button inspector lays out its rows inline"
)]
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
    // The global profile edits the hold action; an app profile only shows
    // that its own action replaces it.
    let hold = data
        .editing_app
        .is_none()
        .then(|| data.long_press.get(&button))
        .flatten();
    // A picker open on the hold shows only with the hold card: the view
    // closes it when another profile comes under edit, and never reads it as
    // the press.
    let binds_hold = picker.target == Some(PickerTarget::Hold);
    let observer = picker.view.clone();
    let on_pick: PickFn = Rc::new(move |action, _window, cx| {
        AppState::apply(cx, |state| {
            if binds_hold {
                state.commit_long_press(button, Some(action))
            } else {
                state.commit_binding(button, action)
            }
        });
        observer.update(cx, |view, cx| {
            view.close_action_picker();
            cx.notify();
        });
    });
    let press_picker = ActionPickerContext {
        open: picker.open && !binds_hold,
        ..picker
    };
    // A long press runs its press action on release, so that one cannot be
    // held; its hold action can hold a chord until release. The held
    // actions the picker adds for a plain press (DPI Shift, G-Shift) start
    // with the press itself, so neither arm offers them.
    let (offer, release) = if hold.is_some() {
        (
            ActionOffer {
                extra: &[],
                hidden: data.hidden_actions,
            },
            if binds_hold {
                Release::Delivered
            } else {
                Release::None
            },
        )
    } else {
        (
            ActionOffer {
                extra: data.extra_actions,
                hidden: data.hidden_actions,
            },
            Release::Delivered,
        )
    };

    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!(button.translation_key()),
            Some(button_status(button, &action, data, overridden)),
            pal,
        ))
        .child(if hold.is_some() {
            press_action_card(&action, press_picker, pal).into_any_element()
        } else {
            current_action_card(&action, press_picker, pal).into_any_element()
        })
        .children(long_press_section(
            button, &action, hold, data, overridden, picker, pal,
        ))
        .children(wheel_hold_section(
            button,
            data,
            overridden,
            picker.view,
            pal,
        ))
        .when(overridden, |panel| {
            let observer = picker.view.clone();
            panel.child(
                control_button("inspector-use-default")
                    .w_full()
                    .icon(IconName::Undo)
                    .label(tr!("profiles.use_the_default_profile"))
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, |state| state.clear_app_binding(button));
                        observer.update(cx, |view, cx| {
                            view.close_action_picker();
                            cx.notify();
                        });
                    }),
            )
        })
        .when(can_enable_gestures(button, data.editing_app), |panel| {
            let observer = picker.view.clone();
            let unavailable = button == ButtonId::DpiToggle && !data.dpi_gestures;
            panel
                .child(
                    control_button("inspector-use-gestures")
                        .w_full()
                        .icon(Icon::empty().path(GESTURE_BUTTON_ICON))
                        .label(tr!("actions.use_gestures"))
                        .disabled(unavailable)
                        .on_click(move |_, _, cx| {
                            AppState::apply(cx, |state| state.commit_gesture_mode(button, true));
                            observer.update(cx, |view, cx| {
                                view.select_gesture_direction(GestureDirection::Click);
                                cx.notify();
                            });
                        }),
                )
                .when(unavailable, |panel| {
                    panel.child(
                        div()
                            .text_body()
                            .text_color(pal.text_muted)
                            .child(tr!("actions.dpi_gestures_unavailable")),
                    )
                })
        })
        .children(
            data.press_force
                .map(|press_force| force_sensing_row(press_force, pal)),
        )
        .when(picker.open, |panel| {
            panel.child(action_library(
                "inspector-action",
                Some(match hold {
                    Some(hold) if binds_hold => hold,
                    _ => &action,
                }),
                picker,
                offer,
                release,
                &on_pick,
                pal,
                cx,
            ))
        })
}

/// The long-press control: in the global profile, the switch and, while it
/// is on, the card that picks the hold action; in an app profile that has not
/// overridden a long-press button, a note that an action picked there
/// replaces the hold too. `press` is the action the button runs when
/// clicked; `hold` is the hold action the global profile edits.
fn long_press_section(
    button: ButtonId,
    press: &Action,
    hold: Option<&Action>,
    data: &BindingInspectorData<'_>,
    overridden: bool,
    picker: ActionPickerContext<'_>,
    pal: Palette,
) -> Option<gpui::AnyElement> {
    match data.editing_app {
        None if button.supports_long_press() => Some(
            v_flex()
                .gap_3()
                .child(long_press_row(
                    button,
                    press,
                    hold.is_some(),
                    picker.view,
                    pal,
                ))
                .children(hold.map(|hold| {
                    hold_action_card(
                        hold,
                        ActionPickerContext {
                            open: picker.target == Some(PickerTarget::Hold),
                            toggle: MouseModelView::toggle_hold_picker,
                            ..picker
                        },
                        pal,
                    )
                }))
                .into_any_element(),
        ),
        Some(app) if data.long_press.contains_key(&button) && !overridden => Some(
            div()
                .debug_selector(|| "inspector-long-press-app-note".into())
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!(
                    "actions.app_profile_action_replaces_long_press",
                    app => app.to_string()
                ))
                .into_any_element(),
        ),
        _ => None,
    }
}

/// The long-press switch. On, holding the button runs an action of its own,
/// which starts as nothing until one is picked; off, the hold action goes
/// and the press keeps its own.
///
/// The gesture inspector offers it too: turning it on there leaves gesture
/// mode, so the selected direction goes back to Click.
///
/// A press that lasts only while the button is held (DPI Shift, G-Shift)
/// cannot run on release, so the switch stays off and says why.
fn long_press_row(
    button: ButtonId,
    press: &Action,
    enabled: bool,
    view: &Entity<MouseModelView>,
    pal: Palette,
) -> impl IntoElement {
    let observer = view.clone();
    let refused = !enabled && !LongPressBinding::takes_press(press);
    let description = if refused {
        tr!(
            "actions.held_press_takes_no_hold_action",
            action => localized_action_label(press)
        )
    } else {
        tr!(
            "actions.another_action_when_held_description",
            seconds => held_seconds()
        )
    };
    toggle_row(
        "inspector-long-press-row",
        pal,
        tr!("actions.another_action_when_held"),
        description,
        Toggle::new("inspector-long-press-toggle")
            .selected(enabled)
            .disabled(refused)
            .on_change(move |enabled, _window, cx| {
                let hold = enabled.then_some(Action::None);
                AppState::apply(cx, |state| state.commit_long_press(button, hold));
                observer.update(cx, |view, cx| {
                    view.select_gesture_direction(GestureDirection::Click);
                    cx.notify();
                });
            }),
    )
}

/// How long a long press is held, in seconds, as the inspector shows it.
fn held_seconds() -> String {
    format!("{:.1}", LONG_PRESS_THRESHOLD.as_secs_f32())
}

/// The heading's status line. A button that holds the wheel, or has a hold
/// action, is customized even while its press keeps the default action.
fn button_status(
    button: ButtonId,
    action: &Action,
    data: &BindingInspectorData<'_>,
    overridden: bool,
) -> gpui::SharedString {
    let default = *action == default_binding_on(data.layout, button)
        && !data.wheel_hold.contains(&button)
        && !data.long_press.contains_key(&button);
    match (data.editing_app, overridden, default) {
        (Some(app), true, _) => tr!("actions.overridden_in_app", app => app.to_string()),
        (Some(_), false, _) => tr!("profiles.inherited_from_default"),
        (None, _, true) => tr!("pointer.device_default"),
        (None, _, false) => tr!("profiles.customized"),
    }
}

/// Back/Forward's wheel-hold control: the switch in the global profile, or,
/// in an app profile that has not overridden the button, a note that an
/// action picked there replaces it.
fn wheel_hold_section(
    button: ButtonId,
    data: &BindingInspectorData<'_>,
    overridden: bool,
    view: &Entity<MouseModelView>,
    pal: Palette,
) -> Option<gpui::AnyElement> {
    let enabled = data.wheel_hold.contains(&button);
    match data.editing_app {
        None if button.supports_wheel_hold() && (data.virtual_thumbwheel || enabled) => {
            Some(wheel_hold_row(button, enabled, view, pal).into_any_element())
        }
        Some(app) if enabled && !overridden => Some(
            div()
                .debug_selector(|| "inspector-wheel-hold-app-note".into())
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!(
                    "actions.app_profile_action_replaces_wheel_hold",
                    app => app.to_string()
                ))
                .into_any_element(),
        ),
        _ => None,
    }
}

/// Back/Forward's wheel-hold switch. Shown only in the global profile: a
/// per-app entry holds one action, so the mode is device-wide. Turning it
/// off stays possible on a device that does not report raw wheel, so a
/// binding carried over from another mouse can be removed.
///
/// The gesture inspector offers it too. Turning it on there leaves gesture
/// mode, stashing the direction map, so the selected direction goes back
/// to Click as "Use a single action" does.
fn wheel_hold_row(
    button: ButtonId,
    enabled: bool,
    view: &Entity<MouseModelView>,
    pal: Palette,
) -> impl IntoElement {
    let observer = view.clone();
    toggle_row(
        "inspector-wheel-hold-row",
        pal,
        tr!("actions.hold_to_scroll_sideways"),
        tr!("actions.hold_to_scroll_sideways_description"),
        Toggle::new("inspector-wheel-hold-toggle")
            .selected(enabled)
            .on_change(move |enabled, _window, cx| {
                AppState::apply(cx, |state| state.commit_wheel_hold(button, *enabled));
                if *enabled {
                    observer.update(cx, |view, cx| {
                        view.select_gesture_direction(GestureDirection::Click);
                        cx.notify();
                    });
                }
            }),
    )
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
    // Gesture mode never holds the wheel, so the switch here is off and only
    // turning it on is useful, which needs measured raw wheel.
    let offer_wheel_hold = button.supports_wheel_hold() && data.virtual_thumbwheel;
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
    let turn_off = picker.view.clone();

    v_flex()
        .gap_3()
        .child(inspector_heading(
            tr!(button.translation_key()),
            Some(tr!("actions.five_directions")),
            pal,
        ))
        .child(gesture_directions(
            direction,
            gesture_map,
            button,
            picker.view,
            pal,
        ))
        .child(current_action_card(&current, picker, pal))
        .when(offer_wheel_hold, |panel| {
            panel.child(wheel_hold_row(button, false, picker.view, pal))
        })
        .when(button.supports_long_press(), |panel| {
            let click = gesture_action(gesture_map, button, GestureDirection::Click);
            panel.child(long_press_row(button, &click, false, picker.view, pal))
        })
        .child(
            control_button("inspector-single-action")
                .w_full()
                .label(tr!("actions.use_a_single_action"))
                .on_click(move |_, _, cx| {
                    AppState::apply(cx, |state| state.commit_gesture_mode(button, false));
                    turn_off.update(cx, |view, cx| {
                        view.select_gesture_direction(GestureDirection::Click);
                        cx.notify();
                    });
                }),
        )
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
                    MenuRow::new(("inspector-direction", index))
                        .selected(selected)
                        .role(Role::Button)
                        .aria_label(aria_label)
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_2()
                                // `.size_4()` is not decoration: a bare `Icon`
                                // falls through to the current font size, which
                                // would leave these a step under the 16px leading
                                // column the action rows below use.
                                .child(gesture_direction_icon(direction).size_4())
                                .child(
                                    v_flex()
                                        .min_w_0()
                                        .child(
                                            div()
                                                .text_body()
                                                .child(tr!(direction.translation_key())),
                                        )
                                        .child(
                                            div()
                                                .truncate()
                                                .text_caption()
                                                .text_color(pal.text_muted)
                                                .child(localized_action_label(&action)),
                                        ),
                                ),
                        )
                        .when(selected, |row| {
                            row.child(
                                Icon::new(IconName::Check)
                                    .size_3()
                                    .text_color(rgb(ACCENT_BLUE)),
                            )
                        })
                        .on_click(move |_, _, cx| {
                            view.update(cx, |view, cx| {
                                view.select_gesture_direction(direction);
                                cx.notify();
                            });
                        })
                }),
        )
}

/// Whether the default-profile inspector may promote `button` into gesture
/// mode. Per-app bindings are single-action overrides, so they cannot carry a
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

#[expect(
    clippy::too_many_lines,
    reason = "the thumb-wheel inspector lays out its rows inline"
)]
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
                            MenuRow::new(("inspector-thumbwheel", index))
                                .selected(selected)
                                .role(Role::Button)
                                .aria_label(tr!(preset.translation_key()))
                                .child(
                                    h_flex()
                                        .items_center()
                                        .gap_2()
                                        .child(
                                            svg()
                                                .path(preset.icon())
                                                .size_4()
                                                .text_color(pal.text_muted),
                                        )
                                        .child(div().child(tr!(preset.translation_key()))),
                                )
                                .when(selected, |row| {
                                    row.child(
                                        Icon::new(IconName::Check)
                                            .size_3()
                                            .text_color(rgb(ACCENT_BLUE)),
                                    )
                                })
                                .on_click(move |_, _, cx| {
                                    AppState::apply(cx, |state| {
                                        state.commit_thumbwheel_preset(preset)
                                    });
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

/// The thumb wheel's capacitive tap, bound like a button below the rotation
/// preset in the wheel's inspector.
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

/// Custom actions for the thumb wheel, one direction at a time: the
/// Up / Down choice, then the same action library a button's picker offers.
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

/// The press card of a long-press button: the action a press shorter than
/// the hold runs.
fn press_action_card(
    action: &Action,
    picker: ActionPickerContext<'_>,
    pal: Palette,
) -> impl IntoElement {
    selection_card(
        "inspector-current-action",
        tr!("actions.on_press"),
        action_icon_path(action),
        localized_action_label(action),
        picker,
        pal,
    )
}

/// The card that picks the action holding a long-press button runs.
fn hold_action_card(
    action: &Action,
    picker: ActionPickerContext<'_>,
    pal: Palette,
) -> impl IntoElement {
    selection_card(
        "inspector-hold-action",
        tr!("actions.when_held", seconds => held_seconds()),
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

/// Whether the control the picker binds delivers a release, so a held action
/// can last as long as its press. Thumb-wheel turns fire once and have none.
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

/// A single-field "Custom Shortcut" editor, matching the Action Ring editor's
/// `shortcut_editor` (`features/action_ring/editor.rs`) so the same custom
/// action is reachable from the plain per-button picker, not just the ring.
/// Record fills the field from the next key press; Add commits the field.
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

/// One Tap / Hold segment of the custom shortcut editor; the current mode
/// takes the selected border and fill.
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

    static NO_LONG_PRESS: BTreeMap<ButtonId, Action> = BTreeMap::new();

    fn global_profile<'a>(
        bindings: &'a BTreeMap<ButtonId, Action>,
        gesture_maps: &'a BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>>,
        wheel_hold: &'a BTreeSet<ButtonId>,
    ) -> BindingInspectorData<'a> {
        BindingInspectorData {
            selected: None,
            bindings,
            layout: None,
            gesture_maps,
            dpi_gestures: false,
            extra_actions: &[],
            hidden_actions: &[],
            virtual_thumbwheel: true,
            wheel_hold,
            long_press: &NO_LONG_PRESS,
            editing_app: None,
            overridden: None,
            press_force: None,
        }
    }

    #[test]
    fn a_g_button_on_its_stock_function_reads_as_the_device_default() {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        let (bindings, gesture_maps, held) = (BTreeMap::new(), BTreeMap::new(), BTreeSet::new());
        let mut data = global_profile(&bindings, &gesture_maps, &held);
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
        let data = global_profile(&bindings, &gesture_maps, &plain);
        assert_eq!(
            button_status(ButtonId::Back, &action, &data, false),
            tr!("pointer.device_default")
        );
        let held = BTreeSet::from([ButtonId::Back]);
        let data = global_profile(&bindings, &gesture_maps, &held);
        assert_eq!(
            button_status(ButtonId::Back, &action, &data, false),
            tr!("profiles.customized")
        );
    }
}
