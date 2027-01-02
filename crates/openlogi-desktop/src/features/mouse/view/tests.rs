use std::cell::Cell;
use std::rc::Rc;

use gpui::{
    Entity, KeyBinding, KeyDownEvent, Keystroke, Modifiers, TestAppContext, VisualTestContext,
    actions, size,
};
use openlogi_core::binding::default_binding;
use openlogi_core::config::Config;

use super::ShortcutError::{ShiftedSymbol, Unrecognized};
use super::*;
use crate::features::mouse::editor_mode::Selection;
use crate::features::mouse::inspector::{InvalidDrafts, ShortcutMode};
use crate::features::mouse::leader_lines::Side;
use crate::features::mouse::thumbwheel::ThumbwheelDirection;
use crate::services::assets::AssetResolver;
use crate::services::i18n::LOCALE_LOCK;
use crate::state::Sources;

fn install_app_state(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let state =
            cx.new(|_| AppState::new(Sources::in_memory(Config::default(), &resolver, commands)));
        AppState::set_global(state, cx);
    });
}

fn picker_open(view: &MouseModelView) -> bool {
    view.mode.tap_disclosed()
}

fn thumbwheel_presets_open(view: &MouseModelView) -> bool {
    view.mode
        .selection()
        .is_some_and(Selection::thumbwheel_presets_open)
}

fn picker_drafts(view: &MouseModelView) -> PickerDrafts {
    *view.mode.drafts().expect("the picker is open")
}

