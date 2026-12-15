use gpui::{TestAppContext, VisualTestContext, size};
use openlogi_core::binding::{Action, KeyCombo, RingAction};
use openlogi_core::config::Config;

use super::*;
use crate::services::assets::AssetResolver;
use crate::state::Sources;

/// A ring whose top slot sends `Super+K`, optionally named by the user.
fn shortcut_layout(label: Option<&str>) -> ActionRingLayout {
    let combo: KeyCombo = "Super+K".parse().expect("a valid chord");
    let action =
        RingAction::new(Action::CustomShortcut(combo.into())).expect("a valid ring action");
    let mut layout = ActionRingLayout::empty();
    layout.push(&[], ActionRingItem::new(action));
    layout.set_label(&[0], label.map(str::to_owned));
    layout
}

#[test]
fn preview_names_a_slot_by_its_custom_label() {
    let layout = shortcut_layout(Some("Kitty"));

    assert_eq!(entry_caption(&layout.items[0]).as_ref(), "Kitty");
}

#[test]
fn preview_names_an_unlabelled_slot_by_its_action() {
    let layout = shortcut_layout(None);

    assert_eq!(entry_caption(&layout.items[0]).as_ref(), "Super+K");
}

/// The panel in a column narrower than the ring and the slot editor side
/// by side, as the Actions Ring tab is at the main window's minimum width.
struct NarrowHost {
    panel: Entity<ActionRingPanel>,
}

impl Render for NarrowHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(NARROW_W)).child(self.panel.clone())
    }
}

const NARROW_W: f32 = 500.;

/// Draw the panel in the narrow column with an ephemeral config.
fn draw_narrow_panel(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let state =
            cx.new(|_| AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands)));
        AppState::set_global(state, cx);
    });
    let (_, cx) = cx.add_window_view(|_, cx| NarrowHost {
        panel: cx.new(ActionRingPanel::new),
    });
    cx.simulate_resize(size(px(800.), px(1200.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx
}

#[gpui::test]
fn the_slot_editor_wraps_below_the_ring_in_a_narrow_column(cx: &mut TestAppContext) {
    let cx = draw_narrow_panel(cx);

    let editor = cx
        .debug_bounds("ring-slot-editor")
        .expect("the slot editor renders");
    assert!(
        editor.left() >= px(0.) && editor.right() <= px(NARROW_W),
        "the slot editor {editor:?} must stay inside the {NARROW_W}px column"
    );
    assert!(
        editor.top() >= px(PREVIEW_SIZE),
        "the slot editor {editor:?} wraps below the ring"
    );
}

/// The Small / Medium / Large segment sits on the Ring size row, beside
/// its caption, and stays inside the preview column.
#[gpui::test]
fn a_new_item_can_be_backed_out_of(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);

    click(cx, "ring-add-item");
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), None);
    click(cx, "ring-add-item");
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected),
        None,
        "a pending new item leaves Add action with nothing to do"
    );
    click(cx, "ring-new-item-cancel");
    assert!(cx.debug_bounds("ring-new-item-row").is_none());
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.selected),
        Some(7),
        "backing out lands on the last row"
    );
    assert_eq!(ring_items(cx, None).len(), 8, "nothing was added");

    click(cx, "ring-add-item");
    click(cx, "ring-new");
    assert!(
        cx.debug_bounds("ring-new-item-row").is_none(),
        "naming a new ring backs out of the pending item"
    );
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), Some(7));
}

#[gpui::test]
fn the_items_come_after_the_rings_own_settings(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);
    let size = cx.debug_bounds("ring-size-row").expect("size row");
    let list = cx.debug_bounds("ring-item-list").expect("item list");
    let add = cx.debug_bounds("ring-add-item").expect("add button");
    assert!(
        size.bottom() < list.top(),
        "the size {size:?} leads the list {list:?}"
    );
    assert!(
        add.top() > list.bottom(),
        "the add buttons {add:?} close the list {list:?}"
    );
}

