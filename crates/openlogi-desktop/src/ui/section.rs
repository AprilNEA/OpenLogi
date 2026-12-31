//! Set a clear step below the card title: at the title's size there is no
//! hierarchy at all. Uppercasing the already *translated* text is not a
//! transform a UI layer can safely apply: casing is per-language, and GPUI has
//! no `text-transform` to defer it to.
//!
//! [`section_label`] returns a [`Div`] so each caller still places it: a
//! popover list insets its heading to match its rows, a panel lets it sit
//! flush.

use gpui::{Div, ParentElement, SharedString, Styled, div};
use gpui_kit::component::v_flex;

use crate::ui::theme::{Palette, Typography as _};

/// The text is pre-localized by the caller and rendered verbatim, in the case
/// the catalog supplies.
pub fn section_label(label: impl Into<SharedString>, pal: Palette) -> Div {
    div()
        .text_caption()
        .text_color(pal.text_muted)
        .child(label.into())
}

/// Rows bring their own inset and draw the hairline above them, so the card
/// adds only its boundary.
pub fn settings_group(pal: Palette) -> Div {
    v_flex()
        .w_full()
        .rounded(pal.card_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.panel)
}
