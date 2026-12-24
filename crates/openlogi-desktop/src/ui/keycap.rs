//! Keycaps: how the app draws a key or a chord.

use gpui::{
    Div, FontWeight, InteractiveElement as _, ParentElement as _, SharedString, Styled as _,
    linear_color_stop, linear_gradient, point, px, rems,
};
use gpui_kit::component::h_flex;
use openlogi_core::binding::{KeyCombo, Modifiers};

use super::theme::{Palette, Typography as _};

/// The chord an empty recorder sketches, as the platform writes it.
pub(crate) const EXAMPLE_CHORD: [&str; 2] = if cfg!(target_os = "macos") {
    ["⌘", "K"]
} else {
    ["Ctrl", "K"]
};

/// One key, raised off the well it sits in.
pub(crate) fn keycap(label: impl Into<SharedString>, pal: Palette) -> Div {
    let [top, bottom] = pal.keycap_fill();
    cap_shape(label, pal)
        .border_color(pal.keycap_edge())
        .bg(linear_gradient(
            180.,
            linear_color_stop(top, 0.),
            linear_color_stop(bottom, 1.),
        ))
        .shadow(vec![gpui::BoxShadow {
            color: pal.keycap_edge(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: false,
        }])
        .text_color(pal.text_primary)
}

/// The outline of a key that is not pressed yet.
pub(crate) fn ghost_keycap(label: impl Into<SharedString>, pal: Palette) -> Div {
    cap_shape(label, pal)
        .border_dashed()
        .border_color(pal.keycap_edge())
        .text_color(pal.text_muted)
        .opacity(0.7)
}

fn cap_shape(label: impl Into<SharedString>, pal: Palette) -> Div {
    h_flex()
        .flex_none()
        .justify_center()
        .h(rems(1.5))
        .min_w(rems(1.5))
        .px_1p5()
        .rounded(pal.control_radius * 0.75)
        .border_1()
        .text_caption()
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}

/// A row of keycaps, as wide as its keys.
pub(crate) fn keycap_row() -> Div {
    h_flex().flex_none().gap_1()
}

/// `combo` as keycaps, wrapping onto another line when its container is too
/// narrow for all modifiers plus the main key.
pub(crate) fn chord_keycaps(combo: &KeyCombo, pal: Palette) -> Div {
    h_flex()
        .flex_wrap()
        .w_full()
        .min_w_0()
        .gap_1()
        .children(
            modifier_labels(combo.modifiers())
                .into_iter()
                .map(|label| keycap(label, pal)),
        )
        .child(keycap(combo.rendered_key(), pal).debug_selector(|| "chord-main-key".into()))
}

/// Keycap labels for `modifiers`, in the order the platform writes them:
/// macOS glyphs in Apple's ⌃⌥⇧⌘ order, names elsewhere.
pub(crate) fn modifier_labels(modifiers: Modifiers) -> Vec<&'static str> {
    // Off macOS, Command is Control; on macOS, Super is Command.
    let order: [(Modifiers, &'static str); 4] = if cfg!(target_os = "macos") {
        [
            (Modifiers::CONTROL, "⌃"),
            (Modifiers::OPTION, "⌥"),
            (Modifiers::SHIFT, "⇧"),
            (Modifiers::COMMAND.union(Modifiers::SUPER), "⌘"),
        ]
    } else {
        let logo = if cfg!(target_os = "windows") {
            "Win"
        } else {
            "Super"
        };
        [
            (Modifiers::COMMAND.union(Modifiers::CONTROL), "Ctrl"),
            (Modifiers::SUPER, logo),
            (Modifiers::OPTION, "Alt"),
            (Modifiers::SHIFT, "Shift"),
        ]
    };
    order
        .into_iter()
        .filter(|(flags, _)| modifiers.intersects(*flags))
        .map(|(_, label)| label)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(chord: &str) -> Vec<&'static str> {
        let combo: KeyCombo = chord.parse().expect("a valid chord");
        modifier_labels(combo.modifiers())
    }

    /// Two chord modifiers can stand for one physical key, which must not
    /// draw two caps.
    #[test]
    fn modifiers_that_share_a_key_draw_one_cap() {
        if cfg!(target_os = "macos") {
            assert_eq!(labels("Cmd+Super+K"), ["⌘"]);
            assert_eq!(labels("Cmd+Shift+Alt+Ctrl+K"), ["⌃", "⌥", "⇧", "⌘"]);
        } else {
            assert_eq!(labels("Cmd+Ctrl+K"), ["Ctrl"]);
            assert_eq!(labels("Shift+Alt+Ctrl+K"), ["Ctrl", "Alt", "Shift"]);
        }
    }
}