#[gpui::test]
fn the_icon_grid_spans_the_fields_edge_to_edge(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);
    look(cx);
    let name = cx.debug_bounds("ring-slot-name-input").expect("name field");
    let first = cx.debug_bounds("ring-default-icon").expect("first icon");
    // The default icon leads, so the seventh custom one ends the first row.
    let last = cx
        .debug_bounds("ring-custom-icon-6")
        .expect("last icon of the row");
    assert_eq!(
        first.left(),
        name.left(),
        "the first column starts on the field edge"
    );
    assert_eq!(
        last.right(),
        name.right(),
        "the last column ends on the field edge"
    );
    assert_eq!(first.top(), last.top(), "both sit on the first row");
}

/// The catalog folds to its section headers; the item's own section is
/// open, a header opens or closes its section, and a search opens every
/// section with a match.
#[gpui::test]
fn catalog_sections_fold_behind_their_headers(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    assert!(cx.debug_bounds("ring-action-section-Mouse").is_some());
    assert!(
        cx.debug_bounds("ring-action-LeftClick").is_none(),
        "a section without the item's action starts folded"
    );
    click(cx, "ring-action-section-Mouse");
    assert!(cx.debug_bounds("ring-action-LeftClick").is_some());
    click(cx, "ring-action-section-Mouse");
    assert!(cx.debug_bounds("ring-action-LeftClick").is_none());

    type_into(cx, "ring-action-search", "left");
    assert!(
        cx.debug_bounds("ring-action-LeftClick").is_some(),
        "a search shows its matches whatever was folded"
    );
}

#[gpui::test]
fn a_rows_caption_selects_its_item(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);
    click(cx, "ring-item-select-2");
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), Some(2));
}

#[gpui::test]
fn the_ring_size_segment_shares_a_row_with_its_caption(cx: &mut TestAppContext) {
    let cx = draw_narrow_panel(cx);

    let row = cx
        .debug_bounds("ring-size-row")
        .expect("the ring size row renders");
    let segment = cx
        .debug_bounds("ring-size-row-control")
        .expect("the ring size segment renders");
    let preview = cx
        .debug_bounds("ring-preview")
        .expect("the preview renders");
    assert!(
        segment.top() >= row.top() && segment.bottom() <= row.bottom(),
        "the segment {segment:?} sits on the row {row:?}"
    );
    assert_eq!(segment.right(), row.right(), "the segment ends the row");
    let chips = cx
        .debug_bounds("ring-chip-0")
        .expect("the ring chips render");
    assert!(
        row.bottom() < chips.top() && chips.bottom() < preview.top(),
        "the size {row:?}, shared by every ring, sits above the chips {chips:?} \
         that pick one, and the preview {preview:?} follows"
    );
}

/// The panel beside a known mouse, so slot edits have a device to persist
/// under, in a window wide enough for the ring and the slot editor side by
/// side.
fn draw_device_panel(cx: &mut TestAppContext) -> (Entity<ActionRingPanel>, &mut VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let inventory = crate::state::tests::direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
        let state = cx.new(|_| {
            AppState::new(Sources {
                inventories: &[inventory],
                ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
            })
        });
        AppState::set_global(state, cx);
    });
    let (panel, cx) = cx.add_window_view(|_, cx| ActionRingPanel::new(cx));
    cx.simulate_resize(size(px(900.), px(1000.)));
    // Focus events, which end a recording, only fire in an active window.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (panel, cx)
}

