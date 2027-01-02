//! Mouse diagram, hotspots, labels, and binding pickers.

mod editor_mode;
mod force_sensing;
pub mod geometry;
mod hotspots;
mod inspector;
pub mod leader_lines;
pub(crate) mod thumbwheel;
pub mod view;

use crate::state::AppState;
use gpui::{App, SharedString};
use hotspots::MouseControlId;
use openlogi_core::binding::ButtonId;

/// The G304 setup guide (p. 11) numbers the front side button 4 and
/// the rear one 5. The G305 artwork and HID buttons use the opposite
/// numbering. Keep the guide numbers strictly in the presentation layer.
fn guide_number(model: u16, control: MouseControlId) -> Option<u8> {
    match (model, control.button()?) {
        (0x4074, ButtonId::MiddleClick) => Some(3),
        (0x4074, ButtonId::Forward) => Some(4),
        (0x4074, ButtonId::Back) => Some(5),
        _ => None,
    }
}

fn control_name(control: MouseControlId, cx: &App) -> SharedString {
    let name = tr!(control.translation_key());
    let number = AppState::try_read(cx)
        .and_then(AppState::current_record)
        .and_then(|record| record.model_info.as_ref())
        .and_then(|model| guide_number(model.model_ids[0], control));
    match number {
        Some(n) => format!("{n} · {name}").into(),
        None => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn g304_diagram_uses_guide_numbers_without_renumbering_hid_slots() {
        use openlogi_core::binding::STANDARD_BUTTONS;
        for (slot, button, number) in [
            (3, ButtonId::MiddleClick, 3),
            (5, ButtonId::Forward, 4),
            (4, ButtonId::Back, 5),
        ] {
            assert_eq!(STANDARD_BUTTONS.button_for_g_number(slot), Some(button));
            assert_eq!(guide_number(0x4074, button.into()), Some(number));
            assert_eq!(guide_number(0x407f, button.into()), None);
        }
        assert_eq!(
            guide_number(0x4074, MouseControlId::ThumbwheelRotation),
            None
        );
    }
}
