//! Display helpers for the shared action vocabulary.

use gpui::SharedString;
use openlogi_core::binding::Action;

/// Localized label for an action, including its dynamic payload: core's
/// [`Action::label_template`] rendered against this binary's catalog, the
/// same template the overlay renders. A custom shortcut has none and shows
/// its name or chord.
pub(crate) fn localized_action_label(action: &Action) -> SharedString {
    match action.label_template() {
        Some(template) => template
            .render(|key| rust_i18n::t!(key).into_owned())
            .into(),
        None => action.label().into(),
    }
}