/// Unfold the more actions (shortcut, path, text, command) if folded.
fn more(cx: &mut VisualTestContext) {
    if cx.debug_bounds("ring-custom-shortcut").is_none() {
        click(cx, "ring-more-actions-header");
    }
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    if selector == "ring-record-shortcut" {
        more(cx);
    }
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Click into the field at `selector`, replace its text with `text`.
fn type_into(cx: &mut VisualTestContext, selector: &'static str, text: &str) {
    if selector == "ring-custom-shortcut-input" {
        more(cx);
    }
    click(cx, selector);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a backspace"
    } else {
        "ctrl-a backspace"
    });
    cx.simulate_input(text);
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Show the editor's appearance half: name, icon and picture.
fn look(cx: &mut VisualTestContext) {
    click(cx, "ring-tab-look");
}

/// Show the editor's action half: shortcut, catalog and typed actions.
fn act(cx: &mut VisualTestContext) {
    click(cx, "ring-tab-action");
}

fn top_entry(cx: &mut VisualTestContext) -> Option<ActionRingItem> {
    ring_items(cx, None).into_iter().next()
}

fn ring_items(cx: &mut VisualTestContext, ring: Option<&str>) -> Vec<ActionRingItem> {
    cx.update(|_, cx| {
        AppState::try_read(cx)
            .expect("the state is installed")
            .current_ring_layout(ring)
            .items
    })
}

fn shortcut(chord: &str) -> Action {
    Action::CustomShortcut(chord.parse::<KeyCombo>().expect("a valid chord").into())
}

#[gpui::test]
fn a_typed_shortcut_is_added_to_the_slot(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);
    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(Action::Cut)
    );

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+Shift+P");
    click(cx, "ring-commit-own");

    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(shortcut("Ctrl+Shift+P"))
    );
    assert!(cx.debug_bounds("ring-custom-shortcut-error").is_none());
    assert!(
        cx.debug_bounds("ring-commit-own").is_some(),
        "the commit button stays in place"
    );

    // Disabled while empty: an enabled one would report the blank chord.
    type_into(cx, "ring-custom-shortcut-input", "");
    click(cx, "ring-commit-own");
    assert!(cx.debug_bounds("ring-custom-shortcut-error").is_none());
    // Enter follows the same rule as the button.
    click(cx, "ring-custom-shortcut-input");
    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("ring-custom-shortcut-error").is_none());
    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(shortcut("Ctrl+Shift+P"))
    );
}

#[gpui::test]
fn a_folder_is_removed_on_the_second_press_and_an_action_on_the_first(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    click(cx, "ring-add-folder");
    assert_eq!(ring_items(cx, None).len(), 9);
    click(cx, "ring-clear-slot");
    assert_eq!(ring_items(cx, None).len(), 9, "the first press only asks");
    click(cx, "ring-clear-slot");
    assert_eq!(ring_items(cx, None).len(), 8);

    click(cx, "ring-clear-slot");
    assert_eq!(ring_items(cx, None).len(), 7, "an action goes at once");
}

#[gpui::test]
fn enter_in_the_shortcut_field_adds_it(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    type_into(cx, "ring-custom-shortcut-input", "Alt+F4");
    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(shortcut("Alt+F4"))
    );
}

#[gpui::test]
fn an_unrecognized_shortcut_shows_why_and_changes_nothing(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+Banana");
    click(cx, "ring-commit-own");

    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(Action::Cut)
    );
    assert!(
        cx.debug_bounds("ring-custom-shortcut-error").is_some(),
        "a rejected shortcut must say so instead of doing nothing"
    );

    // Editing the field clears the error.
    cx.simulate_input("x");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("ring-custom-shortcut-error").is_none());
}

#[gpui::test]
fn record_fills_the_field_from_the_pressed_chord(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);
    let field = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| {
            panel
                .shortcut_input
                .as_ref()
                .expect("the field exists")
                .read(cx)
                .value()
                .to_string()
        })
    };

    click(cx, "ring-record-shortcut");
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_some());
    // A chord the window would otherwise act on is recorded instead.
    cx.simulate_keystrokes("ctrl-shift-p");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(field(cx), "Ctrl+Shift+P");
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_none());
    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(Action::Cut),
        "recording alone commits nothing"
    );

    click(cx, "ring-commit-own");
    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(shortcut("Ctrl+Shift+P"))
    );

    // Escape cancels a recording and keeps the field.
    click(cx, "ring-record-shortcut");
    cx.simulate_keystrokes("escape");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(field(cx), "Ctrl+Shift+P");
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_none());
}

