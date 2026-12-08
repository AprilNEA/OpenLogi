#[cfg(target_os = "windows")]
use gpui::{Bounds, ScrollDelta, ScrollEvent, point};
use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use openlogi_core::binding::{Action, Binding};
#[cfg(target_os = "windows")]
use openlogi_core::config::UiScale;
use openlogi_core::config::{Config, DeviceConfig, LinkConfig, LinkOverrides};
use openlogi_core::device::{Capabilities, DeviceKind};

use super::*;
use crate::services::assets::AssetResolver;
use crate::services::i18n::LOCALE_LOCK;
use crate::state::Sources;
#[cfg(target_os = "windows")]
use crate::windows::{WindowRegistry, settings};

const MOUSE: &str = "unit:6be9d300";
const LINK: &str = "direct:046d:b042";

/// A mouse with a haptic panel and reprogrammable controls.
fn haptic_mouse() -> Capabilities {
    Capabilities {
        pointer: true,
        buttons: true,
        haptic_panel: true,
        ..Capabilities::default()
    }
}

fn app(exe: &str, chord: &str, focus: bool) -> DictationApp {
    DictationApp {
        exe: exe.into(),
        shortcut: chord.parse().unwrap(),
        focus,
    }
}

fn configured() -> DictationToggle {
    DictationToggle {
        enabled: true,
        button: ButtonId::HapticPanel,
        apps: vec![
            app("claude.exe", "Ctrl+D", true),
            app("handy.exe", "Ctrl+Space", false),
        ],
        previous: Vec::new(),
    }
}

/// Install an `AppState` with `toggle` saved, `edit` applied, and a device of
/// `kind` with `capabilities` (`None`: not known yet) selected.
fn install(
    toggle: Option<DictationToggle>,
    edit: impl FnOnce(&mut Config),
    kind: DeviceKind,
    capabilities: Option<Capabilities>,
    cx: &mut TestAppContext,
) {
    rust_i18n::set_locale("en");
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::register_builtin_themes(cx);
        let mut config = Config::ephemeral();
        let mut device = DeviceConfig::default();
        device.links.insert(
            LINK.into(),
            LinkConfig {
                capabilities,
                overrides: LinkOverrides::default(),
            },
        );
        config.devices.insert(MOUSE.into(), device);
        config.app_settings.dictation_toggle = toggle;
        edit(&mut config);
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let mut state = AppState::new(Sources::in_memory(config, &resolver, commands));
        state.set_current_device_for_test(MOUSE, LINK, kind, capabilities);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
}

/// The card alone in a window, with `toggle` saved and a haptic mouse
/// selected.
fn card(
    toggle: Option<DictationToggle>,
    edit: impl FnOnce(&mut Config),
    cx: &mut TestAppContext,
) -> (Entity<DictationPanel>, &mut VisualTestContext) {
    install(toggle, edit, DeviceKind::Mouse, Some(haptic_mouse()), cx);
    let (view, cx) = cx.add_window_view(DictationPanel::new);
    cx.simulate_resize(size(px(650.), px(1600.)));
    draw(cx);
    (view, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn click(cx: &mut VisualTestContext, selector: &str) {
    let bounds = cx
        .debug_bounds(Box::leak(selector.to_owned().into_boxed_str()))
        .unwrap_or_else(|| panic!("{selector} renders"));
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw(cx);
}

fn saved(cx: &mut VisualTestContext) -> Option<DictationToggle> {
    cx.update(|_, cx| {
        AppState::try_read(cx)
            .unwrap()
            .app_settings()
            .dictation_toggle
            .clone()
    })
}

/// Make `apps` (path, name) the recently seen applications, which the Add
/// app picker offers first.
#[cfg(target_os = "windows")]
fn seen(cx: &mut VisualTestContext, apps: &[(&str, &str)]) {
    let recent = apps
        .iter()
        .map(|(id, name)| openlogi_core::app::ForegroundApp {
            id: (*id).into(),
            display_name: (*name).into(),
        })
        .collect();
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_foreground(openlogi_ipc::ForegroundApps {
                current: None,
                recent,
            })
        });
    });
    draw(cx);
}

/// Pick the application at `path` from the Add app picker, as the user does.
#[cfg(target_os = "windows")]
fn pick(cx: &mut VisualTestContext, path: &str) {
    click(cx, "dictation:add-app");
    // The popover anchors on one frame and paints on the next.
    draw(cx);
    draw(cx);
    click(cx, &format!("dictation:app:{path}"));
    draw(cx);
}

#[gpui::test]
fn the_switch_turns_the_toggle_off_and_keeps_the_rest(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(Some(configured()), |_| {}, cx);
    click(cx, "dictation-toggle-control");
    assert_eq!(
        saved(cx),
        Some(DictationToggle {
            enabled: false,
            ..configured()
        })
    );
}

