use gpui::{Modifiers, TestAppContext, VisualTestContext, size};
use openlogi_core::binding::{Action, Binding};
use openlogi_core::config::{Config, DeviceConfig, LinkConfig, LinkOverrides};
use openlogi_core::device::Capabilities;

use super::*;
use crate::services::assets::AssetResolver;
use crate::services::i18n::LOCALE_LOCK;
use crate::state::Sources;

const MOUSE: &str = "unit:6be9d300";
const LINK: &str = "direct:046d:b042";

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

/// The card alone in a window, with `toggle` saved and a mouse selected.
fn card(
    toggle: Option<DictationToggle>,
    edit: impl FnOnce(&mut Config),
    cx: &mut TestAppContext,
) -> (Entity<DictationPanel>, &mut VisualTestContext) {
    rust_i18n::set_locale("en");
    cx.update(|cx| {
        gpui_kit::init(cx);
        theme::register_builtin_themes(cx);
        let mut config = Config::ephemeral();
        let mut device = DeviceConfig::default();
        device.links.insert(
            LINK.into(),
            LinkConfig {
                capabilities: Some(Capabilities::default()),
                overrides: LinkOverrides::default(),
            },
        );
        config.devices.insert(MOUSE.into(), device);
        config.app_settings.dictation_toggle = toggle;
        edit(&mut config);
        let (commands, _) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let mut state = AppState::new(Sources::in_memory(config, &resolver, commands));
        state.set_current_record_for_test(MOUSE, LINK);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(DictationPanel::new);
    cx.simulate_resize(size(px(650.), px(1600.)));
    draw(cx);
    (view, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn click(cx: &mut VisualTestContext, selector: &'static str) {
    let bounds = cx.debug_bounds(selector).expect(selector);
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
fn the_first_application_is_added_with_its_recorded_shortcut_and_turns_it_on(
    cx: &mut TestAppContext,
) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (view, cx) = card(None, |_| {}, cx);
    view.update_in(cx, |view, window, cx| {
        view.add("claude.exe".into(), window, cx);
    });
    draw(cx);
    cx.debug_bounds("dictation-draft").expect("a draft row");
    cx.simulate_keystrokes("ctrl-d");
    draw(cx);
    let toggle = saved(cx).expect("saved");
    assert!(toggle.enabled);
    assert_eq!(toggle.apps, [app("claude.exe", "Ctrl+D", true)]);
    assert!(cx.debug_bounds("dictation-draft").is_none());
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
    let (view, cx) = card(Some(configured()), |_| {}, cx);
    click(cx, "dictation-shortcut-claude.exe");
    cx.simulate_keystrokes("ctrl-space");
    draw(cx);
    assert_eq!(saved(cx), Some(configured()));
    view.read_with(cx, |view, _| {
        let error = view.error.as_ref().expect("an error");
        assert!(error.contains("already used"), "{error}");
    });
}

#[gpui::test]
fn an_occupied_button_is_replaced_only_after_the_question(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (view, cx) = card(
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
    let add = |cx: &mut VisualTestContext| {
        view.update_in(cx, |view, window, cx| {
            view.add("claude.exe".into(), window, cx);
        });
        draw(cx);
        cx.simulate_keystrokes("ctrl-d");
        draw(cx);
        assert_eq!(saved(cx), None);
    };
    add(cx);
    click(cx, "dictation-keep");
    assert_eq!(saved(cx), None);
    add(cx);
    click(cx, "dictation-replace");
    let toggle = saved(cx).expect("saved");
    assert_eq!(
        toggle.previous[0].binding,
        Some(Binding::Single(Action::Copy))
    );
    assert!(cx.debug_bounds("dictation-replace").is_none());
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

#[gpui::test]
fn rows_stay_inside_a_narrow_card(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_, cx) = card(Some(configured()), |_| {}, cx);
    for row in ["dictation-remove-claude.exe", "dictation-remove-handy.exe"] {
        let bounds = cx.debug_bounds(row).expect(row);
        assert!(bounds.right() <= px(650.), "{row} at {bounds:?}");
    }
}

/// The closing picker takes focus back; the recording it started must outlive
/// that. Windows-only: only there are profiles keyed by executable.
#[cfg(target_os = "windows")]
#[gpui::test]
fn an_application_picked_from_the_list_is_recorded_at_once(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (view, cx) = card(Some(configured()), |_| {}, cx);
    let recent = |id: &str, name: &str| openlogi_core::app::ForegroundApp {
        id: id.into(),
        display_name: name.into(),
    };
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_foreground(openlogi_ipc::ForegroundApps {
                current: None,
                recent: vec![
                    recent(r"c:\apps\claude.exe", "Claude"),
                    recent(r"c:\apps\chrome.exe", "Chrome"),
                ],
            })
        });
    });
    draw(cx);
    click(cx, "dictation:add-app");
    // The popover anchors on one frame and paints on the next.
    draw(cx);
    draw(cx);
    assert!(
        cx.debug_bounds(r"dictation:app:c:\apps\claude.exe")
            .is_none(),
        "a listed application is not offered again"
    );
    click(cx, r"dictation:app:c:\apps\chrome.exe");
    draw(cx);
    cx.debug_bounds("dictation-draft").expect("a draft row");
    view.read_with(cx, |view, _| assert!(view.is_recording("chrome.exe")));
    cx.simulate_keystrokes("escape");
    draw(cx);
    click(cx, "dictation-record-draft");
    cx.simulate_keystrokes("ctrl-alt-g");
    draw(cx);
    assert_eq!(
        saved(cx).unwrap().apps.last(),
        Some(&app("chrome.exe", "Ctrl+Alt+G", true))
    );
}

#[gpui::test]
fn a_draft_can_be_dropped(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let (view, cx) = card(Some(configured()), |_| {}, cx);
    view.update_in(cx, |view, window, cx| {
        view.add("chrome.exe".into(), window, cx);
    });
    draw(cx);
    click(cx, "dictation-cancel-draft");
    assert!(cx.debug_bounds("dictation-draft").is_none());
    assert_eq!(saved(cx), Some(configured()));
}

#[test]
fn an_application_is_known_by_its_executable() {
    assert_eq!(
        executable(r"C:\Apps\Claude.exe").as_deref(),
        Some("claude.exe")
    );
    assert_eq!(executable("exe:handy.exe").as_deref(), Some("handy.exe"));
    assert_eq!(executable("com.apple.Safari"), None);
}
