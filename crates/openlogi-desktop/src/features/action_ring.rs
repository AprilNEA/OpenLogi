//! Actions Ring editor for the active device: its rings, their items and
//! folders.

mod action_icons;
mod editor;

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, SharedString, StatefulInteractiveElement as _,
    Styled, Subscription, Window, div, img, prelude::FluentBuilder as _, px, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonGroup, ButtonVariants as _},
    h_flex,
    input::InputState,
    tooltip::Tooltip,
    v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingConfig, ActionRingIcon, ActionRingItem, ActionRingLayout, ActionRingPath,
    ActionRingSize, Category, KeyCombo, MAX_RING_ITEMS, RingAction, RingMetrics, RingSpokes,
    ShortcutLabel,
};
use openlogi_ui::action_icons::RING_CANCEL_ICON;

use self::action_icons::action_icon_path;
use self::editor::{EditorParts, EditorTab, OwnKind, PowerUserInputs, SlotDrafts, action_library};
use crate::features::binding_editor::{
    Recording, RecordsShortcut, ShortcutError, ShortcutRecorder,
};
use crate::features::keyboard::editors::{PowerUserKind, text_editor_placeholder};
use crate::state::{AppState, StateEvent};
use crate::ui::action::localized_action_label;
use crate::ui::components::{Toggle, control_input, toggle_row};
use crate::ui::theme::{self, Palette, PressableStyle as _, SelectableStyle as _, Typography as _};

/// A program the Open kind's placeholder offers as an example, one this OS
/// has at that path.
const PATH_EXAMPLE: &str = if cfg!(target_os = "windows") {
    r"C:\Windows\notepad.exe"
} else if cfg!(target_os = "macos") {
    "/Applications/Safari.app"
} else {
    "firefox"
};

/// Stateful Actions Ring editor. Ring configuration itself lives in
/// [`AppState`]; this entity owns selection and editor input state.
pub struct ActionRingPanel {
    focus_handle: FocusHandle,
    /// The ring being edited: a named ring, or the main ring for `None`.
    ring: Option<String>,
    /// The folder whose items the editor shows, by path; empty for the top
    /// level of the ring.
    folder: ActionRingPath,
    /// The item of the showing level being edited, by index, or `None` for
    /// a new item: an action picked then is added to the level.
    selected: Option<usize>,
    /// The name field of a ring to create.
    ring_name_input: Option<Entity<InputState>>,
    /// Whether the ring bar shows the name field, opened by its `+` button.
    naming_ring: bool,
    /// The picture path field of the selected item.
    image_input: Option<Entity<InputState>>,
    application_input: Option<Entity<InputState>>,
    shortcut_input: Option<Entity<InputState>>,
    label_input: Option<Entity<InputState>>,
    /// The Record button's area; a recording lasts while focus stays in it.
    shortcut_record_focus: FocusHandle,
    /// The recording in progress, if any. Dropping it stops the recording.
    shortcut_recorder: Option<ShortcutRecorder>,
    /// Why the custom shortcut field was rejected, until it next changes.
    shortcut_error: Option<ShortcutError>,
    /// Why the name field was rejected, until it next changes.
    label_error: Option<ShortcutError>,
    /// The profile, slot, action and name the shortcut and name fields were
    /// last filled from: a change to any of them refills both.
    seeded_from: Option<SeedKey>,
    type_text_input: Option<Entity<InputState>>,
    applescript_input: Option<Entity<InputState>>,
    shell_command_input: Option<Entity<InputState>>,
    /// The action catalog's search field.
    action_search_input: Option<Entity<InputState>>,
    /// Which half of an action item's editor shows.
    editor_tab: EditorTab,
    /// Delete was pressed once on a folder or named ring and waits for the
    /// second press that removes it with everything inside.
    confirming_delete: bool,
    /// Catalog sections opened or closed by hand for the item being edited;
    /// the rest open only if they hold the item's action.
    chosen_sections: Vec<(Category, bool)>,
    /// The more actions opened or closed by hand for the item being edited;
    /// `None` opens them only if the item runs one.
    more_actions_open: Option<bool>,
    /// The kind of own-value action picked by hand for the item being
    /// edited; `None` shows the kind the item runs.
    own_kind: Option<OwnKind>,
    #[expect(dead_code, reason = "held to keep the AppState subscription alive")]
    state_obs: Subscription,
}

impl ActionRingPanel {
    /// Create the editor and repaint it after any config/device change.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs =
            AppState::repaint_on(cx, |event| matches!(event, StateEvent::BindingsChanged(_)));
        Self {
            focus_handle: cx.focus_handle(),
            ring: None,
            folder: Vec::new(),
            selected: Some(0),
            ring_name_input: None,
            naming_ring: false,
            image_input: None,
            application_input: None,
            shortcut_input: None,
            label_input: None,
            shortcut_record_focus: cx.focus_handle(),
            shortcut_recorder: None,
            shortcut_error: None,
            label_error: None,
            seeded_from: None,
            type_text_input: None,
            applescript_input: None,
            shell_command_input: None,
            action_search_input: None,
            editor_tab: EditorTab::default(),
            confirming_delete: false,
            chosen_sections: Vec::new(),
            more_actions_open: None,
            own_kind: None,
            state_obs,
        }
    }

    /// Get-or-create the three Power User text inputs, split out of `render`
    /// to keep it under clippy's line budget.
    fn power_user_inputs(
        &mut self,
        current: Option<&Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PowerUserInputs {
        PowerUserInputs {
            type_text: editor_input(
                &mut self.type_text_input,
                OwnKind::Text,
                OwnKind::Text.placeholder(current, tr!("action_ring.type_text_example")),
                window,
                cx,
            ),
            applescript: editor_input(
                &mut self.applescript_input,
                OwnKind::AppleScript,
                OwnKind::AppleScript.placeholder(
                    current,
                    text_editor_placeholder(PowerUserKind::RunAppleScript),
                ),
                window,
                cx,
            ),
            shell_command: editor_input(
                &mut self.shell_command_input,
                OwnKind::Command,
                OwnKind::Command.placeholder(current, tr!("action_ring.shell_example")),
                window,
                cx,
            ),
        }
    }
}

/// What the slot editor's shortcut and name fields were filled from.
#[derive(Clone, PartialEq, Eq)]
struct SeedKey {
    /// The device and application profile being edited, as
    /// [`AppState::action_ring_editor_owner`] names it.
    owner: (Option<String>, Option<String>),
    ring: Option<String>,
    path: Option<ActionRingPath>,
    action: Option<Action>,
    label: Option<String>,
    image: Option<String>,
}

impl ActionRingPanel {
    /// Edit item `index` of the showing level, or a new item with `None`.
    /// Callers must `cx.notify()`.
    fn select(&mut self, index: Option<usize>) {
        self.selected = index;
        // A pending delete belongs to the item it was pressed on.
        self.confirming_delete = false;
        // A recording belongs to the item it was started for.
        self.shortcut_recorder = None;
        // Each item opens the catalog at its own action's section.
        self.chosen_sections.clear();
        self.more_actions_open = None;
        self.own_kind = None;
    }

