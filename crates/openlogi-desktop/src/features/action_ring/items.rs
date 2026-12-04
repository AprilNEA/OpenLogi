//! Actions with an inline editor in the ring's Shortcut section.

use openlogi_core::binding::{Action, ApplicationTarget};

use crate::features::keyboard::editors::PowerUserKind;

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ShortcutItem {
    pub template: Action,
    pub text: Option<PowerUserKind>,
}

impl ShortcutItem {
    const fn text(template: Action, kind: PowerUserKind) -> Self {
        Self {
            template,
            text: Some(kind),
        }
    }

    pub const ALL: &'static [Self] = &[
        Self {
            template: Action::UnboundCustomShortcut,
            text: None,
        },
        Self::text(
            Action::UnboundOpenApplication,
            PowerUserKind::OpenApplication,
        ),
        Self::text(Action::UnboundTypeText, PowerUserKind::TypeText),
        #[cfg(target_os = "macos")]
        Self::text(Action::UnboundRunAppleScript, PowerUserKind::RunAppleScript),
        Self::text(
            Action::UnboundRunShellCommand,
            PowerUserKind::RunShellCommand,
        ),
    ];

    pub fn for_action(action: &Action) -> Option<&'static Self> {
        let template = match action {
            Action::CustomShortcut(_) => &Action::UnboundCustomShortcut,
            Action::OpenApplication(_) => &Action::UnboundOpenApplication,
            Action::TypeText(_) => &Action::UnboundTypeText,
            Action::RunAppleScript(_) => &Action::UnboundRunAppleScript,
            Action::RunShellCommand(_) => &Action::UnboundRunShellCommand,
            other => other,
        };
        Self::ALL.iter().find(|item| &item.template == template)
    }

    pub fn apply_text(&self, text: String, current: &Action) -> Option<Action> {
        let kind = self.text?;
        if text.is_empty() {
            return Some(self.template.clone());
        }
        Some(match kind {
            PowerUserKind::OpenApplication => {
                if let Action::OpenApplication(target) = current
                    && target.path() == text.trim()
                {
                    return Some(current.clone());
                }
                Action::OpenApplication(ApplicationTarget::new(text, "").ok()?)
            }
            PowerUserKind::TypeText => Action::TypeText(text),
            PowerUserKind::RunAppleScript => Action::RunAppleScript(text),
            PowerUserKind::RunShellCommand => Action::RunShellCommand(text),
            PowerUserKind::CustomShortcut | PowerUserKind::Workflow => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_shortcuts_only_accept_recorded_keys() {
        let current = Action::UnboundCustomShortcut;
        let item = ShortcutItem::for_action(&current).unwrap();
        assert_eq!(item.apply_text("Ctrl+Alt+T".into(), &current), None);
        assert_eq!(item.apply_text(String::new(), &current), None);
    }
}
