use std::collections::BTreeMap;

use gpui::{Modifiers, MouseButton, Pixels, Point, TestAppContext, VisualTestContext, point, size};
use gpui_kit::component::scroll::ScrollableElement as _;
use openlogi_core::binding::{Action, ActionRingDrop, KeyCombo, RingAction};
use openlogi_core::config::{Config, UiScale};

use super::arrange::drop_at;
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

/// The panel in a scrolling column, as the detail tab's body holds it.
struct ScrollHost {
    panel: Entity<ActionRingPanel>,
}

impl Render for ScrollHost {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .min_h_0()
            .overflow_y_scrollbar()
            .id("ring-scroll-host")
            .debug_selector(|| "ring-scroll-host".into())
            .child(self.panel.clone())
    }
}

const MIN_WINDOW_H: f32 = 680.;

/// Scroll the host until `selector`'s bottom edge is inside the window.
fn scroll_until_visible(
    cx: &mut VisualTestContext,
    selector: &'static str,
) -> gpui::Bounds<Pixels> {
    let host = cx
        .debug_bounds("ring-scroll-host")
        .expect("the scroll host renders");
    for _ in 0..200 {
        let bounds = cx.debug_bounds(selector).expect("the element renders");
        if bounds.bottom() <= px(MIN_WINDOW_H) {
            return bounds;
        }
        cx.simulate_event(gpui::ScrollEvent {
            position: host.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-120.))),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
    panic!("{selector} never scrolled into the window")
}

/// At the main window's minimum size and 125% scale, with the header
/// wrapping above the ring, a drag still lands and the whole editor can be
/// reached by scrolling.
#[gpui::test]
fn ring_arrangement_reaches_controls_in_scaled_minimum_window(cx: &mut TestAppContext) {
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
    let (_, cx) = cx.add_window_view(|_, cx| ScrollHost {
        panel: cx.new(ActionRingPanel::new),
    });
    cx.simulate_resize(size(px(720.), px(MIN_WINDOW_H)));
    cx.update(|window, cx| {
        crate::ui::theme::apply_scale(window, UiScale::ExtraLarge);
        window.draw(cx).clear(cx);
    });

    let bottom_slot = scroll_until_visible(cx, "ring-slot-Bottom");
    let top_slot = cx
        .debug_bounds("ring-slot-Top")
        .expect("the top slot renders");
    assert!(
        top_slot.top() >= px(0.) && bottom_slot.bottom() <= px(MIN_WINDOW_H),
        "the whole ring fits the window: Top {top_slot:?}, Bottom {bottom_slot:?}"
    );
    drag(cx, "ring-slot-Top", 2.0, PREVIEW_RADIUS);
    let actions = ring_actions(cx);
    assert_eq!(actions[0], Some(Action::Paste), "Top took Right's action");
    assert_eq!(actions[2], Some(Action::Cut), "Right took Top's action");

    let panel = scroll_until_visible(cx, "action-ring-panel");
    assert!(
        panel.bottom() <= px(MIN_WINDOW_H),
        "the editor's last control at {panel:?} scrolls into the window"
    );
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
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

/// Press on `from` and move past the drag threshold, revealing the drop zone.
fn lift(cx: &mut VisualTestContext, from: &'static str) {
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
}

/// The point `eighths` of a turn clockwise from the top and `radius` out
/// from the ring's centre, read off the drop zone a drag reveals.
fn on_ring(cx: &mut VisualTestContext, eighths: f32, radius: f32) -> Point<Pixels> {
    let centre = cx
        .debug_bounds("ring-drop-zone")
        .expect("a drag reveals the drop zone")
        .center();
    let (sin, cos) = (eighths * std::f32::consts::FRAC_PI_4).sin_cos();
    centre + point(px(sin * radius), px(-cos * radius))
}

fn hover(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_move(at, MouseButton::Left, Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn release(cx: &mut VisualTestContext, at: Point<Pixels>) {
    cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::none());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Drag `from` and release it `eighths` of a turn round the ring, `radius`
/// out from its centre.
fn drag(cx: &mut VisualTestContext, from: &'static str, eighths: f32, radius: f32) {
    lift(cx, from);
    let end = on_ring(cx, eighths, radius);
    hover(cx, end);
    release(cx, end);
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
        cx.debug_bounds("ring-drop-zone").is_none(),
        "the drop zone appears only while dragging"
    );

    drag(cx, "ring-slot-Top", 4.2, PREVIEW_RADIUS + 34.);

    let actions = ring_actions(cx);
    assert_eq!(actions[0], Some(Action::PlayPause));
    assert_eq!(actions[4], Some(Action::Cut));
    assert_eq!(
        cx.update(|_, cx| panel.read(cx).selected_slot),
        ActionRingSlot::Bottom,
        "the editor follows the dragged action"
    );
    assert!(cx.debug_bounds("ring-drop-zone").is_none());
}

#[gpui::test]
fn dropping_a_slot_between_two_shifts_the_ones_in_between(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_panel_for_a_mouse(cx);

    drag(cx, "ring-slot-Top", 2.6, PREVIEW_RADIUS - 40.);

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
    assert!(cx.debug_bounds("ring-drop-zone").is_none());
}

#[test]
fn hovering_a_slot_previews_a_swap_named_after_its_action() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let mut layout = ActionRingLayout::default();
    layout.set_label(ActionRingSlot::Bottom, Some("Kitty".to_owned()));
    let mut drag = RingDrag::lifted(ActionRingSlot::Top);
    drag.over = Some(ActionRingDrop::Onto(ActionRingSlot::Bottom));

    let preview = DropPreview::new(&layout, drag).expect("a swap changes the layout");

    assert_eq!(
        preview.destination(ActionRingSlot::Top),
        ActionRingSlot::Bottom
    );
    assert_eq!(preview.hint.as_ref(), "Swap with Kitty");
    assert_eq!(
        preview.destination(ActionRingSlot::Bottom),
        ActionRingSlot::Top,
        "the preview carries the swapped action to the lifted slot"
    );
}

#[test]
fn hovering_a_gap_or_an_empty_slot_previews_a_move() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let mut layout = ActionRingLayout::default();
    layout.set_action(ActionRingSlot::Bottom, None);
    for (target, landing) in [
        (
            ActionRingDrop::After(ActionRingSlot::Right),
            ActionRingSlot::Right,
        ),
        (
            ActionRingDrop::Onto(ActionRingSlot::Bottom),
            ActionRingSlot::Bottom,
        ),
    ] {
        let mut drag = RingDrag::lifted(ActionRingSlot::Top);
        drag.over = Some(target);

        let preview = DropPreview::new(&layout, drag).expect("the drop changes the layout");

        assert_eq!(
            preview.destination(ActionRingSlot::Top),
            landing,
            "{target:?}"
        );
        assert_eq!(preview.hint.as_ref(), "Move here", "{target:?}");
    }
}

