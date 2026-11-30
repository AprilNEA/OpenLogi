//! Manual modes (binding layers) editor for a device.
//!
//! Lets users create and delete named modes under `[devices.<id>.modes]`,
//! choose the device's `default_mode`, activate a mode live on the agent, and
//! configure per-mode button overrides that layer above `[devices.<id>.bindings]`
//! and below `[devices.<id>.per_app_bindings]`.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use gpui::{
    AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement, Render, Role,
    SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px, rgb, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Disableable as _, Icon,
    button::ButtonVariants as _,
    h_flex,
    input::{InputEvent, InputState},
    v_flex,
};
use openlogi_core::binding::{Action, Binding, ButtonId};
use openlogi_core::config::normalize_mode_name;
use openlogi_core::hid::DeviceRoute;
use openlogi_ui::action_icons::MODE_SWITCH_ICON;

use crate::features::binding_editor::{
    ActionOffer, PickFn, action_icon_path, action_rows_with, compact_panel, editor_scroll_list,
};
use crate::state::{AppState, DeviceKey, DeviceRecord, StateEvent};
use crate::ui::action::localized_action_label;
use crate::ui::components::{PanelCard, control_button, control_input, localize_placeholder};
use crate::ui::section::section_label;
use crate::ui::theme::{
    self, ACCENT_BLUE, FocusRingStyle as _, Palette, PressableStyle as _, Typography as _,
};

/// Default buttons offered for per-mode overrides on a mouse or pointer device.
const PRIMARY_MODE_BUTTONS: &[ButtonId] = &[
    ButtonId::MiddleClick,
    ButtonId::Back,
    ButtonId::Forward,
    ButtonId::DpiToggle,
    ButtonId::GestureButton,
    ButtonId::ThumbwheelScrollUp,
    ButtonId::ThumbwheelScrollDown,
];

/// Device-detail panel for creating, activating, and editing manual modes.
pub struct ModesPanel {
    device_key: Option<DeviceKey>,
    selected_mode: Option<String>,
    editing_button: Option<ButtonId>,
    new_mode_input: Entity<InputState>,
    action_search: Entity<InputState>,
    #[expect(
        dead_code,
        reason = "held to keep the Enter-to-create subscription alive"
    )]
    new_mode_sub: Subscription,
    #[expect(dead_code, reason = "held to keep live picker filtering alive")]
    search_sub: Subscription,
    #[expect(dead_code, reason = "held to keep AppState repaints alive")]
    state_obs: Subscription,
}

impl ModesPanel {
    /// Construct the manual-modes editor panel for the device detail workspace.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let new_mode_input = cx
            .new(|cx| InputState::new(window, cx).placeholder(tr!("modes.mode_name_placeholder")));
        let action_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("actions.search_actions")));

        let new_mode_sub = cx.subscribe_in(
            &new_mode_input,
            window,
            |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create_mode_from_input(window, cx);
                }
            },
        );
        let search_sub = cx.subscribe(&action_search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::BindingsChanged(_) | StateEvent::AgentChanged
            )
        });

        Self {
            device_key: None,
            selected_mode: None,
            editing_button: None,
            new_mode_input,
            action_search,
            new_mode_sub,
            search_sub,
            state_obs,
        }
    }

    fn create_mode_from_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.new_mode_input.read(cx).value().to_string();
        let Some(name) = normalize_mode_name(&raw) else {
            return;
        };
        let Some(key) = AppState::try_read(cx)
            .and_then(AppState::current_record)
            .map(DeviceRecord::device_key)
        else {
            return;
        };
        let created_name = name.to_owned();
        AppState::apply(cx, |state| state.commit_create_mode(&key, name));
        self.new_mode_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        self.selected_mode = Some(created_name);
        self.editing_button = None;
        cx.notify();
    }

    fn sync_device_selection(&mut self, key: &DeviceKey, available: &[String], active: &str) {
        if self.device_key.as_ref() != Some(key) {
            self.device_key = Some(key.clone());
            self.selected_mode = Some(active.to_owned());
            self.editing_button = None;
            return;
        }
        let still_present = self
            .selected_mode
            .as_ref()
            .is_some_and(|selected| available.iter().any(|mode| mode == selected));
        if !still_present {
            self.selected_mode = Some(active.to_owned());
            self.editing_button = None;
        }
    }
}