#[gpui::test]
fn a_slot_name_is_saved_and_cleared(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    look(cx);
    type_into(cx, "ring-slot-name-input", "  Snip  ");
    click(cx, "ring-save-name");
    let entry = top_entry(cx).expect("the top slot is populated");
    assert_eq!(entry.custom_label(), Some("Snip"));
    assert_eq!(
        entry.action(),
        Some(&Action::Cut),
        "naming keeps the action"
    );

    // The name survives a new action, like the icon does.
    act(cx);
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+K");
    click(cx, "ring-commit-own");
    let entry = top_entry(cx).expect("the top slot is populated");
    assert_eq!(entry.custom_label(), Some("Snip"));

    // A blank name restores the action's own.
    look(cx);
    type_into(cx, "ring-slot-name-input", "");
    click(cx, "ring-save-name");
    assert_eq!(
        top_entry(cx).and_then(|e| e.custom_label().map(str::to_owned)),
        None
    );
}

#[gpui::test]
fn a_name_longer_than_the_limit_is_rejected(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    look(cx);
    type_into(cx, "ring-slot-name-input", &"x".repeat(65));
    click(cx, "ring-save-name");

    assert_eq!(
        top_entry(cx).and_then(|e| e.custom_label().map(str::to_owned)),
        None
    );
    assert!(cx.debug_bounds("ring-slot-name-error").is_some());
}

#[gpui::test]
fn the_fields_follow_the_selected_slot(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);
    let fields = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| {
            let value = |input: &Option<Entity<InputState>>| {
                input
                    .as_ref()
                    .expect("the field exists")
                    .read(cx)
                    .value()
                    .to_string()
            };
            (value(&panel.shortcut_input), value(&panel.label_input))
        })
    };

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+K");
    click(cx, "ring-commit-own");
    look(cx);
    type_into(cx, "ring-slot-name-input", "Palette");
    click(cx, "ring-save-name");

    // Another slot starts blank, and a half-typed draft stays behind.
    act(cx);
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+J");
    click(cx, "ring-slot-2");
    assert_eq!(fields(cx), (String::new(), String::new()));

    // Back on the shortcut slot, the fields show what it holds.
    click(cx, "ring-slot-0");
    assert_eq!(fields(cx), ("Ctrl+K".to_string(), "Palette".to_string()));
}

