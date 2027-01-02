use std::collections::BTreeMap;

use gpui::{TestAppContext, VisualTestContext, size};
use openlogi_core::binding::{Action, KeyCombo, RingAction};
use openlogi_core::config::Config;

use super::*;
use crate::services::assets::AssetResolver;
use crate::state::Sources;
use crate::state::tests::direct_inventory;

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

fn draw_narrow_panel(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let state =
            cx.new(|_| AppState::new(Sources::in_memory(Config::default(), &resolver, commands)));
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

#[gpui::test]
fn blank_ring_commands_show_an_error_and_valid_commands_clear_it(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let state = cx.new(|_| {
            crate::state::tests::state_with_inventory(
                Config::default(),
                &[crate::state::tests::direct_inventory(
                    [0xa3, 0x93, 0xca, 0xe0].into(),
                )],
            )
            .0
        });
        AppState::set_global(state, cx);
    });
    let (panel, cx) = cx.add_window_view(|_, cx| ActionRingPanel::new(cx));
    cx.simulate_resize(size(px(1200.), px(1000.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let submit = |text: &str, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel
                    .shell_command_input
                    .as_ref()
                    .unwrap()
                    .update(cx, |input, cx| {
                        input.set_value(text.to_string(), window, cx);
                    });
            });
            window.draw(cx).clear(cx);
        });
        let add = cx
            .debug_bounds("ring-custom-command-add")
            .expect("Add command is drawn");
        let editor = cx.debug_bounds("ring-slot-editor").unwrap();
        cx.simulate_event(gpui::ScrollEvent {
            position: editor.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(
                px(0.),
                editor.center().y - add.center().y,
            )),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let add = cx.debug_bounds("ring-custom-command-add").unwrap();
        cx.simulate_click(add.center(), gpui::Modifiers::none());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    submit(" \t ", cx);
    assert!(cx.debug_bounds("ring-custom-command-error").is_some());
    cx.update(|_, cx| {
        assert_eq!(
            AppState::try_read(cx)
                .unwrap()
                .current_action_ring()
                .default
                .slots[&ActionRingSlot::Top]
                .action(),
            &Action::Cut
        );
    });
    submit("echo hello", cx);
    assert!(cx.debug_bounds("ring-custom-command-error").is_none());
    cx.update(|_, cx| {
        let ring = AppState::try_read(cx).unwrap().current_action_ring();
        assert_eq!(
            ring.default.slots[&ActionRingSlot::Top].action(),
            &Action::RunShellCommand("echo hello".into())
        );
    });
}

/// Beside the text, the segment would leave the caption a few words per line.
#[gpui::test]
fn the_ring_size_segment_sits_under_its_caption(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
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

/// The panel for a device whose top slot runs a shell command and whose
/// top-right slot sends a shortcut.
fn draw_bound_panel(cx: &mut TestAppContext) -> (Entity<ActionRingPanel>, &mut VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let state = cx.new(|_| {
            AppState::new(Sources {
                inventories: &[direct_inventory([0xa3, 0x93, 0xca, 0xe0].into())],
                ..Sources::in_memory(Config::default(), &resolver, commands)
            })
        });
        AppState::set_global(state, cx);
        bind(ActionRingSlot::Top, shell("open -a Kitty"), cx);
        let combo = "Ctrl+Alt+T".parse().expect("a valid chord");
        bind(ActionRingSlot::TopRight, Action::CustomShortcut(combo), cx);
    });
    let (host, cx) = cx.add_window_view(|_, cx| NarrowHost {
        panel: cx.new(ActionRingPanel::new),
    });
    let panel = host.read_with(cx, |host, _| host.panel.clone());
    cx.simulate_resize(size(px(800.), px(1200.)));
    redraw(cx);
    (panel, cx)
}

fn shell(command: &str) -> Action {
    Action::RunShellCommand(command.to_owned())
}

fn bind(slot: ActionRingSlot, action: Action, cx: &mut App) {
    let action = RingAction::new(action).expect("a valid ring action");
    AppState::apply(cx, |state| {
        state.commit_action_ring_slot(slot, Some(action))
    });
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Click the middle of the control `selector` names, then draw the result.
fn click(selector: &str, cx: &mut VisualTestContext) {
    // `debug_bounds` takes a static name; the tests leak a handful.
    let name: &'static str = selector.to_owned().leak();
    let bounds = cx.debug_bounds(name).expect("the control renders");
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    redraw(cx);
}

/// The text in the shell command and shortcut fields.
fn field_text(panel: &Entity<ActionRingPanel>, cx: &VisualTestContext) -> (String, String) {
    panel.read_with(cx, |panel, cx| {
        let text = |input: &Option<Entity<InputState>>| {
            let input = input.as_ref().expect("the input was rendered");
            input.read(cx).value().to_string()
        };
        (
            text(&panel.shell_command_input),
            text(&panel.shortcut_input),
        )
    })
}

#[gpui::test]
fn the_slot_editor_shows_the_selected_slots_value(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_bound_panel(cx);

    assert_eq!(
        field_text(&panel, cx),
        ("open -a Kitty".into(), String::new())
    );
    let card = cx
        .debug_bounds("ring-slot-editor")
        .expect("the slot editor renders");
    let payload = cx
        .debug_bounds("ring-slot-payload")
        .expect("the header shows the command");
    assert!(
        payload.left() >= card.left() && payload.right() <= card.right(),
        "the command {payload:?} stays inside the card {card:?}"
    );

    click(
        &format!("ring-slot-{}", ActionRingSlot::TopRight.index()),
        cx,
    );
    assert_eq!(field_text(&panel, cx), (String::new(), "Ctrl+Alt+T".into()));
    assert!(
        cx.debug_bounds("ring-slot-payload").is_none(),
        "a shortcut's label already names it"
    );
}

#[gpui::test]
fn a_draft_survives_an_icon_change_but_not_a_new_binding(cx: &mut TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (panel, cx) = draw_bound_panel(cx);
    let input = panel.read_with(cx, |panel, _| {
        panel.shell_command_input.clone().expect("rendered")
    });
    cx.update(|window, cx| {
        input.update(cx, |input, cx| input.set_value("draft", window, cx));
    });
    click("ring-custom-icon-0", cx);
    let icon = cx.read(|cx| {
        AppState::try_read(cx).and_then(|state| {
            state.current_action_ring_layout().slots[&ActionRingSlot::Top].custom_icon()
        })
    });
    assert_eq!(icon, Some(ActionRingIcon::ALL[0]), "the click set the icon");
    assert_eq!(field_text(&panel, cx).0, "draft");

    cx.update(|_, cx| bind(ActionRingSlot::Top, shell("pwd"), cx));
    redraw(cx);
    assert_eq!(field_text(&panel, cx).0, "pwd");
}