/// Snapshot of mode state read once per render frame for the current device.
struct ModesViewData {
    device_key: DeviceKey,
    route: Option<DeviceRoute>,
    online: bool,
    active_mode: String,
    default_mode: String,
    available_modes: Vec<String>,
    named_modes: BTreeSet<String>,
    base_bindings: BTreeMap<ButtonId, Action>,
    mode_bindings: BTreeMap<ButtonId, Binding>,
    mode_actions: Vec<Action>,
}

impl ModesViewData {
    fn read(selected_mode: Option<&str>, cx: &gpui::App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        let record = state.current_record()?;
        let device_key = record.device_key();
        let config_key = device_key.as_str();
        let active_mode = state.active_mode_for(config_key);
        let default_mode = state.default_mode_for(config_key).to_owned();
        let available_modes = state.available_modes_for(config_key);
        let named_modes: BTreeSet<String> =
            state.device_modes_for(config_key).into_iter().collect();
        let effective_selected = selected_mode
            .filter(|mode| available_modes.iter().any(|candidate| candidate == mode))
            .unwrap_or(&active_mode);
        let mode_bindings = state
            .mode_bindings_for(config_key, effective_selected)
            .cloned()
            .unwrap_or_default();

        Some(Self {
            route: record.route.clone(),
            online: record.is_online(),
            base_bindings: state.base_button_bindings_for(config_key),
            mode_actions: state.mode_actions_for(config_key),
            device_key,
            active_mode,
            default_mode,
            available_modes,
            named_modes,
            mode_bindings,
        })
    }
}

impl Render for ModesPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        localize_placeholder(
            &self.new_mode_input,
            tr!("modes.mode_name_placeholder"),
            window,
            cx,
        );
        localize_placeholder(
            &self.action_search,
            tr!("actions.search_actions"),
            window,
            cx,
        );

        let pal = theme::palette(cx);
        let Some(data) = ModesViewData::read(self.selected_mode.as_deref(), cx) else {
            return v_flex().w_full();
        };

        self.sync_device_selection(&data.device_key, &data.available_modes, &data.active_mode);
        let selected_mode = self
            .selected_mode
            .clone()
            .unwrap_or_else(|| data.active_mode.clone());
        let is_named_mode = data.named_modes.contains(&selected_mode);
        let view = cx.entity();

        let modes_card = PanelCard::new(
            tr!("modes.title"),
            Icon::empty().path(MODE_SWITCH_ICON),
            v_flex()
                .gap_3()
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("modes.description")),
                )
                .child(mode_list(&data, &selected_mode, &view, pal))
                .child(add_mode_row(&self.new_mode_input, &view, pal))
                .into_any_element(),
        );

        let bindings_card = PanelCard::new(
            tr!("modes.bindings_heading", mode => selected_mode.clone()),
            Icon::empty().path("action-icons/mouse-pointer-click.svg"),
            if is_named_mode {
                let query = self.action_search.read(cx).value().to_string();
                named_mode_bindings_body(
                    &data,
                    &selected_mode,
                    self.editing_button,
                    &self.action_search,
                    &query,
                    &view,
                    pal,
                )
                .into_any_element()
            } else {
                base_mode_summary_body(&data, pal).into_any_element()
            },
        );

        v_flex()
            .w_full()
            .gap_4()
            .child(modes_card)
            .child(bindings_card)
    }
}

/// The list of available modes (base layer + named modes) with live activation,
/// default selection, and deletion controls.
fn mode_list(
    data: &ModesViewData,
    selected_mode: &str,
    view: &Entity<ModesPanel>,
    pal: Palette,
) -> impl IntoElement {
    v_flex().gap_1p5().children(
        data.available_modes
            .iter()
            .enumerate()
            .map(|(index, mode)| mode_row(index, mode, data, selected_mode, view, pal)),
    )
}

