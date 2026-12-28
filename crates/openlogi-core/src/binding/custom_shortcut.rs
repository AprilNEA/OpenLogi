//! The payload of [`Action::CustomShortcut`](super::Action::CustomShortcut):
//! a key chord plus an optional user-chosen name.

use std::fmt;
use std::str::FromStr;

use nutype::nutype;
use serde::de::{self, MapAccess, Visitor};
use serde::ser::SerializeMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::key_combo::{KeyCombo, KeyComboParseError};

/// Longest name, in characters, a custom shortcut accepts.
pub const SHORTCUT_LABEL_MAX_CHARS: usize = 64;

/// A user-chosen name for a custom shortcut, shown in place of its chord.
///
/// Surrounding whitespace is trimmed; the result must be non-empty, at most
/// [`SHORTCUT_LABEL_MAX_CHARS`] characters, and free of control characters,
/// so a name always renders on one line.
#[nutype(
    sanitize(trim),
    validate(
        not_empty,
        len_char_max = SHORTCUT_LABEL_MAX_CHARS,
        predicate = |name: &str| !name.chars().any(char::is_control),
    ),
    derive(Clone, Debug, PartialEq, Eq, Hash, AsRef, Display, TryFrom, Serialize, Deserialize),
)]
pub struct ShortcutLabel(String);

impl ShortcutLabel {
    /// Reads an optional name field: blank text means no name, anything else
    /// must be a valid [`ShortcutLabel`].
    ///
    /// # Errors
    ///
    /// Returns the validation error for non-blank text that is too long or
    /// spans more than one line.
    pub fn parse_optional(text: &str) -> Result<Option<Self>, ShortcutLabelError> {
        if text.trim().is_empty() {
            Ok(None)
        } else {
            Self::try_new(text).map(Some)
        }
    }
}

/// A key chord a button sends, with an optional name for it.
///
/// Human-readable formats keep the unnamed form the config has always used, a
/// bare chord string (`"Alt+Shift+F"`), and store a named shortcut as a table
/// (`{ keys = "Alt+Shift+F", label = "Voice input" }`). Binary IPC always
/// carries both fields.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CustomShortcut {
    combo: KeyCombo,
    label: Option<ShortcutLabel>,
}

impl CustomShortcut {
    /// An unnamed shortcut for `combo`.
    #[must_use]
    pub const fn new(combo: KeyCombo) -> Self {
        Self { combo, label: None }
    }

    /// The same shortcut with `label` as its name, or unnamed for `None`.
    #[must_use]
    pub fn with_label(self, label: Option<ShortcutLabel>) -> Self {
        Self { label, ..self }
    }

    /// The chord the shortcut sends.
    #[must_use]
    pub const fn combo(&self) -> &KeyCombo {
        &self.combo
    }

    /// The user-chosen name, if any.
    #[must_use]
    pub const fn label(&self) -> Option<&ShortcutLabel> {
        self.label.as_ref()
    }

    /// What a list shows for the shortcut: its name, or the chord when it
    /// has none.
    #[must_use]
    pub fn display_label(&self) -> String {
        self.label
            .as_ref()
            .map_or_else(|| self.combo.rendered_label(), ToString::to_string)
    }
}

impl super::Action {
    /// `self` with the name of the shortcut it replaces, when an editor that
    /// only knows the chord rewrites a named shortcut.
    ///
    /// Only a bare [`Action::CustomShortcut`](super::Action::CustomShortcut)
    /// replacing a named one takes the name; any other pair returns `self`.
    #[must_use]
    pub fn keeping_shortcut_name(self, replaced: Option<&Self>) -> Self {
        match (self, replaced) {
            (Self::CustomShortcut(picked), Some(Self::CustomShortcut(bound)))
                if picked.label.is_none() && bound.label.is_some() =>
            {
                Self::CustomShortcut(picked.with_label(bound.label.clone()))
            }
            (picked, _) => picked,
        }
    }
}

