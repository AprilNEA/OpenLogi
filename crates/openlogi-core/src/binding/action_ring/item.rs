//! One entry of an Actions Ring: an action, or a folder of further entries.

use serde::{Deserialize, Serialize};

use super::{ActionRingIcon, RingAction};
use crate::binding::Action;

/// What an [`ActionRingItem`] does when chosen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionRingItemKind {
    /// Run an action.
    Action(RingAction),
    /// Open a nested ring of further items.
    Folder(Vec<ActionRingItem>),
}

/// One populated position of an Actions Ring.
///
/// Keeping the action (or folder) and its presentation overrides in one value
/// makes an orphan icon or name impossible: removing an item removes all of
/// it.
///
/// In TOML an action item is `{ action = "Copy" }` and a folder is
/// `{ label = "Browser", folder = [ { action = "NewTab" }, ... ] }`; both
/// take the optional `icon`, `image` and `label` overrides.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "ItemRepr", into = "ItemRepr")]
pub struct ActionRingItem {
    kind: ActionRingItemKind,
    icon: Option<ActionRingIcon>,
    image: Option<String>,
    label: Option<String>,
}

/// Why a stored ring item could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ActionRingItemError {
    /// Neither `action` nor `folder` was given.
    #[error("an Actions Ring item needs either an `action` or a `folder`")]
    Empty,
    /// Both `action` and `folder` were given.
    #[error("an Actions Ring item cannot hold both an `action` and a `folder`")]
    Ambiguous,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ItemRepr {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    action: Option<RingAction>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    icon: Option<ActionRingIcon>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    image: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    /// Last: TOML writes an array of tables after the item's plain keys.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folder: Option<Vec<ActionRingItem>>,
}

impl TryFrom<ItemRepr> for ActionRingItem {
    type Error = ActionRingItemError;

    fn try_from(repr: ItemRepr) -> Result<Self, Self::Error> {
        let kind = match (repr.action, repr.folder) {
            (Some(action), None) => ActionRingItemKind::Action(action),
            (None, Some(items)) => ActionRingItemKind::Folder(items),
            (None, None) => return Err(ActionRingItemError::Empty),
            (Some(_), Some(_)) => return Err(ActionRingItemError::Ambiguous),
        };
        Ok(Self {
            kind,
            icon: repr.icon,
            image: repr.image,
            label: repr.label,
        })
    }
}

impl From<ActionRingItem> for ItemRepr {
    fn from(item: ActionRingItem) -> Self {
        let (action, folder) = match item.kind {
            ActionRingItemKind::Action(action) => (Some(action), None),
            ActionRingItemKind::Folder(items) => (None, Some(items)),
        };
        Self {
            action,
            icon: item.icon,
            image: item.image,
            label: item.label,
            folder,
        }
    }
}

impl ActionRingItem {
    /// An item that runs `action`, shown with the action's own icon and name.
    #[must_use]
    pub const fn new(action: RingAction) -> Self {
        Self {
            kind: ActionRingItemKind::Action(action),
            icon: None,
            image: None,
            label: None,
        }
    }

    /// An empty folder named `label`.
    #[must_use]
    pub const fn folder(label: String) -> Self {
        Self {
            kind: ActionRingItemKind::Folder(Vec::new()),
            icon: None,
            image: None,
            label: Some(label),
        }
    }

    /// What this item does.
    #[must_use]
    pub const fn kind(&self) -> &ActionRingItemKind {
        &self.kind
    }

    /// The action this item runs, or `None` for a folder.
    #[must_use]
    pub fn action(&self) -> Option<&Action> {
        match &self.kind {
            ActionRingItemKind::Action(action) => Some(action.action()),
            ActionRingItemKind::Folder(_) => None,
        }
    }

    /// The items inside this folder, or `None` for an action.
    #[must_use]
    pub fn children(&self) -> Option<&[Self]> {
        match &self.kind {
            ActionRingItemKind::Folder(items) => Some(items),
            ActionRingItemKind::Action(_) => None,
        }
    }

    pub(super) const fn children_mut(&mut self) -> Option<&mut Vec<Self>> {
        match &mut self.kind {
            ActionRingItemKind::Folder(items) => Some(items),
            ActionRingItemKind::Action(_) => None,
        }
    }

    /// Whether this item opens a folder.
    #[must_use]
    pub const fn is_folder(&self) -> bool {
        matches!(self.kind, ActionRingItemKind::Folder(_))
    }

    /// User-selected built-in icon, or `None` to derive it.
    #[must_use]
    pub const fn custom_icon(&self) -> Option<ActionRingIcon> {
        self.icon
    }

    /// The icon to draw when no [`Self::custom_image`] applies: the chosen
    /// icon, else the action's own, else a folder.
    #[must_use]
    pub fn icon(&self) -> ActionRingIcon {
        self.icon.unwrap_or_else(|| match &self.kind {
            ActionRingItemKind::Action(action) => ActionRingIcon::for_action(action.action()),
            ActionRingItemKind::Folder(_) => ActionRingIcon::Folder,
        })
    }

    /// Path of a user-chosen picture (SVG, PNG or JPEG) drawn in place of the
    /// icon, or `None`.
    #[must_use]
    pub fn custom_image(&self) -> Option<&str> {
        self.image.as_deref()
    }

    /// User-provided display label, or `None` to derive one from the action.
    /// Free text: the overlay renders it verbatim.
    #[must_use]
    pub fn custom_label(&self) -> Option<&str> {
        self.label.as_deref()
    }

    pub(super) fn replace_action(&mut self, action: RingAction) {
        self.kind = ActionRingItemKind::Action(action);
    }

    pub(super) const fn set_icon(&mut self, icon: Option<ActionRingIcon>) {
        self.icon = icon;
    }

    pub(super) fn set_image(&mut self, image: Option<String>) {
        self.image = image;
    }

    pub(super) fn set_label(&mut self, label: Option<String>) {
        self.label = label;
    }
}