fn click_picker_control(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// In the order GPUI's platforms report a shifted digit or symbol: a modifier
/// change that holds Shift, then the shifted character without Shift (#2121).
fn press_shifted_symbol(cx: &mut VisualTestContext, key: &str) {
    let cmd = Modifiers {
        platform: true,
        ..Modifiers::default()
    };
    cx.simulate_modifiers_change(Modifiers { shift: true, ..cmd });
    cx.simulate_event(KeyDownEvent {
        keystroke: Keystroke {
            modifiers: cmd,
            key: key.into(),
            key_char: None,
        },
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_modifiers_change(Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn assert_forward_binding(cx: &mut VisualTestContext, expected: &Action) {
    cx.update(|_, cx| {
        assert_eq!(
            AppState::try_read(cx)
                .unwrap()
                .button_bindings()
                .get(&ButtonId::Forward),
            Some(expected)
        );
    });
}

#[gpui::test]
fn long_bindings_stay_inside_their_label_card(cx: &mut TestAppContext) {
    // #1401: the card's Button base centres its children on the cross axis,
    // so without `items_stretch` the value row keeps its natural width and
    // overflows both edges once the binding name is wider than the card. The
    // English defaults are enough to trip it under the test text system
    // ("Forward (Button 5)" measures a 206px row over a 156px card). Pinned
    // to English under the lock: another test in this binary leaves the
    // process locale at zh-CN, whose labels are short enough to fit and
    // would have made this a false pass.
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    // Wide enough for labels on both sides (`model_layout` hides them under 960).
    cx.simulate_resize(size(px(1200.), px(800.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    for (card_selector, row_selector) in [
        (
            "label-card-Button(Forward)",
            "label-value-row-Button(Forward)",
        ),
        (
            "label-card-Button(MiddleClick)",
            "label-value-row-Button(MiddleClick)",
        ),
    ] {
        let card = cx
            .debug_bounds(card_selector)
            .expect("the synthetic model renders a label card for this control");
        let row = cx
            .debug_bounds(row_selector)
            .expect("the label card renders its value row");
        assert!(
            card.contains(&row.origin) && card.contains(&row.bottom_right()),
            "{row_selector}: value row {row:?} must sit inside its card {card:?}"
        );
    }

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// At the smallest window with cards the synthetic model shrinks by its width
/// until its five cards no longer fit beside it, and over the canvas edge the
/// clipped tab can cut them off.
#[gpui::test]
fn cards_that_reach_past_a_shrunk_model_stay_on_the_canvas(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(960.), px(680.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let canvas = cx
        .debug_bounds("mouse-canvas")
        .expect("the model canvas renders");
    for selector in [
        "label-card-Button(MiddleClick)",
        "label-card-Button(Back)",
        "label-card-Button(DpiToggle)",
        "label-card-Button(Forward)",
        "label-card-Button(GestureButton)",
    ] {
        let card = cx.debug_bounds(selector).expect(selector);
        let inside = card.top() >= canvas.top() - px(0.5)
            && card.bottom() <= canvas.bottom() + px(0.5)
            && card.left() >= canvas.left() - px(0.5)
            && card.right() <= canvas.right() + px(0.5);
        assert!(
            inside,
            "{selector}: card {card:?} leaves the canvas {canvas:?}"
        );
    }

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn action_picker_renders_after_opening_through_the_inspector(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1000.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");
    view.read_with(cx, |view, _| assert!(picker_open(view)));
    assert!(cx.debug_bounds("inspector-action-Copy").is_some());

    click_picker_control(cx, "inspector-action-custom-shortcut-add");
    view.read_with(cx, |view, _| {
        assert_eq!(picker_drafts(view).invalid.shortcut, Some(Unrecognized));
        assert!(!picker_drafts(view).invalid.application);
    });
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-error")
            .is_some()
    );

    click_picker_control(cx, "inspector-action-custom-application-add");
    view.read_with(cx, |view, _| {
        assert!(picker_open(view));
        assert_eq!(picker_drafts(view).invalid.shortcut, Some(Unrecognized));
        assert!(picker_drafts(view).invalid.application);
    });
    assert!(
        cx.debug_bounds("inspector-action-custom-application-error")
            .is_some()
    );
    assert_forward_binding(cx, &default_binding(ButtonId::Forward));

    click_picker_control(cx, "inspector-action-custom-shortcut-input");
    cx.simulate_input("Cmd+K");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |view, _| {
        assert_eq!(picker_drafts(view).invalid.shortcut, None);
        assert!(picker_drafts(view).invalid.application);
    });
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-error")
            .is_none()
    );
    assert!(
        cx.debug_bounds("inspector-action-custom-application-error")
            .is_some()
    );
    click_picker_control(cx, "inspector-action-custom-shortcut-add");
    view.read_with(cx, |view, _| assert!(!picker_open(view)));
    assert_forward_binding(cx, &Action::CustomShortcut("Cmd+K".parse().unwrap()));

    click_picker_control(cx, "inspector-current-action");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.custom_shortcut_input.read(cx).value(), "");
        assert_eq!(view.custom_application_input.read(cx).value(), "");
        assert!(!picker_drafts(view).invalid.application);
    });
    assert!(
        cx.debug_bounds("inspector-action-custom-application-error")
            .is_none()
    );
    click_picker_control(cx, "inspector-action-custom-application-input");
    cx.simulate_input("/Applications/Calculator.app");
    click_picker_control(cx, "inspector-action-custom-application-add");
    view.read_with(cx, |view, _| assert!(!picker_open(view)));
    cx.update(|_, cx| {
        let Action::OpenApplication(target) =
            &AppState::try_read(cx).unwrap().button_bindings()[&ButtonId::Forward]
        else {
            panic!("the application editor must commit an application action");
        };
        assert_eq!(target.path(), "/Applications/Calculator.app");
    });

    click_picker_control(cx, "inspector-current-action");
    click_picker_control(cx, "inspector-action-shortcut-hold");
    view.read_with(cx, |view, _| {
        assert_eq!(picker_drafts(view).shortcut_mode, ShortcutMode::Hold);
    });
    click_picker_control(cx, "inspector-action-custom-shortcut-input");
    cx.simulate_input("Cmd+K");
    click_picker_control(cx, "inspector-action-custom-shortcut-add");
    view.read_with(cx, |view, _| assert!(!picker_open(view)));
    assert_forward_binding(cx, &Action::HoldShortcut("Cmd+K".parse().unwrap()));

    click_picker_control(cx, "inspector-current-action");
    view.read_with(cx, |view, _| {
        assert_eq!(picker_drafts(view).shortcut_mode, ShortcutMode::Tap);
    });
    cx.update(|window, cx| {
        view.read(cx)
            .action_search
            .focus_handle(cx)
            .focus(window, cx);
    });
    cx.simulate_input("Copy");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "inspector-action-Copy");
    view.read_with(cx, |view, _| assert!(!picker_open(view)));
    assert_forward_binding(cx, &Action::Copy);

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// #2117: Record fills the custom shortcut field from the next key press.
#[gpui::test]
fn record_fills_the_custom_shortcut_from_the_next_key_press(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1000.)));
    // Focus events, which end a recording, only fire in an active window.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");
    let shortcut_text = |cx: &mut VisualTestContext| {
        view.read_with(cx, |view, cx| {
            view.custom_shortcut_input.read(cx).value().to_string()
        })
    };
    let press = |cx: &mut VisualTestContext, keystroke: &str| {
        cx.simulate_keystrokes(keystroke);
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };

    click_picker_control(cx, "inspector-action-custom-shortcut-record");
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-recording")
            .is_some()
    );
    press(cx, "ctrl-shift-pageup");
    assert_eq!(shortcut_text(cx), "Ctrl+Shift+PageUp");
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-recording")
            .is_none()
    );
    view.read_with(cx, |view, _| {
        assert!(picker_open(view), "recording alone commits nothing");
    });
    assert_forward_binding(cx, &default_binding(ButtonId::Forward));

    click_picker_control(cx, "inspector-action-custom-shortcut-record");
    press(cx, "escape");
    assert_eq!(shortcut_text(cx), "Ctrl+Shift+PageUp", "Escape cancels");
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-recording")
            .is_none()
    );

    click_picker_control(cx, "inspector-action-custom-shortcut-record");
    press(cx, "f21");
    view.read_with(cx, |view, _| {
        assert_eq!(picker_drafts(view).invalid.shortcut, Some(Unrecognized));
    });
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-error")
            .is_some()
    );

    // #2121: Cmd+Shift+] arrives as Cmd+`}`.
    click_picker_control(cx, "inspector-action-custom-shortcut-record");
    press_shifted_symbol(cx, "}");
    view.read_with(cx, |view, _| {
        assert_eq!(picker_drafts(view).invalid.shortcut, Some(ShiftedSymbol));
        assert!(!view.mode.is_recording());
    });
    assert_eq!(shortcut_text(cx), "Ctrl+Shift+PageUp");

    // Moving focus out of the Record area ends the recording, so the next
    // key press reaches the newly focused field (#2138 review).
    click_picker_control(cx, "inspector-action-custom-shortcut-record");
    click_picker_control(cx, "inspector-action-custom-application-input");
    view.read_with(cx, |view, _| assert!(!view.mode.is_recording()));
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-recording")
            .is_none()
    );
    cx.simulate_input("x");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.custom_application_input.read(cx).value(), "x");
    });
    assert_eq!(shortcut_text(cx), "Ctrl+Shift+PageUp");

    click_picker_control(cx, "inspector-action-custom-shortcut-add");
    view.read_with(cx, |view, _| assert!(!picker_open(view)));
    assert_forward_binding(
        cx,
        &Action::CustomShortcut("Ctrl+Shift+PageUp".parse().unwrap()),
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

actions!(mouse_view_test, [CloseProbe]);

/// The count is of Cmd+W presses that reach `CloseProbe`, bound app-wide as the
/// app binds closing the window: the chord a recording that outlived its picker
/// would swallow. Callers hold `LOCALE_LOCK` in English.
fn recording_forward(
    cx: &mut TestAppContext,
) -> (
    Entity<MouseModelView>,
    Rc<Cell<u32>>,
    &mut VisualTestContext,
) {
    cx.update(gpui_kit::init);
    let closed = Rc::new(Cell::new(0));
    cx.update(|cx| {
        cx.bind_keys([KeyBinding::new("cmd-w", CloseProbe, None)]);
        let counter = closed.clone();
        cx.on_action(move |_: &CloseProbe, _| counter.set(counter.get() + 1));
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut other = crate::state::tests::direct_inventory([0x11, 0x22, 0x33, 0x44].into());
        other.receiver.product_id = 0xb037;
        let mice = [
            crate::state::tests::direct_inventory([0xa3, 0x93, 0xca, 0xe0].into()),
            other,
        ];
        let state = cx.new(|_| {
            AppState::new(Sources {
                inventories: &mice,
                ..Sources::in_memory(Config::default(), &resolver, commands)
            })
        });
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1000.)));
    // Focus events, which end a recording, only fire in an active window.
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");
    click_picker_control(cx, "inspector-action-custom-shortcut-record");
    view.read_with(cx, |view, _| assert!(view.mode.is_recording()));
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-recording")
            .is_some()
    );
    (view, closed, cx)
}

