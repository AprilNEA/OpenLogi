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
            cx.new(|_| AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands)));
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

/// The open picker's drafts; panics while the picker is closed.
fn picker_drafts(view: &MouseModelView) -> PickerDrafts {
    *view.mode.drafts().expect("the picker is open")
}

fn click_picker_control(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Press `key` with Cmd+Shift held, in the order GPUI's platforms report a
/// shifted digit or symbol: a modifier change that holds Shift, then the
/// shifted character without Shift (#2121).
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

    // Selectors are `label-card-{MouseControlId:?}` / `label-value-row-{MouseControlId:?}`.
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
/// until its five cards no longer fit beside it. The canvas grows to hold the
/// ones that reach past the model, rather than leaving them over its edge
/// where the clipped tab can cut them off.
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

/// #2117: Record fills the custom shortcut field from the next key press, and
/// Add commits the field as before.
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

    // #2121: Cmd+Shift+] arrives as Cmd+`}`. Record refuses it and leaves
    // the field as it was.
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

/// Two mice, with the mouse view recording Forward's custom shortcut, and
/// the count of Cmd+W presses that reach `CloseProbe`, bound app-wide as the
/// app binds closing the window: the chord a recording that outlived its
/// picker would swallow. Callers hold `LOCALE_LOCK` in English.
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
        let mut other = crate::state::tests::direct_inventory([0x11, 0x22, 0x33, 0x44]);
        other.receiver.product_id = 0xb037;
        let mice = [
            crate::state::tests::direct_inventory([0xa3, 0x93, 0xca, 0xe0]),
            other,
        ];
        let state = cx.new(|_| {
            AppState::new(Sources {
                inventories: &mice,
                ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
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

/// Switching devices ends the editor's mode, a recording included. The
/// other mouse has a Forward button too, so a recording that survived would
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

/// Closing the picker, as picking an action or resetting the button does,
/// ends its recording rather than leaving it to intercept key presses.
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

/// #2122: a mouse button can be bound to a shell command from the picker, the
/// way the Actions Ring and keyboard editors already allow.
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
                wheel_hold: &BTreeSet::new(),
                editing_app: None,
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
                macro_editor: None,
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

/// Installs the known mouse, with or without raw wheel on Back/Forward, and
/// opens the mouse view on it with `button` selected. Callers hold
/// `LOCALE_LOCK` in English: a locale change from another test between a
/// click's mouse-down redraw and its mouse-up reflows the inspector, and the
/// release then misses the switch.
fn wheel_hold_view(
    cx: &mut TestAppContext,
    raw_wheel: bool,
    config: Config,
    button: ButtonId,
) -> (Entity<MouseModelView>, &mut VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut inventory = crate::state::tests::direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
        inventory.paired[0]
            .capabilities
            .as_mut()
            .expect("the fixture mouse has capabilities")
            .virtual_thumbwheel = raw_wheel;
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

#[gpui::test]
fn the_wheel_hold_switch_turns_holding_back_into_sideways_scrolling(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = wheel_hold_view(cx, true, Config::ephemeral(), ButtonId::Back);
    assert!(
        cx.debug_bounds("inspector-wheel-hold-row").is_some(),
        "Back offers the switch on a mouse that reports raw wheel"
    );
    assert!(!holds_the_wheel(cx, ButtonId::Back));

    click_picker_control(cx, "inspector-wheel-hold-row-control");
    assert!(holds_the_wheel(cx, ButtonId::Back));

    click_picker_control(cx, "inspector-wheel-hold-row-control");
    assert!(!holds_the_wheel(cx, ButtonId::Back));

    view.update(cx, |view, _| {
        view.select(MouseControlId::Button(ButtonId::MiddleClick));
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("inspector-wheel-hold-row").is_none(),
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
    let (view, cx) = wheel_hold_view(cx, false, Config::ephemeral(), ButtonId::Forward);
    assert!(
        cx.debug_bounds("inspector-wheel-hold-row").is_none(),
        "no switch where holding cannot scroll"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn a_carried_over_wheel_hold_can_still_be_turned_off(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::ephemeral();
    config.set_wheel_hold(
        crate::state::tests::KNOWN_MOUSE_KEY,
        ButtonId::Forward,
        true,
    );
    let (view, cx) = wheel_hold_view(cx, false, config, ButtonId::Forward);
    assert!(
        cx.debug_bounds("inspector-wheel-hold-row").is_some(),
        "a setting from another mouse stays visible so it can be turned off"
    );

    click_picker_control(cx, "inspector-wheel-hold-row-control");

    assert!(!holds_the_wheel(cx, ButtonId::Forward));
    assert!(
        cx.debug_bounds("inspector-wheel-hold-row").is_none(),
        "once off, it cannot be turned back on here"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn an_app_profile_explains_that_an_action_replaces_wheel_hold(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::ephemeral();
    config.set_wheel_hold(crate::state::tests::KNOWN_MOUSE_KEY, ButtonId::Back, true);
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    assert!(cx.debug_bounds("inspector-wheel-hold-app-note").is_none());

    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_editing_app(Some("com.apple.Safari".into()))
        });
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        cx.debug_bounds("inspector-wheel-hold-row").is_none(),
        "the switch is device-wide, so an app profile does not show it"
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
    let mut config = Config::ephemeral();
    config.set_gesture_mode(crate::state::tests::KNOWN_MOUSE_KEY, ButtonId::Back, true);
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    view.update(cx, |view, _| {
        view.select_gesture_direction(GestureDirection::Up);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(in_gesture_mode(cx, ButtonId::Back));
    assert!(
        cx.debug_bounds("inspector-wheel-hold-row").is_some(),
        "the gesture inspector offers the switch too"
    );

    click_picker_control(cx, "inspector-wheel-hold-row-control");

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
        cx.debug_bounds("inspector-wheel-hold-row").is_some(),
        "the single-action inspector shows the switch, now on"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn a_gesture_button_without_raw_wheel_offers_no_wheel_hold(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::ephemeral();
    config.set_gesture_mode(
        crate::state::tests::KNOWN_MOUSE_KEY,
        ButtonId::Forward,
        true,
    );
    let (view, cx) = wheel_hold_view(cx, false, config, ButtonId::Forward);
    assert!(in_gesture_mode(cx, ButtonId::Forward));
    assert!(
        cx.debug_bounds("inspector-wheel-hold-row").is_none(),
        "no switch where holding cannot scroll"
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// An app profile replaces a gesture button's gestures with a button binding,
/// which gets a release, so its picker offers the held actions too.
#[gpui::test]
fn an_inherited_gesture_button_offers_the_held_actions(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::ephemeral();
    config.set_gesture_mode(crate::state::tests::KNOWN_MOUSE_KEY, ButtonId::Back, true);
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_editing_app(Some("com.apple.Safari".into()))
        });
    });
    view.update(cx, |view, _| {
        view.mode = mem::take(&mut view.mode).open_picker();
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(cx.debug_bounds("inspector-gesture-override-Copy").is_some());
    assert!(
        cx.debug_bounds("inspector-gesture-override-DpiShift")
            .is_some()
    );
    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// Card metrics for values whose widest measures `widest` on one line and
/// splits evenly onto more, with the card chrome and line height the default
/// rem size gives.
fn values(widest: f32) -> ValueMetrics {
    ValueMetrics {
        fit_w: [widest, widest / 2., widest / 3.],
        chrome_w: 70.,
        line_h: 22.,
    }
}

/// Every card sits inside the canvas, apart from its neighbours.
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

/// The smallest window with cards shrinks a G502's fallback model by its
/// width to about 315 px, short of what its nine cards on one side need.
/// They reach past the model into the tab's height, closing their gaps,
/// instead of running off the canvas. Two-line cards would not fit at all,
/// so a value too long for its card keeps one line.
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

/// The fallback silhouette shrinks on a small window, but its cards keep
/// their height, so they must be placed at the scaled size, not scaled after.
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

/// A value no card is wide enough for — "DPI-Voreinstellungen
/// durchschalten" in German — wraps onto a second line in the widest card
/// the room allows, and the taller cards still fit beside the model.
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

/// The MX Master's six values in Russian with its thumb wheel on the
/// desktop preset: "Предыдущий / следующий рабочий стол", the longest value
/// its controls show in any shipped catalog, wraps past two lines even in the
/// widest card the default window allows. Its card takes a third line instead
/// of cutting the value off, and the taller cards still fit beside the model.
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
        // How the value text wraps the longest value at the card's width.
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

/// The mouse view below chrome taller than the fixed reserve it used to
/// assume, as the app's header, profile bar and status line together are.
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

/// The mouse view with the fixture mouse and `config`, the thumb wheel
/// selected and its picker closed, at `window` size.
fn thumbwheel_view(
    cx: &mut TestAppContext,
    config: Config,
    window: gpui::Size<gpui::Pixels>,
) -> (Entity<MouseModelView>, &mut VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let inventory = crate::state::tests::direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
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

/// Pick Copy for `direction` through the Custom section, the way the user
/// does: open the picker from the card, choose the direction, click the row.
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
    let (view, cx) = thumbwheel_view(cx, Config::ephemeral(), size(px(1200.), px(4000.)));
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

    // An app profile takes the pick as its own override of that direction.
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
            Some(&Action::Copy)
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

/// A wheel turn fires its action once, so the wheel's picker leaves out the
/// actions that last as long as a press, and the shortcut editor's Hold mode.
#[gpui::test]
fn thumbwheel_picker_excludes_held_actions(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = thumbwheel_view(cx, Config::ephemeral(), size(px(1200.), px(1000.)));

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

    // A button's picker still offers both.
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

/// At the main window's minimum size and the 125% interface scale, the
/// inspector scrolls far enough to show the wheel picker's last action.
#[gpui::test]
fn thumbwheel_picker_reaches_its_last_action_in_a_scaled_minimum_window(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = thumbwheel_view(cx, Config::ephemeral(), size(px(720.), px(680.)));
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

fn macro_text(view: &Entity<MouseModelView>, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, cx| {
        view.macro_editor
            .read(cx)
            .key_macro()
            .map(|key_macro| key_macro.source().to_string())
    })
}

fn set_macro_text(view: &Entity<MouseModelView>, cx: &mut VisualTestContext, text: &str) {
    cx.update(|window, cx| {
        let editor = view.read(cx).macro_editor.clone();
        editor.update(cx, |editor, cx| editor.reset(text, window, cx));
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// The macro editor binds only text that parses: Add does nothing for an
/// invalid macro, binds a valid one, and reopening the picker loads the bound
/// macro for editing.
#[gpui::test]
fn macro_editor_binds_only_a_valid_macro(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1400.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");
    assert!(cx.debug_bounds("macro-editor-input").is_some());
    assert!(cx.debug_bounds("macro-editor-status").is_none());

    set_macro_text(&view, cx, "tap 4\ntap Rihgt");
    assert_eq!(macro_text(&view, cx), None);
    assert!(cx.debug_bounds("macro-editor-status").is_some());
    click_picker_control(cx, "inspector-action-macro-add");
    view.read_with(cx, |view, _| assert!(picker_open(view)));
    assert_forward_binding(cx, &default_binding(ButtonId::Forward));

    let source = "# Slot four\ntap 4\nwait 100\ntap Right x4 delay=50";
    set_macro_text(&view, cx, source);
    click_picker_control(cx, "inspector-action-macro-add");
    view.read_with(cx, |view, _| assert!(!picker_open(view)));
    assert_forward_binding(cx, &Action::Macro(source.parse().unwrap()));

    click_picker_control(cx, "inspector-current-action");
    assert_eq!(macro_text(&view, cx).as_deref(), Some(source));

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// Typing in the macro editor re-checks the text on every change.
#[gpui::test]
fn typing_in_the_macro_editor_revalidates(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1400.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");

    click_picker_control(cx, "macro-editor-input");
    cx.simulate_input("tap");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(macro_text(&view, cx), None);
    cx.simulate_input(" 4");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(macro_text(&view, cx).as_deref(), Some("tap 4"));

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// Record captures key presses and releases and writes them as macro text.
#[gpui::test]
fn recording_writes_pressed_keys_as_macro_text(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1400.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");

    click_picker_control(cx, "macro-editor-record");
    for key in ["4", "right"] {
        let keystroke = Keystroke {
            modifiers: Modifiers::default(),
            key: key.into(),
            key_char: None,
        };
        cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        // Each line shows as its key is pressed, before Stop.
        let shown = view.read_with(cx, |view, cx| view.macro_editor.read(cx).text(cx));
        let expected = if key == "4" { "tap 4" } else { "tap Right" };
        assert!(shown.contains(expected), "{shown}");
    }
    click_picker_control(cx, "macro-editor-record");

    let text = macro_text(&view, cx).expect("the recording is a valid macro");
    let recorded: openlogi_core::binding::KeyMacro = text.parse().unwrap();
    assert_eq!(recorded.timeline().edges().len(), 4, "{text}");
    assert!(
        text.contains("tap 4") && text.contains("tap Right"),
        "{text}"
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The main wheel's directions are reached from the middle button and bind
/// like a button.
#[gpui::test]
fn a_macro_binds_to_a_main_wheel_direction(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1400.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(MiddleClick)");
    click_picker_control(cx, "inspector-wheel-up");
    assert!(cx.debug_bounds("inspector-use-gestures").is_none());
    click_picker_control(cx, "inspector-current-action");
    assert!(
        cx.debug_bounds("inspector-action-shortcut-hold").is_none(),
        "a wheel notch has no release, so Hold is not offered"
    );

    set_macro_text(&view, cx, "tap PageUp");
    click_picker_control(cx, "inspector-action-macro-add");
    cx.update(|_, cx| {
        assert_eq!(
            AppState::try_read(cx)
                .unwrap()
                .button_bindings()
                .get(&ButtonId::WheelScrollUp),
            Some(&Action::Macro("tap PageUp".parse().unwrap()))
        );
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The thumb wheel's tap and each of its two directions open on their own
/// macro, and the editor follows the target when it changes.
#[gpui::test]
fn thumbwheel_macros_reopen_for_editing(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let key = crate::state::tests::KNOWN_MOUSE_KEY;
    let mut config = Config::ephemeral();
    for (button, text) in [
        (ButtonId::Thumbwheel, "tap T"),
        (ButtonId::ThumbwheelScrollUp, "tap U"),
        (ButtonId::ThumbwheelScrollDown, "tap D"),
    ] {
        let action = Action::Macro(text.parse().unwrap());
        config.set_binding(key, button, openlogi_core::binding::Binding::Single(action));
    }
    let (view, cx) = thumbwheel_view(cx, config, size(px(1200.), px(6000.)));

    click_picker_control(cx, "inspector-current-action");
    assert_eq!(macro_text(&view, cx).as_deref(), Some("tap T"));

    click_picker_control(cx, "inspector-current-thumbwheel-preset");
    assert_eq!(macro_text(&view, cx).as_deref(), Some("tap U"));
    click_picker_control(cx, "inspector-thumbwheel-direction-down");
    assert_eq!(macro_text(&view, cx).as_deref(), Some("tap D"));
    set_macro_text(&view, cx, "tap D\ntap E");
    click_picker_control(cx, "inspector-thumbwheel-direction-down");
    assert_eq!(
        macro_text(&view, cx).as_deref(),
        Some("tap D\ntap E"),
        "choosing the direction already shown keeps the draft"
    );
    click_picker_control(cx, "inspector-thumbwheel-action-macro-add");
    assert_eq!(
        thumbwheel_binding(cx, ButtonId::ThumbwheelScrollDown),
        Some(Action::Macro("tap D\ntap E".parse().unwrap()))
    );
    assert_eq!(
        macro_text(&view, cx).as_deref(),
        Some("tap T"),
        "the tap's picker, still open, has its own macro back"
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A macro drafted in one profile cannot be added to another: opening a
/// profile or the G-Shift layer closes the picker that held the draft.
#[gpui::test]
fn changing_profile_closes_the_picker_and_its_draft(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = wheel_hold_view(cx, true, Config::ephemeral(), ButtonId::Back);
    let changes: [fn(&mut AppState) -> crate::state::StateEvents; 2] = [
        |state| state.set_editing_app(Some("com.example.editor".to_string())),
        |state| state.set_binding_layer(BindingLayer::GShift),
    ];
    for change in changes {
        click_picker_control(cx, "inspector-current-action");
        set_macro_text(&view, cx, "tap A");
        view.read_with(cx, |view, _| assert!(picker_open(view)));
        cx.update(|_, cx| AppState::apply(cx, change));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        view.read_with(cx, |view, _| {
            assert!(!picker_open(view));
            assert_eq!(
                view.mode.control(),
                Some(MouseControlId::Button(ButtonId::Back)),
                "the button stays selected"
            );
        });
        assert!(cx.debug_bounds("inspector-action-macro-add").is_none());
    }

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// An application profile's picker opens on that profile's macro for the
/// button, even when the default profile has the button in gesture mode with
/// a macro of its own, and Add writes back to the application profile.
#[gpui::test]
fn app_macro_prefill_ignores_default_gestures(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let key = crate::state::tests::KNOWN_MOUSE_KEY;
    let app = r"c:\tools\editor.exe";
    let default_click = Action::Macro("tap D".parse().unwrap());
    let in_app = Action::Macro("tap A\ntap P".parse().unwrap());
    let mut config = Config::ephemeral();
    config.set_gesture_mode(key, ButtonId::Back, true);
    config.set_gesture_direction(
        key,
        ButtonId::Back,
        GestureDirection::Click,
        default_click.clone(),
    );
    config.set_per_app_binding(key, app, ButtonId::Back, Some(in_app.clone()));
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    cx.update(|_, cx| {
        AppState::apply(cx, |state| state.set_editing_app(Some(app.to_string())));
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "inspector-current-action");
    assert_eq!(macro_text(&view, cx).as_deref(), Some("tap A\ntap P"));

    click_picker_control(cx, "inspector-action-macro-add");
    cx.update(|_, cx| {
        let state = AppState::try_read(cx).unwrap();
        assert_eq!(state.button_bindings().get(&ButtonId::Back), Some(&in_app));
        assert_eq!(
            state.gesture_bindings()[&ButtonId::Back].get(&GestureDirection::Click),
            Some(&default_click)
        );
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A wheel direction's picker leaves out the actions that need to know which
/// device fired them: the hook that sees a turn cannot tell, so they would be
/// saved and never run. A button's picker still offers them.
#[gpui::test]
fn main_wheel_picker_excludes_device_required_actions(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = wheel_hold_view(cx, true, Config::ephemeral(), ButtonId::Back);
    cx.simulate_resize(size(px(1200.), px(6000.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "inspector-current-action");
    assert!(
        cx.debug_bounds("inspector-action-EasySwitchChannel1")
            .is_some(),
        "a button can switch its own device's channel"
    );
    assert!(cx.debug_bounds("inspector-action-Copy").is_some());

    click_picker_control(cx, "label-card-Button(MiddleClick)");
    click_picker_control(cx, "inspector-wheel-up");
    click_picker_control(cx, "inspector-current-action");
    assert!(cx.debug_bounds("inspector-action-Copy").is_some());
    for hidden in [
        "inspector-action-EasySwitchChannel1",
        "inspector-action-EasySwitchChannel2",
        "inspector-action-EasySwitchChannel3",
    ] {
        assert!(cx.debug_bounds(hidden).is_none(), "{hidden}");
    }

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A middle button in gesture mode still offers Wheel Up and Wheel Down: the
/// wheel's bindings are separate from the button's gestures.
#[gpui::test]
fn wheel_choices_remain_available_with_middle_gestures(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::ephemeral();
    config.set_gesture_mode(
        crate::state::tests::KNOWN_MOUSE_KEY,
        ButtonId::MiddleClick,
        true,
    );
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::MiddleClick);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(in_gesture_mode(cx, ButtonId::MiddleClick));
    assert!(
        cx.debug_bounds("inspector-use-gestures").is_none(),
        "the gesture inspector is showing, not the single-action one"
    );
    assert!(cx.debug_bounds("inspector-wheel-click").is_some());
    assert!(cx.debug_bounds("inspector-wheel-down").is_some());

    click_picker_control(cx, "inspector-wheel-up");
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.mode.selection().and_then(Selection::button),
            Some((ButtonId::WheelScrollUp, GestureDirection::Click))
        );
    });
    // And back to the button, whose gestures are untouched.
    click_picker_control(cx, "inspector-wheel-click");
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.mode
                .selection()
                .and_then(Selection::button)
                .map(|(button, _)| button),
            Some(ButtonId::MiddleClick)
        );
    });
    assert!(in_gesture_mode(cx, ButtonId::MiddleClick));

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A gesture direction's picker opens on that direction's macro, and Add
/// writes it back to the same direction: Click's macro is neither shown nor
/// overwritten.
#[gpui::test]
fn gesture_macro_prefill_matches_commit_target(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let key = crate::state::tests::KNOWN_MOUSE_KEY;
    let on_click = Action::Macro("tap C".parse().unwrap());
    let on_up = Action::Macro("tap U\ntap P".parse().unwrap());
    let mut config = Config::ephemeral();
    config.set_gesture_mode(key, ButtonId::Back, true);
    config.set_gesture_direction(
        key,
        ButtonId::Back,
        GestureDirection::Click,
        on_click.clone(),
    );
    config.set_gesture_direction(key, ButtonId::Back, GestureDirection::Up, on_up.clone());
    let (view, cx) = wheel_hold_view(cx, true, config, ButtonId::Back);
    view.update(cx, |view, _| {
        view.select_gesture_direction(GestureDirection::Up);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    click_picker_control(cx, "inspector-current-action");
    assert_eq!(macro_text(&view, cx).as_deref(), Some("tap U\ntap P"));

    click_picker_control(cx, "inspector-gesture-action-macro-add");
    cx.update(|_, cx| {
        let state = AppState::try_read(cx).unwrap();
        let directions = &state.gesture_bindings()[&ButtonId::Back];
        assert_eq!(directions.get(&GestureDirection::Up), Some(&on_up));
        assert_eq!(directions.get(&GestureDirection::Click), Some(&on_click));
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// While a recording runs the editor offers no macro, so Add cannot bind
/// the text that was there before; stopping publishes what was recorded.
#[gpui::test]
fn a_recording_cannot_be_added_until_it_stops(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1400.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");
    set_macro_text(&view, cx, "tap Z");
    assert_eq!(macro_text(&view, cx).as_deref(), Some("tap Z"));

    click_picker_control(cx, "macro-editor-record");
    let keystroke = Keystroke {
        modifiers: Modifiers::default(),
        key: "4".into(),
        key_char: None,
    };
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert_eq!(macro_text(&view, cx), None, "no draft while recording");
    let bound_before = cx.update(|_, cx| {
        AppState::try_read(cx)
            .unwrap()
            .button_bindings()
            .get(&ButtonId::Forward)
            .cloned()
    });
    // Add is disabled; a click on it must not bind the old `tap Z`.
    click_picker_control(cx, "inspector-action-macro-add");
    let bound_after = cx.update(|_, cx| {
        AppState::try_read(cx)
            .unwrap()
            .button_bindings()
            .get(&ButtonId::Forward)
            .cloned()
    });
    assert_eq!(bound_after, bound_before);
    assert_ne!(bound_after, Some(Action::Macro("tap Z".parse().unwrap())));

    // A click on the disabled button may or may not have moved focus off
    // the recorder; stop the recording if it is still running.
    if view.read_with(cx, |view, cx| view.macro_editor.read(cx).is_recording()) {
        click_picker_control(cx, "macro-editor-record");
    }
    let recorded = macro_text(&view, cx).expect("stopping publishes the recording");
    assert!(recorded.contains("tap 4"), "{recorded}");

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A saved macro is listed in the picker and binds by name, so the binding
/// follows later edits to the library.
#[gpui::test]
fn a_saved_macro_binds_by_name(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    cx.update(|cx| {
        AppState::update(cx, |state, _| {
            let (_, saved) = state.commit_macro_save(None, "Greet", "tap H".parse().unwrap());
            saved.unwrap();
        });
    });
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1400.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");
    assert!(cx.debug_bounds("inspector-action-macro-library").is_some());

    click_picker_control(cx, "inspector-action-SavedMacro(\"Greet\")");
    cx.update(|_, cx| {
        assert_eq!(
            AppState::try_read(cx)
                .unwrap()
                .button_bindings()
                .get(&ButtonId::Forward),
            Some(&Action::SavedMacro("Greet".into()))
        );
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A modifier held around a key records as `down` / `up` lines around the
/// key's tap.
#[gpui::test]
fn recording_keeps_a_modifier_held_across_a_key(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1400.)));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(Forward)");
    click_picker_control(cx, "inspector-current-action");

    click_picker_control(cx, "macro-editor-record");
    let shift = Modifiers {
        shift: true,
        ..Modifiers::default()
    };
    cx.simulate_modifiers_change(shift);
    let keystroke = Keystroke {
        modifiers: shift,
        key: "a".into(),
        key_char: None,
    };
    cx.simulate_event(KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.simulate_modifiers_change(Modifiers::default());
    click_picker_control(cx, "macro-editor-record");

    let text = macro_text(&view, cx).expect("the recording is a valid macro");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines[0].starts_with("down Shift"), "{text}");
    assert!(lines[1].starts_with("tap A"), "{text}");
    assert!(lines[2].starts_with("up Shift"), "{text}");

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A bound wheel direction offers its way back to scrolling, and taking it
/// stores the direction's own scroll, which the agent leaves to the system.
#[gpui::test]
fn a_bound_wheel_direction_can_go_back_to_scrolling(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    install_app_state(cx);
    let (view, cx) = cx.add_window_view(MouseModelView::new);
    cx.simulate_resize(size(px(1200.), px(1400.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    click_picker_control(cx, "label-card-Button(MiddleClick)");
    click_picker_control(cx, "inspector-wheel-down");
    assert!(cx.debug_bounds("inspector-wheel-use-scrolling").is_none());

    click_picker_control(cx, "inspector-current-action");
    set_macro_text(&view, cx, "tap PageDown");
    click_picker_control(cx, "inspector-action-macro-add");
    click_picker_control(cx, "inspector-wheel-use-scrolling");
    cx.update(|_, cx| {
        assert_eq!(
            AppState::try_read(cx)
                .unwrap()
                .button_bindings()
                .get(&ButtonId::WheelScrollDown),
            Some(&Action::ScrollDown)
        );
    });
    assert!(cx.debug_bounds("inspector-wheel-use-scrolling").is_none());

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}
