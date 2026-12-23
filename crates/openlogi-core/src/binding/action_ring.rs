//! Actions Ring configuration vocabulary.
//!
//! The ring is host-side UI: a trigger opens a ring of actions and folders and the
//! agent executes the selected action. The types live beside [`Action`] because
//! they are persisted directly in `config.toml` and shared by the agent and GUI.

use std::collections::BTreeMap;

use nutype::nutype;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::Action;
use crate::app::{AppAliases, overlay_for, profile_key_for};

mod icon;
mod item;

pub use icon::ActionRingIcon;
pub use item::{ActionRingItem, ActionRingItemError, ActionRingItemKind};

/// Most items one ring level holds. Past this the slots crowd each other even
/// on the largest ring.
pub const MAX_RING_ITEMS: usize = 16;

/// How deep folders nest: the top level plus two levels of folders.
pub const MAX_RING_DEPTH: usize = 3;

/// The address of one item in a ring: its index on the top level, then its
/// index inside each folder on the way down. Empty addresses the top level.
pub type ActionRingPath = Vec<u16>;

/// Where `count` items sit around a ring: evenly spaced, clockwise, the
/// first one at twelve o'clock.
///
/// Every frontend that draws or aims at a ring (the overlay, the settings
/// preview) asks this one type, so a slot is chosen where it is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RingSpokes {
    count: usize,
}

impl RingSpokes {
    /// The spokes of a ring with `count` items.
    #[must_use]
    pub const fn new(count: usize) -> Self {
        Self { count }
    }

    /// How many items the ring holds.
    #[must_use]
    pub const fn count(self) -> usize {
        self.count
    }

    #[expect(
        clippy::cast_precision_loss,
        reason = "a ring holds at most a few dozen items"
    )]
    fn step(self) -> f32 {
        std::f32::consts::TAU / self.count.max(1) as f32
    }

    /// Unit vector from the ring's centre to item `index`, with positive Y
    /// pointing **down**: the screen convention both GPUI frontends draw in.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "a ring holds at most a few dozen items"
    )]
    pub fn unit_offset(self, index: usize) -> (f32, f32) {
        let angle = (index as f32).mul_add(self.step(), -std::f32::consts::FRAC_PI_2);
        let (sin, cos) = angle.sin_cos();
        (cos, sin)
    }

    /// The item whose sector holds the direction `(x, y)` from the centre,
    /// in the same down-pointing Y as [`Self::unit_offset`]. Each sector is
    /// centred on its item, so the boundaries fall halfway between
    /// neighbours. `None` for an empty ring.
    #[must_use]
    pub fn toward(self, x: f32, y: f32) -> Option<usize> {
        if self.count == 0 {
            return None;
        }
        // Clockwise from twelve o'clock.
        let angle = x.atan2(-y).rem_euclid(std::f32::consts::TAU);
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a rounded, non-negative angle in steps is a small integer"
        )]
        let index = (angle / self.step()).round() as usize;
        Some(index % self.count)
    }

    /// Top-left corner at which to place item `index`'s `slot_size` box, on
    /// a square `canvas` whose ring has the given `radius`.
    #[must_use]
    pub fn placement(self, index: usize, canvas: f32, radius: f32, slot_size: f32) -> (f32, f32) {
        let (x, y) = self.unit_offset(index);
        (
            x.mul_add(radius, canvas / 2.0) - slot_size / 2.0,
            y.mul_add(radius, canvas / 2.0) - slot_size / 2.0,
        )
    }

    /// The ring radius at which `count` slots of `slot_size`, `gap` apart,
    /// fit around the ring, but never less than `base`.
    #[must_use]
    #[expect(
        clippy::cast_precision_loss,
        reason = "a ring holds at most a few dozen items"
    )]
    pub fn radius_for(self, base: f32, slot_size: f32, gap: f32) -> f32 {
        let needed = self.count as f32 * (slot_size + gap) / std::f32::consts::TAU;
        base.max(needed)
    }
}