    /// Show the field of own-value kind `kind`, ready to type in.
    fn pick_own_kind(&mut self, kind: OwnKind, window: &mut Window, cx: &mut Context<Self>) {
        self.own_kind = Some(kind);
        // A recording belongs to the shortcut field.
        self.shortcut_recorder = None;
        if let Some(input) = self.own_input(kind) {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// The field that holds kind `kind`'s value, once rendered.
    fn own_input(&self, kind: OwnKind) -> Option<Entity<InputState>> {
        match kind {
            OwnKind::Shortcut => self.shortcut_input.clone(),
            OwnKind::Open => self.application_input.clone(),
            OwnKind::Text => self.type_text_input.clone(),
            OwnKind::AppleScript => self.applescript_input.clone(),
            OwnKind::Command => self.shell_command_input.clone(),
        }
    }

    /// Commit kind `kind`'s field as the item's one action. A shortcut is
    /// parsed first and says why when it cannot be.
    fn submit_own(&mut self, kind: OwnKind, cx: &mut Context<Self>) {
        let Some(input) = self.own_input(kind) else {
            return;
        };
        let (_, layout) = action_ring_editor_state(self.ring.as_deref(), cx);
        let current = self
            .selected_path()
            .and_then(|path| layout.item(&path).and_then(ActionRingItem::action).cloned());
        // Enter follows the commit button: nothing blank or unchanged.
        if !kind.is_new(&input.read(cx).value(), current.as_ref()) {
            return;
        }
        if kind == OwnKind::Shortcut {
            self.submit_shortcut(cx);
            return;
        }
        let value = input.read(cx).value().to_string();
        if let Some(action) = kind.action(&value) {
            self.commit_action(action, cx);
        }
    }

    /// Open or close the more actions for the item being edited.
    fn show_more_actions(&mut self, open: bool, cx: &mut Context<Self>) {
        self.more_actions_open = Some(open);
        cx.notify();
    }

    /// Open or close one catalog section for the item being edited.
    fn show_section(&mut self, category: Category, open: bool, cx: &mut Context<Self>) {
        self.chosen_sections
            .retain(|(chosen, _)| *chosen != category);
        self.chosen_sections.push((category, open));
        cx.notify();
    }

    /// The path of the item being edited, or `None` for a new item.
    fn selected_path(&self) -> Option<ActionRingPath> {
        let index = u16::try_from(self.selected?).ok()?;
        let mut path = self.folder.clone();
        path.push(index);
        Some(path)
    }

    /// Edit the ring `ring` (the main ring for `None`) from its top level.
    fn open_ring(&mut self, ring: Option<String>, cx: &mut Context<Self>) {
        self.ring = ring;
        self.folder.clear();
        self.select(Some(0));
        cx.notify();
    }

    /// Show the items of the folder at `path`.
    fn open_folder(&mut self, path: ActionRingPath, cx: &mut Context<Self>) {
        self.folder = path;
        self.select(Some(0));
        cx.notify();
    }

    /// Show the level above the open folder, with that folder selected.
    fn close_folder(&mut self, cx: &mut Context<Self>) {
        let opened = self.folder.pop();
        self.select(opened.map(usize::from));
        cx.notify();
    }

    /// Fall back to what still exists when the ring, folder or item being
    /// edited went away: deleted, or never in the profile now shown.
    fn reconcile(&mut self, ring: &ActionRingConfig, layout: &ActionRingLayout) {
        if self
            .ring
            .as_ref()
            .is_some_and(|name| !ring.rings.contains_key(name))
        {
            self.ring = None;
            self.folder.clear();
            self.selected = Some(0);
        }
        while !self.folder.is_empty() && layout.level(&self.folder).is_none() {
            self.folder.pop();
        }
        let count = layout.level(&self.folder).map_or(0, <[_]>::len);
        if self.selected.is_some_and(|index| index >= count) {
            self.selected = (count > 0).then_some(0);
        }
    }

    /// Run `action` from the item being edited, or add it as a new item of
    /// the showing level and edit that.
    fn commit_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let Ok(action) = RingAction::new(action) else {
            return;
        };
        let ring = self.ring.clone();
        if let Some(path) = self.selected_path() {
            AppState::apply(cx, |state| {
                state.commit_action_ring_action(ring.as_deref(), &path, action)
            });
        } else {
            let folder = self.folder.clone();
            let mut added = None;
            AppState::apply(cx, |state| {
                let (events, path) = state.add_action_ring_item(
                    ring.as_deref(),
                    &folder,
                    ActionRingItem::new(action),
                );
                added = path;
                events
            });
            if let Some(index) = added.and_then(|path| path.last().copied()) {
                self.select(Some(usize::from(index)));
            }
        }
        cx.notify();
    }

    /// Add an empty folder to the showing level and edit it.
    fn add_folder(&mut self, cx: &mut Context<Self>) {
        let (ring, folder) = (self.ring.clone(), self.folder.clone());
        let mut added = None;
        AppState::apply(cx, |state| {
            let (events, path) = state.add_action_ring_item(
                ring.as_deref(),
                &folder,
                ActionRingItem::folder(tr!("action_ring.folder").to_string()),
            );
            added = path;
            events
        });
        if let Some(index) = added.and_then(|path| path.last().copied()) {
            self.select(Some(usize::from(index)));
        }
        cx.notify();
    }

    /// Remove the item being edited, or, for a folder, ask first: it goes
    /// with everything inside it.
    fn request_remove(&mut self, cx: &mut Context<Self>) {
        let (_, layout) = action_ring_editor_state(self.ring.as_deref(), cx);
        let folder = self
            .selected_path()
            .and_then(|path| layout.item(&path).map(ActionRingItem::is_folder))
            .unwrap_or(false);
        if folder && !self.confirming_delete {
            self.confirming_delete = true;
            cx.notify();
            return;
        }
        self.remove_selected(cx);
    }

    /// Open level `depth` of the folders shown (0 for the ring's top level),
    /// with the folder that led down from it selected.
    fn open_level(&mut self, depth: usize, cx: &mut Context<Self>) {
        let opened = self.folder.get(depth).copied();
        self.folder.truncate(depth);
        self.select(opened.map(usize::from));
        cx.notify();
    }

    /// Remove the item being edited, with everything inside it.
    fn remove_selected(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.selected_path() else {
            return;
        };
        let ring = self.ring.clone();
        AppState::apply(cx, |state| {
            state.remove_action_ring_item(ring.as_deref(), &path)
        });
        let index = self.selected.unwrap_or_default();
        self.select(index.checked_sub(1).or(Some(0)));
        cx.notify();
    }

    /// Show the action or the appearance half of the item editor.
    fn show_tab(&mut self, tab: EditorTab, cx: &mut Context<Self>) {
        self.editor_tab = tab;
        cx.notify();
    }

    /// Edit item `index` of the showing level, or open it when `opens`.
    fn click_item(&mut self, index: usize, opens: bool, cx: &mut Context<Self>) {
        self.select(Some(index));
        match self.selected_path() {
            Some(path) if opens => self.open_folder(path, cx),
            _ => cx.notify(),
        }
    }

    /// Move item `from` of the showing level to position `to`, and edit it
    /// there.
    fn move_item(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let Ok(index) = u16::try_from(from) else {
            return;
        };
        let mut path = self.folder.clone();
        path.push(index);
        let ring = self.ring.clone();
        let mut moved = None;
        AppState::apply(cx, |state| {
            let (events, path) = state.move_action_ring_item(ring.as_deref(), &path, to);
            moved = path;
            events
        });
        if let Some(index) = moved.and_then(|path| path.last().copied()) {
            self.select(Some(usize::from(index)));
        }
        cx.notify();
    }

    /// Open the ring bar's name field, ready to type.
    /// Where the editor is: the ring, then each folder down to the one
    /// showing.
    /// The ring's picture with the folder trail above it and the items
    /// below, beside the editor that edits them.
    fn preview_column(
        &self,
        ring: &ActionRingConfig,
        layout: &ActionRingLayout,
        target: SlotTarget,
        view: &Entity<Self>,
        pal: Palette,
    ) -> impl IntoElement {
        let level = layout.level(&self.folder).unwrap_or_default();
        let crumbs = self.crumbs(layout);
        let preview = PreviewGeometry::new(ring.size, level.len());
        v_flex()
            .flex_none()
            .w(px(PREVIEW_SIZE.max(preview.canvas)))
            .gap_3()
            .when(crumbs.len() > 1, |column| {
                column.child(folder_bar(&crumbs, view, pal))
            })
            // Off, the picture of the ring fades; the list and editor stay
            // at full contrast, still editable, and the switch's caption
            // says why.
            .child(
                h_flex()
                    .justify_center()
                    .when(!ring.enabled, |ring| ring.opacity(0.55))
                    .child(ring_preview(
                        level,
                        self.selected,
                        !self.folder.is_empty(),
                        preview,
                        view,
                        pal,
                    )),
            )
            // The items and what adds to them close the column.
            .child(item_section(level, self.selected, target, view, pal))
    }

    fn crumbs(&self, layout: &ActionRingLayout) -> Vec<SharedString> {
        std::iter::once(
            self.ring
                .clone()
                .map_or_else(|| tr!("action_ring.main_ring"), SharedString::from),
        )
        .chain(
            (1..=self.folder.len())
                .filter_map(|depth| layout.item(&self.folder[..depth]).map(entry_caption)),
        )
        .collect()
    }

    /// One creation at a time: a new item still waiting for its action is
    /// backed out of first, as its own cancel button would.
    fn start_naming_ring(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected.is_none() {
            let (_, layout) = action_ring_editor_state(self.ring.as_deref(), cx);
            let count = layout.level(&self.folder).map_or(0, <[_]>::len);
            if count > 0 {
                self.select(Some(count - 1));
            }
        }
        self.naming_ring = true;
        if let Some(input) = &self.ring_name_input {
            input.update(cx, |input, cx| input.focus(window, cx));
        }
        cx.notify();
    }

    /// Close the ring bar's name field and drop what was typed.
    fn cancel_naming_ring(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.naming_ring = false;
        if let Some(input) = &self.ring_name_input {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.notify();
    }

    /// Set or restore the built-in icon of the item being edited.
    fn commit_icon(&mut self, icon: Option<ActionRingIcon>, cx: &mut Context<Self>) {
        let Some(path) = self.selected_path() else {
            return;
        };
        let ring = self.ring.clone();
        AppState::apply(cx, |state| {
            state.commit_action_ring_icon(ring.as_deref(), &path, icon)
        });
        cx.notify();
    }

    /// Draw the picture at `image` for the item being edited, or none.
    fn commit_image(&mut self, image: Option<String>, cx: &mut Context<Self>) {
        let Some(path) = self.selected_path() else {
            return;
        };
        let ring = self.ring.clone();
        let image = image
            .map(|image| image.trim().trim_matches('"').to_owned())
            .filter(|image| !image.is_empty());
        AppState::apply(cx, |state| {
            state.commit_action_ring_image(ring.as_deref(), &path, image)
        });
        cx.notify();
    }

    /// Commit the picture field as the selected item's picture.
    fn submit_image(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.image_input else {
            return;
        };
        let text = input.read(cx).value().to_string();
        self.commit_image(Some(text), cx);
    }

    /// Ask the system for a picture file and use it for the selected item.
    fn browse_image(window: &mut Window, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("action_ring.choose_picture")),
        });
        cx.spawn_in(window, async move |panel, cx| {
            let Some(path) = picked
                .await
                .ok()
                .and_then(Result::ok)
                .flatten()
                .and_then(|paths| paths.into_iter().next())
            else {
                return;
            };
            let _ = panel.update(cx, |panel, cx| {
                panel.commit_image(Some(path.to_string_lossy().into_owned()), cx);
            });
        })
        .detach();
    }

    /// Create a ring named as the ring-name field says, and edit it.
    fn create_ring(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(input) = self.ring_name_input.clone() else {
            return;
        };
        let name = input.read(cx).value().trim().to_string();
        let mut created = false;
        AppState::apply(cx, |state| {
            let (events, saved) = state.create_action_ring(&name);
            created = saved;
            events
        });
        if created {
            input.update(cx, |input, cx| input.set_value("", window, cx));
            self.naming_ring = false;
            self.open_ring(Some(name), cx);
        }
    }

    /// Delete the named ring being edited and return to the main ring, on
    /// the second press: the first only asks.
    fn delete_ring(&mut self, cx: &mut Context<Self>) {
        let Some(name) = self.ring.clone() else {
            return;
        };
        if !self.confirming_delete {
            self.confirming_delete = true;
            cx.notify();
            return;
        }
        AppState::apply(cx, |state| state.delete_action_ring(&name));
        self.open_ring(None, cx);
    }

    /// Fill the action, name and picture fields from the selected slot whenever the
    /// profile being edited, the slot, or its action or name differs from
    /// what they were last filled from, so the fields edit what the slot
    /// holds instead of starting blank, and drafts typed for one slot or
    /// profile never carry over to another.
    fn seed_slot_drafts(
        &mut self,
        entry: Option<&ActionRingItem>,
        shortcut: &Entity<InputState>,
        label: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = SeedKey {
            owner: AppState::try_read(cx)
                .map_or_else(Default::default, AppState::action_ring_editor_owner),
            ring: self.ring.clone(),
            path: self.selected_path(),
            action: entry.and_then(|entry| entry.action().cloned()),
            label: entry.and_then(|entry| entry.custom_label().map(str::to_owned)),
            image: entry.and_then(|entry| entry.custom_image().map(str::to_owned)),
        };
        if self.seeded_from.as_ref() == Some(&key) {
            return;
        }
        if self
            .seeded_from
            .as_ref()
            .is_some_and(|seeded| seeded.owner != key.owner)
        {
            // A recording belongs to the profile it was started for.
            self.shortcut_recorder = None;
        }
        // Each own-value field holds what the item runs if it is that kind,
        // and nothing otherwise, so no field looks saved that is not.
        for kind in [
            OwnKind::Shortcut,
            OwnKind::Open,
            OwnKind::Text,
            OwnKind::AppleScript,
            OwnKind::Command,
        ] {
            let field = if kind == OwnKind::Shortcut {
                Some(shortcut.clone())
            } else {
                self.own_input(kind)
            };
            if let Some(field) = field {
                let value = kind.saved(key.action.as_ref()).unwrap_or_default();
                field.update(cx, |input, cx| input.set_value(value, window, cx));
            }
        }
        let name = key.label.clone().unwrap_or_default();
        let image = key.image.clone().unwrap_or_default();
        label.update(cx, |input, cx| input.set_value(name, window, cx));
        if let Some(input) = &self.image_input {
            input.update(cx, |input, cx| input.set_value(image, window, cx));
        }
        self.shortcut_error = None;
        self.label_error = None;
        self.seeded_from = Some(key);
    }

    /// Commit the shortcut field as the selected slot's action, or show why
    /// it can't be.
    fn submit_shortcut(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.shortcut_input else {
            return;
        };
        let text = input.read(cx).value().to_string();
        match text.parse::<KeyCombo>() {
            Ok(combo) => {
                self.shortcut_error = None;
                let (_, layout) = action_ring_editor_state(self.ring.as_deref(), cx);
                let replaced = self
                    .selected_path()
                    .and_then(|path| layout.item(&path).and_then(ActionRingItem::action).cloned());
                let action =
                    Action::CustomShortcut(combo.into()).keeping_shortcut_name(replaced.as_ref());
                self.commit_action(action, cx);
            }
            Err(_) => self.shortcut_error = Some(ShortcutError::Unrecognized),
        }
        cx.notify();
    }

    /// Commit the name field as the selected slot's name, or show why it
    /// can't be. A blank field restores the action's own name.
    fn submit_label(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.label_input else {
            return;
        };
        let text = input.read(cx).value().to_string();
        match ShortcutLabel::parse_optional(&text) {
            Ok(label) => {
                self.label_error = None;
                if let Some(path) = self.selected_path() {
                    let ring = self.ring.clone();
                    AppState::apply(cx, |state| {
                        state.commit_action_ring_label(ring.as_deref(), &path, label)
                    });
                }
            }
            Err(_) => self.label_error = Some(ShortcutError::InvalidName),
        }
        cx.notify();
    }

    /// Start recording the custom shortcut, or stop the recording in
    /// progress.
    fn toggle_shortcut_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_recorder = match self.shortcut_recorder.take() {
            Some(_) => None,
            None => Some(ShortcutRecorder::start(
                &self.shortcut_record_focus,
                window,
                cx,
            )),
        };
        cx.notify();
    }

    /// The custom shortcut and name drafts the slot editor shows.
    fn slot_drafts(
        &mut self,
        label_placeholder: SharedString,
        current: Option<&Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Entity<InputState>) {
        let shortcut = slot_input(
            &mut self.shortcut_input,
            OwnKind::Shortcut.placeholder(
                current,
                tr!(
                    "action_ring.shortcut_hint",
                    example => crate::features::binding_editor::EXAMPLE_SHORTCUT
                ),
            ),
            DraftField::Shortcut,
            window,
            cx,
        );
        let label = slot_input(
            &mut self.label_input,
            label_placeholder,
            DraftField::Label,
            window,
            cx,
        );
        (shortcut, label)
    }
}

