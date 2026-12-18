//! Reusable profile tabs and feature-independent controls.

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    App, Entity, InteractiveElement, IntoElement, ParentElement, RenderOnce, Role,
    StatefulInteractiveElement as _, Styled, Window, div, img, prelude::FluentBuilder as _, px,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    IconName, Sizable as _,
    button::ButtonVariants as _,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
};

use super::catalog::{AppCatalogPicker, ApplicationIconState, ProfileIconCache};
use super::picker::add_app_popover;
use super::{ProfileChoice, ProfileScopeActions, ProfileScopeModel};
use crate::ui::components::control_button;
use crate::ui::theme::{self, Palette, PressableStyle as _, Typography as _};

/// Icon edge inside single-line profile tabs.
const TAB_ICON_EDGE: f32 = 18.;

/// Feature-independent profile switcher. Feature adapters provide the
/// profiles and own selection/removal behavior through [`ProfileScopeActions`].
#[derive(IntoElement)]
pub(crate) struct ProfileScopeShell {
    id_base: &'static str,
    model: ProfileScopeModel,
    catalog: Entity<AppCatalogPicker>,
    icons: ProfileIconCache,
    actions: ProfileScopeActions,
}

impl ProfileScopeShell {
    pub(super) fn new(
        id_base: &'static str,
        model: ProfileScopeModel,
        catalog: Entity<AppCatalogPicker>,
        icons: ProfileIconCache,
        actions: ProfileScopeActions,
    ) -> Self {
        Self {
            id_base,
            model,
            catalog,
            icons,
            actions,
        }
    }
}

impl RenderOnce for ProfileScopeShell {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        profile_scope_content(self, pal)
    }
}

fn profile_scope_content(shell: ProfileScopeShell, pal: Palette) -> impl IntoElement + use<> {
    let default_selected = shell.model.editing_app.is_none();
    let selected_profile = shell
        .model
        .editing_app
        .as_deref()
        .and_then(|app| {
            shell
                .model
                .profiles
                .iter()
                .find(|profile| profile.app == app)
        })
        .cloned();
    let profile_tabs = shell
        .model
        .profiles
        .iter()
        .map(|profile| {
            let selected = shell.model.editing_app.as_deref() == Some(profile.app.as_str());
            let app = profile.app.clone();
            let selector = format!("{}:app:{}", shell.id_base, profile.app);
            let actions = shell.actions.clone();
            profile_tab(
                format!("{}:app:{}", shell.id_base, profile.app),
                profile.name.clone(),
                Some(application_mark(
                    shell.icons.state(&profile.icon),
                    &profile.name,
                    TAB_ICON_EDGE,
                    pal,
                )),
                selected,
                pal,
            )
            .debug_selector(move || selector.clone())
            .on_click(move |_event, _window, cx| {
                actions.select(Some(app.clone()), cx);
            })
        })
        .collect::<Vec<_>>();
    let default_actions = shell.actions.clone();
    let id_base = shell.id_base;

    h_flex()
        .flex_shrink_0()
        .w_full()
        .debug_selector(move || format!("{id_base}:bar"))
        .items_center()
        .gap_2()
        .border_b_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .px_4()
        .py_2()
        .child(
            div()
                .flex_none()
                .text_body()
                .text_color(pal.text_muted)
                .child(tr!("profiles.profile")),
        )
        .child(
            h_flex()
                .id(format!("{}:tabs-scroll", shell.id_base))
                .debug_selector(move || format!("{id_base}:tabs-scroll"))
                .flex_1()
                .min_w_0()
                .items_center()
                .gap_1()
                .overflow_x_scroll()
                .child(
                    profile_tab(
                        format!("{}:default", shell.id_base),
                        tr!("common.default"),
                        None,
                        default_selected,
                        pal,
                    )
                    .debug_selector(move || format!("{id_base}:default"))
                    .on_click(move |_event, _window, cx| {
                        default_actions.select(None, cx);
                    }),
                )
                .children(profile_tabs),
        )
        .child(add_app_popover(
            shell.id_base,
            shell.model.choices,
            shell.catalog,
            shell.icons,
            shell.actions.clone(),
            pal,
        ))
        .when_some(selected_profile, |row, profile| {
            row.child(profile_options_menu(shell.id_base, profile, shell.actions))
        })
}