/// The eight positions of the schema-12 ring, clockwise from the top: how a
/// file written before items became a list names them. Read only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
enum LegacySlot {
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    TopLeft,
}
/// Why an [`Action`] cannot be placed in an Actions Ring slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum RingActionError {
    /// Empty slots are represented by an absent map entry, not `Action::None`.
    #[error("Do Nothing is represented by an empty Actions Ring slot")]
    EmptyAction,
    /// A ring cannot recursively open itself.
    #[error("Show Actions Ring cannot be assigned inside an Actions Ring")]
    RecursiveTrigger,
}

/// An action that is valid inside an Actions Ring.
///
/// Construction and deserialization reject actions that would make the ring's
/// state ambiguous (`None`) or recursively invoke another ring
/// (`ShowActionsRing`).
#[nutype(
    validate(with = validate_ring_action, error = RingActionError),
    derive(Clone, Debug, PartialEq, Eq, Hash, AsRef, TryFrom, Into, Serialize, Deserialize),
)]
pub struct RingAction(Action);

impl RingAction {
    /// Validate and wrap an ordinary action for placement in a ring.
    pub fn new(action: Action) -> Result<Self, RingActionError> {
        Self::try_new(action)
    }

    /// The action the agent should execute when this slot is activated.
    #[must_use]
    pub fn action(&self) -> &Action {
        self.as_ref()
    }

    /// Consume the wrapper and return its action.
    #[must_use]
    pub fn into_action(self) -> Action {
        self.into_inner()
    }
}

fn validate_ring_action(action: &Action) -> Result<(), RingActionError> {
    match action {
        Action::None => Err(RingActionError::EmptyAction),
        Action::ShowActionsRing | Action::ShowNamedActionsRing(_) => {
            Err(RingActionError::RecursiveTrigger)
        }
        _ => Ok(()),
    }
}

/// The items of one ring, clockwise from twelve o'clock.
///
/// Items spread evenly around the ring, however many there are (up to
/// [`MAX_RING_ITEMS`] per level), so a ring of three has no empty gaps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "LayoutRepr")]
pub struct ActionRingLayout {
    /// The top-level items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub items: Vec<ActionRingItem>,
}

/// A stored layout: `items` since schema 13, or the eight named `slots` a
/// schema-12 file holds, which load in their clockwise order.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutRepr {
    #[serde(default)]
    items: Vec<ActionRingItem>,
    #[serde(default)]
    slots: BTreeMap<LegacySlot, ActionRingItem>,
}

impl From<LayoutRepr> for ActionRingLayout {
    fn from(repr: LayoutRepr) -> Self {
        let mut items = repr.items;
        items.extend(repr.slots.into_values());
        Self { items }
    }
}

impl ActionRingLayout {
    /// An empty ring.
    #[must_use]
    pub const fn empty() -> Self {
        Self { items: Vec::new() }
    }

    /// The item at `path`, or `None` when nothing is there.
    #[must_use]
    pub fn item(&self, path: &[u16]) -> Option<&ActionRingItem> {
        let (last, folders) = path.split_last()?;
        self.level(folders)?.get(usize::from(*last))
    }

    fn item_mut(&mut self, path: &[u16]) -> Option<&mut ActionRingItem> {
        let (last, folders) = path.split_last()?;
        self.level_mut(folders)?.get_mut(usize::from(*last))
    }

    /// The items of the level `folder` opens: the top level for an empty
    /// path, else the folder's contents. `None` when `folder` is no folder.
    #[must_use]
    pub fn level(&self, folder: &[u16]) -> Option<&[ActionRingItem]> {
        match folder.split_last() {
            None => Some(&self.items),
            Some(_) => self.item(folder)?.children(),
        }
    }

    fn level_mut(&mut self, folder: &[u16]) -> Option<&mut Vec<ActionRingItem>> {
        match folder.split_last() {
            None => Some(&mut self.items),
            Some(_) => self.item_mut(folder)?.children_mut(),
        }
    }