#[gpui::test]
fn drafts_and_recordings_stay_with_the_profile_they_were_made_in(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);
    let fields = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| {
            let value = |input: &Option<Entity<InputState>>| {
                input
                    .as_ref()
                    .expect("the field exists")
                    .read(cx)
                    .value()
                    .to_string()
            };
            (value(&panel.shortcut_input), value(&panel.label_input))
        })
    };
    // The profile picker beside the panel opens a profile through this call.
    let open_profile = |cx: &mut VisualTestContext, app: Option<&str>| {
        cx.update(|_, cx| {
            AppState::apply(cx, |state| {
                state.set_editing_action_ring_app(app.map(str::to_owned))
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+K");
    click(cx, "ring-commit-own");
    look(cx);
    type_into(cx, "ring-slot-name-input", "Palette");
    click(cx, "ring-save-name");

    // An application's layout shows what its own slot holds (an unsaved one
    // inherits the default), not drafts typed for the default layout, and a
    // recording started for the default layout stops.
    act(cx);
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+J");
    look(cx);
    type_into(cx, "ring-slot-name-input", "Draft");
    act(cx);
    click(cx, "ring-record-shortcut");
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_some());
    open_profile(cx, Some("com.example.editor"));
    assert_eq!(fields(cx), ("Ctrl+K".to_string(), "Palette".to_string()));
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_none());

    // Saved there, the application's shortcut stays in its own layout.
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+L");
    click(cx, "ring-commit-own");
    look(cx);
    type_into(cx, "ring-slot-name-input", "Editor");
    open_profile(cx, None);
    assert_eq!(fields(cx), ("Ctrl+K".to_string(), "Palette".to_string()));
    open_profile(cx, Some("com.example.editor"));
    assert_eq!(fields(cx), ("Ctrl+L".to_string(), "Palette".to_string()));
}

#[gpui::test]
fn a_new_chord_keeps_the_name_of_the_shortcut_it_replaces(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);
    let named = Action::CustomShortcut(
        openlogi_core::binding::CustomShortcut::new("Ctrl+K".parse().expect("a valid chord"))
            .with_label(Some(
                ShortcutLabel::try_new("Voice input").expect("a valid name"),
            )),
    );
    cx.update(|_, cx| {
        let action = RingAction::new(named).expect("a valid ring action");
        AppState::apply(cx, |state| {
            state.commit_action_ring_action(None, &[0], action)
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+L");
    click(cx, "ring-commit-own");

    let Some(Action::CustomShortcut(saved)) =
        top_entry(cx).map(|e| e.action().cloned().expect("an action item"))
    else {
        panic!("the top slot holds a custom shortcut");
    };
    assert_eq!(saved.combo().rendered_label(), "Ctrl+L");
    assert_eq!(
        saved.label().map(ToString::to_string).as_deref(),
        Some("Voice input")
    );
}

/// The action half leads with the more actions, folded for an item that
/// runs a catalog action, above the catalog; the catalog's search narrows
/// it to matching actions.
#[gpui::test]
fn the_more_actions_lead_and_the_search_narrows_the_catalog(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    let header = cx
        .debug_bounds("ring-more-actions-header")
        .expect("the more actions header renders");
    let catalog = cx
        .debug_bounds("ring-action-catalog")
        .expect("the catalog renders");
    assert!(
        header.bottom() <= catalog.top(),
        "the more actions come first"
    );
    assert!(
        cx.debug_bounds("ring-custom-shortcut").is_none(),
        "folded while the item runs a catalog action"
    );
    assert!(cx.debug_bounds("ring-action-Copy").is_some());

    type_into(cx, "ring-action-search", "past");
    assert!(cx.debug_bounds("ring-action-Paste").is_some());
    assert!(cx.debug_bounds("ring-action-Copy").is_none());

    click(cx, "ring-action-Paste");
    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(Action::Paste)
    );
}

/// The more actions open and close on their header, and fold again when
/// another catalog item is picked.
#[gpui::test]
fn the_more_actions_fold_behind_their_header(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    click(cx, "ring-more-actions-header");
    let shortcut = cx
        .debug_bounds("ring-custom-shortcut")
        .expect("opening shows the shortcut");
    let catalog = cx.debug_bounds("ring-action-catalog").expect("catalog");
    assert!(
        shortcut.bottom() <= catalog.top(),
        "the shortcut sits above the catalog"
    );

    click(cx, "ring-more-actions-header");
    assert!(
        cx.debug_bounds("ring-custom-shortcut").is_none(),
        "closing hides it"
    );

    click(cx, "ring-more-actions-header");
    click(cx, "ring-item-select-2");
    assert!(
        cx.debug_bounds("ring-custom-shortcut").is_none(),
        "another catalog item starts folded"
    );
}

#[gpui::test]
fn add_action_appends_a_ninth_item_and_edits_it(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);
    assert_eq!(ring_items(cx, None).len(), 8);

    assert!(cx.debug_bounds("ring-new-item-row").is_none());
    click(cx, "ring-add-item");
    assert!(
        cx.debug_bounds("ring-new-item-row").is_some(),
        "the list shows where the new item lands"
    );
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+9");
    click(cx, "ring-commit-own");
    assert!(cx.debug_bounds("ring-new-item-row").is_none());

    let items = ring_items(cx, None);
    assert_eq!(items.len(), 9, "a ring holds more than eight items");
    assert_eq!(items[8].action(), Some(&shortcut("Ctrl+9")));
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), Some(8));
    assert!(cx.debug_bounds("ring-slot-8").is_some());

    click(cx, "ring-clear-slot");
    assert_eq!(ring_items(cx, None).len(), 8);
}

#[gpui::test]
fn a_folder_opens_takes_its_own_items_and_leads_back(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);

    click(cx, "ring-add-folder");
    assert!(ring_items(cx, None)[8].is_folder());
    click(cx, "ring-open-folder");
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.folder.clone()),
        vec![8]
    );

    click(cx, "ring-add-item");
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+T");
    click(cx, "ring-commit-own");
    let folder = ring_items(cx, None)[8].clone();
    assert_eq!(
        folder.children().map(|items| items[0].action().cloned()),
        Some(Some(shortcut("Ctrl+T")))
    );

    assert!(cx.debug_bounds("ring-folder-path").is_some());
    click(cx, "ring-crumb-0");
    assert_eq!(
        panel.read_with(cx, |panel, _| panel.folder.clone()),
        Vec::<u16>::new()
    );
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), Some(8));
}

