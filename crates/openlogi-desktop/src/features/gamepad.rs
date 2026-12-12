//! A mouse's virtual gamepad: the option on the mouse's Device tab that
//! creates it, and the controller's own page, which maps mouse buttons to
//! controller buttons and switches its rumble.

use gpui::{App, IntoElement, ParentElement, SharedString, Styled, div};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use openlogi_core::binding::{ButtonId, GamepadButton, VIRTUAL_GAMEPAD_SUPPORTED};
use openlogi_core::config::GamepadConfig;

use crate::features::mouse::view::diagram_buttons;
use crate::state::{AppState, DeviceRecord};
use crate::ui::components::{PanelCard, Toggle, control_button, toggle_row};
use crate::ui::theme::{Palette, Typography as _};

/// The icon of a virtual gamepad, on its card, its tab and the option.
pub(crate) const GAMEPAD_ICON: &str = "action-icons/gamepad-2.svg";

/// Whether this platform can send a game's rumble to the mouse. macOS games
/// and browsers rumble only controllers they know by vendor and product ID.
const RUMBLE_SUPPORTED: bool = cfg!(target_os = "linux");

/// The Device-tab card of a mouse that can stand for a virtual gamepad:
/// `enabled` is whether its gamepad is on. Shown switched off, with the
/// reason, where the platform cannot create one.
pub(crate) fn gamepad_option_card(enabled: bool, pal: Palette) -> impl IntoElement {
    let description = if VIRTUAL_GAMEPAD_SUPPORTED {
        tr!("gamepad.create_description")
    } else {
        tr!("gamepad.unsupported_windows")
    };
    PanelCard::new(
        tr!("gamepad.virtual_gamepad"),
        Icon::empty().path(GAMEPAD_ICON),
        toggle_row(
            "virtual-gamepad-row",
            pal,
            tr!("gamepad.create"),
            description,
            Toggle::new("virtual-gamepad-toggle")
                .selected(VIRTUAL_GAMEPAD_SUPPORTED && enabled)
                .disabled(!VIRTUAL_GAMEPAD_SUPPORTED)
                .label((!VIRTUAL_GAMEPAD_SUPPORTED).then(|| tr!("common.unavailable")))
                .on_change(|enabled, _window, cx| {
                    AppState::apply(cx, |state| state.commit_virtual_gamepad(*enabled));
                }),
        ),
    )
}

/// The controller page: its rumble, then the mouse buttons that press its
/// buttons.
pub(crate) fn gamepad_page(pal: Palette, cx: &App) -> impl IntoElement {
    let Some(state) = AppState::try_read(cx) else {
        return v_flex();
    };
    let Some(pad) = state.current_gamepad() else {
        return v_flex();
    };
    let mouse_name = pad.mouse.map_or("", |mouse| mouse.display_name.as_str());
    v_flex()
        .w_full()
        .gap_3()
        .child(rumble_card(&pad.settings, mouse_name, pal))
        .child(buttons_card(pad.mouse, &pad.settings, pal))
}

fn rumble_card(settings: &GamepadConfig, mouse: &str, pal: Palette) -> impl IntoElement {
    let description = if RUMBLE_SUPPORTED {
        tr!("gamepad.rumble_description", mouse => mouse)
    } else {
        tr!("gamepad.rumble_unsupported")
    };
    PanelCard::new(
        tr!("gamepad.rumble"),
        Icon::empty().path("action-icons/bell.svg"),
        toggle_row(
            "gamepad-rumble-row",
            pal,
            tr!("gamepad.rumble"),
            description,
            Toggle::new("gamepad-rumble-toggle")
                .selected(RUMBLE_SUPPORTED && settings.rumble)
                .disabled(!RUMBLE_SUPPORTED)
                .label((!RUMBLE_SUPPORTED).then(|| tr!("common.unavailable")))
                .on_change(|rumble, _window, cx| {
                    AppState::apply(cx, |state| state.commit_gamepad_rumble(*rumble));
                }),
        ),
    )
}

/// One row per button the mouse's diagram shows, but its main clicks: the
/// pointer stays usable whatever the pad maps.
fn buttons_card(
    mouse: Option<&DeviceRecord>,
    settings: &GamepadConfig,
    pal: Palette,
) -> impl IntoElement {
    let buttons = mouse.map_or_else(Vec::new, diagram_buttons);
    let rows = buttons
        .into_iter()
        .filter(|button| !matches!(button, ButtonId::LeftClick | ButtonId::RightClick))
        .map(|button| button_row(button, settings.buttons.get(&button).copied(), pal));
    PanelCard::new(
        tr!("gamepad.buttons"),
        Icon::empty().path(GAMEPAD_ICON),
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("gamepad.buttons_description")),
            )
            .children(rows),
    )
}

fn button_row(button: ButtonId, mapped: Option<GamepadButton>, pal: Palette) -> impl IntoElement {
    let current = mapped.map_or_else(
        || tr!("gamepad.not_mapped"),
        |gamepad| SharedString::new_static(gamepad.name()),
    );
    let name: SharedString = rust_i18n::t!(button.translation_key()).into_owned().into();
    h_flex()
        .justify_between()
        .items_center()
        .gap_4()
        .child(
            div()
                .text_body()
                .text_color(pal.text_primary)
                .child(name.clone()),
        )
        .child(
            control_button(format!("gamepad-button-{button:?}"))
                .label(current)
                .icon(IconName::ChevronDown)
                .dropdown_menu(move |menu, _, _| {
                    let menu = menu.item(
                        PopupMenuItem::new(tr!("gamepad.not_mapped"))
                            .checked(mapped.is_none())
                            .on_click(move |_, _, cx| {
                                AppState::apply(cx, |state| {
                                    state.commit_gamepad_button(button, None)
                                });
                            }),
                    );
                    GamepadButton::ALL.into_iter().fold(menu, |menu, gamepad| {
                        menu.item(
                            PopupMenuItem::new(gamepad.name())
                                .checked(mapped == Some(gamepad))
                                .on_click(move |_, _, cx| {
                                    AppState::apply(cx, |state| {
                                        state.commit_gamepad_button(button, Some(gamepad))
                                    });
                                }),
                        )
                    })
                }),
        )
}