    /// Whether the level `folder` opens can take another item, and a folder
    /// another level of nesting.
    #[must_use]
    pub fn can_add(&self, folder: &[u16], item: &ActionRingItem) -> bool {
        let depth_left = MAX_RING_DEPTH.saturating_sub(folder.len() + 1);
        self.level(folder)
            .is_some_and(|items| items.len() < MAX_RING_ITEMS)
            && (!item.is_folder() || depth_left > 0)
    }

    /// Append `item` to the level `folder` opens and return its path, or
    /// `None` when [`Self::can_add`] refuses it.
    pub fn push(&mut self, folder: &[u16], item: ActionRingItem) -> Option<ActionRingPath> {
        if !self.can_add(folder, &item) {
            return None;
        }
        let items = self.level_mut(folder)?;
        let index = u16::try_from(items.len()).ok()?;
        items.push(item);
        let mut path = folder.to_vec();
        path.push(index);
        Some(path)
    }

    /// Remove the item at `path`, with everything inside it.
    pub fn remove(&mut self, path: &[u16]) -> Option<ActionRingItem> {
        let (last, folders) = path.split_last()?;
        let items = self.level_mut(folders)?;
        let index = usize::from(*last);
        (index < items.len()).then(|| items.remove(index))
    }

    /// Move the item at `path` one place clockwise (`later`) or back, and
    /// return its new path. `None` when it is already at that end.
    pub fn shift(&mut self, path: &[u16], later: bool) -> Option<ActionRingPath> {
        let index = usize::from(*path.last()?);
        let target = if later {
            index.checked_add(1)?
        } else {
            index.checked_sub(1)?
        };
        let count = self.level(&path[..path.len() - 1])?.len();
        (target < count).then_some(())?;
        self.move_to(path, target)
    }

    /// Move the item at `path` to position `to` of its level, the items
    /// between closing up behind it, and return its new path. A `to` past
    /// the end moves it last; `None` when no item is at `path`.
    pub fn move_to(&mut self, path: &[u16], to: usize) -> Option<ActionRingPath> {
        let (last, folders) = path.split_last()?;
        let items = self.level_mut(folders)?;
        let from = usize::from(*last);
        if from >= items.len() {
            return None;
        }
        let to = to.min(items.len() - 1);
        let item = items.remove(from);
        items.insert(to, item);
        let mut moved = folders.to_vec();
        moved.push(u16::try_from(to).ok()?);
        Some(moved)
    }

    /// Make the item at `path` run `action`, keeping its icon, picture and
    /// name. A folder at `path` becomes an action and loses its contents.
    pub fn set_action(&mut self, path: &[u16], action: RingAction) {
        if let Some(item) = self.item_mut(path) {
            item.replace_action(action);
        }
    }

    /// Set the built-in icon of the item at `path`, or derive it with `None`.
    pub fn set_icon(&mut self, path: &[u16], icon: Option<ActionRingIcon>) {
        if let Some(item) = self.item_mut(path) {
            item.set_icon(icon);
        }
    }

    /// Set the picture drawn for the item at `path`, or none.
    pub fn set_image(&mut self, path: &[u16], image: Option<String>) {
        if let Some(item) = self.item_mut(path) {
            item.set_image(image);
        }
    }

    /// Name the item at `path`, or restore its derived name with `None`.
    pub fn set_label(&mut self, path: &[u16], label: Option<String>) {
        if let Some(item) = self.item_mut(path) {
            item.set_label(label);
        }
    }
}

impl Default for ActionRingLayout {
    #[expect(
        clippy::expect_used,
        reason = "the built-in ring actions are statically known to satisfy RingAction's invariant"
    )]
    fn default() -> Self {
        let actions = [
            Action::Cut,
            Action::Copy,
            Action::Paste,
            Action::BrowserForward,
            Action::PlayPause,
            Action::BrowserBack,
            Action::Undo,
            Action::Redo,
        ];
        let items = actions
            .into_iter()
            .map(|action| {
                ActionRingItem::new(
                    RingAction::new(action).expect("default ring actions must be valid"),
                )
            })
            .collect();
        Self { items }
    }
}