#[gpui::test]
fn a_named_ring_is_created_edited_on_its_own_and_deleted(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);

    assert!(
        cx.debug_bounds("ring-new-name").is_none(),
        "the name field waits behind the + button"
    );
    click(cx, "ring-new");
    type_into(cx, "ring-new-name", "Scratch");
    click(cx, "ring-create-cancel");
    assert!(cx.debug_bounds("ring-new-name").is_none());
    assert!(
        cx.update(|_, cx| AppState::try_read(cx)
            .unwrap()
            .current_action_ring()
            .rings
            .is_empty()),
        "backing out creates nothing"
    );

    click(cx, "ring-new");
    type_into(cx, "ring-new-name", "Browser");
    click(cx, "ring-create");
    assert_eq!(
        panel
            .read_with(cx, |panel, _| panel.ring.clone())
            .as_deref(),
        Some("Browser")
    );
    assert!(
        cx.debug_bounds("ring-new-name").is_none(),
        "the field closes once the ring exists"
    );
    assert!(
        ring_items(cx, Some("Browser")).is_empty(),
        "a new ring starts empty"
    );

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+N");
    click(cx, "ring-commit-own");
    assert_eq!(
        ring_items(cx, Some("Browser"))[0].action(),
        Some(&shortcut("Ctrl+N"))
    );
    assert_eq!(ring_items(cx, None).len(), 8, "the main ring is untouched");

    // The first press only asks: the ring goes with everything in it.
    click(cx, "ring-delete");
    assert_eq!(
        panel
            .read_with(cx, |panel, _| panel.ring.clone())
            .as_deref(),
        Some("Browser")
    );
    click(cx, "ring-delete");
    assert_eq!(panel.read_with(cx, |panel, _| panel.ring.clone()), None);
    assert!(cx.update(|_, cx| {
        AppState::try_read(cx)
            .unwrap()
            .current_action_ring()
            .rings
            .is_empty()
    }));
}

#[gpui::test]
fn a_picture_path_is_saved_and_removed(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    look(cx);
    assert!(
        cx.debug_bounds("ring-clear-picture").is_none(),
        "there is no picture to remove yet"
    );
    type_into(cx, "ring-slot-picture-input", "C:/icons/cut.png");
    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        top_entry(cx)
            .and_then(|e| e.custom_image().map(str::to_owned))
            .as_deref(),
        Some("C:/icons/cut.png")
    );

    click(cx, "ring-clear-picture");
    assert_eq!(
        top_entry(cx).and_then(|e| e.custom_image().map(str::to_owned)),
        None
    );
}