#[gpui::test]
fn the_switch_does_nothing_while_no_application_is_listed(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(None, |_| {}, cx);
    click(cx, "dictation-toggle-control");
    assert_eq!(saved(cx), None);
}

#[gpui::test]
fn only_the_buttons_the_mouse_has_are_offered(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let plain = Capabilities {
        pointer: true,
        ..Capabilities::default()
    };
    // The saved toggle is on the haptic panel, which this mouse lacks.
    install(
        Some(configured()),
        |_| {},
        DeviceKind::Mouse,
        Some(plain),
        cx,
    );
    let (view, cx) = cx.add_window_view(DictationPanel::new);
    draw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.offered,
            [ButtonId::MiddleClick, ButtonId::Back, ButtonId::Forward]
        );
    });
}

#[gpui::test]
fn a_mouse_not_measured_yet_gets_no_buttons_and_no_editing(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    install(Some(configured()), |_| {}, DeviceKind::Mouse, None, cx);
    let (view, cx) = cx.add_window_view(DictationPanel::new);
    draw(cx);
    view.read_with(cx, |view, _| assert!(view.offered.is_empty()));
    click(cx, "dictation-remove-handy.exe");
    assert_eq!(saved(cx), Some(configured()), "the card is locked");
}

#[gpui::test]
fn a_camera_gets_no_buttons(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    install(
        Some(configured()),
        |_| {},
        DeviceKind::Camera,
        Some(Capabilities::default()),
        cx,
    );
    let (view, cx) = cx.add_window_view(DictationPanel::new);
    draw(cx);
    view.read_with(cx, |view, _| assert!(view.offered.is_empty()));
}

#[gpui::test]
fn a_keyboard_gets_no_buttons_and_no_editing(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    install(
        Some(configured()),
        |_| {},
        DeviceKind::Keyboard,
        Some(Capabilities {
            buttons: true,
            ..Capabilities::default()
        }),
        cx,
    );
    let (view, cx) = cx.add_window_view(DictationPanel::new);
    draw(cx);
    view.read_with(cx, |view, _| assert!(view.offered.is_empty()));
    click(cx, "dictation-remove-handy.exe");
    assert_eq!(saved(cx), Some(configured()), "the card is locked");
    cx.update(|_, cx| {
        view.update(cx, |view, cx| view.edit(cx, |toggle| toggle.apps.clear()));
    });
    draw(cx);
    assert_eq!(
        saved(cx),
        Some(configured()),
        "nothing is saved on a device without a button to offer"
    );
}

/// Select the device `key`, of `kind` with `capabilities`.
fn select(
    cx: &mut VisualTestContext,
    key: &str,
    kind: DeviceKind,
    capabilities: Option<Capabilities>,
) {
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_current_device_for_test(key, LINK, kind, capabilities);
            StateEvent::InventoryChanged.into()
        });
    });
    draw(cx);
}

#[gpui::test]
fn dictation_supported_button_boundary(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (view, cx) = card(Some(configured()), |_| {}, cx);
    let os_hook = [ButtonId::MiddleClick, ButtonId::Back, ButtonId::Forward];
    let cases: [(DeviceKind, Option<Capabilities>, &[ButtonId]); 5] = [
        // Not measured yet: nothing, whatever the kind says.
        (DeviceKind::Mouse, None, &[]),
        // Reprogrammable controls but no pointer sensor: a mouse by name only.
        (
            DeviceKind::Mouse,
            Some(Capabilities {
                buttons: true,
                ..Capabilities::default()
            }),
            &[],
        ),
        // A measured pointer sensor makes it one, whatever the kind says.
        (
            DeviceKind::Keyboard,
            Some(Capabilities {
                pointer: true,
                ..Capabilities::default()
            }),
            &os_hook,
        ),
        // Motion scaling without adjustable DPI, as on a trackball.
        (
            DeviceKind::Unknown,
            Some(Capabilities {
                pointer_scaling: true,
                buttons: true,
                ..Capabilities::default()
            }),
            &[
                ButtonId::GestureButton,
                ButtonId::DpiToggle,
                ButtonId::MiddleClick,
                ButtonId::Back,
                ButtonId::Forward,
            ],
        ),
        (
            DeviceKind::Mouse,
            Some(haptic_mouse()),
            &[
                ButtonId::HapticPanel,
                ButtonId::GestureButton,
                ButtonId::DpiToggle,
                ButtonId::MiddleClick,
                ButtonId::Back,
                ButtonId::Forward,
            ],
        ),
    ];
    for (kind, capabilities, expected) in cases {
        select(cx, MOUSE, kind, capabilities);
        view.read_with(cx, |view, _| {
            assert_eq!(view.offered, expected, "{kind:?} {capabilities:?}");
        });
        let reason = cx.update(|_, cx| DictationPanel::lock_reason(cx));
        let expected_reason = match (expected.is_empty(), capabilities) {
            (false, _) => None,
            (true, None) => Some(tr!("app.dictation_buttons_unknown")),
            (true, Some(_)) => Some(tr!("app.dictation_needs_mouse")),
        };
        assert_eq!(reason, expected_reason, "{kind:?} {capabilities:?}");
    }
}

