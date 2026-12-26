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
    let action = RingAction::new(Action::CustomShortcut(combo)).expect("a valid ring action");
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
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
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
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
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

#[gpui::test]
fn clicking_a_ring_size_segment_commits_that_size(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let mice = [crate::state::tests::direct_inventory([
            0xa3, 0x93, 0xca, 0xe0,
        ])];
        let state = cx.new(|_| {
            AppState::new(Sources {
                inventories: &mice,
                ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
            })
        });
        AppState::set_global(state, cx);
    });
    let (_, cx) = cx.add_window_view(|_, cx| NarrowHost {
        panel: cx.new(ActionRingPanel::new),
    });
    cx.simulate_resize(size(px(800.), px(1200.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    for (selector, expected) in [
        ("ring-size-small", ActionRingSize::Small),
        ("ring-size-large", ActionRingSize::Large),
    ] {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let size = cx.read(|cx| {
            AppState::try_read(cx)
                .expect("AppState is installed")
                .current_action_ring()
                .size
        });
        assert_eq!(size, expected, "{selector} commits {expected:?}");
    }
}

/// Clicking the capture box records the ring's custom shortcut from the next
/// key press, through the same field the mouse picker uses, instead of making
/// the user type the chord.
#[gpui::test]
fn record_fills_the_ring_shortcut_from_the_next_key_press(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let cx = draw_narrow_panel(cx);
    // Focus events, which end a recording, only fire in an active window.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    let panel = cx.update(|window, cx| {
        let host = window
            .root::<NarrowHost>()
            .flatten()
            .expect("the host is the window root");
        host.read(cx).panel.clone()
    });
    let click = |cx: &mut VisualTestContext, selector: &'static str| {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    let press = |cx: &mut VisualTestContext, keystroke: &str| {
        cx.simulate_keystrokes(keystroke);
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    let shortcut_text = |cx: &mut VisualTestContext| {
        panel.read_with(cx, |panel, cx| {
            let shortcut = panel.shortcut.as_ref().expect("the field is rendered");
            shortcut.read(cx).draft_text(cx)
        })
    };

    click(cx, "ring-custom-shortcut-record");
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_some());
    press(cx, "ctrl-shift-pageup");
    assert_eq!(shortcut_text(cx), "Ctrl+Shift+PageUp");
    assert!(cx.debug_bounds("ring-custom-shortcut-recording").is_none());

    click(cx, "ring-custom-shortcut-record");
    press(cx, "escape");
    assert_eq!(shortcut_text(cx), "Ctrl+Shift+PageUp", "Escape cancels");

    click(cx, "ring-custom-shortcut-record");
    press(cx, "f21");
    assert_eq!(shortcut_text(cx), "Ctrl+Shift+PageUp");
    assert!(
        cx.debug_bounds("ring-custom-shortcut-error").is_some(),
        "a key no chord can send shows the field's error"
    );

    // The recorded chord is only a preview until Use; clearing it empties
    // the field.
    click(cx, "ring-custom-shortcut-clear");
    assert_eq!(shortcut_text(cx), "");
    assert!(cx.debug_bounds("ring-custom-shortcut-error").is_none());
    assert!(cx.debug_bounds("ring-custom-shortcut-record").is_some());

    // Typing is the fallback behind a toggle that swaps the capture box for
    // the text input.
    assert!(cx.debug_bounds("ring-custom-shortcut-input").is_none());
    click(cx, "ring-custom-shortcut-typing-toggle");
    assert!(cx.debug_bounds("ring-custom-shortcut-input").is_some());
    assert!(cx.debug_bounds("ring-custom-shortcut-record").is_none());
}

/// Press and release `key`, as activating a focused button takes both.
fn press_and_release(cx: &mut VisualTestContext, key: &'static str) {
    let keystroke = gpui::Keystroke::parse(key).expect("keystroke parses");
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Return commits the recorded chord to the edited slot, and a chord recorded
/// for one slot and not used is gone once another slot is edited.
#[gpui::test]
fn a_recorded_chord_reaches_only_the_slot_it_was_recorded_for(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let mice = [crate::state::tests::direct_inventory([
            0xa3, 0x93, 0xca, 0xe0,
        ])];
        let state = cx.new(|_| {
            AppState::new(Sources {
                inventories: &mice,
                ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
            })
        });
        AppState::set_global(state, cx);
    });
    let (_, cx) = cx.add_window_view(|_, cx| NarrowHost {
        panel: cx.new(ActionRingPanel::new),
    });
    cx.simulate_resize(size(px(800.), px(1200.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let record = |cx: &mut VisualTestContext, keystroke: &str| {
        let bounds = cx
            .debug_bounds("ring-custom-shortcut-record")
            .expect("the capture box renders");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes(keystroke);
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    let action = |cx: &mut VisualTestContext, slot: ActionRingSlot| {
        cx.update(|_, cx| {
            let layout = AppState::try_read(cx)
                .expect("the state is set")
                .current_action_ring_layout();
            layout.slots[&slot].action().clone()
        })
    };
    let untouched = action(cx, ActionRingSlot::Right);

    record(cx, "ctrl-shift-k");
    assert_eq!(action(cx, ActionRingSlot::Top), Action::Cut, "a preview");
    press_and_release(cx, "enter");
    let chord: KeyCombo = "Ctrl+Shift+K".parse().expect("a valid chord");
    assert_eq!(
        action(cx, ActionRingSlot::Top),
        Action::CustomShortcut(chord)
    );
    assert!(cx.debug_bounds("ring-custom-shortcut-current").is_some());

    record(cx, "ctrl-j");
    assert!(cx.debug_bounds("ring-custom-shortcut-use").is_some());
    let right_slot = cx
        .debug_bounds("ring-preview-slot-Right")
        .expect("the right ring slot renders in the preview");
    cx.simulate_click(right_slot.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("ring-custom-shortcut-use").is_none());
    assert_eq!(action(cx, ActionRingSlot::Right), untouched);
}
