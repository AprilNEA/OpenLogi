//! The Equalizer panel's preset row: curated built-in curves, the user's own
//! saved curves, and the save/delete dialogs that manage the latter.
//!
//! Presets are global, not per-device (see
//! [`openlogi_core::config::Config::custom_eq_presets`]): clicking one
//! applies its curve to the active headset through the same
//! [`AppState::commit_eq`] every slider uses, so it participates in no
//! separate write path.
//!
//! Saving and deleting presets here is a deliberate exception to the rule
//! that app-wide controls live in Settings (`.agents/rules/gui.md`, "Setting
//! scope"), approved by the maintainer: a preset is made from the curve on
//! this page and only means anything next to it, so its management stays
//! with the faders.

use gpui::{
    App, AppContext as _, ElementId, IntoElement, ParentElement, SharedString, Styled, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::component::button::{Button, ButtonVariant, ButtonVariants as _};
use gpui_kit::component::dialog::DialogButtonProps;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{IconName, Selectable as _, WindowExt as _, h_flex, v_flex};
use openlogi_core::hid::{BuiltinEqPreset, EqBands};

use crate::state::AppState;
use crate::ui::components::{control_button, control_input, save_cancel_footer};
use crate::ui::theme::{self, Palette, SelectableStyle as _, Typography as _};

fn preset_label(preset: BuiltinEqPreset) -> SharedString {
    match preset {
        BuiltinEqPreset::Flat => tr!("eq.preset_flat"),
        BuiltinEqPreset::VShape => tr!("eq.preset_v_shape"),
        BuiltinEqPreset::BassBoost => tr!("eq.preset_bass_boost"),
        BuiltinEqPreset::VocalPodcast => tr!("eq.preset_vocal_podcast"),
        BuiltinEqPreset::FpsGaming => tr!("eq.preset_fps_gaming"),
        BuiltinEqPreset::AcousticClassical => tr!("eq.preset_acoustic_classical"),
        BuiltinEqPreset::TrebleClarity => tr!("eq.preset_treble_clarity"),
    }
}

/// The presets section: a label, the built-in row, and the user's saved row
/// (only when non-empty). The "save current curve" action lives with the
/// panel's other bottom-of-page actions — see [`save_button`].
pub(super) fn section(
    current: EqBands,
    custom: &[(String, EqBands)],
    pal: &Palette,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("eq.presets_heading")),
        )
        .child(builtin_row(current, *pal))
        .when(!custom.is_empty(), |section| {
            section.child(custom_row(custom, current, *pal))
        })
}

/// A preset's button, marked with the accent border and fill while its
/// curve is the one on the faders, so the choice reads apart from a hover.
fn preset_button(
    id: impl Into<ElementId>,
    label: SharedString,
    selected: bool,
    pal: Palette,
) -> Button {
    control_button(id)
        .outline()
        .label(label)
        .selected(selected)
        .selected_border(selected, pal)
        .selected_fill(selected)
}

fn builtin_row(current: EqBands, pal: Palette) -> impl IntoElement {
    h_flex()
        .gap_2()
        .flex_wrap()
        .children(
            BuiltinEqPreset::ALL
                .into_iter()
                .enumerate()
                .map(|(index, preset)| {
                    let bands = preset.bands();
                    preset_button(
                        ("eq-builtin-preset", index),
                        preset_label(preset),
                        bands == current,
                        pal,
                    )
                    .on_click(move |_, _, cx| {
                        AppState::apply(cx, |state| state.commit_eq(bands));
                    })
                }),
        )
}

fn custom_row(custom: &[(String, EqBands)], current: EqBands, pal: Palette) -> impl IntoElement {
    h_flex().gap_2().flex_wrap().children(
        custom
            .iter()
            .enumerate()
            .map(|(index, (name, bands))| custom_preset_chip(index, name, *bands, current, pal)),
    )
}

fn custom_preset_chip(
    index: usize,
    name: &str,
    bands: EqBands,
    current: EqBands,
    pal: Palette,
) -> impl IntoElement {
    let name = name.to_string();
    let delete_name = name.clone();
    h_flex()
        .gap_1()
        .items_center()
        .child(
            preset_button(
                ("eq-custom-preset", index),
                SharedString::from(name.clone()),
                bands == current,
                pal,
            )
            .on_click(move |_, _, cx| {
                AppState::apply(cx, |state| state.commit_eq(bands));
            }),
        )
        .child(
            control_button(("eq-custom-preset-delete", index))
                .ghost()
                .icon(IconName::Delete)
                .on_click(move |_, window, cx| {
                    open_delete_confirmation(window, cx, delete_name.clone());
                }),
        )
}

/// The "save current curve as a preset" action, placed at the bottom of the
/// panel alongside its reset-to-flat button.
pub(super) fn save_button(current: EqBands) -> impl IntoElement {
    control_button("eq-save-preset")
        .outline()
        .icon(IconName::Plus)
        .label(tr!("eq.save_preset"))
        .on_click(move |_, window, cx| {
            open_save_dialog(window, cx, current);
        })
}

/// Ask for a name to save `eq` under. An empty name saves nothing — there is
/// no rename case here (unlike `gaming::open_profile_name_dialog`), since
/// every save either creates a new preset or replaces one of the same name.
fn open_save_dialog(window: &mut Window, cx: &mut App, eq: EqBands) {
    let input =
        cx.new(|cx| InputState::new(window, cx).placeholder(tr!("eq.save_preset_placeholder")));
    window.open_dialog(cx, move |dialog, window, cx| {
        input.update(cx, |input, cx| input.focus(window, cx));
        dialog
            .w(px(420.))
            .title(tr!("eq.save_preset_title"))
            .child(
                v_flex().gap_2().child(control_input(&input)).child(
                    div()
                        .text_caption()
                        .text_color(theme::palette(cx).text_muted)
                        .child(tr!("eq.save_preset_description")),
                ),
            )
            .footer(save_cancel_footer())
            .on_ok({
                let input = input.clone();
                move |_, _, cx| {
                    let name = input.read(cx).value().trim().to_string();
                    if !name.is_empty() {
                        AppState::apply(cx, |state| state.save_eq_preset(name, eq));
                    }
                    true
                }
            })
    });
}

fn open_delete_confirmation(window: &mut Window, cx: &mut App, name: String) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        alert
            .title(tr!("eq.delete_preset_title", name => name.clone()))
            .description(tr!("eq.delete_preset_body"))
            .button_props(
                DialogButtonProps::default()
                    .ok_text(tr!("eq.delete_preset_confirm"))
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text(tr!("common.cancel"))
                    .show_cancel(true),
            )
            .on_ok({
                let name = name.clone();
                move |_, _, cx| {
                    AppState::apply(cx, |state| state.delete_eq_preset(&name));
                    true
                }
            })
    });
}
