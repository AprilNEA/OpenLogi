//! Game Mode (`0x4522 DisableKeysByUsage`) detail card for keyboards.

use gpui::{Context, IntoElement, ParentElement, SharedString, Styled, div};
use gpui_kit::component::{Icon, Selectable as _, v_flex};

use crate::app::AppView;
use crate::state::AppState;
use crate::ui::components::{PanelCard, Toggle, toggle_row};
use crate::ui::theme::{Palette, Typography as _};

/// Game Mode (`0x4522 DisableKeysByUsage`) toggles for keyboards that support
/// disabling keys by HID usage code.
pub(super) fn game_mode_card(pal: Palette, cx: &mut Context<AppView>) -> Option<impl IntoElement> {
    let state = AppState::try_read(cx)?;
    if !state.current_record()?.capabilities?.disable_keys_by_usage {
        return None;
    }
    let disabled = state.current_game_mode_disabled_usages();
    let usages: [(u8, &'static str, SharedString); 7] = [
        (
            0xe3,
            "game-mode-win-left",
            tr!("keyboard.game_mode_win_left"),
        ),
        (
            0xe7,
            "game-mode-win-right",
            tr!("keyboard.game_mode_win_right"),
        ),
        (0x65, "game-mode-menu", tr!("keyboard.game_mode_menu")),
        (
            0x39,
            "game-mode-caps-lock",
            tr!("keyboard.game_mode_caps_lock"),
        ),
        (0x49, "game-mode-insert", tr!("keyboard.game_mode_insert")),
        (
            0x47,
            "game-mode-scroll-lock",
            tr!("keyboard.game_mode_scroll_lock"),
        ),
        (
            0x53,
            "game-mode-num-lock",
            tr!("keyboard.game_mode_num_lock"),
        ),
    ];

    let rows = usages.into_iter().map(|(usage, selector, label)| {
        let is_disabled = disabled.contains(&usage);
        toggle_row(
            selector,
            pal,
            label,
            SharedString::default(),
            Toggle::new(("game-mode-toggle", u64::from(usage)))
                .selected(is_disabled)
                .on_change(move |checked, _window, cx| {
                    AppState::apply(cx, |state| state.commit_game_mode_usage(usage, *checked));
                }),
        )
    });

    Some(PanelCard::new(
        tr!("keyboard.game_mode"),
        Icon::empty().path("action-icons/keyboard.svg"),
        v_flex()
            .gap_3()
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("keyboard.game_mode_description")),
            )
            .children(rows),
    ))
}