impl RecordsShortcut for ActionRingPanel {
    /// A recorded chord fills the shortcut field, and Add commits it, as in
    /// the button picker. A key the recorder cannot turn into a chord shows
    /// the field's error and leaves the field as it was.
    fn shortcut_recorded(
        &mut self,
        recording: Recording,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shortcut_recorder = None;
        match recording {
            Recording::Chord(combo) => {
                if let Some(input) = &self.shortcut_input {
                    input.update(cx, |input, cx| {
                        input.set_value(combo.rendered_label(), window, cx);
                    });
                }
                self.shortcut_error = None;
            }
            Recording::Cancelled => {}
            Recording::Unsupported => self.shortcut_error = Some(ShortcutError::Unrecognized),
            Recording::ShiftedSymbol => self.shortcut_error = Some(ShortcutError::ShiftedSymbol),
        }
        cx.notify();
    }
}

/// Which slot-editor draft a field holds.
#[derive(Clone, Copy)]
enum DraftField {
    Shortcut,
    Label,
}

/// Get-or-create a draft field. Editing it clears its error, and Enter
/// commits it like its button.
fn slot_input(
    state: &mut Option<Entity<InputState>>,
    placeholder: SharedString,
    field: DraftField,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    if let Some(input) = state {
        let input = input.clone();
        crate::ui::components::localize_placeholder(&input, placeholder, window, cx);
        return input;
    }
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    cx.subscribe_in(
        &input,
        window,
        move |panel, _, event: &InputEvent, _, cx| match (event, field) {
            // Every edit repaints: the commit button follows the field.
            (InputEvent::Change, DraftField::Shortcut) => {
                panel.shortcut_error = None;
                cx.notify();
            }
            (InputEvent::Change, DraftField::Label) => {
                panel.label_error = None;
                cx.notify();
            }
            (InputEvent::PressEnter { .. }, DraftField::Shortcut) => {
                panel.submit_own(OwnKind::Shortcut, cx);
            }
            (InputEvent::PressEnter { .. }, DraftField::Label) => panel.submit_label(cx),
            _ => {}
        },
    )
    .detach();
    *state = Some(input.clone());
    input
}