fn mode_row(
    index: usize,
    mode: &str,
    data: &ModesViewData,
    selected_mode: &str,
    view: &Entity<ModesPanel>,
    pal: Palette,
) -> impl IntoElement {
    let is_selected = mode == selected_mode;
    let is_active = mode == data.active_mode;
    let is_default = mode == data.default_mode;

    let select_mode = mode.to_owned();
    let view_for_select = view.clone();

    h_flex()
        .id(("mode-row", index))
        .w_full()
        .items_center()
        .justify_between()
        .gap_2()
        .px_2p5()
        .py_2()
        .rounded(pal.control_radius)
        .border_1()
        .border_color(if is_selected {
            rgb(ACCENT_BLUE).into()
        } else {
            pal.border
        })
        .bg(if is_selected { pal.control } else { pal.panel })
        .child(
            BaseButton::new(("mode-select", index))
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap_2()
                .cursor_pointer()
                .focus_visible(move |style| style.focus_ring(pal))
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .truncate()
                        .child(mode.to_owned()),
                )
                .when(is_active, |row| {
                    row.child(mode_pill(tr!("modes.active_badge"), true, pal))
                })
                .when(is_default, |row| {
                    row.child(mode_pill(tr!("modes.default_mode_badge"), false, pal))
                })
                .on_click(move |_, _, cx| {
                    view_for_select.update(cx, |panel, cx| {
                        panel.selected_mode = Some(select_mode.clone());
                        panel.editing_button = None;
                        cx.notify();
                    });
                }),
        )
        .child(mode_row_actions(index, mode, data, view))
}

fn mode_row_actions(
    index: usize,
    mode: &str,
    data: &ModesViewData,
    view: &Entity<ModesPanel>,
) -> impl IntoElement {
    let is_active = mode == data.active_mode;
    let is_default = mode == data.default_mode;
    let is_named = data.named_modes.contains(mode);

    let activate_route = data.route.clone();
    let activate_mode_name = mode.to_owned();
    let default_key = data.device_key.clone();
    let default_mode_name = mode.to_owned();
    let delete_key = data.device_key.clone();
    let delete_mode_name = mode.to_owned();
    let view_for_delete = view.clone();

    h_flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .when(!is_active, |actions| {
            let enabled = data.online && activate_route.is_some();
            actions.child(
                control_button(("mode-activate", index))
                    .outline()
                    .disabled(!enabled)
                    .label(tr!("modes.activate"))
                    .on_click(move |_, _, cx| {
                        if let Some(route) = activate_route.clone()
                            && let Some(state) = AppState::try_read(cx)
                        {
                            state.activate_mode(route, activate_mode_name.clone());
                        }
                    }),
            )
        })
        .when(!is_default, |actions| {
            actions.child(
                control_button(("mode-set-default", index))
                    .ghost()
                    .label(tr!("modes.set_as_default"))
                    .on_click(move |_, _, cx| {
                        let key = default_key.clone();
                        let name = default_mode_name.clone();
                        AppState::apply(cx, |state| {
                            state.commit_set_default_mode(&key, Some(&name))
                        });
                    }),
            )
        })
        .when(is_named, |actions| {
            actions.child(
                control_button(("mode-delete", index))
                    .ghost()
                    .label(tr!("modes.delete"))
                    .on_click(move |_, _, cx| {
                        let key = delete_key.clone();
                        let name = delete_mode_name.clone();
                        AppState::apply(cx, |state| state.commit_remove_mode(&key, &name));
                        view_for_delete.update(cx, |panel, cx| {
                            if panel.selected_mode.as_deref() == Some(delete_mode_name.as_str()) {
                                panel.selected_mode = None;
                                panel.editing_button = None;
                            }
                            cx.notify();
                        });
                    }),
            )
        })
}

/// Inline form to create a new named mode.
fn add_mode_row(
    input: &Entity<InputState>,
    view: &Entity<ModesPanel>,
    pal: Palette,
) -> impl IntoElement {
    let view_for_create = view.clone();
    v_flex()
        .gap_1p5()
        .pt_1()
        .child(section_label(tr!("modes.add_mode"), pal))
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap_2()
                .child(div().flex_1().min_w_0().child(control_input(input)))
                .child(
                    control_button("modes-create-button")
                        .primary()
                        .label(tr!("modes.create"))
                        .on_click(move |_, window, cx| {
                            view_for_create.update(cx, |panel, cx| {
                                panel.create_mode_from_input(window, cx);
                            });
                        }),
                ),
        )
}