fn top_actions(cx: &mut VisualTestContext) -> Vec<Action> {
    ring_items(cx, None)
        .iter()
        .filter_map(|item| item.action().cloned())
        .collect()
}

#[gpui::test]
fn the_list_arrows_move_an_item_and_keep_editing_it(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);
    assert_eq!(
        top_actions(cx)[..3],
        [Action::Cut, Action::Copy, Action::Paste]
    );

    click(cx, "ring-item-down-0");
    assert_eq!(
        top_actions(cx)[..3],
        [Action::Copy, Action::Cut, Action::Paste]
    );
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), Some(1));

    click(cx, "ring-item-up-2");
    assert_eq!(
        top_actions(cx)[..3],
        [Action::Copy, Action::Paste, Action::Cut]
    );
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), Some(1));

    // The first row has nowhere further up to go.
    click(cx, "ring-item-up-0");
    assert_eq!(top_actions(cx)[0], Action::Copy);
}

/// Press at `from`, move far enough to start a drag, and release at `to`.
fn drag(cx: &mut VisualTestContext, from: &'static str, to: &'static str) {
    use gpui::{Modifiers, MouseButton, point};
    let start = cx.debug_bounds(from).expect(from).center();
    let end = cx.debug_bounds(to).expect(to).center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(
        point(start.x + px(12.), start.y + px(12.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

#[gpui::test]
fn dragging_a_row_or_a_slot_drops_the_item_in_that_place(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);

    drag(cx, "ring-item-row-0", "ring-item-row-2");
    assert_eq!(
        top_actions(cx)[..3],
        [Action::Copy, Action::Paste, Action::Cut]
    );
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), Some(2));

    drag(cx, "ring-slot-2", "ring-slot-0");
    assert_eq!(
        top_actions(cx)[..3],
        [Action::Cut, Action::Copy, Action::Paste]
    );
    assert_eq!(panel.read_with(cx, |panel, _| panel.selected), Some(0));
}

#[gpui::test]
fn the_preview_takes_the_size_the_ring_opens_at(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);
    let width = |cx: &mut VisualTestContext| {
        cx.debug_bounds("ring-preview")
            .expect("the preview renders")
            .size
            .width
    };

    let medium = width(cx);
    click(cx, "ring-size-small");
    let small = width(cx);
    click(cx, "ring-size-large");
    let large = width(cx);
    assert!(
        small < medium && medium < large,
        "{small:?} < {medium:?} < {large:?}"
    );
    // Drawn at the overlay's own size, to the pixel the layout rounds to.
    let metrics = ActionRingSize::Large.metrics().for_items(8);
    let expected = 2.0 * (metrics.radius + metrics.selected_slot / 2.0 + PREVIEW_MARGIN);
    assert!(
        (f32::from(large) - expected).abs() < 1.0,
        "{large:?} is the real ring's {expected}px"
    );
}

/// What the field of own-value kind `kind` holds.
fn own_value(panel: &Entity<ActionRingPanel>, kind: OwnKind, cx: &mut VisualTestContext) -> String {
    panel.read_with(cx, |panel, cx| {
        panel
            .own_input(kind)
            .map_or_else(String::new, |input| input.read(cx).value().to_string())
    })
}