impl Focusable for ActionRingPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ActionRingPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let (ring, layout) = action_ring_editor_state(self.ring.as_deref(), cx);
        self.reconcile(&ring, &layout);
        let level = layout.level(&self.folder).unwrap_or_default();
        let entry = self.selected.and_then(|index| level.get(index));
        let current = entry.and_then(ActionRingItem::action);
        let application_input = editor_input(
            &mut self.application_input,
            OwnKind::Open,
            OwnKind::Open.placeholder(
                current,
                tr!("action_ring.path_hint", example => PATH_EXAMPLE),
            ),
            window,
            cx,
        );
        let ring_name_input = ring_name_field(&mut self.ring_name_input, window, cx);
        let image_input = image_field(&mut self.image_input, window, cx);
        let power_user = self.power_user_inputs(current, window, cx);
        let (shortcut_input, label_input) =
            self.slot_drafts(label_placeholder(entry), current, window, cx);
        self.seed_slot_drafts(entry, &shortcut_input, &label_input, window, cx);
        let search_input = search_field(&mut self.action_search_input, window, cx);
        let query = search_input.read(cx).value().to_string();
        let view = cx.entity();
        let drafts = SlotDrafts {
            view: &view,
            shortcut: &shortcut_input,
            label: &label_input,
            image: &image_input,
            shortcut_record_focus: &self.shortcut_record_focus,
            recording: self.shortcut_recorder.is_some(),
            shortcut_error: self.shortcut_error,
            label_error: self.label_error,
        };
        let target = SlotTarget {
            index: self.selected,
            count: level.len(),
            folder_depth: self.folder.len(),
        };

        v_flex()
            .w_full()
            .gap_4()
            .tab_group()
            .track_focus(&self.focus_handle)
            .child(panel_header(pal))
            .child(shared_settings(
                &ring,
                current_device_supports_haptics(cx),
                pal,
                cx,
            ))
            .child(ring_bar(
                &ring,
                self.ring.as_deref(),
                self.naming_ring.then_some(&ring_name_input),
                self.confirming_delete,
                &view,
                pal,
                cx,
            ))
            .child(
                // The editor wraps below the ring when the window is too narrow
                // for both, rather than clipping them.
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .justify_center()
                    .gap_4()
                    .child(self.preview_column(&ring, &layout, target, &view, pal))
                    .child(action_library(
                        &EditorParts {
                            target,
                            current: entry,
                            tab: self.editor_tab,
                            application_input: &application_input,
                            search: &search_input,
                            query: &query,
                            confirming_delete: self.confirming_delete,
                            chosen_sections: &self.chosen_sections,
                            more_actions_open: self.more_actions_open,
                            own_kind: self.own_kind,
                        },
                        &drafts,
                        &power_user,
                        pal,
                        cx,
                    )),
            )
    }
}

