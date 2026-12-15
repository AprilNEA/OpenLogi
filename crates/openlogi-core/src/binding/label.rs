//! An action's label in any language: a catalog key and the values its
//! placeholders take.
//!
//! [`Action::label`] is English. A process that paints an action's name
//! renders [`Action::label_template`] against its own catalog instead, so a
//! label with an argument (`DPI Preset 2`, `Open Safari`) reads in the user's
//! language too. The template is plain data, so it crosses the IPC wire where
//! the executable action must not.

use serde::{Deserialize, Serialize};

use super::Action;

/// A catalog key and the values its `%{name}` placeholders take.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LabelTemplate {
    /// The catalog key, such as `pointer.dpi_preset`.
    pub key: String,
    /// Each placeholder's name and the value it takes, in catalog order.
    pub args: Vec<(String, String)>,
}

impl LabelTemplate {
    fn new(key: &str) -> Self {
        Self {
            key: key.to_owned(),
            args: Vec::new(),
        }
    }

    fn arg(mut self, name: &str, value: impl Into<String>) -> Self {
        self.args.push((name.to_owned(), value.into()));
        self
    }

    /// The label in the caller's language: `translate` gives the catalog
    /// text for [`Self::key`], whose placeholders this fills.
    #[must_use]
    pub fn render(&self, translate: impl FnOnce(&str) -> String) -> String {
        self.args
            .iter()
            .fold(translate(&self.key), |text, (name, value)| {
                text.replace(&format!("%{{{name}}}"), value)
            })
    }
}

impl Action {
    /// This action's label as a catalog template, or `None` for a custom
    /// shortcut: its label is the user's own name or the chord itself, which
    /// read the same in every language.
    ///
    /// # Panics
    ///
    /// Never: every action without a payload has a catalog key.
    #[must_use]
    #[expect(
        clippy::expect_used,
        reason = "the preceding match arms handle every action without a static key"
    )]
    pub fn label_template(&self) -> Option<LabelTemplate> {
        let template =
            match self {
                Self::CustomShortcut(_) => return None,
                Self::SetDpiPreset(index) => LabelTemplate::new("pointer.dpi_preset")
                    .arg("index", (u16::from(*index) + 1).to_string()),
                Self::HoldShortcut(combo) => {
                    LabelTemplate::new("actions.hold_shortcut").arg("chord", combo.rendered_label())
                }
                Self::TapKeyHoldingModifiers(combo) => match combo.rendered_modifiers() {
                    Some(modifiers) => LabelTemplate::new("actions.hold_modifiers_tap_key")
                        .arg("modifiers", modifiers)
                        .arg("key", combo.rendered_key()),
                    None => LabelTemplate::new("actions.tap_key").arg("key", combo.rendered_key()),
                },
                Self::HoldModifier(modifiers) => LabelTemplate::new("actions.hold_shortcut")
                    .arg("chord", modifiers.rendered_label()),
                Self::TypeText(text) => {
                    LabelTemplate::new("actions.type_text_action").arg("text", text.clone())
                }
                Self::RunAppleScript(_) => LabelTemplate::new("actions.run_applescript_heading"),
                Self::RunShellCommand(_) => LabelTemplate::new("actions.run_shell_command_heading"),
                Self::Workflow(steps) if steps.len() == 1 => {
                    LabelTemplate::new("actions.workflow_step_count_singular")
                }
                Self::Workflow(steps) => LabelTemplate::new("actions.workflow_step_count_plural")
                    .arg("count", steps.len().to_string()),
                Self::OpenApplication(target) => LabelTemplate::new("actions.open_named_target")
                    .arg("name", target.display_name()),
                Self::ShowNamedActionsRing(name) => {
                    LabelTemplate::new("action_ring.named_ring").arg("name", name.clone())
                }
                _ => LabelTemplate::new(
                    self.translation_key()
                        .expect("every other action is payload-free and has a catalog key"),
                ),
            };
        Some(template)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::{ApplicationTarget, WorkflowStep};

    /// A stand-in catalog: the key, then each placeholder, so a test sees
    /// which key a template names and that every argument was filled.
    fn catalog(key: &str) -> String {
        match key {
            "pointer.dpi_preset" => "Preset DPI %{index}".to_owned(),
            "actions.open_named_target" => "Ouvrir %{name}".to_owned(),
            "actions.workflow_step_count_plural" => "%{count} étapes".to_owned(),
            other => format!("[{other}]"),
        }
    }

    #[test]
    fn a_label_with_an_argument_renders_in_the_callers_language() {
        let render = |action: Action| {
            action
                .label_template()
                .expect("not a custom shortcut")
                .render(catalog)
        };
        assert_eq!(render(Action::SetDpiPreset(1)), "Preset DPI 2");
        assert_eq!(
            render(Action::OpenApplication(
                ApplicationTarget::new("/Applications/Safari.app", "").expect("a target")
            )),
            "Ouvrir Safari"
        );
        assert_eq!(
            render(Action::Workflow(vec![
                WorkflowStep::TypeText("hi".into()),
                WorkflowStep::Delay { millis: 10 },
            ])),
            "2 étapes"
        );
        assert_eq!(render(Action::Copy), "[common.copy]");
    }

    #[test]
    fn a_custom_shortcut_has_no_template() {
        let combo: crate::binding::KeyCombo = "Ctrl+K".parse().expect("valid chord");
        assert_eq!(Action::CustomShortcut(combo.into()).label_template(), None);
    }

    /// Every action the picker offers has a template whose key the shared
    /// catalog carries, checked against the English source of truth.
    #[test]
    fn every_template_key_is_in_the_catalog() {
        let catalog: toml::Table = include_str!("../../../openlogi-ui/locales/en.toml")
            .parse()
            .expect("the English catalog parses");
        let has = |key: &str| {
            let mut node = &toml::Value::Table(catalog.clone());
            for part in key.split('.') {
                match node.get(part) {
                    Some(next) => node = next,
                    None => return false,
                }
            }
            node.is_str()
        };
        let combo: crate::binding::KeyCombo = "Ctrl+K".parse().expect("valid chord");
        let actions = Action::catalog().into_iter().chain([
            Action::SetDpiPreset(0),
            Action::HoldShortcut(combo.clone()),
            Action::TapKeyHoldingModifiers(combo),
            Action::TapKeyHoldingModifiers("K".parse().expect("valid key")),
            Action::HoldModifier("Ctrl".parse().expect("valid modifier")),
            Action::TypeText("hi".into()),
            Action::RunAppleScript(String::new()),
            Action::RunShellCommand(String::new()),
            Action::Workflow(vec![WorkflowStep::Delay { millis: 1 }]),
            Action::Workflow(Vec::new()),
            Action::OpenApplication(ApplicationTarget::new("/bin/ls", "").expect("a target")),
        ]);
        for action in actions {
            let template = action.label_template().expect("not a custom shortcut");
            assert!(
                has(&template.key),
                "{} is missing from en.toml",
                template.key
            );
        }
    }
}