/// Summary view when the base layer (with no `[modes.<base>]` table) is selected.
fn base_mode_summary_body(data: &ModesViewData, pal: Palette) -> impl IntoElement {
    let buttons = mode_buttons_for(data);
    v_flex()
        .gap_2()
        .child(div().text_caption().text_color(pal.text_muted).child(
            if data.named_modes.is_empty() {
                tr!("modes.no_modes_yet")
            } else {
                tr!("modes.base_layer_hint")
            },
        ))
        .children(buttons.into_iter().enumerate().map(|(index, button)| {
            let action = data
                .base_bindings
                .get(&button)
                .cloned()
                .unwrap_or(Action::None);
            h_flex()
                .id(("base-mode-binding", index))
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .px_2p5()
                .py_1p5()
                .rounded(pal.control_radius)
                .border_1()
                .border_color(pal.border)
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!(button.translation_key())),
                )
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(
                            svg()
                                .path(action_icon_path(&action))
                                .size_3p5()
                                .flex_none()
                                .text_color(pal.text_muted),
                        )
                        .child(localized_action_label(&action)),
                )
        }))
}

/// Context shared across per-button rows inside [`named_mode_bindings_body`].
struct ModeBindingEditorCtx<'a> {
    data: &'a ModesViewData,
    mode: &'a str,
    editing_button: Option<ButtonId>,
    action_search: &'a Entity<InputState>,
    query: &'a str,
    view: &'a Entity<ModesPanel>,
    pal: Palette,
}

/// Per-button override editor for a named mode under `[devices.<id>.modes.<name>]`.
fn named_mode_bindings_body(
    data: &ModesViewData,
    mode: &str,
    editing_button: Option<ButtonId>,
    action_search: &Entity<InputState>,
    query: &str,
    view: &Entity<ModesPanel>,
    pal: Palette,
) -> impl IntoElement {
    let ctx = ModeBindingEditorCtx {
        data,
        mode,
        editing_button,
        action_search,
        query,
        view,
        pal,
    };
    let buttons = mode_buttons_for(data);
    v_flex().gap_2().children(
        buttons
            .into_iter()
            .enumerate()
            .map(|(index, button)| mode_binding_row(index, button, &ctx)),
    )
}

fn mode_binding_row(
    index: usize,
    button: ButtonId,
    ctx: &ModeBindingEditorCtx<'_>,
) -> impl IntoElement {
    let mode_override = ctx.data.mode_bindings.get(&button);
    let is_overridden = mode_override.is_some();
    let effective_action = mode_override
        .map(Binding::click_action)
        .or_else(|| ctx.data.base_bindings.get(&button).cloned())
        .unwrap_or(Action::None);
    let picker_open = ctx.editing_button == Some(button);

    let pal = ctx.pal;
    let view_for_toggle = ctx.view.clone();
    let search_for_toggle = ctx.action_search.clone();
    let reset_key = ctx.data.device_key.clone();
    let reset_mode = ctx.mode.to_owned();

    v_flex()
        .id(("mode-binding-row", index))
        .w_full()
        .gap_2()
        .px_2p5()
        .py_2()
        .rounded(pal.control_radius)
        .border_1()
        .border_color(pal.border)
        .child(
            h_flex()
                .w_full()
                .items_center()
                .justify_between()
                .gap_2()
                .child(mode_binding_label(button, is_overridden, pal))
                .child(
                    h_flex()
                        .flex_none()
                        .items_center()
                        .gap_1p5()
                        .child(
                            BaseButton::new(("mode-binding-pick", index))
                                .role(Role::Button)
                                .selected(picker_open)
                                .flex()
                                .items_center()
                                .gap_1p5()
                                .px_2p5()
                                .h(px(theme::CONTROL_H))
                                .rounded(pal.control_radius)
                                .border_1()
                                .border_color(pal.border)
                                .bg(pal.control)
                                .cursor_pointer()
                                .text_caption()
                                .text_color(pal.text_primary)
                                .pressable_fill(false, pal)
                                .focus_visible(move |style| style.focus_ring(pal))
                                .child(
                                    svg()
                                        .path(action_icon_path(&effective_action))
                                        .size_3p5()
                                        .flex_none()
                                        .text_color(pal.text_muted),
                                )
                                .child(localized_action_label(&effective_action))
                                .on_click(move |_, window, cx| {
                                    search_for_toggle.update(cx, |input, cx| {
                                        input.set_value("", window, cx);
                                    });
                                    view_for_toggle.update(cx, |panel, cx| {
                                        panel.editing_button =
                                            if panel.editing_button == Some(button) {
                                                None
                                            } else {
                                                Some(button)
                                            };
                                        cx.notify();
                                    });
                                }),
                        )
                        .when(is_overridden, |actions| {
                            actions.child(
                                control_button(("mode-binding-reset", index))
                                    .ghost()
                                    .label(tr!("modes.clear_override"))
                                    .on_click(move |_, _, cx| {
                                        let key = reset_key.clone();
                                        let mode_name = reset_mode.clone();
                                        AppState::apply(cx, |state| {
                                            state
                                                .commit_mode_binding(&key, &mode_name, button, None)
                                        });
                                    }),
                            )
                        }),
                ),
        )
        .when(picker_open, |row| {
            row.child(mode_action_picker(button, &effective_action, ctx))
        })
}

