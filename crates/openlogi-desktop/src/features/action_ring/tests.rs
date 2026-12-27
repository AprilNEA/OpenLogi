use std::collections::BTreeMap;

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
    let mut layout = ActionRingLayout {
        slots: BTreeMap::new(),
    };
    layout.set_action(ActionRingSlot::Top, Some(action));
    layout.set_label(ActionRingSlot::Top, label.map(str::to_owned));
    layout
}

#[test]
fn preview_names_a_slot_by_its_custom_label() {
    let layout = shortcut_layout(Some("Kitty"));

    assert_eq!(
        entry_caption(&layout.slots[&ActionRingSlot::Top]).as_ref(),
        "Kitty"
    );
}

#[test]
fn preview_names_an_unlabelled_slot_by_its_action() {
    let layout = shortcut_layout(None);

    assert_eq!(
        entry_caption(&layout.slots[&ActionRingSlot::Top]).as_ref(),
        "Super+K"
    );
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

/// The Small / Medium / Large segment sits under the Ring size caption, at
/// the row's leading edge, instead of beside the text where it would leave
/// the caption a few words per line.
#[gpui::test]
fn the_ring_size_segment_sits_under_its_caption(cx: &mut TestAppContext) {
    let cx = draw_narrow_panel(cx);

    let row = cx
        .debug_bounds("ring-size-row")
        .expect("the ring size row renders");
    let segment = cx
        .debug_bounds("ring-size-row-control")
        .expect("the ring size segment renders");
    assert_eq!(
        segment.left(),
        row.left(),
        "the segment {segment:?} starts at the row's leading edge {row:?}"
    );
    assert!(
        segment.top() > row.top() && segment.bottom() <= row.bottom(),
        "the segment {segment:?} is the row's last line {row:?}"
    );
    assert!(
        segment.right() <= row.right(),
        "the segment {segment:?} stays inside the row {row:?}"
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

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Click into the field at `selector`, replace its text with `text`.
fn type_into(cx: &mut VisualTestContext, selector: &'static str, text: &str) {
    click(cx, selector);
    cx.simulate_keystrokes(if cfg!(target_os = "macos") {
        "cmd-a backspace"
    } else {
        "ctrl-a backspace"
    });
    cx.simulate_input(text);
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn top_entry(cx: &mut VisualTestContext) -> Option<ActionRingEntry> {
    cx.update(|_, cx| {
        AppState::try_read(cx)
            .expect("the state is installed")
            .current_action_ring_layout()
            .slots
            .get(&ActionRingSlot::Top)
            .cloned()
    })
}

fn shortcut(chord: &str) -> Action {
    Action::CustomShortcut(chord.parse::<KeyCombo>().expect("a valid chord").into())
}

#[gpui::test]
fn a_typed_shortcut_is_added_to_the_slot(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);
    assert_eq!(top_entry(cx).map(|e| e.action().clone()), Some(Action::Cut));

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+Shift+P");
    click(cx, "ring-add-shortcut");

    assert_eq!(
        top_entry(cx).map(|e| e.action().clone()),
        Some(shortcut("Ctrl+Shift+P"))
    );
    assert!(cx.debug_bounds("ring-custom-shortcut-error").is_none());
}

#[gpui::test]
fn enter_in_the_shortcut_field_adds_it(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    type_into(cx, "ring-custom-shortcut-input", "Alt+F4");
    cx.simulate_keystrokes("enter");
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert_eq!(
        top_entry(cx).map(|e| e.action().clone()),
        Some(shortcut("Alt+F4"))
    );
}

#[gpui::test]
fn an_unrecognized_shortcut_shows_why_and_changes_nothing(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+Banana");
    click(cx, "ring-add-shortcut");

    assert_eq!(top_entry(cx).map(|e| e.action().clone()), Some(Action::Cut));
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
        top_entry(cx).map(|e| e.action().clone()),
        Some(Action::Cut),
        "recording alone commits nothing"
    );

    click(cx, "ring-add-shortcut");
    assert_eq!(
        top_entry(cx).map(|e| e.action().clone()),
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

    type_into(cx, "ring-slot-name-input", "  Snip  ");
    click(cx, "ring-save-name");
    let entry = top_entry(cx).expect("the top slot is populated");
    assert_eq!(entry.custom_label(), Some("Snip"));
    assert_eq!(entry.action(), &Action::Cut, "naming keeps the action");

    // The name survives a new action, like the icon does.
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+K");
    click(cx, "ring-add-shortcut");
    let entry = top_entry(cx).expect("the top slot is populated");
    assert_eq!(entry.custom_label(), Some("Snip"));

    // A blank name restores the action's own.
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
    click(cx, "ring-add-shortcut");
    type_into(cx, "ring-slot-name-input", "Palette");
    click(cx, "ring-save-name");

    // Another slot starts blank, and a half-typed draft stays behind.
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+J");
    click(cx, "ring-slot-2");
    assert_eq!(fields(cx), (String::new(), String::new()));

    // Back on the shortcut slot, the fields show what it holds.
    click(cx, "ring-slot-0");
    assert_eq!(fields(cx), ("Ctrl+K".to_string(), "Palette".to_string()));
}

/// Saving one field keeps what is typed in the other, in either order.
#[gpui::test]
fn saving_one_field_keeps_the_others_draft(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = draw_device_panel(cx);

    type_into(cx, "ring-slot-name-input", "Palette");
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+K");
    click(cx, "ring-add-shortcut");
    click(cx, "ring-save-name");
    let entry = top_entry(cx).expect("the top slot is populated");
    assert_eq!(entry.action(), &shortcut("Ctrl+K"));
    assert_eq!(entry.custom_label(), Some("Palette"));

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+J");
    type_into(cx, "ring-slot-name-input", "Search");
    click(cx, "ring-save-name");
    click(cx, "ring-add-shortcut");
    let entry = top_entry(cx).expect("the top slot is populated");
    assert_eq!(entry.action(), &shortcut("Ctrl+J"));
    assert_eq!(entry.custom_label(), Some("Search"));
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
    click(cx, "ring-add-shortcut");
    type_into(cx, "ring-slot-name-input", "Palette");
    click(cx, "ring-save-name");

    // An application's layout shows what its own slot holds (an unsaved one
    // inherits the default), not drafts typed for the default layout, and a
    // recording started for the default layout stops.
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+J");
    type_into(cx, "ring-slot-name-input", "Draft");
    click(cx, "ring-record-shortcut");
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_some());
    open_profile(cx, Some("com.example.editor"));
    assert_eq!(fields(cx), ("Ctrl+K".to_string(), "Palette".to_string()));
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_none());

    // Saved there, the application's shortcut stays in its own layout.
    type_into(cx, "ring-custom-shortcut-input", "Ctrl+L");
    click(cx, "ring-add-shortcut");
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
            state.commit_action_ring_slot(ActionRingSlot::Top, Some(action))
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    type_into(cx, "ring-custom-shortcut-input", "Ctrl+L");
    click(cx, "ring-add-shortcut");

    let Some(Action::CustomShortcut(saved)) = top_entry(cx).map(|e| e.action().clone()) else {
        panic!("the top slot holds a custom shortcut");
    };
    assert_eq!(saved.combo().rendered_label(), "Ctrl+L");
    assert_eq!(
        saved.label().map(ToString::to_string).as_deref(),
        Some("Voice input")
    );
}

#[gpui::test]
fn custom_shortcut_stays_inside_the_slot_editor(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_device_panel(cx);

    let card = cx
        .debug_bounds("ring-slot-editor")
        .expect("the slot editor renders");
    let shortcut = cx
        .debug_bounds("ring-custom-shortcut")
        .expect("the custom shortcut editor renders");
    assert!(
        shortcut.top() >= card.top() && shortcut.bottom() <= card.bottom(),
        "custom shortcut {shortcut:?} is cut off by the slot editor {card:?}"
    );

    // Scrolling the library leaves the shortcut field where it was.
    cx.simulate_event(gpui::ScrollEvent {
        position: card.center(),
        delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.0), px(-200.0))),
        ..Default::default()
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let scrolled = panel.read_with(cx, |panel, _| panel.library_scroll.offset().y);
    assert!(scrolled < px(0.0), "the library scrolls");
    assert_eq!(cx.debug_bounds("ring-custom-shortcut"), Some(shortcut));
}