/// An item runs one action: the kinds show one field at a time, a field of
/// another kind says it replaces what the item runs, and committing it does.
#[gpui::test]
fn an_own_value_kind_replaces_the_items_one_action(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);

    click(cx, "ring-more-actions-header");
    assert!(cx.debug_bounds("ring-custom-shortcut-input").is_some());
    assert!(
        cx.debug_bounds("ring-command-input").is_none(),
        "one kind's field at a time"
    );
    assert!(
        cx.debug_bounds("ring-own-replaces").is_some(),
        "a catalog action is what a new value replaces"
    );

    click(cx, "ring-kind-command");
    assert!(cx.debug_bounds("ring-custom-shortcut-input").is_none());
    type_into(cx, "ring-command-input", "echo hi");
    click(cx, "ring-commit-own");
    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(Action::RunShellCommand("echo hi".to_owned()))
    );
    assert!(
        cx.debug_bounds("ring-own-replaces").is_none(),
        "the item runs this kind now"
    );
    assert_eq!(
        own_value(&panel, OwnKind::Shortcut, cx),
        "",
        "the replaced kind's field holds nothing that looks saved"
    );

    // Enter commits like the button.
    type_into(cx, "ring-command-input", "echo bye");
    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(
        top_entry(cx).map(|e| e.action().cloned().expect("an action item")),
        Some(Action::RunShellCommand("echo bye".to_owned()))
    );
}

/// A value typed but not committed stays with the item it was typed for.
#[gpui::test]
fn an_uncommitted_value_does_not_follow_to_another_item(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);

    click(cx, "ring-more-actions-header");
    click(cx, "ring-kind-command");
    type_into(cx, "ring-command-input", "echo draft");
    click(cx, "ring-item-select-2");
    click(cx, "ring-item-select-0");

    assert_eq!(own_value(&panel, OwnKind::Command, cx), "");
    assert!(
        cx.debug_bounds("ring-command-input").is_none(),
        "each item opens on its own kind"
    );
}

/// In the narrowest card and the longer Ukrainian labels, every kind this
/// platform offers, the field's buttons and a replace caption naming a long
/// typed value all stay inside the card, the kinds keep one row, and the
/// shortcut field spans the row.
#[gpui::test]
fn the_own_actions_fit_the_narrowest_card_in_ukrainian(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);
    rust_i18n::set_locale("uk");
    click(cx, "ring-more-actions-header");
    // Text where the platform types text, otherwise a command: either takes
    // a long value to name in the replace caption.
    let long = if OwnKind::offered().contains(&OwnKind::Text) {
        OwnKind::Text
    } else {
        OwnKind::Command
    };
    click(cx, long.selector());
    type_into(
        cx,
        long.input_selector(),
        "Дякую за лист, відповім детальніше трохи пізніше сьогодні ввечері",
    );
    click(cx, "ring-commit-own");
    click(cx, OwnKind::Shortcut.selector());
    cx.simulate_resize(size(px(300.), px(1600.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let card = cx
        .debug_bounds("ring-slot-editor")
        .expect("the card renders");
    let kinds = OwnKind::offered().iter().map(|kind| kind.selector());
    for selector in kinds.chain([
        "ring-record-shortcut",
        "ring-commit-own",
        "ring-own-replaces",
    ]) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        assert!(
            bounds.left() >= card.left() && bounds.right() <= card.right(),
            "{selector} {bounds:?} must stay inside the card {card:?}"
        );
    }
    // The field takes the whole row and the buttons sit under it, so a
    // long chord, path or command is never squeezed by them.
    let field = cx
        .debug_bounds(OwnKind::Shortcut.input_selector())
        .expect("the shortcut field renders");
    let commit = cx
        .debug_bounds("ring-commit-own")
        .expect("the commit button renders");
    assert!(
        field.right() >= commit.right() - px(1.) && commit.top() >= field.bottom(),
        "the shortcut field {field:?} must span the row above the buttons {commit:?}"
    );
    let caption = cx
        .debug_bounds("ring-own-replaces")
        .expect("the replace caption renders");
    assert!(
        commit.top() >= caption.bottom() + px(8.),
        "the buttons {commit:?} must stand apart from the field's caption {caption:?}"
    );
    let first = cx
        .debug_bounds(OwnKind::Shortcut.selector())
        .expect("the first kind renders");
    for selector in OwnKind::offered().iter().map(|kind| kind.selector()) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        assert_eq!(
            bounds.top(),
            first.top(),
            "{selector} must stay on the kind switch's one row"
        );
    }
    rust_i18n::set_locale("en");
}