/// The page title and what the ring does, with the switch that turns every
/// ring of the device on or off beside it.
fn panel_header(pal: Palette) -> impl IntoElement {
    v_flex()
        .gap_1()
        .min_w_0()
        .child(
            div()
                .text_subheading()
                .child(tr!("action_ring.actions_ring")),
        )
        .child(
            div()
                .debug_selector(|| "ring-page-caption".into())
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("action_ring.action_ring_description")),
        )
}

/// The name field's placeholder: the name a blank field falls back to.
fn label_placeholder(entry: Option<&ActionRingItem>) -> SharedString {
    entry.map_or_else(
        || tr!("action_ring.slot_name"),
        |entry| match entry.action() {
            Some(action) => localized_action_label(action),
            None => tr!("action_ring.folder"),
        },
    )
}

/// On/off, size and haptics hold for every ring of the device, so they sit
/// together above the chips that pick a ring.
fn shared_settings(
    ring: &ActionRingConfig,
    haptics_supported: bool,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .debug_selector(|| "ring-shared-settings".into())
        .gap_3()
        .pb_4()
        .border_b_1()
        .border_color(pal.border)
        .child(enabled_row(ring.enabled, pal))
        .child(ring_size_row(ring.size, pal, cx))
        .when(haptics_supported, |settings| {
            settings.child(haptics_row(ring, pal))
        })
}

/// The switch for every ring of the device, first of the page's settings;
/// its caption says what off means.
fn enabled_row(enabled: bool, pal: Palette) -> impl IntoElement {
    toggle_row(
        "ring-enabled-row",
        pal,
        tr!("action_ring.enable_ring"),
        if enabled {
            tr!("action_ring.rings_on")
        } else {
            tr!("action_ring.rings_off")
        },
        Toggle::new("ring-enabled-toggle")
            .selected(enabled)
            .on_change(|enabled, _, cx| {
                AppState::apply(cx, |state| state.commit_action_ring_enabled(*enabled));
            }),
    )
}

/// Where the item being edited sits: what the slot editor's buttons may do.
#[derive(Clone, Copy)]
pub(super) struct SlotTarget {
    /// Its index on the showing level, or `None` for a new item.
    pub(super) index: Option<usize>,
    /// How many items the showing level holds.
    pub(super) count: usize,
    /// How many folders deep the showing level is.
    pub(super) folder_depth: usize,
}

/// The device's rings to pick from, a `+` that opens a field to name a
/// new one, and a way to delete the named ring being edited.
fn ring_bar(
    ring: &ActionRingConfig,
    editing: Option<&str>,
    naming: Option<&Entity<InputState>>,
    confirming_delete: bool,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    let chip = |id: usize, label: SharedString, target: Option<String>| {
        let selected = editing == target.as_deref();
        let view = view.clone();
        Button::new(("ring-chip", id))
            .debug_selector(move || format!("ring-chip-{id}"))
            .compact()
            .outline()
            .selected(selected)
            .label(label)
            .on_click(move |_, _, cx| {
                let target = target.clone();
                view.update(cx, |panel, cx| panel.open_ring(target, cx));
            })
    };
    let delete_view = view.clone();
    v_flex()
        .gap_2()
        .child(
            h_flex()
                .flex_wrap()
                .items_center()
                .gap_2()
                .child(chip(0, tr!("action_ring.main_ring"), None))
                .children(ring.rings.keys().enumerate().map(|(index, name)| {
                    chip(
                        index + 1,
                        SharedString::from(name.clone()),
                        Some(name.clone()),
                    )
                }))
                .map(|bar| {
                    let Some(input) = naming else {
                        let start_view = view.clone();
                        return bar.child(
                            Button::new("ring-new")
                                .debug_selector(|| "ring-new".into())
                                .compact()
                                .outline()
                                .icon(Icon::new(IconName::Plus))
                                .tooltip(tr!("action_ring.new_ring"))
                                .on_click(move |_, window, cx| {
                                    start_view.update(cx, |panel, cx| {
                                        panel.start_naming_ring(window, cx);
                                    });
                                }),
                        );
                    };
                    let named = !input.read(cx).value().trim().is_empty();
                    bar.child(ring_name_editor(input, named, view))
                })
                .when(editing.is_some(), |bar| {
                    bar.child(
                        Button::new("ring-delete")
                            .debug_selector(|| "ring-delete".into())
                            .compact()
                            .ghost()
                            .text_color(pal.text_danger)
                            .icon(Icon::new(IconName::Delete).text_color(pal.text_danger))
                            .label(if confirming_delete {
                                tr!("action_ring.confirm_delete")
                            } else {
                                tr!("action_ring.delete_ring")
                            })
                            .on_click(move |_, _, cx| {
                                delete_view.update(cx, ActionRingPanel::delete_ring);
                            }),
                    )
                }),
        )
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(match editing {
                    Some(name) => rust_i18n::t!("action_ring.named_ring_hint", name = name)
                        .into_owned()
                        .into(),
                    None => tr!("action_ring.main_ring_hint"),
                }),
        )
}

/// The open name field of a new ring, with a way to back out, and Add once
/// there is a name to add, like every other commit on the page.
fn ring_name_editor(
    input: &Entity<InputState>,
    named: bool,
    view: &Entity<ActionRingPanel>,
) -> impl IntoElement {
    let create_view = view.clone();
    let cancel_view = view.clone();
    h_flex()
        .items_center()
        .gap_2()
        .child(
            div()
                .w(px(180.0))
                .debug_selector(|| "ring-new-name".into())
                .child(control_input(input).cleanable(true)),
        )
        .when(named, |editor| {
            editor.child(
                Button::new("ring-create")
                    .debug_selector(|| "ring-create".into())
                    .compact()
                    .label(tr!("action_ring.create_ring"))
                    .on_click(move |_, window, cx| {
                        create_view.update(cx, |panel, cx| panel.create_ring(window, cx));
                    }),
            )
        })
        .child(
            Button::new("ring-create-cancel")
                .debug_selector(|| "ring-create-cancel".into())
                .compact()
                .ghost()
                .icon(Icon::new(IconName::Close))
                .tooltip(tr!("common.cancel"))
                .on_click(move |_, window, cx| {
                    cancel_view.update(cx, |panel, cx| panel.cancel_naming_ring(window, cx));
                }),
        )
}

/// Get-or-create the new ring's name field; Enter creates the ring.
fn ring_name_field(
    state: &mut Option<Entity<InputState>>,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    let placeholder = tr!("action_ring.new_ring_name");
    if let Some(input) = state {
        let input = input.clone();
        crate::ui::components::localize_placeholder(&input, placeholder, window, cx);
        return input;
    }
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    cx.subscribe_in(
        &input,
        window,
        |panel, _, event: &InputEvent, window, cx| match event {
            InputEvent::PressEnter { .. } => panel.create_ring(window, cx),
            // Add appears once there is a name.
            InputEvent::Change => cx.notify(),
            _ => {}
        },
    )
    .detach();
    *state = Some(input.clone());
    input
}