/// How large the overlay draws the ring around the cursor.
///
/// The core stores the semantic choice; the overlay owns the geometry each
/// size maps to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionRingSize {
    /// A tighter ring, for a hand that barely moves the mouse.
    Small,
    /// The standard ring.
    #[default]
    Medium,
    /// A wider ring with larger slots.
    Large,
}

impl ActionRingSize {
    /// Every size, smallest first: the order the settings offer them.
    pub const ALL: [Self; 3] = [Self::Small, Self::Medium, Self::Large];

    /// The ring's dimensions at this size. Medium is the standard ring; each
    /// step scales it by about a fifth.
    #[must_use]
    pub const fn metrics(self) -> RingMetrics {
        match self {
            Self::Small => RingMetrics {
                radius: 62.0,
                slot: 36.0,
                selected_slot: 42.0,
                glyph: 16.0,
                cancel: 24.0,
                cancel_glyph: 12.0,
            },
            Self::Medium => RingMetrics {
                radius: 76.0,
                slot: 44.0,
                selected_slot: 50.0,
                glyph: 20.0,
                cancel: 28.0,
                cancel_glyph: 14.0,
            },
            Self::Large => RingMetrics {
                radius: 96.0,
                slot: 54.0,
                selected_slot: 62.0,
                glyph: 24.0,
                cancel: 32.0,
                cancel_glyph: 16.0,
            },
        }
    }
}

/// The ring's own dimensions, in points: what the overlay draws and the
/// settings preview shows at the same size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RingMetrics {
    /// From the centre to each slot's centre.
    pub radius: f32,
    /// A slot's diameter.
    pub slot: f32,
    /// A hovered slot's diameter: about 15% larger around the same centre.
    pub selected_slot: f32,
    /// A slot's icon.
    pub glyph: f32,
    /// The centre circle's diameter.
    pub cancel: f32,
    /// The centre circle's icon.
    pub cancel_glyph: f32,
}

impl RingMetrics {
    /// The least room between two neighbouring slots, as a share of a slot.
    const SLOT_GAP: f32 = 0.3;

    /// These metrics with the ring widened so `count` items keep their
    /// neighbours apart.
    #[must_use]
    pub fn for_items(self, count: usize) -> Self {
        Self {
            radius: RingSpokes::new(count).radius_for(
                self.radius,
                self.selected_slot,
                self.slot * Self::SLOT_GAP,
            ),
            ..self
        }
    }
}

/// A ring of its own besides a device's main one, opened by
/// [`Action::ShowNamedActionsRing`] with its name.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedActionRing {
    /// Layout used when the foreground application has no override.
    #[serde(default = "ActionRingLayout::empty")]
    pub default: ActionRingLayout,
    /// Complete layout overrides keyed by foreground application identifier.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub per_app: BTreeMap<String, ActionRingLayout>,
}

impl NamedActionRing {
    /// A new ring with no items.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            default: ActionRingLayout::empty(),
            per_app: BTreeMap::new(),
        }
    }
}

/// Per-device Actions Ring settings and application-specific layouts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionRingConfig {
    /// Whether a ring action opens this device's rings.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Whether ring hover and activation transitions play device haptics.
    #[serde(default = "default_true")]
    pub haptics: bool,
    /// How large the ring is drawn.
    #[serde(default)]
    pub size: ActionRingSize,
    /// The main ring's layout when the foreground application has no override.
    #[serde(default)]
    pub default: ActionRingLayout,
    /// The main ring's layout overrides keyed by foreground application.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub per_app: BTreeMap<String, ActionRingLayout>,
    /// Further rings, keyed by the name a button's
    /// [`Action::ShowNamedActionsRing`] opens them with.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub rings: BTreeMap<String, NamedActionRing>,
}

