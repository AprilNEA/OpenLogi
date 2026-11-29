use std::collections::BTreeMap;

use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, point, size};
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

/// The panel at full width for a known mouse, so ring edits are saved
/// under its key. Callers hold `LOCALE_LOCK`: the header's wrapping, and so
/// the ring's position, depends on the locale a parallel test may set.
fn draw_panel_for_a_mouse(
    cx: &mut TestAppContext,
) -> (Entity<ActionRingPanel>, &mut VisualTestContext) {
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
    let (panel, cx) = cx.add_window_view(|_, cx| ActionRingPanel::new(cx));
    cx.simulate_resize(size(px(1200.), px(1200.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (panel, cx)
}

/// Press on `from`, move past the drag threshold, then release over `to`,
/// which a drag reveals.
fn drag(cx: &mut VisualTestContext, from: &'static str, to: &'static str) {
    let start = cx
        .debug_bounds(from)
        .expect("the dragged slot renders")
        .center();
    cx.simulate_mouse_down(start, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_move(
        start + point(px(12.), px(12.)),
        MouseButton::Left,
        Modifiers::none(),
    );
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let end = cx
        .debug_bounds(to)
        .expect("a drag shows where the slot can land")
        .center();
    cx.simulate_mouse_move(end, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(end, MouseButton::Left, Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn ring_actions(cx: &mut VisualTestContext) -> [Option<Action>; 8] {
    cx.update(|_, cx| {
        let layout = AppState::try_read(cx)
            .expect("the state is installed")
            .current_action_ring_layout();
        ActionRingSlot::ALL.map(|slot| layout.slots.get(&slot).map(|entry| entry.action().clone()))
    })
}

#[gpui::test]
fn dropping_a_slot_on_another_swaps_them(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_panel_for_a_mouse(cx);
    assert!(
        cx.debug_bounds("ring-drop-onto-Bottom").is_none(),
        "drop targets appear only while dragging"
    );

    drag(cx, "ring-slot-Top", "ring-drop-onto-Bottom");

    let actions = ring_actions(cx);
    assert_eq!(actions[0], Some(Action::PlayPause));
    assert_eq!(actions[4], Some(Action::Cut));
    assert_eq!(
        cx.update(|_, cx| panel.read(cx).selected_slot),
        ActionRingSlot::Bottom,
        "the editor follows the dragged action"
    );
    assert!(cx.debug_bounds("ring-drop-onto-Bottom").is_none());
}

#[gpui::test]
fn dropping_a_slot_between_two_shifts_the_ones_in_between(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_panel_for_a_mouse(cx);

    drag(cx, "ring-slot-Top", "ring-drop-after-Right");

    assert_eq!(
        ring_actions(cx)[..4],
        [
            Some(Action::Copy),
            Some(Action::Paste),
            Some(Action::Cut),
            Some(Action::BrowserForward),
        ]
    );
    assert_eq!(
        cx.update(|_, cx| panel.read(cx).selected_slot),
        ActionRingSlot::Right
    );
    assert!(cx.debug_bounds("ring-drop-after-Right").is_none());
}