/// Where the showing level sits: the ring, then each folder down to it.
/// Every crumb but the last opens its level; the one before the last is the
/// way back up.
fn folder_bar(
    crumbs: &[SharedString],
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let last = crumbs.len() - 1;
    h_flex()
        .debug_selector(|| "ring-folder-path".into())
        .flex_wrap()
        .items_center()
        .gap_1()
        .children(crumbs.iter().enumerate().map(|(depth, name)| {
            let view = view.clone();
            let crumb = if depth == last {
                div()
                    .px_1()
                    .text_body()
                    .text_color(pal.text_primary)
                    .child(name.clone())
                    .into_any_element()
            } else {
                Button::new(("ring-crumb", depth))
                    .debug_selector(move || format!("ring-crumb-{depth}"))
                    .compact()
                    .ghost()
                    .when(depth + 1 == last, |up| {
                        up.icon(Icon::new(IconName::ArrowLeft))
                    })
                    .label(name.clone())
                    .on_click(move |_, _, cx| {
                        view.update(cx, |panel, cx| panel.open_level(depth, cx));
                    })
                    .into_any_element()
            };
            h_flex()
                .items_center()
                .gap_1()
                .when(depth > 0, |row| {
                    row.child(
                        Icon::new(IconName::ChevronRight)
                            .size_3()
                            .text_color(pal.text_muted),
                    )
                })
                .child(crumb)
        }))
}

/// Add an action or a folder at the end of the showing level, while it has
/// room: under the list they extend.
/// `adding` is true while a new item is already waiting for its action: the
/// dashed row stands for it, and both buttons wait until it is finished or
/// cancelled.
fn add_bar(target: SlotTarget, adding: bool, view: &Entity<ActionRingPanel>) -> impl IntoElement {
    let full = target.count >= MAX_RING_ITEMS;
    let deep = target.folder_depth + 1 >= openlogi_core::binding::MAX_RING_DEPTH;
    let action_view = view.clone();
    let folder_view = view.clone();
    h_flex()
        .gap_2()
        .child(
            Button::new("ring-add-item")
                .debug_selector(|| "ring-add-item".into())
                .flex_1()
                .compact()
                .outline()
                .icon(Icon::new(IconName::Plus))
                .label(tr!("action_ring.add_action"))
                .disabled(full || adding)
                .on_click(move |_, _, cx| {
                    action_view.update(cx, |panel, cx| {
                        panel.select(None);
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("ring-add-folder")
                .debug_selector(|| "ring-add-folder".into())
                .flex_1()
                .compact()
                .outline()
                .icon(Icon::empty().path("action-icons/folder-plus.svg"))
                .label(tr!("action_ring.add_folder"))
                .disabled(full || deep || adding)
                .on_click(move |_, _, cx| folder_view.update(cx, ActionRingPanel::add_folder)),
        )
}

/// The showing level's items: a heading with how full the level is, how to
/// reorder, the rows, and the buttons that add to them.
fn item_section(
    items: &[ActionRingItem],
    selected: Option<usize>,
    target: SlotTarget,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .pt_4()
        .border_t_1()
        .border_color(pal.border)
        .child(
            h_flex()
                .items_baseline()
                .justify_between()
                .child(div().text_body().child(tr!("action_ring.items")))
                .child(
                    div()
                        .debug_selector(|| "ring-item-count".into())
                        .text_caption()
                        // A full level can take no more: say so where the
                        // add buttons stop working.
                        .text_color(if target.count >= MAX_RING_ITEMS {
                            pal.text_danger
                        } else {
                            pal.text_muted
                        })
                        .child(format!("{}/{MAX_RING_ITEMS}", target.count)),
                ),
        )
        .child(item_list(items, selected, view, pal))
        .when(
            selected.is_none() && target.count < MAX_RING_ITEMS,
            |section| section.child(new_item_row(target.count, view, pal)),
        )
        .child(add_bar(target, selected.is_none(), view))
}

/// Get-or-create the catalog's search field; typing filters the catalog.
fn search_field(
    state: &mut Option<Entity<InputState>>,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    let placeholder = tr!("action_ring.search_actions");
    if let Some(input) = state {
        let input = input.clone();
        crate::ui::components::localize_placeholder(&input, placeholder, window, cx);
        return input;
    }
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    cx.subscribe_in(&input, window, |_, _, event: &InputEvent, _, cx| {
        if matches!(event, InputEvent::Change) {
            cx.notify();
        }
    })
    .detach();
    *state = Some(input.clone());
    input
}

/// Get-or-create the picture path field; Enter uses the path.
fn image_field(
    state: &mut Option<Entity<InputState>>,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    let placeholder = tr!("action_ring.picture_path");
    if let Some(input) = state {
        let input = input.clone();
        crate::ui::components::localize_placeholder(&input, placeholder, window, cx);
        return input;
    }
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    cx.subscribe_in(&input, window, |panel, _, event: &InputEvent, _, cx| {
        if matches!(event, InputEvent::PressEnter { .. }) {
            panel.submit_image(cx);
        }
    })
    .detach();
    *state = Some(input.clone());
    input
}

/// The size every ring of the device opens at; the preview follows it.
fn ring_size_row(size: ActionRingSize, pal: Palette, cx: &App) -> impl IntoElement {
    h_flex()
        .debug_selector(|| "ring-size-row".into())
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .text_body()
                .text_color(pal.text_primary)
                .child(tr!("action_ring.ring_size")),
        )
        .child(
            div()
                .debug_selector(|| "ring-size-row-control".into())
                .flex_none()
                .child(size_segment(size, cx)),
        )
}

/// Haptic feedback, on a device that has it, for every ring.
fn haptics_row(ring: &ActionRingConfig, pal: Palette) -> impl IntoElement {
    div().child(toggle_row(
        "ring-haptics-row",
        pal,
        tr!("action_ring.haptic_feedback"),
        tr!("action_ring.action_ring_haptic_description"),
        Toggle::new("ring-haptics-toggle")
            .selected(ring.haptics)
            .on_change(|haptics, _, cx| {
                AppState::apply(cx, |state| state.commit_action_ring_haptics(*haptics));
            }),
    ))
}

fn action_ring_editor_state(
    ring: Option<&str>,
    cx: &Context<ActionRingPanel>,
) -> (ActionRingConfig, ActionRingLayout) {
    AppState::try_read(cx).map_or_else(
        || {
            let config = ActionRingConfig::default();
            let layout = config.default.clone();
            (config, layout)
        },
        |state| (state.current_action_ring(), state.current_ring_layout(ring)),
    )
}

fn editor_input(
    state: &mut Option<Entity<InputState>>,
    kind: OwnKind,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    let state = state
        .get_or_insert_with(|| {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.clone()));
            // The field's commit button follows what it holds, and Enter
            // commits it like that button.
            cx.subscribe_in(
                &input,
                window,
                move |panel, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => cx.notify(),
                    InputEvent::PressEnter { .. } => panel.submit_own(kind, cx),
                    _ => {}
                },
            )
            .detach();
            input
        })
        .clone();
    // Callers pass a per-render `tr!` string, so a cached input follows a live
    // language switch instead of keeping the placeholder it was built with.
    crate::ui::components::localize_placeholder(&state, placeholder, window, cx);
    state
}