impl Default for ActionRingConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            haptics: true,
            size: ActionRingSize::default(),
            default: ActionRingLayout::default(),
            per_app: BTreeMap::new(),
            rings: BTreeMap::new(),
        }
    }
}

impl ActionRingConfig {
    /// Whether this value is exactly the implicit default and can be omitted
    /// from `config.toml`.
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }

    /// The default layout and per-application layouts of `ring`: the main
    /// ring for `None`, else the named ring, if there is one by that name.
    #[must_use]
    pub fn layouts(
        &self,
        ring: Option<&str>,
    ) -> Option<(&ActionRingLayout, &BTreeMap<String, ActionRingLayout>)> {
        match ring {
            None => Some((&self.default, &self.per_app)),
            Some(name) => self
                .rings
                .get(name)
                .map(|ring| (&ring.default, &ring.per_app)),
        }
    }

    /// Mutable [`Self::layouts`].
    pub fn layouts_mut(
        &mut self,
        ring: Option<&str>,
    ) -> Option<(
        &mut ActionRingLayout,
        &mut BTreeMap<String, ActionRingLayout>,
    )> {
        match ring {
            None => Some((&mut self.default, &mut self.per_app)),
            Some(name) => self
                .rings
                .get_mut(name)
                .map(|ring| (&mut ring.default, &mut ring.per_app)),
        }
    }

    /// Resolve the complete layout of the main ring for the foreground
    /// application.
    ///
    /// `per_app` takes the same selectors as `per_app_bindings` and is matched
    /// the same way ([`overlay_for`]): the exact key, then on Windows the
    /// `exe:<filename>` fallback a versioned install path needs, then the
    /// `app:<alias>` key of the alias in `aliases` that lists the application.
    #[must_use]
    pub fn effective_layout(&self, aliases: &AppAliases, app_id: Option<&str>) -> ActionRingLayout {
        self.effective_ring_layout(None, aliases, app_id)
            .unwrap_or_else(|| self.default.clone())
    }

    /// [`Self::effective_layout`] for `ring`, or `None` when no ring has
    /// that name.
    #[must_use]
    pub fn effective_ring_layout(
        &self,
        ring: Option<&str>,
        aliases: &AppAliases,
        app_id: Option<&str>,
    ) -> Option<ActionRingLayout> {
        let (default, per_app) = self.layouts(ring)?;
        Some(
            app_id
                .and_then(|app| overlay_for(per_app, aliases, app))
                .unwrap_or(default)
                .clone(),
        )
    }

    /// The key of the main ring's `per_app` layout
    /// [`Self::effective_layout`] resolves `app` to, or `None` when the
    /// default layout applies.
    #[must_use]
    pub fn profile_for<'a>(&'a self, aliases: &AppAliases, app: &str) -> Option<&'a str> {
        profile_key_for(&self.per_app, aliases, app)
    }

    /// The complete layout of the main ring saved under the profile key
    /// `key`. See [`Self::ring_profile_layout`].
    #[must_use]
    pub fn profile_layout(&self, key: Option<&str>) -> ActionRingLayout {
        self.ring_profile_layout(None, key)
    }

    /// The complete layout of `ring` saved under the profile key `key`, or
    /// its default layout when `key` is `None` or has none: what an editor
    /// that addresses `key` shows. Unlike [`Self::effective_layout`], no
    /// other key's layout stands in, because the first edit creates `key`'s
    /// layout from the default, and the editor must show the layout that
    /// edit changes. An unknown ring shows as empty.
    #[must_use]
    pub fn ring_profile_layout(&self, ring: Option<&str>, key: Option<&str>) -> ActionRingLayout {
        let Some((default, per_app)) = self.layouts(ring) else {
            return ActionRingLayout::empty();
        };
        key.and_then(|key| per_app.get(key))
            .unwrap_or(default)
            .clone()
    }
}

const fn default_true() -> bool {
    true
}

#[cfg(test)]
mod tests;