impl From<KeyCombo> for CustomShortcut {
    fn from(combo: KeyCombo) -> Self {
        Self::new(combo)
    }
}

impl FromStr for CustomShortcut {
    type Err = KeyComboParseError;

    /// Parses a chord into an unnamed shortcut.
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self::new)
    }
}

/// Field names of the named, table form.
const KEYS_FIELD: &str = "keys";
const LABEL_FIELD: &str = "label";

#[derive(Serialize, Deserialize)]
struct CustomShortcutWire {
    combo: KeyCombo,
    label: Option<ShortcutLabel>,
}

impl Serialize for CustomShortcut {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if !serializer.is_human_readable() {
            return CustomShortcutWire {
                combo: self.combo.clone(),
                label: self.label.clone(),
            }
            .serialize(serializer);
        }
        match &self.label {
            None => self.combo.serialize(serializer),
            Some(label) => {
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry(KEYS_FIELD, &self.combo)?;
                map.serialize_entry(LABEL_FIELD, label)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for CustomShortcut {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        if !deserializer.is_human_readable() {
            let wire = CustomShortcutWire::deserialize(deserializer)?;
            return Ok(Self {
                combo: wire.combo,
                label: wire.label,
            });
        }
        deserializer.deserialize_any(CustomShortcutVisitor)
    }
}

struct CustomShortcutVisitor;

impl<'de> Visitor<'de> for CustomShortcutVisitor {
    type Value = CustomShortcut;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        formatter.write_str("a key chord string or a `{ keys, label }` table")
    }

    fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
    where
        E: de::Error,
    {
        value.parse().map_err(E::custom)
    }

    fn visit_map<A>(self, mut map: A) -> Result<Self::Value, A::Error>
    where
        A: MapAccess<'de>,
    {
        let mut combo: Option<KeyCombo> = None;
        let mut label: Option<ShortcutLabel> = None;
        while let Some(field) = map.next_key::<String>()? {
            match field.as_str() {
                KEYS_FIELD if combo.is_some() => {
                    return Err(de::Error::duplicate_field(KEYS_FIELD));
                }
                KEYS_FIELD => combo = Some(map.next_value()?),
                LABEL_FIELD if label.is_some() => {
                    return Err(de::Error::duplicate_field(LABEL_FIELD));
                }
                LABEL_FIELD => label = Some(map.next_value()?),
                other => return Err(de::Error::unknown_field(other, &[KEYS_FIELD, LABEL_FIELD])),
            }
        }
        let combo = combo.ok_or_else(|| de::Error::missing_field(KEYS_FIELD))?;
        // A table exists to carry a name; one without it is a typo for the
        // bare-string form, so it fails loudly like any other unknown shape.
        let label = label.ok_or_else(|| de::Error::missing_field(LABEL_FIELD))?;
        Ok(CustomShortcut {
            combo,
            label: Some(label),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::{CustomShortcut, SHORTCUT_LABEL_MAX_CHARS, ShortcutLabel};
    use crate::binding::KeyCombo;

    #[derive(Debug, Deserialize, serde::Serialize, PartialEq)]
    struct Doc {
        shortcut: CustomShortcut,
    }

    fn combo(text: &str) -> KeyCombo {
        text.parse().expect("valid chord")
    }

    fn label(text: &str) -> ShortcutLabel {
        ShortcutLabel::try_new(text).expect("valid label")
    }

    #[test]
    fn a_rewritten_chord_keeps_the_name_of_the_shortcut_it_replaces() {
        use crate::binding::Action;

        let named = Action::CustomShortcut(
            CustomShortcut::new(combo("Ctrl+K")).with_label(Some(label("Voice"))),
        );
        let picked = Action::CustomShortcut(CustomShortcut::new(combo("Ctrl+L")));
        assert_eq!(
            picked.clone().keeping_shortcut_name(Some(&named)),
            Action::CustomShortcut(
                CustomShortcut::new(combo("Ctrl+L")).with_label(Some(label("Voice")))
            )
        );
        // A new name, an unnamed predecessor, or another action replaced: no change.
        let renamed = Action::CustomShortcut(
            CustomShortcut::new(combo("Ctrl+L")).with_label(Some(label("Other"))),
        );
        assert_eq!(renamed.clone().keeping_shortcut_name(Some(&named)), renamed);
        assert_eq!(picked.clone().keeping_shortcut_name(None), picked);
        assert_eq!(
            picked.clone().keeping_shortcut_name(Some(&Action::Copy)),
            picked
        );
        assert_eq!(
            Action::Copy.keeping_shortcut_name(Some(&named)),
            Action::Copy
        );
    }

    #[test]
    fn unnamed_shortcut_keeps_the_bare_string_form() {
        let doc = Doc {
            shortcut: CustomShortcut::new(combo("Alt+Shift+F")),
        };
        let text = toml::to_string(&doc).expect("serialize");
        assert_eq!(text.trim(), r#"shortcut = "Alt+Shift+F""#);
        assert_eq!(toml::from_str::<Doc>(&text).expect("parse"), doc);
    }

    #[test]
    fn named_shortcut_round_trips_as_a_table() {
        let doc = Doc {
            shortcut: CustomShortcut::new(combo("Alt+Shift+F"))
                .with_label(Some(label("Voice input"))),
        };
        let text = toml::to_string(&doc).expect("serialize");
        let parsed: Doc = toml::from_str(&text).expect("parse");
        assert_eq!(parsed, doc);
        assert_eq!(parsed.shortcut.display_label(), "Voice input");
    }

    #[test]
    fn inline_table_with_keys_and_label_parses() {
        let parsed: Doc =
            toml::from_str(r#"shortcut = { keys = "Ctrl+Shift+Space", label = " Launcher " }"#)
                .expect("parse");
        assert_eq!(parsed.shortcut.combo(), &combo("Ctrl+Shift+Space"));
        assert_eq!(
            parsed.shortcut.label().map(AsRef::as_ref),
            Some("Launcher"),
            "the name is trimmed"
        );
    }

    #[test]
    fn display_label_falls_back_to_the_chord() {
        assert_eq!(
            CustomShortcut::new(combo("Ctrl+Shift+Space")).display_label(),
            "Ctrl+Shift+Space"
        );
    }

    #[test]
    fn table_shapes_that_carry_no_name_or_unknown_fields_are_rejected() {
        for text in [
            r#"shortcut = { keys = "Alt+F" }"#,
            r#"shortcut = { label = "Name" }"#,
            r#"shortcut = { keys = "Alt+F", label = "Name", icon = "Keyboard" }"#,
            r#"shortcut = { keys = "Alt+F", label = "" }"#,
            r#"shortcut = { keys = "Alt+F", label = "   " }"#,
            "shortcut = { keys = \"Alt+F\", label = \"two\\nlines\" }",
            r#"shortcut = { keys = "Ctrl+Shift", label = "Bare modifiers" }"#,
        ] {
            let _ = toml::from_str::<Doc>(text).expect_err(text);
        }
    }

    #[test]
    fn optional_name_field_treats_blank_as_unnamed() {
        assert_eq!(ShortcutLabel::parse_optional("").expect("blank"), None);
        assert_eq!(ShortcutLabel::parse_optional("  \t ").expect("blank"), None);
        assert_eq!(
            ShortcutLabel::parse_optional(" Lock ").expect("named"),
            Some(label("Lock"))
        );
        let _ = ShortcutLabel::parse_optional("two\nlines").expect_err("multi-line name");
    }

    #[test]
    fn label_length_is_bounded_in_characters() {
        let longest = "й".repeat(SHORTCUT_LABEL_MAX_CHARS);
        let _ = ShortcutLabel::try_new(longest.clone()).expect("max length");
        let _ = ShortcutLabel::try_new(format!("{longest}й")).expect_err("one past max length");
    }
}