/// Small / Medium / Large. Each button commits its own size: the group's own
/// `on_click` hears only pointer clicks, so Enter and Space on a focused
/// segment would not reach it.
fn size_segment(current: ActionRingSize, cx: &App) -> ButtonGroup {
    ButtonGroup::new("ring-size")
        .outline()
        .children(ActionRingSize::ALL.map(|size| {
            let (id, label) = match size {
                ActionRingSize::Small => ("ring-size-small", tr!("action_ring.size_small")),
                ActionRingSize::Medium => ("ring-size-medium", tr!("action_ring.size_medium")),
                ActionRingSize::Large => ("ring-size-large", tr!("action_ring.size_large")),
            };
            Button::new(id)
                .debug_selector(move || id.into())
                .label(label)
                .selected(current == size)
                .selected_segment(current == size, cx)
                .on_click(move |_, _, cx| {
                    AppState::apply(cx, |state| state.commit_action_ring_size(size));
                })
        }))
}

fn current_device_supports_haptics(cx: &Context<ActionRingPanel>) -> bool {
    AppState::try_read(cx).is_some_and(|state| {
        state
            .current_record()
            .is_some_and(|record| record.capabilities_or_presumed().haptic_feedback)
    })
}

/// The narrowest the preview column gets, so its controls keep their room
/// beside a small ring.
const PREVIEW_SIZE: f32 = 320.0;
/// Room around the ring for a selected slot's border and focus ring.
const PREVIEW_MARGIN: f32 = 12.0;

/// The preview drawn at the ring's real size: the overlay's metrics for the
/// chosen size, widened for the showing level like the overlay's.
#[derive(Clone, Copy)]
struct PreviewGeometry {
    metrics: RingMetrics,
    /// The square the ring is drawn on.
    canvas: f32,
}

impl PreviewGeometry {
    fn new(size: ActionRingSize, count: usize) -> Self {
        let metrics = size.metrics().for_items(count);
        Self {
            metrics,
            canvas: 2.0 * (metrics.radius + metrics.selected_slot / 2.0 + PREVIEW_MARGIN),
        }
    }
}

/// An item being dragged to a new place, and what the drag shows of it.
#[derive(Clone)]
struct DraggedRingItem {
    index: usize,
    caption: SharedString,
    icon: &'static str,
    image: Option<String>,
    pal: Palette,
}

impl DraggedRingItem {
    fn new(index: usize, entry: &ActionRingItem, pal: Palette) -> Self {
        Self {
            index,
            caption: entry_caption(entry),
            icon: entry_icon_path(entry),
            image: entry.custom_image().map(str::to_owned),
            pal,
        }
    }
}

impl Render for DraggedRingItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let pal = self.pal;
        h_flex()
            .h(px(30.0))
            .px_3()
            .gap_2()
            .items_center()
            .rounded_full()
            .border_1()
            .border_color(theme::accent())
            .bg(pal.panel)
            .opacity(0.9)
            .shadow_md()
            .text_caption()
            .text_color(pal.text_primary)
            .child(slot_face(
                self.icon,
                self.image.as_deref(),
                16.0,
                pal.text_primary,
            ))
            .child(self.caption.clone())
    }
}

/// What a slot shows: its picture, or its icon in `color`.
fn slot_face(
    icon: &'static str,
    image: Option<&str>,
    size: f32,
    color: gpui::Hsla,
) -> gpui::AnyElement {
    match image {
        Some(path) => img(std::path::PathBuf::from(path))
            .flex_none()
            .size(px(size + 4.0))
            .rounded_sm()
            .into_any_element(),
        None => svg()
            .path(icon)
            .flex_none()
            .size(px(size))
            .text_color(color)
            .into_any_element(),
    }
}

/// A view of the showing level as the ring draws it, at its real size.
/// Clicking a slot edits it; dragging one onto another moves it there.
fn ring_preview(
    items: &[ActionRingItem],
    selected: Option<usize>,
    in_folder: bool,
    geometry: PreviewGeometry,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let PreviewGeometry { metrics, canvas } = geometry;
    let spokes = RingSpokes::new(items.len());
    let centre_icon = if in_folder {
        ActionRingIcon::ArrowLeft.asset_path()
    } else {
        RING_CANCEL_ICON
    };
    let track = 2.0 * (metrics.radius + metrics.slot / 2.0 + 4.0);
    let back_view = view.clone();
    div()
        .debug_selector(|| "ring-preview".into())
        .relative()
        .flex_none()
        .self_center()
        .size(px(canvas))
        .child(
            div()
                .absolute()
                .left(px((canvas - track) / 2.0))
                .top(px((canvas - track) / 2.0))
                .size(px(track))
                .rounded_full()
                .border_1()
                .border_color(pal.border)
                .bg(pal.panel),
        )
        .child(
            div()
                .id("ring-preview-centre")
                .absolute()
                .left(px((canvas - metrics.cancel) / 2.0))
                .top(px((canvas - metrics.cancel) / 2.0))
                .size(px(metrics.cancel))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                // Only a folder's centre does something here (back up), so
                // only it looks like a control; at the top the overlay's
                // cancel mark is drawn as part of the picture.
                .when(in_folder, |centre| {
                    centre
                        .bg(pal.muted)
                        .cursor_pointer()
                        .on_click(move |_, _, cx| back_view.update(cx, ActionRingPanel::close_folder))
                })
                // An `svg` paints only with its own text colour.
                .child(
                    svg()
                        .path(centre_icon)
                        .size(px(metrics.cancel_glyph))
                        .flex_none()
                        .text_color(pal.text_muted),
                ),
        )
        .children(items.iter().enumerate().map(|(index, entry)| {
            slot_button(index, spokes, geometry, entry, selected == Some(index), view, pal)
        }))
        .when(items.is_empty(), |preview| {
            preview.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(canvas / 2.0 + metrics.cancel / 2.0 + 8.0))
                    .flex()
                    .justify_center()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("action_ring.empty_ring")),
            )
        })
}