fn mode_binding_label(button: ButtonId, is_overridden: bool, pal: Palette) -> impl IntoElement {
    v_flex()
        .min_w_0()
        .gap_0p5()
        .child(
            div()
                .text_body()
                .text_color(pal.text_primary)
                .child(tr!(button.translation_key())),
        )
        .child(
            div()
                .text_caption()
                .text_color(if is_overridden {
                    rgb(ACCENT_BLUE).into()
                } else {
                    pal.text_muted
                })
                .child(if is_overridden {
                    tr!("modes.override_badge")
                } else {
                    tr!("modes.inherited_from_base")
                }),
        )
}

fn mode_action_picker(
    button: ButtonId,
    effective_action: &Action,
    ctx: &ModeBindingEditorCtx<'_>,
) -> impl IntoElement {
    let pick_key = ctx.data.device_key.clone();
    let pick_mode = ctx.mode.to_owned();
    let view_for_pick = ctx.view.clone();
    let on_pick: PickFn = Rc::new(move |action, _window, cx| {
        let key = pick_key.clone();
        let mode_name = pick_mode.clone();
        AppState::apply(cx, |state| {
            state.commit_mode_binding(&key, &mode_name, button, Some(Binding::Single(action)))
        });
        view_for_pick.update(cx, |panel, cx| {
            panel.editing_button = None;
            cx.notify();
        });
    });
    let rows = action_rows_with(
        "mode-action-pick",
        Some(effective_action),
        ctx.query,
        ActionOffer {
            extra: &ctx.data.mode_actions,
            hidden: &[],
        },
        &on_pick,
        ctx.pal,
    );
    compact_panel(ctx.pal)
        .gap_2()
        .child(control_input(ctx.action_search))
        .child(
            div()
                .h(px(220.0))
                .child(editor_scroll_list("mode-action-picker-scroll", rows)),
        )
}

/// Buttons displayed for mode editing: primary mouse controls plus any button
/// already customized in either the base bindings or the selected mode.
fn mode_buttons_for(data: &ModesViewData) -> Vec<ButtonId> {
    let mut buttons: Vec<ButtonId> = PRIMARY_MODE_BUTTONS.to_vec();
    for button in data
        .base_bindings
        .keys()
        .chain(data.mode_bindings.keys())
        .copied()
    {
        if !matches!(button, ButtonId::LeftClick | ButtonId::RightClick)
            && !buttons.contains(&button)
        {
            buttons.push(button);
        }
    }
    buttons
}

/// Compact pill badge used to highlight the active or default mode.
fn mode_pill(label: SharedString, accent: bool, pal: Palette) -> impl IntoElement {
    div()
        .px_2()
        .py_0p5()
        .rounded_full()
        .text_caption()
        .border_1()
        .border_color(if accent {
            rgb(ACCENT_BLUE).into()
        } else {
            pal.border
        })
        .text_color(if accent {
            rgb(ACCENT_BLUE).into()
        } else {
            pal.text_muted
        })
        .child(label)
}
