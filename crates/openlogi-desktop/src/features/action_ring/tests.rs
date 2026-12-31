use std::collections::BTreeMap;

use gpui::{TestAppContext, VisualTestContext, size};
use openlogi_core::binding::{Action, KeyCombo, RingAction};
use openlogi_core::config::Config;

use super::*;
use crate::services::assets::AssetResolver;
use crate::state::Sources;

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

/// Narrower than the ring and the slot editor side by side, as the Actions Ring
/// tab is at the main window's minimum width.
struct NarrowHost {
    panel: Entity<ActionRingPanel>,
}

impl Render for NarrowHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().w(px(NARROW_W)).child(self.panel.clone())
    }
}

const NARROW_W: f32 = 500.;

fn install_state(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let state =
            cx.new(|_| AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands)));
        AppState::set_global(state, cx);
    });
}

fn draw_narrow_panel(cx: &mut TestAppContext) -> &mut VisualTestContext {
    install_state(cx);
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

/// Beside the text, the segment would leave the caption a few words per line.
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

const GLYPH: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="6" height="6"/></svg>"#;

/// The window is activated while an import is still copying its file: that
/// rescan reads the folder before the file exists and supersedes the
/// import's own scan. The import must still leave the icon listed, and a
/// slot given it must preview it rather than its fallback.
#[gpui::test]
fn an_import_overtaken_by_a_rescan_still_lists_its_icon(cx: &mut TestAppContext) {
    let icons = tempfile::tempdir().expect("tempdir");
    let picked = tempfile::tempdir().expect("tempdir");
    let source = picked.path().join("zoom.svg");
    std::fs::write(&source, GLYPH).expect("write");
    let dir: std::sync::Arc<std::path::Path> = icons.path().into();

    install_state(cx);
    let panel = cx.new(|cx| ActionRingPanel::with_icons_dir(Some(dir.clone()), cx));

    // The import starts copying...
    let ticket = panel.update(cx, |panel, _| panel.scan_order.issue());
    // ...and the window is activated before the file lands.
    panel.update(cx, ActionRingPanel::rescan_custom_icons);
    cx.run_until_parked();
    panel.read_with(cx, |panel, _| {
        assert!(
            panel.custom_icons.icons.is_empty(),
            "the rescan read the folder before the copy"
        );
    });

    // The copy finishes.
    let (scan, name) = custom_icons::import(Some(&dir), &source).expect("a valid icon");
    panel.update(cx, |panel, cx| panel.settle_import_scan(ticket, scan, cx));
    cx.run_until_parked();

    let mut layout = shortcut_layout(None);
    layout.set_icon(ActionRingSlot::Top, Some(RingIcon::Custom(name.clone())));
    panel.read_with(cx, |panel, _| {
        let listed = panel
            .custom_icons
            .get(&name)
            .expect("the picker lists the imported icon");
        assert_eq!(
            custom_icons::slot_icon_path(&layout.slots[&ActionRingSlot::Top], &panel.custom_icons)
                .as_ref(),
            listed.asset_path(),
            "the preview shows the imported icon, not the action's glyph"
        );
    });
}