fn slot_button(
    index: usize,
    spokes: RingSpokes,
    geometry: PreviewGeometry,
    entry: &ActionRingItem,
    selected: bool,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let metrics = geometry.metrics;
    // The edited slot grows as a hovered one does in the ring.
    let slot_size = if selected {
        metrics.selected_slot
    } else {
        metrics.slot
    };
    let (left, top) = spokes.placement(index, geometry.canvas, metrics.radius, slot_size);
    let label = entry_caption(entry).to_string();
    let accessible_label = label.clone();
    let selected_view = view.clone();
    let drop_view = view.clone();
    let glyph = if selected {
        pal.text_primary
    } else {
        pal.text_muted
    };
    let face = slot_face(
        entry_icon_path(entry),
        entry.custom_image(),
        metrics.glyph,
        glyph,
    );
    let folder = entry.is_folder();
    let dragged = DraggedRingItem::new(index, entry, pal);

    BaseButton::new(("action-ring-slot", index))
        .debug_selector(move || format!("ring-slot-{index}"))
        .selected(selected)
        .absolute()
        .left(px(left))
        .top(px(top))
        .size(px(slot_size))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(if selected {
            theme::accent()
        } else if folder {
            pal.text_muted
        } else {
            pal.border
        })
        .bg(if selected {
            theme::accent_tint()
        } else {
            pal.control
        })
        .text_color(glyph)
        .cursor_pointer()
        .accessibility_label(accessible_label)
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .child(face)
        .pressable_fill(selected, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
        .drag_over::<DraggedRingItem>(|style, _, _, _| {
            style.border_color(theme::accent()).bg(theme::accent_tint())
        })
        .on_drop(move |dragged: &DraggedRingItem, _, cx| {
            let from = dragged.index;
            drop_view.update(cx, |panel, cx| panel.move_item(from, index, cx));
        })
        .on_click(move |event, _, cx| {
            // A second click on a selected folder, or a double click, opens it.
            let opens = folder && (selected || event.click_count() > 1);
            selected_view.update(cx, |panel, cx| panel.click_item(index, opens, cx));
        })
}

/// The showing level as a list, in ring order clockwise from the top: drag
/// a row by its handle, or use its arrows, to move an item.
/// Where an action picked for a new item lands: after the last row,
/// selected like the row it is about to become.
fn new_item_row(count: usize, view: &Entity<ActionRingPanel>, pal: Palette) -> impl IntoElement {
    let cancel_view = view.clone();
    h_flex()
        .debug_selector(|| "ring-new-item-row".into())
        .h(px(32.0))
        .pl_1()
        .pr_1()
        .gap_2()
        .items_center()
        .rounded(pal.control_radius)
        .border_1()
        .border_dashed()
        .border_color(theme::accent())
        .bg(theme::accent_tint())
        .child(div().flex_none().w(px(16.0)))
        .child(
            div()
                .flex_none()
                .w(px(18.0))
                .text_caption()
                .text_color(pal.text_muted)
                .child(format!("{}", count + 1)),
        )
        .child(
            Icon::new(IconName::Plus)
                .size_4()
                .flex_none()
                .text_color(pal.text_primary),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_body()
                .text_color(pal.text_primary)
                .child(tr!("action_ring.new_item")),
        )
        // Backing out selects the last row; an empty level has nothing else
        // to show, so there the new item simply stays.
        .when(count > 0, |row| {
            row.child(
                Button::new("ring-new-item-cancel")
                    .debug_selector(|| "ring-new-item-cancel".into())
                    .xsmall()
                    .ghost()
                    .icon(Icon::new(IconName::Close))
                    .tooltip(tr!("common.cancel"))
                    .on_click(move |_, _, cx| {
                        cancel_view.update(cx, |panel, cx| {
                            panel.select(Some(count - 1));
                            cx.notify();
                        });
                    }),
            )
        })
}

fn item_list(
    items: &[ActionRingItem],
    selected: Option<usize>,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    v_flex()
        .debug_selector(|| "ring-item-list".into())
        .gap_1()
        .when(!items.is_empty(), |list| {
            list.child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("action_ring.order_hint")),
            )
        })
        .children(items.iter().enumerate().map(|(index, entry)| {
            item_row(
                index,
                items.len(),
                entry,
                selected == Some(index),
                view,
                pal,
            )
        }))
}

fn item_row(
    index: usize,
    count: usize,
    entry: &ActionRingItem,
    selected: bool,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let folder = entry.is_folder();
    let caption = entry_caption(entry);
    let dragged = DraggedRingItem::new(index, entry, pal);
    let (click_view, drop_view, select_view) = (view.clone(), view.clone(), view.clone());
    let glyph = if selected {
        pal.text_primary
    } else {
        pal.text_muted
    };
    h_flex()
        .id(("ring-item-row", index))
        .debug_selector(move || format!("ring-item-row-{index}"))
        .h(px(32.0))
        .pl_1()
        .pr_1()
        .gap_2()
        .items_center()
        .rounded(pal.control_radius)
        .border_1()
        .border_color(if selected {
            theme::accent()
        } else {
            pal.border
        })
        .bg(if selected {
            theme::accent_tint()
        } else {
            pal.control
        })
        .cursor_pointer()
        .when(!selected, |row| row.hover(|row| row.bg(pal.control_hover)))
        .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
        .drag_over::<DraggedRingItem>(|style, _, _, _| {
            style.border_color(theme::accent()).bg(theme::accent_tint())
        })
        .on_drop(move |dragged: &DraggedRingItem, _, cx| {
            let from = dragged.index;
            drop_view.update(cx, |panel, cx| panel.move_item(from, index, cx));
        })
        .on_click(move |event, _, cx| {
            let opens = folder && event.click_count() > 1;
            click_view.update(cx, |panel, cx| panel.click_item(index, opens, cx));
        })
        .child(
            Icon::empty()
                .path("action-icons/grip-vertical.svg")
                .size_4()
                .flex_none()
                .text_color(pal.text_muted),
        )
        .child(
            div()
                .flex_none()
                .w(px(18.0))
                .text_caption()
                .text_color(pal.text_muted)
                .child(format!("{}", index + 1)),
        )
        .child(slot_face(
            entry_icon_path(entry),
            entry.custom_image(),
            16.0,
            glyph,
        ))
        // The caption is the row's tab stop: Tab reaches it and Enter or
        // Space selects the item, as a click anywhere on the row does.
        .child(
            Button::new(("ring-item-select", index))
                .debug_selector(move || format!("ring-item-select-{index}"))
                // Text variant: no box of its own, so hover belongs to the
                // whole row and the caption starts where the new item's does.
                .text()
                .small()
                .flex_1()
                .min_w_0()
                .accessibility_label(caption.clone())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(caption),
                )
                .on_click(move |event, _, cx| {
                    let opens = folder && event.click_count() > 1;
                    select_view.update(cx, |panel, cx| panel.click_item(index, opens, cx));
                }),
        )
        .when(folder, |row| {
            row.child(
                div()
                    .flex_none()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(format!("{}", entry.children().map_or(0, <[_]>::len))),
            )
        })
        .child(move_buttons(index, count, view))
}

/// A list row's arrows: move its item one place earlier or later.
fn move_buttons(index: usize, count: usize, view: &Entity<ActionRingPanel>) -> impl IntoElement {
    let (up_view, down_view) = (view.clone(), view.clone());
    h_flex()
        .flex_none()
        .child(
            Button::new(("ring-item-up", index))
                .debug_selector(move || format!("ring-item-up-{index}"))
                .ghost()
                .small()
                .icon(Icon::new(IconName::ChevronUp))
                .tooltip(tr!("action_ring.move_earlier"))
                .disabled(index == 0)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    up_view.update(cx, |panel, cx| panel.move_item(index, index - 1, cx));
                }),
        )
        .child(
            Button::new(("ring-item-down", index))
                .debug_selector(move || format!("ring-item-down-{index}"))
                .ghost()
                .small()
                .icon(Icon::new(IconName::ChevronDown))
                .tooltip(tr!("action_ring.move_later"))
                .disabled(index + 1 >= count)
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    down_view.update(cx, |panel, cx| panel.move_item(index, index + 1, cx));
                }),
        )
}

/// The built-in icon a slot shows when it has no picture.
fn entry_icon_path(entry: &ActionRingItem) -> &'static str {
    match (entry.custom_icon(), entry.action()) {
        (Some(icon), _) => icon.asset_path(),
        (None, Some(action)) => action_icon_path(action),
        (None, None) => ActionRingIcon::Folder.asset_path(),
    }
}

/// The name a slot shows in the preview: the label the user gave it,
/// verbatim, or its action's localized name. The agent makes the same choice
/// for the ring itself, so the preview and the ring name a slot alike.
fn entry_caption(entry: &ActionRingItem) -> SharedString {
    match (entry.custom_label(), entry.action()) {
        (Some(label), _) => SharedString::from(label.to_owned()),
        (None, Some(action)) => localized_action_label(action),
        (None, None) => tr!("action_ring.folder"),
    }
}

#[cfg(test)]
mod tests;