/// The other mouse has a Forward button too, so a recording that survived would
/// keep its Record area, and the focus in it, and swallow the next Cmd+W.
#[gpui::test]
fn a_device_switch_ends_a_recording(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, closed, cx) = recording_forward(cx);

    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            let other = state.selected_device_index().map_or(0, |index| 1 - index);
            state.select_device(other)
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    view.read_with(cx, |view, _| {
        assert!(matches!(view.mode, EditorMode::Idle));
    });
    assert!(cx.debug_bounds("inspector-current-action").is_none());
    cx.simulate_keystrokes("cmd-w");
    assert_eq!(closed.get(), 1, "Cmd+W reaches its binding");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.custom_shortcut_input.read(cx).value(), "");
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn closing_the_picker_ends_its_recording(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, closed, cx) = recording_forward(cx);

    view.update(cx, |view, cx| {
        view.close_action_picker();
        cx.notify();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    view.read_with(cx, |view, _| {
        assert!(matches!(view.mode, EditorMode::Selected(_)));
    });
    assert!(
        cx.debug_bounds("inspector-action-custom-shortcut-record")
            .is_none()
    );
    cx.simulate_keystrokes("cmd-w");
    assert_eq!(closed.get(), 1, "Cmd+W reaches its binding");

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// #2122: the Actions Ring and keyboard editors already allow this.
#[gpui::test]
fn the_action_picker_binds_a_button_to_a_shell_command(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1000.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");

    click_picker_control(cx, "inspector-action-custom-command-add");
    view.read_with(cx, |view, _| {
        assert!(picker_open(view));
        assert_eq!(
            picker_drafts(view).invalid,
            InvalidDrafts {
                command: true,
                ..InvalidDrafts::default()
            }
        );
    });
    assert!(
        cx.debug_bounds("inspector-action-custom-command-error")
            .is_some()
    );
    assert_forward_binding(cx, &default_binding(ButtonId::Forward));

    click_picker_control(cx, "inspector-action-custom-command-input");
    cx.simulate_input("snipaste snip");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |view, _| assert!(!picker_drafts(view).invalid.command));
    assert!(
        cx.debug_bounds("inspector-action-custom-command-error")
            .is_none()
    );
    click_picker_control(cx, "inspector-action-custom-command-add");
    view.read_with(cx, |view, _| assert!(!picker_open(view)));
    assert_forward_binding(cx, &Action::RunShellCommand("snipaste snip".into()));

    click_picker_control(cx, "inspector-current-action");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.custom_command_input.read(cx).value(), "");
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn a_selected_gesture_can_render_in_the_binding_inspector(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.run_until_parked();

    view.update(cx, |view, cx| {
        view.select(MouseControlId::Button(ButtonId::MiddleClick));
        view.select_gesture_direction(GestureDirection::Up);
        let gesture_maps = BTreeMap::from([(
            ButtonId::MiddleClick,
            BTreeMap::from([(
                GestureDirection::Click,
                default_binding(ButtonId::MiddleClick),
            )]),
        )]);
        let bindings = BTreeMap::new();
        let entity = cx.entity();

        binding_inspector(
            BindingInspectorData {
                selected: view.mode.selection(),
                bindings: &bindings,
                layout: None,
                gesture_maps: &gesture_maps,
                dpi_gestures: false,
                virtual_thumbwheel: false,
                drag_hold_capable: false,
                wheel_hold: &BTreeSet::new(),
                drag_hold: &BTreeMap::new(),
                editing_app: None,
                layer: BindingLayer::Normal,
                overridden: None,
                press_force: None,
                extra_actions: &[],
                hidden_actions: &[],
            },
            ActionPickerContext {
                open: true,
                search: &view.action_search,
                shortcut_input: &view.custom_shortcut_input,
                application_input: &view.custom_application_input,
                command_input: &view.custom_command_input,
                shortcut_mode: ShortcutMode::Tap,
                wheel_direction: ThumbwheelDirection::Up,
                shortcut_recording: false,
                shortcut_record_focus: &view.shortcut_record_focus,
                invalid: InvalidDrafts::default(),
                view: &entity,
                toggle: MouseModelView::toggle_action_picker,
            },
            cx,
        );
    });
    cx.run_until_parked();
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn selecting_another_control_closes_the_action_picker(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.run_until_parked();

    view.update(cx, |view, _| {
        view.select(MouseControlId::Button(ButtonId::Back));
        view.mode = mem::take(&mut view.mode).open_picker();
        assert!(picker_open(view));

        view.select(MouseControlId::Button(ButtonId::Forward));

        assert!(!picker_open(view));
        assert_eq!(
            view.mode.control(),
            Some(MouseControlId::Button(ButtonId::Forward))
        );
    });
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn thumbwheel_tap_picker_toggles_independently_of_the_rotation_picker(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(4000.)));
    view.update(cx, |view, _| {
        view.select(MouseControlId::ThumbwheelRotation);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    view.read_with(cx, |view, _| {
        assert!(thumbwheel_presets_open(view));
        assert!(!picker_open(view));
    });

    click_picker_control(cx, "inspector-current-action");
    view.read_with(cx, |view, _| {
        assert!(
            thumbwheel_presets_open(view),
            "opening the tap picker must not close the rotation preset picker"
        );
        assert!(picker_open(view));
    });

    click_picker_control(cx, "inspector-thumbwheel-tap-custom-shortcut-input");
    cx.simulate_input("Cmd+K");
    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    view.read_with(cx, |view, cx| {
        assert_eq!(view.custom_shortcut_input.read(cx).value(), "Cmd+K");
        assert!(picker_open(view));
    });

    click_picker_control(cx, "inspector-current-action");
    view.read_with(cx, |view, _| {
        assert!(
            thumbwheel_presets_open(view),
            "closing the tap picker must not close the rotation preset picker"
        );
        assert!(!picker_open(view));
    });

    click_picker_control(cx, "label-card-Button(Forward)");
    view.read_with(cx, |view, _| {
        assert!(!thumbwheel_presets_open(view));
        assert!(!picker_open(view));
    });
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn thumbwheel_inspector_renders_a_tap_action_picker_alongside_the_preset_picker(
    cx: &mut TestAppContext,
) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(4000.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    view.update(cx, |view, _| {
        view.select(MouseControlId::ThumbwheelRotation);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    click_picker_control(cx, "inspector-current-action");
    assert!(
        cx.debug_bounds("inspector-current-thumbwheel-preset")
            .is_some()
    );
    assert!(cx.debug_bounds("inspector-current-action").is_some());
    assert!(cx.debug_bounds("inspector-thumbwheel-tap-Copy").is_some());
    assert!(
        cx.debug_bounds("inspector-thumbwheel-tap-DpiShift")
            .is_none(),
        "a tap releases immediately, so it cannot offer DPI Shift"
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn clicking_the_rotation_card_keeps_a_typed_tap_draft(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1000.)));
    view.update(cx, |view, _| {
        view.select(MouseControlId::ThumbwheelRotation);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "inspector-current-action");
    assert!(cx.debug_bounds("inspector-thumbwheel-tap-Copy").is_some());
    assert!(
        cx.debug_bounds("inspector-thumbwheel-tap-DpiShift")
            .is_none(),
        "a tap releases immediately, so it cannot offer DPI Shift"
    );
    click_picker_control(cx, "inspector-thumbwheel-tap-custom-shortcut-input");
    cx.simulate_input("Cmd+K");

    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    assert!(cx.debug_bounds("inspector-thumbwheel-presets").is_some());
    assert!(
        cx.debug_bounds("inspector-thumbwheel-tap-custom-shortcut-input")
            .is_some()
    );
    view.read_with(cx, |view, cx| {
        assert!(thumbwheel_presets_open(view));
        assert!(picker_open(view));
        assert_eq!(view.custom_shortcut_input.read(cx).value(), "Cmd+K");
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn rotation_preset_editor_records_a_shortcut_without_the_tap_picker(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(4000.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();

    view.update(cx, |view, _| {
        view.select(MouseControlId::ThumbwheelRotation);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    view.read_with(cx, |view, _| {
        assert!(thumbwheel_presets_open(view));
        assert!(!picker_open(view));
        assert!(view.mode.drafts().is_some());
    });

    click_picker_control(cx, "inspector-thumbwheel-action-custom-shortcut-record");
    view.read_with(cx, |view, _| assert!(view.mode.is_recording()));
    assert!(
        cx.debug_bounds("inspector-thumbwheel-action-custom-shortcut-recording")
            .is_some()
    );

    cx.simulate_keystrokes("f21");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |view, _| {
        assert_eq!(picker_drafts(view).invalid.shortcut, Some(Unrecognized));
        assert!(!view.mode.is_recording());
    });
    assert!(
        cx.debug_bounds("inspector-thumbwheel-action-custom-shortcut-error")
            .is_some()
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn reopening_the_picker_clears_every_custom_action_draft(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.run_until_parked();
    let held = PickerDrafts {
        shortcut_mode: ShortcutMode::Hold,
        wheel_direction: ThumbwheelDirection::Down,
        invalid: InvalidDrafts {
            shortcut: Some(ShiftedSymbol),
            application: true,
            command: true,
        },
    };

    view.update_in(cx, |view, window, cx| {
        view.select(MouseControlId::Button(ButtonId::Forward));
        view.open_action_picker(window, cx);
        for (input, text) in [
            (&view.action_search, "Copy"),
            (&view.custom_shortcut_input, "Cmd+K"),
            (&view.custom_application_input, "/bin/true"),
            (&view.custom_command_input, "echo hi"),
        ] {
            input.update(cx, |input, cx| input.set_value(text, window, cx));
        }
        view.edit_picker_drafts(|drafts| *drafts = held);
        assert_eq!(picker_drafts(view), held);

        view.close_action_picker();
        view.open_action_picker(window, cx);
    });

    view.update(cx, |view, cx| {
        assert_eq!(view.action_search.read(cx).value(), "");
        assert_eq!(view.custom_shortcut_input.read(cx).value(), "");
        assert_eq!(view.custom_application_input.read(cx).value(), "");
        assert_eq!(view.custom_command_input.read(cx).value(), "");
        assert_eq!(picker_drafts(view), PickerDrafts::default());
    });
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[test]
fn active_thumbwheel_directions_highlight_the_paired_control() {
    assert_eq!(
        MouseControlId::from_active_button(ButtonId::ThumbwheelScrollUp),
        MouseControlId::ThumbwheelRotation
    );
    assert_eq!(
        MouseControlId::from_active_button(ButtonId::ThumbwheelScrollDown),
        MouseControlId::ThumbwheelRotation
    );
}

#[test]
fn fallback_model_only_adds_thumbwheel_when_capability_is_measured() {
    let without = model_hotspots(None, None, false, MOUSE_MODEL_SIZE);
    let with = model_hotspots(None, None, true, MOUSE_MODEL_SIZE);
    assert_eq!(
        without
            .iter()
            .filter(|hotspot| hotspot.id == MouseControlId::ThumbwheelRotation)
            .count(),
        0
    );
    assert_eq!(
        with.iter()
            .filter(|hotspot| hotspot.id == MouseControlId::ThumbwheelRotation)
            .count(),
        1
    );
}

/// Callers hold `LOCALE_LOCK` in English: a locale change from another test
/// between a click's mouse-down redraw and its mouse-up reflows the inspector,
/// and the release then misses the row.
fn wheel_hold_view(
    cx: &mut TestAppContext,
    raw_wheel: bool,
    config: Config,
    button: ButtonId,
) -> (Entity<MouseModelView>, &mut VisualTestContext) {
    held_mode_view(cx, raw_wheel, false, config, button)
}

/// [`wheel_hold_view`], also choosing whether the mouse reports raw XY on
/// Back/Forward, which hold and drag needs.
fn held_mode_view(
    cx: &mut TestAppContext,
    raw_wheel: bool,
    raw_xy: bool,
    config: Config,
    button: ButtonId,
) -> (Entity<MouseModelView>, &mut VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut inventory = crate::state::tests::direct_inventory([0xa3, 0x93, 0xca, 0xe0].into());
        let capabilities = inventory.paired[0]
            .capabilities
            .as_mut()
            .expect("the fixture mouse has capabilities");
        capabilities.virtual_thumbwheel = raw_wheel;
        capabilities.drag_hold = raw_xy;
        let state = cx.new(|_| {
            AppState::new(Sources {
                inventories: &[inventory],
                ..Sources::in_memory(config, &resolver, commands)
            })
        });
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1000.)));
    view.update(cx, |view, _| view.select(MouseControlId::Button(button)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (view, cx)
}

fn holds_the_wheel(cx: &mut VisualTestContext, button: ButtonId) -> bool {
    cx.update(|_, cx| {
        AppState::try_read(cx)
            .expect("state is installed")
            .wheel_hold_buttons()
            .contains(&button)
    })
}

fn drag_hold_of(
    cx: &mut VisualTestContext,
    button: ButtonId,
) -> Option<openlogi_core::binding::HeldDrag> {
    cx.update(|_, cx| {
        AppState::try_read(cx)
            .expect("state is installed")
            .drag_hold_buttons()
            .get(&button)
            .copied()
    })
}

#[gpui::test]
fn the_mode_list_turns_holding_back_into_sideways_scrolling(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = wheel_hold_view(cx, true, Config::default(), ButtonId::Back);
    assert!(
        cx.debug_bounds("inspector-mode-scroll-sideways").is_some(),
        "Back offers sideways scrolling on a mouse that reports raw wheel"
    );
    assert!(!holds_the_wheel(cx, ButtonId::Back));

    click_picker_control(cx, "inspector-mode-scroll-sideways");
    assert!(holds_the_wheel(cx, ButtonId::Back));

    click_picker_control(cx, "inspector-mode-single");
    assert!(!holds_the_wheel(cx, ButtonId::Back));

    view.update(cx, |view, _| {
        view.select(MouseControlId::Button(ButtonId::MiddleClick));
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("inspector-mode-list").is_some(),
        "Middle click still has a single action and gestures to choose from"
    );
    assert!(
        cx.debug_bounds("inspector-mode-scroll-sideways").is_none(),
        "only Back and Forward can hold the wheel"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn a_mouse_without_raw_wheel_offers_no_wheel_hold(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = wheel_hold_view(cx, false, Config::default(), ButtonId::Forward);
    assert!(
        cx.debug_bounds("inspector-mode-scroll-sideways").is_none(),
        "no sideways mode where holding cannot scroll"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn a_carried_over_wheel_hold_can_still_be_turned_off(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::default();
    config.edit_device(
        &ConfigKey::legacy_model(crate::state::tests::KNOWN_MOUSE_KEY),
        |device| {
            device.set_wheel_hold(ButtonId::Forward, true);
        },
    );
    let (view, cx) = wheel_hold_view(cx, false, config, ButtonId::Forward);
    assert!(
        cx.debug_bounds("inspector-mode-scroll-sideways").is_some(),
        "a setting from another mouse stays listed so it can be left"
    );

    click_picker_control(cx, "inspector-mode-single");

    assert!(!holds_the_wheel(cx, ButtonId::Forward));
    assert!(
        cx.debug_bounds("inspector-mode-scroll-sideways").is_none(),
        "once left, it cannot be picked again here"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn an_app_profile_explains_that_an_action_replaces_wheel_hold(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::default();
    config.edit_device(
        &ConfigKey::legacy_model(crate::state::tests::KNOWN_MOUSE_KEY),
        |device| {
            device.set_wheel_hold(ButtonId::Back, true);
        },
    );
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    assert!(cx.debug_bounds("inspector-wheel-hold-app-note").is_none());

    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_editing_app(Some("com.apple.Safari".into()))
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        cx.debug_bounds("inspector-mode-gestures").is_some()
            && cx.debug_bounds("inspector-mode-scroll-sideways").is_none(),
        "an app profile lists gestures, but not the device-wide held modes"
    );
    assert!(
        cx.debug_bounds("inspector-wheel-hold-app-note").is_some(),
        "the app profile says what picking an action does"
    );
    view.update(cx, |view, _| {
        view.select(MouseControlId::Button(ButtonId::Forward));
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("inspector-wheel-hold-app-note").is_none(),
        "a button that does not hold the wheel has nothing to explain"
    );
    view.update(cx, |view, _| {
        view.select(MouseControlId::Button(ButtonId::Back));
    });
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.commit_binding(ButtonId::Back, Action::Copy)
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("inspector-wheel-hold-app-note").is_none(),
        "once the app overrides the button, its own action already applies"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

fn in_gesture_mode(cx: &mut VisualTestContext, button: ButtonId) -> bool {
    cx.update(|_, cx| {
        AppState::try_read(cx)
            .expect("state is installed")
            .gesture_bindings()
            .contains_key(&button)
    })
}

#[gpui::test]
fn a_gesture_button_offers_wheel_hold_and_leaves_gestures_for_it(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::default();
    config.edit_device(
        &ConfigKey::legacy_model(crate::state::tests::KNOWN_MOUSE_KEY),
        |device| {
            device.set_gesture_mode(ButtonId::Back, true);
        },
    );
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    view.update(cx, |view, _| {
        view.select_gesture_direction(GestureDirection::Up);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(in_gesture_mode(cx, ButtonId::Back));
    assert!(
        cx.debug_bounds("inspector-mode-scroll-sideways").is_some(),
        "the gesture inspector lists the modes too"
    );

    click_picker_control(cx, "inspector-mode-scroll-sideways");

    assert!(holds_the_wheel(cx, ButtonId::Back));
    assert!(
        !in_gesture_mode(cx, ButtonId::Back),
        "holding the wheel leaves gesture mode"
    );
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.mode.selection().and_then(Selection::button),
            Some((ButtonId::Back, GestureDirection::Click))
        );
    });
    assert!(
        cx.debug_bounds("inspector-mode-gestures").is_some(),
        "the list stays, so gestures can be picked again"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn a_gesture_button_without_raw_wheel_offers_no_wheel_hold(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::default();
    config.edit_device(
        &ConfigKey::legacy_model(crate::state::tests::KNOWN_MOUSE_KEY),
        |device| {
            device.set_gesture_mode(ButtonId::Forward, true);
        },
    );
    let (view, cx) = wheel_hold_view(cx, false, config, ButtonId::Forward);
    assert!(in_gesture_mode(cx, ButtonId::Forward));
    assert!(
        cx.debug_bounds("inspector-mode-scroll-sideways").is_none(),
        "no sideways mode where holding cannot scroll"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn a_carried_over_swipe_can_be_left_but_not_changed(cx: &mut TestAppContext) {
    use openlogi_core::binding::HeldDrag;

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::default();
    config.edit_device(
        &ConfigKey::legacy_model(crate::state::tests::KNOWN_MOUSE_KEY),
        |device| {
            device.set_drag_hold(ButtonId::Back, Some(HeldDrag::ThreeFingerSwipe));
        },
    );
    let (view, cx) = held_mode_view(cx, false, false, config, ButtonId::Back);
    assert!(
        cx.debug_bounds("inspector-mode-hold-and-drag").is_some(),
        "the mode stays listed while the button is in it"
    );
    for swipe in ["inspector-drag-hold-two", "inspector-drag-hold-three"] {
        assert!(
            cx.debug_bounds(swipe).is_none(),
            "{swipe} would do nothing on a mouse without raw XY"
        );
    }

    click_picker_control(cx, "inspector-mode-single");
    assert_eq!(drag_hold_of(cx, ButtonId::Back), None);
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// Hold and drag and sideways scrolling are two shapes of one binding. The
/// list moves between them in one pick and keeps the click action, where
/// the old sideways switch quietly ended hold and drag.
#[cfg(target_os = "macos")]
#[gpui::test]
fn the_mode_list_moves_between_hold_and_drag_and_sideways_scrolling(cx: &mut TestAppContext) {
    use openlogi_core::binding::HeldDrag;

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = held_mode_view(cx, true, true, Config::default(), ButtonId::Back);
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.commit_binding(ButtonId::Back, Action::Copy)
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "inspector-mode-hold-and-drag");
    assert_eq!(
        drag_hold_of(cx, ButtonId::Back),
        Some(HeldDrag::ThreeFingerSwipe),
        "Back starts on Spaces, as Mac Mouse Fix sets it up"
    );
    click_picker_control(cx, "inspector-drag-hold-two");
    assert_eq!(
        drag_hold_of(cx, ButtonId::Back),
        Some(HeldDrag::TwoFingerSwipe)
    );
    click_picker_control(cx, "inspector-mode-hold-and-drag");
    assert_eq!(
        drag_hold_of(cx, ButtonId::Back),
        Some(HeldDrag::TwoFingerSwipe),
        "picking the current mode keeps the chosen swipe"
    );

    click_picker_control(cx, "inspector-mode-scroll-sideways");
    assert!(holds_the_wheel(cx, ButtonId::Back));
    assert_eq!(drag_hold_of(cx, ButtonId::Back), None);
    assert!(
        cx.debug_bounds("inspector-drag-hold-two").is_none(),
        "the swipe choice belongs to hold and drag only"
    );

    click_picker_control(cx, "inspector-mode-single");
    assert!(!holds_the_wheel(cx, ButtonId::Back));
    cx.update(|_, cx| {
        let state = AppState::try_read(cx).expect("state is installed");
        assert_eq!(
            state.button_bindings().get(&ButtonId::Back),
            Some(&Action::Copy),
            "every move keeps the click action"
        );
    });
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// An app profile edits the gesture map it inherits in place: a direction
/// edit gives the app its own map, a single action stashes that map, gestures
/// bring it back, and the default profile's map never changes.
#[gpui::test]
fn an_app_profile_edits_its_own_gestures_without_changing_the_default(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let key = ConfigKey::legacy_model(crate::state::tests::KNOWN_MOUSE_KEY);
    let mut config = Config::default();
    config.edit_device(&key, |device| {
        device.set_gesture_mode(ButtonId::Back, true);
        device.set_gesture_direction(ButtonId::Back, GestureDirection::Up, Action::Copy);
    });
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    let map = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            AppState::try_read(cx)
                .unwrap()
                .gesture_bindings()
                .get(&ButtonId::Back)
                .cloned()
        })
    };
    let up = |cx: &mut VisualTestContext| map(cx).map(|map| map[&GestureDirection::Up].clone());
    let edit = |cx: &mut VisualTestContext, app: Option<&str>| {
        let app = app.map(Into::into);
        cx.update(|_, cx| {
            AppState::apply(cx, |state| state.set_editing_app(app));
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    let original = map(cx);
    // Tall enough that the action rows below the directions need no scrolling.
    cx.simulate_resize(size(px(1200.), px(2600.)));
    edit(cx, Some("com.apple.Safari"));

    // Inherited: the gesture editor shows, with nothing to reset.
    assert!(cx.debug_bounds("inspector-direction-Up").is_some());
    assert!(cx.debug_bounds("inspector-use-default").is_none());
    assert_eq!(up(cx), Some(Action::Copy));

    click_picker_control(cx, "inspector-mode-single");
    assert_eq!(up(cx), None);
    click_picker_control(cx, "inspector-mode-gestures");
    assert_eq!(up(cx), Some(Action::Copy));

    let mut expected = map(cx).expect("the app gestures again");
    click_picker_control(cx, "inspector-direction-Up");
    click_picker_control(cx, "inspector-current-action");
    click_picker_control(cx, "inspector-gesture-action-Paste");
    expected.insert(GestureDirection::Up, Action::Paste);
    assert_eq!(map(cx), Some(expected), "only Up changes in the app");
    edit(cx, None);
    assert_eq!(map(cx), original, "Default keeps its map");

    edit(cx, Some("com.apple.Safari"));
    click_picker_control(cx, "inspector-use-default");
    assert_eq!(up(cx), Some(Action::Copy));
    assert!(cx.debug_bounds("inspector-use-default").is_none());
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The G-Shift layer shows a gesturing button as inherited from the normal
/// layer and offers no gesture controls, which would edit Default.
#[gpui::test]
fn the_gshift_layer_offers_no_gesture_controls(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::default();
    config.edit_device(
        &ConfigKey::legacy_model(crate::state::tests::KNOWN_MOUSE_KEY),
        |device| device.set_gesture_mode(ButtonId::Back, true),
    );
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    cx.update(|_, cx| {
        AppState::apply(cx, |state| state.set_binding_layer(BindingLayer::GShift));
    });
    view.update(cx, |view, _| {
        view.mode = mem::take(&mut view.mode).open_picker();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(cx.debug_bounds("inspector-mode-list").is_none());
    assert!(cx.debug_bounds("inspector-direction-Up").is_none());
    assert!(cx.debug_bounds("inspector-gesture-override-Copy").is_some());
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

fn values(widest: f32) -> ValueMetrics {
    ValueMetrics {
        fit_w: [widest, widest / 2., widest / 3.],
        chrome_w: 70.,
        line_h: 22.,
    }
}

fn assert_cards_on_the_canvas(layout: &ModelLayout) {
    let card_h = layout.card.h;
    for side in [Side::Left, Side::Right] {
        let mut ys: Vec<f32> = layout
            .labels
            .iter()
            .filter(|label| label.side == side)
            .map(|label| label.y)
            .collect();
        ys.sort_by(f32::total_cmp);
        for y in &ys {
            let top = layout.mouse_top + y - card_h / 2.;
            assert!(
                top >= -0.01 && top + card_h <= layout.canvas_h + 0.01,
                "card off the canvas: {ys:?} in {}",
                layout.canvas_h
            );
        }
        for pair in ys.windows(2) {
            assert!(pair[1] - pair[0] >= card_h - 0.01, "cards overlap: {ys:?}");
        }
    }
}

/// The smallest window with cards shrinks a G502's fallback model by its width
/// to about 315 px, short of what its nine cards on one side need. Two-line
/// cards would not fit at all.
#[test]
fn a_crowded_side_keeps_every_card_on_the_canvas() {
    let room = size(416., 526.);
    let g502 = GamingLayout::for_model_key("0407f");
    for widest in [80., 400.] {
        let layout = model_layout(None, g502, room, 960., false, values(widest));
        assert_eq!(layout.labels.len(), 9);
        assert_eq!(layout.card.value_lines, 1);
        assert!(layout.mouse_h < 9. * LABEL_H, "model {}", layout.mouse_h);
        assert!(layout.canvas_h <= room.height + 0.01);
        assert_cards_on_the_canvas(&layout);
    }
}

/// The cards keep their height, so they must be placed at the scaled size, not
/// scaled after.
#[test]
fn a_shrunk_fallback_model_keeps_its_cards_apart() {
    let target_h = MOUSE_MODEL_SIZE.1 * 0.776;
    let layout = model_layout(
        None,
        None,
        size(MODEL_CONTENT_MAX_W, target_h),
        1200.,
        false,
        values(80.),
    );
    assert!((layout.mouse_h - target_h).abs() < 0.01);
    assert_cards_on_the_canvas(&layout);
}

/// The canvas area of the default 1256 × 664 window, and the widest English
/// default value there: "Forward (Button 5)" in the Linux UI font. Fixed
/// 156 px cards cut every one of the MX Master's values off, and a model
/// sized from the viewport ran past the area's bottom edge.
const DEFAULT_ROOM: Size<f32> = Size {
    width: 728.,
    height: 482.,
};
const WIDEST_ENGLISH_VALUE: f32 = 143.;

#[test]
fn english_values_fit_on_one_line_beside_a_model_that_fits_the_room() {
    let layout = model_layout(
        None,
        None,
        DEFAULT_ROOM,
        1256.,
        true,
        values(WIDEST_ENGLISH_VALUE),
    );
    assert_eq!(layout.labels.len(), 6);
    assert!(layout.labels.iter().any(|label| label.side == Side::Left));
    assert!(layout.labels.iter().any(|label| label.side == Side::Right));
    assert_eq!(layout.card.value_lines, 1);
    assert!(
        layout.card.w - 70. >= WIDEST_ENGLISH_VALUE,
        "card {} is too narrow for the value",
        layout.card.w
    );
    assert!(
        layout.canvas_w <= DEFAULT_ROOM.width + 0.01,
        "{}",
        layout.canvas_w
    );
    assert!(
        layout.canvas_h <= DEFAULT_ROOM.height + 0.01,
        "{}",
        layout.canvas_h
    );
    assert_cards_on_the_canvas(&layout);
}

/// The value stands for "DPI-Voreinstellungen durchschalten" in German.
#[test]
fn a_value_too_long_for_the_widest_card_wraps_to_two_lines() {
    let layout = model_layout(None, None, DEFAULT_ROOM, 1256., true, values(267.));
    let two_sided_w = (DEFAULT_ROOM.width - MODEL_MIN_IMAGE_W) / 2. - SIDE_GAP;
    assert!(
        (layout.card.w - two_sided_w).abs() < 0.01,
        "{}",
        layout.card.w
    );
    assert_eq!(layout.card.value_lines, 2);
    assert!((layout.card.h - (LABEL_H + 22.)).abs() < 0.01);
    assert!(layout.labels.iter().any(|label| label.side == Side::Right));
    assert!(
        layout.canvas_w <= DEFAULT_ROOM.width + 0.01,
        "{}",
        layout.canvas_w
    );
    assert!(
        layout.canvas_h <= DEFAULT_ROOM.height + 0.01,
        "{}",
        layout.canvas_h
    );
    assert_cards_on_the_canvas(&layout);
}

/// The MX Master's thumb wheel is on the desktop preset: "Предыдущий /
/// следующий рабочий стол" is the longest value its controls show in any
/// shipped catalog.
#[gpui::test]
fn the_longest_translated_value_wraps_to_three_lines(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("ru");
    let longest = tr!("pointer.previous_next_desktop");
    let shown = [
        tr!("actions.middle_click"),
        tr!("actions.back_button_4"),
        tr!("actions.forward_button_5"),
        tr!("pointer.cycle_dpi_presets"),
        tr!("actions.five_directions"),
        longest.clone(),
    ];
    let cx = cx.add_empty_window();
    let (layout, lines_needed) = cx.update(|window, _| {
        let values = ValueMetrics::measure(shown, window);
        let layout = model_layout(None, None, DEFAULT_ROOM, 1256., true, values);
        let wrapped = window
            .text_system()
            .shape_text(
                longest.clone(),
                px(15.),
                &[window.text_style().to_run(longest.len())],
                Some(px(layout.card.w - values.chrome_w)),
                None,
            )
            .expect("the value shapes");
        let lines: usize = wrapped
            .iter()
            .map(|line| line.wrap_boundaries().len() + 1)
            .sum();
        (layout, lines)
    });
    rust_i18n::set_locale("en");

    assert_eq!(lines_needed, 3, "the value no longer needs a third line");
    assert_eq!(layout.card.value_lines, 3, "{:?}", layout.card);
    assert_eq!(layout.labels.len(), 6);
    assert!(
        layout.canvas_h <= DEFAULT_ROOM.height + 0.01,
        "{}",
        layout.canvas_h
    );
    assert_cards_on_the_canvas(&layout);
}

/// As tall as the app's header, profile bar and status line together are.
struct UnderChrome {
    model: Entity<MouseModelView>,
}

impl Render for UnderChrome {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .size_full()
            .child(div().flex_none().h(px(220.)))
            .child(self.model.clone())
    }
}

#[gpui::test]
fn the_model_and_full_values_fit_the_canvas_area_below_the_chrome(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(|window, cx| UnderChrome {
        model: cx.new(|cx| MouseModelView::new(window, cx)),
    });
    cx.simulate_resize(size(px(1256.), px(664.)));
    // The first frame measures the canvas area; the second lays out in it.
    for _ in 0..2 {
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    let room = cx
        .debug_bounds("mouse-canvas-room")
        .expect("the canvas area renders");
    let canvas = cx
        .debug_bounds("mouse-canvas")
        .expect("the model canvas renders");
    assert!(
        canvas.top() >= room.top() - px(0.5) && canvas.bottom() <= room.bottom() + px(0.5),
        "canvas {canvas:?} runs past the area {room:?}"
    );
    for (selector, value) in [
        ("label-value-text-Button(Forward)", "Forward (Button 5)"),
        ("label-value-text-Button(Back)", "Back (Button 4)"),
        ("label-value-text-Button(MiddleClick)", "Middle Click"),
    ] {
        let shown = cx.debug_bounds(selector).expect(selector);
        let full = cx.update(|window, _| {
            use crate::ui::theme::Typography as _;
            use gpui::{Refineable as _, Styled as _};
            // The value row is body text, so the one-line width has to be
            // measured in that style rather than the window default.
            let mut style = window.text_style();
            style.refine(gpui::div().text_body().text_style());
            let font_size = style.font_size.to_pixels(window.rem_size());
            window
                .text_system()
                .shape_line(value.into(), font_size, &[style.to_run(value.len())], None)
                .width
        });
        assert!(
            shown.size.width >= full - px(0.5) && shown.size.height < px(30.),
            "{value}: shown in {shown:?}, needs {full:?} on one line"
        );
    }

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

fn thumbwheel_view(
    cx: &mut TestAppContext,
    config: Config,
    window: gpui::Size<gpui::Pixels>,
) -> (Entity<MouseModelView>, &mut VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let inventory = crate::state::tests::direct_inventory([0xa3, 0x93, 0xca, 0xe0].into());
        let state = cx.new(|_| {
            AppState::new(Sources {
                inventories: &[inventory],
                ..Sources::in_memory(config, &resolver, commands)
            })
        });
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(window);
    view.update(cx, |view, _| {
        view.select(MouseControlId::ThumbwheelRotation);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    (view, cx)
}

fn thumbwheel_binding(cx: &mut VisualTestContext, button: ButtonId) -> Option<Action> {
    cx.update(|_, cx| {
        AppState::try_read(cx)
            .expect("state is installed")
            .button_bindings()
            .get(&button)
            .cloned()
    })
}

fn pick_copy_for(cx: &mut VisualTestContext, direction: &'static str) {
    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    click_picker_control(cx, direction);
    click_picker_control(cx, "inspector-thumbwheel-action-Copy");
}

#[gpui::test]
fn thumbwheel_custom_picker_commits_selected_direction(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    // Tall enough for the presets, the Custom section and the Copy row.
    let (view, cx) = thumbwheel_view(cx, Config::default(), size(px(1200.), px(4000.)));
    let up = thumbwheel_binding(cx, ButtonId::ThumbwheelScrollUp);

    pick_copy_for(cx, "inspector-thumbwheel-direction-down");
    view.read_with(cx, |view, _| assert!(!picker_open(view)));
    assert_eq!(
        thumbwheel_binding(cx, ButtonId::ThumbwheelScrollDown),
        Some(Action::Copy)
    );
    assert_eq!(
        thumbwheel_binding(cx, ButtonId::ThumbwheelScrollUp),
        up,
        "the other direction keeps its action"
    );

    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_editing_app(Some("com.apple.Safari".into()))
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    pick_copy_for(cx, "inspector-thumbwheel-direction-up");
    cx.update(|_, cx| {
        let state = AppState::try_read(cx).expect("state is installed");
        let overrides = state
            .editing_app_overrides()
            .expect("the app profile is open");
        assert_eq!(
            overrides.get(&ButtonId::ThumbwheelScrollUp),
            Some(&Binding::Single(Action::Copy))
        );
        assert!(
            !overrides.contains_key(&ButtonId::ThumbwheelScrollDown),
            "the other direction keeps inheriting the default profile"
        );
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A wheel turn fires its action once.
#[gpui::test]
fn thumbwheel_picker_excludes_held_actions(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = thumbwheel_view(cx, Config::default(), size(px(1200.), px(1000.)));

    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    assert!(
        cx.debug_bounds("inspector-thumbwheel-action-Copy")
            .is_some()
    );
    assert!(
        cx.debug_bounds("inspector-thumbwheel-action-DpiShift")
            .is_none()
    );
    assert!(
        cx.debug_bounds("inspector-thumbwheel-action-shortcut-hold")
            .is_none()
    );

    view.update(cx, |view, _| {
        view.close_action_picker();
        view.select(MouseControlId::Button(ButtonId::Forward));
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "inspector-current-action");
    assert!(cx.debug_bounds("inspector-action-DpiShift").is_some());
    assert!(cx.debug_bounds("inspector-action-shortcut-hold").is_some());

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The main window's minimum size at the 125% interface scale.
#[gpui::test]
fn thumbwheel_picker_reaches_its_last_action_in_a_scaled_minimum_window(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = thumbwheel_view(cx, Config::default(), size(px(720.), px(680.)));
    cx.update(|window, cx| {
        crate::ui::theme::apply_scale(window, openlogi_core::config::UiScale::ExtraLarge);
        window.draw(cx).clear(cx);
    });
    click_picker_control(cx, "inspector-current-thumbwheel-preset");

    let last = crate::features::binding_editor::grouped_catalog()
        .into_iter()
        .rev()
        .find_map(|(_, actions)| actions.into_iter().rev().find(|action| !action.is_held()))
        .expect("the catalog has actions");
    // `debug_bounds` takes a static selector.
    let selector: &'static str =
        Box::leak(format!("inspector-thumbwheel-action-{last:?}").into_boxed_str());
    let scroll = cx
        .debug_bounds("binding-inspector")
        .expect("the inspector renders");
    let window_h = px(680.);
    for _ in 0..200 {
        let row = cx
            .debug_bounds(selector)
            .expect("the last action row renders");
        if row.bottom() <= window_h {
            break;
        }
        cx.simulate_event(gpui::ScrollEvent {
            position: scroll.center(),
            delta: gpui::ScrollDelta::Pixels(gpui::point(px(0.), px(-120.))),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
    let row = cx
        .debug_bounds(selector)
        .expect("the last action row renders");
    assert!(
        row.top() >= px(0.) && row.bottom() <= window_h,
        "the last action {selector} at {row:?} must scroll into the {window_h:?} window"
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[test]
fn a_drag_hold_callout_names_its_swipe_like_a_gesture_callout() {
    use openlogi_core::binding::HeldDrag;

    let _locale = LOCALE_LOCK.lock().unwrap();
    let bindings = BTreeMap::from([(ButtonId::Back, Action::Paste)]);
    let drags = BTreeMap::from([(ButtonId::Back, HeldDrag::ThreeFingerSwipe)]);
    let back = MouseControlId::Button(ButtonId::Back);

    let label = super::labels::binding_label_for_control(back, &bindings, &[], &drags);
    assert_eq!(label.text, tr!("actions.drag_swipe_spaces"));

    // Without a drag hold the callout shows the click action.
    let plain = super::labels::binding_label_for_control(back, &bindings, &[], &BTreeMap::new());
    assert_eq!(
        plain.text,
        crate::ui::action::localized_action_label(&Action::Paste)
    );
}

#[test]
fn drag_hold_callout_app_override() {
    use openlogi_core::binding::{GestureDirection, HeldDrag};

    let _locale = LOCALE_LOCK.lock().unwrap();
    let no_gestures: BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>> = BTreeMap::new();
    let drags = BTreeMap::from([
        (ButtonId::Back, HeldDrag::ThreeFingerSwipe),
        (ButtonId::Forward, HeldDrag::TwoFingerSwipe),
    ]);
    // The app maps Back to Copy and leaves Forward to the global profile.
    let app_bindings = BTreeMap::from([(ButtonId::Back, Action::Copy)]);
    let overrides = BTreeMap::from([(ButtonId::Back, Binding::Single(Action::Copy))]);
    let label = |button, editing_app| {
        let (gestures, shown) = super::labels::callout_held_modes(
            &no_gestures,
            &drags,
            editing_app,
            BindingLayer::Normal,
            Some(&overrides),
        );
        super::labels::binding_label_for_control(
            MouseControlId::Button(button),
            &app_bindings,
            &gestures,
            &shown,
        )
        .text
    };

    assert_eq!(
        label(ButtonId::Back, true),
        crate::ui::action::localized_action_label(&Action::Copy),
        "an overridden button shows the app's action"
    );
    assert_eq!(
        label(ButtonId::Forward, true),
        tr!("actions.drag_swipe_pages"),
        "an inherited button still shows its swipe"
    );
    assert_eq!(
        label(ButtonId::Back, false),
        tr!("actions.drag_swipe_spaces"),
        "the global profile shows the swipe"
    );
}