/// Start adding Chrome, which records its shortcut.
fn add_chrome(view: &Entity<DictationPanel>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        view.update(cx, |view, cx| view.add("chrome.exe", window, cx));
    });
    draw(cx);
    cx.debug_bounds("dictation-draft").expect("a draft row");
}

#[gpui::test]
fn a_draft_is_dropped_when_another_device_is_selected(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (view, cx) = card(Some(configured()), |_| {}, cx);
    add_chrome(&view, cx);
    select(cx, "unit:other", DeviceKind::Mouse, Some(haptic_mouse()));
    assert!(cx.debug_bounds("dictation-draft").is_none());
    view.read_with(cx, |view, _| assert!(!view.is_recording("chrome.exe")));
    cx.simulate_keystrokes("ctrl-e");
    draw(cx);
    assert_eq!(
        saved(cx),
        Some(configured()),
        "nothing lands on the other device"
    );
}

#[gpui::test]
fn a_locked_card_records_no_draft(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (view, cx) = card(Some(configured()), |_| {}, cx);
    add_chrome(&view, cx);
    cx.simulate_keystrokes("escape");
    draw(cx);
    // The same mouse, its capabilities lost: the draft stays, locked.
    select(cx, MOUSE, DeviceKind::Mouse, None);
    cx.debug_bounds("dictation-draft").expect("the draft stays");
    click(cx, "dictation-record-draft");
    view.read_with(cx, |view, _| assert!(!view.is_recording("chrome.exe")));
}

#[gpui::test]
fn a_shortcut_is_recorded_anew_and_escape_keeps_the_old_one(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(Some(configured()), |_| {}, cx);
    click(cx, "dictation-shortcut-claude.exe");
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert_eq!(saved(cx), Some(configured()));
    click(cx, "dictation-shortcut-claude.exe");
    cx.simulate_keystrokes("ctrl-e");
    draw(cx);
    assert_eq!(
        saved(cx).unwrap().apps[0],
        app("claude.exe", "Ctrl+E", true)
    );
}

#[gpui::test]
fn a_shortcut_another_application_uses_is_refused(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(Some(configured()), |_| {}, cx);
    click(cx, "dictation-shortcut-claude.exe");
    cx.simulate_keystrokes("ctrl-space");
    draw(cx);
    assert_eq!(saved(cx), Some(configured()));
    cx.debug_bounds("dictation-error")
        .expect("the refusal is shown");
}