#[test]
fn a_drop_that_changes_nothing_previews_nothing() {
    let layout = ActionRingLayout::default();
    for target in [
        None,
        Some(ActionRingDrop::Onto(ActionRingSlot::Top)),
        Some(ActionRingDrop::After(ActionRingSlot::TopLeft)),
    ] {
        let mut drag = RingDrag::lifted(ActionRingSlot::Top);
        drag.over = target;
        assert!(
            DropPreview::new(&layout, drag).is_none(),
            "{target:?} leaves the ring as it is"
        );
    }
}

#[gpui::test]
fn releasing_in_the_hub_leaves_the_ring_as_it_was(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_panel_for_a_mouse(cx);
    let before = ring_actions(cx);

    lift(cx, "ring-slot-Top");
    let target = on_ring(cx, 4.0, PREVIEW_RADIUS);
    hover(cx, target);
    let hub = on_ring(cx, 4.0, 10.);
    hover(cx, hub);
    assert!(
        cx.debug_bounds("ring-drop-hint").is_none(),
        "the hub drops nothing, so it previews nothing"
    );
    release(cx, hub);

    assert_eq!(ring_actions(cx), before);
    assert_eq!(cx.update(|_, cx| panel.read(cx).drag.clone()), None);
}

/// A layout replaced mid-drag ends the preview, and releasing over the old
/// target moves nothing: the slot the drag lifted now holds another action.
#[gpui::test]
fn a_drop_onto_a_layout_replaced_mid_drag_moves_nothing(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_panel_for_a_mouse(cx);
    lift(cx, "ring-slot-Top");
    let target = on_ring(cx, 4.0, PREVIEW_RADIUS);
    hover(cx, target);
    assert!(
        cx.debug_bounds("ring-drop-hint").is_some(),
        "the swap is previewed"
    );

    cx.update(|window, cx| {
        let paste = RingAction::new(Action::Paste).expect("a valid ring action");
        AppState::apply(cx, |state| {
            state.commit_action_ring_slot(ActionRingSlot::Top, Some(paste))
        });
        window.draw(cx).clear(cx);
    });
    let replaced = ring_actions(cx);
    assert_eq!(replaced[0], Some(Action::Paste));
    assert!(
        cx.debug_bounds("ring-drop-hint").is_none(),
        "a preview of the old layout is gone"
    );

    release(cx, target);

    assert_eq!(ring_actions(cx), replaced, "the replacement stays put");
    assert_eq!(
        cx.update(|_, cx| panel.read(cx).selected_slot),
        ActionRingSlot::Top,
        "the editor does not follow a drop that did not land"
    );
    assert_eq!(cx.update(|_, cx| panel.read(cx).drag.clone()), None);
}

