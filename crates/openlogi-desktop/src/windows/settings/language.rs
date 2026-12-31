use super::{IndexPath, SelectItem, SharedString};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LanguageChoice {
    System,
    Locale(&'static str),
}

impl LanguageChoice {
    pub(super) fn locale(self) -> Option<String> {
        match self {
            Self::System => None,
            Self::Locale(locale) => Some(locale.to_owned()),
        }
    }
}

#[derive(Clone)]
pub(super) struct LanguageOption {
    label: &'static str,
    value: LanguageChoice,
}

impl SelectItem for LanguageOption {
    type Value = LanguageChoice;

    fn title(&self) -> SharedString {
        if self.value == LanguageChoice::System {
            SharedString::from(rust_i18n::t!("appearance.follow_system").into_owned())
        } else {
            SharedString::from(self.label)
        }
    }

    fn value(&self) -> &Self::Value {
        &self.value
    }
}

pub(super) fn language_options() -> Vec<LanguageOption> {
    let mut options = vec![LanguageOption {
        label: "Follow system",
        value: LanguageChoice::System,
    }];
    options.extend(
        openlogi_core::locale::SUPPORTED
            .iter()
            .map(|(code, name)| LanguageOption {
                label: name,
                value: LanguageChoice::Locale(code),
            }),
    );
    options
}

pub(super) fn selected_language_index(
    current: Option<&str>,
    options: &[LanguageOption],
) -> IndexPath {
    let row = options
        .iter()
        .position(|option| match option.value {
            LanguageChoice::System => current.is_none(),
            LanguageChoice::Locale(locale) => current == Some(locale),
        })
        .unwrap_or_default();
    IndexPath::default().row(row)
}
