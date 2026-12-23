//! Typed DPI entry: an exact value, snapped to the nearest one the sensor
//! reports, for a range too wide to hit a precise DPI with the slider.

use gpui::{App, Window};
use openlogi_core::hid::{Dpi, DpiCapabilities};

use crate::state::AppState;
use crate::ui::value_dialog::open_value_dialog;

/// Ask for the selected mouse's DPI, starting from `current`.
pub(super) fn open_dpi_entry(
    capabilities: DpiCapabilities,
    current: Dpi,
    window: &mut Window,
    cx: &mut App,
) {
    let hint = format!("{}–{}", capabilities.min(), capabilities.max());
    open_value_dialog(
        window,
        cx,
        tr!("pointer.dpi"),
        hint.into(),
        current.to_string(),
        move |text, _, cx| {
            let Some(dpi) = parse_dpi(text, &capabilities) else {
                return false;
            };
            AppState::apply(cx, |state| state.commit_dpi(dpi));
            true
        },
    );
}

/// The supported DPI nearest to `text`, or `None` for text that is not a
/// number inside the sensor's range.
fn parse_dpi(text: &str, capabilities: &DpiCapabilities) -> Option<Dpi> {
    let dpi = Dpi::new(text.parse().ok()?);
    (capabilities.min() <= dpi && dpi <= capabilities.max()).then(|| capabilities.nearest(dpi))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stepped(step: u16) -> DpiCapabilities {
        let values = (100..=25_600).step_by(usize::from(step)).collect();
        DpiCapabilities::new(values).expect("non-empty DPI list")
    }

    #[test]
    fn an_exact_value_is_kept() {
        assert_eq!(parse_dpi("800", &stepped(1)), Some(Dpi::new(800)));
        assert_eq!(parse_dpi("1234", &stepped(1)), Some(Dpi::new(1234)));
    }

    #[test]
    fn a_value_between_steps_snaps_to_the_nearest() {
        assert_eq!(parse_dpi("1234", &stepped(50)), Some(Dpi::new(1250)));
    }

    #[test]
    fn text_outside_the_range_or_not_a_number_is_refused() {
        let capabilities = stepped(50);
        assert_eq!(parse_dpi("50", &capabilities), None);
        assert_eq!(parse_dpi("30000", &capabilities), None);
        assert_eq!(parse_dpi("99999", &capabilities), None);
        assert_eq!(parse_dpi("fast", &capabilities), None);
        assert_eq!(parse_dpi("", &capabilities), None);
    }
}