#[gpui::test]
fn the_drop_hint_appears_in_the_ring_hub_only_over_a_target_that_moves_something(
    cx: &mut TestAppContext,
) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_panel_for_a_mouse(cx);

    lift(cx, "ring-slot-Top");
    let target = on_ring(cx, 7.5, PREVIEW_RADIUS);
    hover(cx, target);
    assert!(
        cx.debug_bounds("ring-drop-hint").is_none(),
        "a gap beside the lifted slot moves nothing"
    );

    let end = on_ring(cx, 4.0, PREVIEW_RADIUS);
    hover(cx, end);

    let hint = cx
        .debug_bounds("ring-drop-hint")
        .expect("hovering a swap shows the hint");
    let hub = on_ring(cx, 0.0, 0.);
    let slot_inner_edge = px(PREVIEW_RADIUS - PREVIEW_SLOT_SIZE / 2.);
    assert!(
        (hint.center().x - hub.x).abs() < px(1.) && (hint.center().y - hub.y).abs() < px(1.),
        "the hint {hint:?} is centred on the ring's hub"
    );
    assert!(
        hint.top() > hub.y - slot_inner_edge && hint.bottom() < hub.y + slot_inner_edge,
        "the hint {hint:?} stays clear of the slots above and below it"
    );

    release(cx, end);
    assert!(cx.debug_bounds("ring-drop-hint").is_none());
    assert_eq!(cx.update(|_, cx| panel.read(cx).drag.clone()), None);
}

/// With motion reduced, a previewed insert draws each shifted slot straight
/// in its new place, and releasing outside the ring puts them all back.
#[gpui::test]
fn hovering_a_gap_draws_the_shifted_slots_where_the_drop_puts_them(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(|cx| cx.set_reduce_motion(true));
    let (_, cx) = draw_panel_for_a_mouse(cx);
    let drawn = |cx: &mut VisualTestContext, selector: &'static str| {
        cx.debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} renders"))
            .center()
    };

    lift(cx, "ring-slot-Top");
    let homes = ActionRingSlot::ALL.map(|slot| on_ring(cx, slot.eighths(), PREVIEW_RADIUS));
    let at_home = |at: Point<Pixels>, slot: ActionRingSlot| {
        let home = homes[slot.index()];
        (at.x - home.x).abs() < px(0.5) && (at.y - home.y).abs() < px(0.5)
    };
    let target = on_ring(cx, 2.5, PREVIEW_RADIUS);
    hover(cx, target);

    assert!(at_home(
        drawn(cx, "ring-slot-TopRight"),
        ActionRingSlot::Top
    ));
    assert!(at_home(
        drawn(cx, "ring-slot-Right"),
        ActionRingSlot::TopRight
    ));
    assert!(
        at_home(drawn(cx, "ring-slot-Top"), ActionRingSlot::Right),
        "the dragged action's snap outline sits where it lands"
    );
    assert!(at_home(
        drawn(cx, "ring-slot-Bottom"),
        ActionRingSlot::Bottom
    ));

    hover(cx, point(px(1100.), px(1100.)));
    release(cx, point(px(1100.), px(1100.)));

    assert!(at_home(
        drawn(cx, "ring-slot-TopRight"),
        ActionRingSlot::TopRight
    ));
}

#[test]
fn every_direction_out_of_the_hub_drops_on_a_slot_or_a_gap() {
    use ActionRingDrop::{After, Onto};
    use ActionRingSlot::{Bottom, Right, Top, TopLeft, TopRight};
    let at = |eighths: f32, radius: f32| {
        let (sin, cos) = (eighths * std::f32::consts::FRAC_PI_4).sin_cos();
        (sin * radius, -cos * radius)
    };
    let drop = |eighths: f32, radius: f32, hovered: Option<ActionRingDrop>| {
        let (x, y) = at(eighths, radius);
        drop_at(x, y, hovered)
    };

    for (eighths, radius, lands) in [
        (0.0, 20.0, None),
        (4.0, PREVIEW_RADIUS, Some(Onto(Bottom))),
        (4.25, PREVIEW_RADIUS * 1.5, Some(Onto(Bottom))),
        (0.0, 40.0, Some(Onto(Top))),
        (7.8, PREVIEW_RADIUS, Some(Onto(Top))),
        (0.4, PREVIEW_RADIUS, Some(After(Top))),
        (0.6, PREVIEW_RADIUS, Some(After(Top))),
        (7.5, PREVIEW_RADIUS, Some(After(TopLeft))),
        (2.35, PREVIEW_RADIUS, Some(After(Right))),
    ] {
        assert_eq!(drop(eighths, radius, None), lands, "{eighths} at {radius}");
    }

    assert_eq!(
        drop(0.33, PREVIEW_RADIUS, Some(Onto(Top))),
        Some(Onto(Top)),
        "a hovered slot holds on just past its edge"
    );
    assert_eq!(
        drop(0.33, PREVIEW_RADIUS, None),
        Some(After(Top)),
        "the same spot is the gap's when nothing is hovered"
    );
    assert_eq!(
        drop(0.45, PREVIEW_RADIUS, Some(Onto(Top))),
        Some(After(Top)),
        "well past the edge, the gap takes over"
    );
    assert_eq!(
        drop(0.8, PREVIEW_RADIUS, Some(After(Top))),
        Some(Onto(TopRight))
    );
}