fn profile_tab(
    id: impl Into<gpui::ElementId>,
    label: impl Into<gpui::SharedString>,
    leading: Option<gpui::Div>,
    selected: bool,
    pal: Palette,
) -> BaseButton {
    let label = label.into();
    BaseButton::new(id)
        .role(Role::Tab)
        .selected(selected)
        .accessibility_label(label.clone())
        .aria_selected(selected)
        .flex()
        .flex_none()
        .items_center()
        .gap_1p5()
        .h(px(theme::CONTROL_H))
        .px_2p5()
        .rounded(pal.control_radius)
        .cursor_pointer()
        .text_body()
        .text_color(pal.text_primary)
        // The same neutral lift as a segment: selection is not an accent.
        .when(selected, |tab| tab.bg(pal.control))
        .pressable_fill(false, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .children(leading)
        .child(label)
}

pub(super) fn application_mark(
    icon: ApplicationIconState,
    name: &str,
    edge: f32,
    pal: Palette,
) -> gpui::Div {
    let slot = h_flex()
        .size(px(edge))
        .flex_none()
        .items_center()
        .justify_center();
    match icon {
        ApplicationIconState::Ready(icon) => slot.child(img(icon).size(px(edge)).flex_none()),
        ApplicationIconState::Loading => slot.child(
            Spinner::new()
                .with_size(px(edge * 0.6))
                .color(pal.text_muted),
        ),
        ApplicationIconState::Missing => {
            let initial = name
                .chars()
                .find(|character| !character.is_whitespace())
                .map_or_else(|| "?".to_string(), |character| character.to_string());
            slot.rounded(px(edge / 4.))
                .bg(pal.muted)
                .map(|tile| {
                    if edge < 24. {
                        tile.text_caption()
                    } else {
                        tile.text_body()
                    }
                })
                .text_color(pal.text_muted)
                .child(initial)
        }
    }
}

fn profile_options_menu(
    id_base: &'static str,
    profile: ProfileChoice,
    actions: ProfileScopeActions,
) -> impl IntoElement {
    control_button(format!("{id_base}:profile-options"))
        .ghost()
        .label(tr!("profiles.profile_options"))
        .debug_selector(move || format!("{id_base}:profile-options"))
        .icon(IconName::ChevronDown)
        .dropdown_menu_with_anchor(gpui::Anchor::TopRight, move |menu, _, _| {
            let device_commands = actions.device.clone();
            let confirm_remove = profile.persisted && device_commands.is_some();
            let removing = profile.clone();
            let removing_actions = actions.clone();
            menu.label(profile.name.clone())
                .when_some(device_commands.clone(), |menu, commands| {
                    let profile = profile.clone();
                    menu.item(
                        PopupMenuItem::new(tr!("profiles.reset_profile_dialog"))
                            .disabled(!profile.persisted)
                            .on_click(move |_, window, cx| {
                                let profile = profile.clone();
                                let reset = commands.reset.clone();
                                // Open after the menu restores focus to its trigger.
                                window.defer(cx, move |window, cx| reset(profile, window, cx));
                            }),
                    )
                    .separator()
                })
                .item(
                    PopupMenuItem::new(if confirm_remove {
                        tr!("profiles.remove_profile_dialog")
                    } else {
                        tr!("profiles.remove_profile")
                    })
                    .on_click(move |_, window, cx| {
                        let profile = removing.clone();
                        let actions = removing_actions.clone();
                        window.defer(cx, move |window, cx| actions.remove(profile, window, cx));
                    }),
                )
                .when_some(device_commands, |menu, commands| {
                    let profile = profile.clone();
                    menu.separator().item(
                        PopupMenuItem::new(tr!("profiles.remove_all_profiles_dialog")).on_click(
                            move |_, window, cx| {
                                let profile = profile.clone();
                                let remove_all = commands.remove_all.clone();
                                window.defer(cx, move |window, cx| remove_all(profile, window, cx));
                            },
                        ),
                    )
                })
        })
}