#[gpui::test]
fn removing_the_last_application_turns_the_toggle_off(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(Some(configured()), |_| {}, cx);
    click(cx, "dictation-remove-claude.exe");
    assert!(saved(cx).unwrap().enabled);
    click(cx, "dictation-remove-handy.exe");
    let toggle = saved(cx).unwrap();
    assert!(!toggle.enabled && toggle.apps.is_empty());
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn the_first_application_is_picked_recorded_and_turns_the_toggle_on(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (view, cx) = card(None, |_| {}, cx);
    seen(cx, &[(r"c:\apps\claude.exe", "Claude")]);
    pick(cx, r"c:\apps\claude.exe");
    cx.debug_bounds("dictation-draft").expect("a draft row");
    view.read_with(cx, |view, _| assert!(view.is_recording("claude.exe")));
    cx.simulate_keystrokes("ctrl-d");
    draw(cx);
    let toggle = saved(cx).expect("saved");
    assert!(toggle.enabled);
    assert_eq!(toggle.apps, [app("claude.exe", "Ctrl+D", true)]);
    assert!(cx.debug_bounds("dictation-draft").is_none());
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn a_listed_application_is_not_offered_and_a_cancelled_recording_keeps_the_draft(
    cx: &mut TestAppContext,
) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(Some(configured()), |_| {}, cx);
    seen(
        cx,
        &[
            (r"c:\apps\claude.exe", "Claude"),
            (r"c:\apps\chrome.exe", "Chrome"),
        ],
    );
    click(cx, "dictation:add-app");
    draw(cx);
    draw(cx);
    assert!(
        cx.debug_bounds(r"dictation:app:c:\apps\claude.exe")
            .is_none(),
        "a listed application is not offered again"
    );
    click(cx, r"dictation:app:c:\apps\chrome.exe");
    cx.simulate_keystrokes("escape");
    draw(cx);
    cx.debug_bounds("dictation-draft").expect("the draft stays");
    click(cx, "dictation-record-draft");
    cx.simulate_keystrokes("ctrl-alt-g");
    draw(cx);
    assert_eq!(
        saved(cx).unwrap().apps.last(),
        Some(&app("chrome.exe", "Ctrl+Alt+G", true))
    );
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn a_draft_can_be_dropped(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(Some(configured()), |_| {}, cx);
    seen(cx, &[(r"c:\apps\chrome.exe", "Chrome")]);
    pick(cx, r"c:\apps\chrome.exe");
    click(cx, "dictation-cancel-draft");
    assert!(cx.debug_bounds("dictation-draft").is_none());
    assert_eq!(saved(cx), Some(configured()));
}

#[cfg(target_os = "windows")]
#[gpui::test]
fn an_occupied_button_is_replaced_only_after_the_question(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(
        None,
        |config| {
            config.set_per_app_binding(
                MOUSE,
                "exe:claude.exe",
                ButtonId::HapticPanel,
                Some(Action::Copy),
            );
        },
        cx,
    );
    seen(cx, &[(r"c:\apps\claude.exe", "Claude")]);
    let ask = |cx: &mut VisualTestContext| {
        pick(cx, r"c:\apps\claude.exe");
        cx.simulate_keystrokes("ctrl-d");
        draw(cx);
        assert_eq!(saved(cx), None, "nothing is saved before the answer");
    };
    ask(cx);
    click(cx, "dictation-keep");
    assert_eq!(saved(cx), None);
    ask(cx);
    click(cx, "dictation-replace");
    let toggle = saved(cx).expect("saved");
    assert_eq!(
        toggle.previous[0].binding,
        Some(Binding::Single(Action::Copy))
    );
    assert!(cx.debug_bounds("dictation-replace").is_none());
}

#[gpui::test]
fn a_question_outlived_by_a_change_saves_nothing(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(
        Some(configured()),
        |config| {
            config.set_binding(MOUSE, ButtonId::Forward, Binding::Single(Action::Copy));
        },
        cx,
    );
    // Move the toggle to Forward, which runs Copy: the card asks first.
    cx.update(|window, cx| {
        let view = window.root::<DictationPanel>().flatten().expect("the card");
        view.update(cx, |view, cx| {
            view.edit(cx, |toggle| toggle.button = ButtonId::Forward);
        });
    });
    draw(cx);
    cx.debug_bounds("dictation-replace").expect("the question");
    // The switch is locked while asking; another window turns it off.
    cx.update(|_, cx| {
        AppState::apply(cx, |state| state.commit_dictation_toggle(false));
    });
    draw(cx);
    click(cx, "dictation-replace");
    let toggle = saved(cx).expect("saved");
    assert_eq!(
        toggle.button,
        ButtonId::HapticPanel,
        "the stale move is dropped"
    );
    assert!(!toggle.enabled);
    cx.debug_bounds("dictation-error")
        .expect("the user is told");
}

/// The card's last control is reachable at 125% in Settings' opening size.
#[cfg(target_os = "windows")]
#[gpui::test]
fn the_last_control_is_reachable_at_125_percent(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    install(
        Some(configured()),
        |config| config.app_settings.ui_scale = UiScale::Large,
        DeviceKind::Mouse,
        Some(haptic_mouse()),
        cx,
    );
    let handle = cx.update(|cx| {
        settings::open(cx);
        cx.global::<WindowRegistry>().settings.unwrap()
    });
    let mut visual = VisualTestContext::from_window(handle.into(), cx);
    let window = size(px(920.), px(640.));
    visual.simulate_resize(window);
    draw(&mut visual);
    let viewport = Bounds::new(point(px(0.), px(0.)), window);
    let last = "dictation-remove-handy.exe";
    // The page paints only what is near the viewport, so the control appears
    // once the card scrolls close.
    let visible = |control: Option<Bounds<gpui::Pixels>>| {
        control.filter(|control| {
            viewport.contains(&control.origin) && viewport.contains(&control.bottom_right())
        })
    };
    let mut control = visible(visual.debug_bounds(last));
    for _ in 0..60 {
        if control.is_some() {
            break;
        }
        visual.simulate_event(ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
            ..Default::default()
        });
        draw(&mut visual);
        control = visible(visual.debug_bounds(last));
    }
    let control = control.unwrap_or_else(|| {
        panic!(
            "{last} at {:?} must scroll into {viewport:?}",
            visual.debug_bounds(last)
        )
    });
    visual.simulate_click(control.center(), Modifiers::default());
    draw(&mut visual);
    assert_eq!(
        saved(&mut visual).unwrap().apps,
        [app("claude.exe", "Ctrl+D", true)]
    );
    visual.update(|window, _| window.remove_window());
}
