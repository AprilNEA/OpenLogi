use gpui::{
    AppContext as _, Modifiers, ScrollDelta, ScrollEvent, TestAppContext, TouchPhase,
    VisualTestContext, point,
};
use gpui_kit::component::Root;
use openlogi_core::binding::{Action, Binding, ButtonId};
use openlogi_core::config::{MACRO_NAME_MAX, UiScale};

use super::*;
use crate::services::assets::AssetResolver;
use crate::services::i18n::LOCALE_LOCK;
use crate::services::options_plus::{ReadError, SmartAction, Unusable};
use crate::state::{ConfigPersistence, Sources};

const DEVICE: &str = "unit:6be9d300";

/// A library holding `Greet`, bound to the Back button of one device.
fn config() -> Config {
    let mut config = Config::ephemeral();
    config
        .save_macro(None, "Greet", "tap H".parse().unwrap())
        .unwrap();
    config.set_binding(
        DEVICE,
        ButtonId::Back,
        Binding::Single(Action::SavedMacro("Greet".into())),
    );
    config
}

fn install_state(cx: &mut TestAppContext, config: Config, read_only: bool) {
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let sources = Sources::in_memory(config, &resolver, sender);
        let sources = if read_only {
            Sources {
                persistence: ConfigPersistence::ReadOnly("read-only".into()),
                ..sources
            }
        } else {
            sources
        };
        let state = cx.new(|_| AppState::new(sources));
        AppState::set_global(state, cx);
    });
}

fn open_window(
    cx: &mut TestAppContext,
    config: Config,
) -> (Entity<MacrosView>, &mut VisualTestContext) {
    install_state(cx, config, false);
    window_on_state(cx)
}

fn window_on_state(cx: &mut TestAppContext) -> (Entity<MacrosView>, &mut VisualTestContext) {
    let mut view = None;
    let (_, visual) = cx.add_window_view(|window, cx| {
        let macros = cx.new(|cx| MacrosView::new(window, cx));
        view = Some(macros.clone());
        Root::new(macros, window, cx)
    });
    draw(visual);
    (view.unwrap(), visual)
}

fn draw(visual: &mut VisualTestContext) {
    visual.update(|window, cx| window.draw(cx).clear(cx));
}

fn click(visual: &mut VisualTestContext, selector: &'static str) {
    let bounds = visual
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("`{selector}` is drawn"));
    visual.simulate_click(bounds.center(), Modifiers::none());
    draw(visual);
}

fn fill(view: &Entity<MacrosView>, visual: &mut VisualTestContext, name: &str, text: &str) {
    visual.update(|window, cx| {
        let (name_input, editor) = {
            let view = view.read(cx);
            (view.name.clone(), view.editor.clone())
        };
        name_input.update(cx, |input, cx| input.set_value(name, window, cx));
        editor.update(cx, |editor, cx| editor.reset(text, window, cx));
    });
    draw(visual);
}

fn library(visual: &mut VisualTestContext) -> Vec<(String, String)> {
    visual.update(|_, cx| {
        AppState::try_read(cx)
            .unwrap()
            .saved_macros()
            .iter()
            .map(|(name, key_macro)| (name.clone(), key_macro.source().to_string()))
            .collect()
    })
}

fn uses(visual: &mut VisualTestContext, name: &str) -> usize {
    visual.update(|_, cx| AppState::try_read(cx).unwrap().macro_uses(name).len())
}

/// The saved macro the window is editing or about to delete.
fn selected(view: &Entity<MacrosView>, visual: &mut VisualTestContext) -> Option<String> {
    view.read_with(visual, |view, _| match &view.mode {
        Mode::Editing { name, .. } | Mode::ConfirmDelete { name } => Some(name.clone()),
        Mode::ConfirmDiscard { editing, .. } => editing.clone(),
        Mode::New { .. } | Mode::Import { .. } => None,
    })
}

fn confirming_delete(view: &Entity<MacrosView>, visual: &mut VisualTestContext) -> bool {
    view.read_with(visual, |view, _| {
        matches!(view.mode, Mode::ConfirmDelete { .. })
    })
}

fn smart_action(name: &str, text: &str) -> SmartAction {
    SmartAction {
        name: name.to_string(),
        outcome: Ok(text.parse().unwrap()),
        skipped: Vec::new(),
    }
}

/// Open the import panel on `found` and let the background read finish.
fn import(
    view: &Entity<MacrosView>,
    visual: &mut VisualTestContext,
    found: Result<Vec<SmartAction>, ReadError>,
) {
    visual.update(|_, cx| {
        view.update(cx, |view, cx| view.begin_import(move || found, cx));
    });
    visual.run_until_parked();
    draw(visual);
}

/// A new macro is saved only once it has a name and text that parses.
#[gpui::test]
fn a_new_macro_is_saved_to_the_library(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, Config::ephemeral());
    assert!(library(visual).is_empty());

    // No name yet: Save does nothing.
    fill(&view, visual, "", "tap A");
    click(visual, "macros-save");
    assert!(library(visual).is_empty());

    // A name, but text that is not a macro: still nothing.
    fill(&view, visual, "Letters", "tap Nope");
    click(visual, "macros-save");
    assert!(library(visual).is_empty());

    fill(&view, visual, "Letters", "tap A\ntap B");
    click(visual, "macros-save");
    assert_eq!(
        library(visual),
        vec![("Letters".to_string(), "tap A\ntap B".to_string())]
    );
    assert_eq!(selected(&view, visual).as_deref(), Some("Letters"));
    assert!(visual.debug_bounds("macros-row-Letters").is_some());
    assert!(visual.debug_bounds("macros-unused").is_some());
}

/// The window opens on the first saved macro and lists where it is bound;
/// renaming it keeps that binding.
#[gpui::test]
fn renaming_a_macro_keeps_its_bindings(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());
    assert!(visual.debug_bounds("macros-use-0").is_some());
    assert_eq!(uses(visual, "Greet"), 1);

    fill(&view, visual, "Hello", "tap H\ntap I");
    click(visual, "macros-save");
    assert_eq!(
        library(visual),
        vec![("Hello".to_string(), "tap H\ntap I".to_string())]
    );
    assert_eq!(uses(visual, "Greet"), 0);
    assert_eq!(uses(visual, "Hello"), 1);
    assert!(visual.debug_bounds("macros-use-0").is_some());
}

/// Choosing another macro, or a new one, while the editor holds unsaved
/// changes asks first; Cancel keeps them and confirming gives them up.
#[gpui::test]
fn unsaved_changes_are_not_replaced_without_asking(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = config();
    config
        .save_macro(None, "Other", "tap O".parse().unwrap())
        .unwrap();
    let (view, visual) = open_window(cx, config);
    let text = |visual: &mut VisualTestContext| {
        view.read_with(visual, |view, cx| view.editor.read(cx).text(cx))
    };

    fill(&view, visual, "Greet", "tap H\ntap I");
    for other in ["macros-row-Other", "macros-new"] {
        click(visual, other);
        assert_eq!(text(visual), "tap H\ntap I");
        click(visual, "macros-discard-cancel");
        assert_eq!(text(visual), "tap H\ntap I");
        assert_eq!(selected(&view, visual).as_deref(), Some("Greet"));
        assert!(visual.debug_bounds("macros-discard-confirm").is_none());
    }

    // An import goes back to them too, rather than showing what it added.
    import(&view, visual, Ok(vec![smart_action("Added", "tap Z")]));
    click(visual, "macros-import-confirm");
    assert_eq!(library(visual).len(), 3);
    assert_eq!(text(visual), "tap H\ntap I");

    click(visual, "macros-row-Other");
    click(visual, "macros-discard-confirm");
    assert_eq!(selected(&view, visual).as_deref(), Some("Other"));
    assert_eq!(text(visual), "tap O");

    // With nothing unsaved there is nothing to ask.
    click(visual, "macros-row-Greet");
    assert_eq!(selected(&view, visual).as_deref(), Some("Greet"));
    assert_eq!(text(visual), "tap H");
}

/// Closing the window with unsaved changes asks first, however it is closed,
/// and closes at once when there is nothing to lose.
#[gpui::test]
fn closing_the_window_asks_about_unsaved_changes(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    install_state(cx, config(), false);
    cx.update(crate::app::menu::install);
    let (view, visual) = window_on_state(cx);
    assert!(visual.simulate_close(), "nothing is unsaved");

    fill(&view, visual, "Greet", "tap H\ntap I");
    assert!(!visual.simulate_close());
    draw(visual);
    click(visual, "macros-discard-cancel");
    assert_eq!(selected(&view, visual).as_deref(), Some("Greet"));

    visual.dispatch_action(crate::app::menu::CloseWindow);
    draw(visual);
    let discard = visual
        .debug_bounds("macros-discard-confirm")
        .expect("the shortcut asks as well");
    assert_eq!(visual.windows().len(), 1);
    visual.simulate_click(discard.center(), Modifiers::none());
    visual.run_until_parked();
    assert!(visual.windows().is_empty(), "confirming closes the window");
}

/// A name another macro has is refused, with the reason shown.
#[gpui::test]
fn a_taken_name_is_refused(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());
    click(visual, "macros-new");
    fill(&view, visual, "Greet", "tap X");
    click(visual, "macros-save");
    assert!(visual.debug_bounds("macros-error").is_some());
    assert_eq!(selected(&view, visual), None, "still an unsaved macro");
    assert_eq!(
        library(visual),
        vec![("Greet".to_string(), "tap H".to_string())]
    );
}

/// A save the config file refuses keeps the macro that was selected, shows
/// the failure, and changes nothing in the library.
#[gpui::test]
fn macro_save_failure_keeps_selection(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    install_state(cx, config(), true);
    let (view, visual) = window_on_state(cx);
    assert_eq!(selected(&view, visual).as_deref(), Some("Greet"));

    fill(&view, visual, "Hello", "tap H\ntap I");
    click(visual, "macros-save");

    assert_eq!(selected(&view, visual).as_deref(), Some("Greet"));
    assert!(visual.debug_bounds("macros-error").is_some());
    assert_eq!(
        library(visual),
        vec![("Greet".to_string(), "tap H".to_string())]
    );
    assert_eq!(uses(visual, "Greet"), 1);

    // The same holds for a deletion that cannot be written.
    click(visual, "macros-delete");
    click(visual, "macros-delete-confirm");
    assert_eq!(selected(&view, visual).as_deref(), Some("Greet"));
    assert!(!confirming_delete(&view, visual));
    assert!(visual.debug_bounds("macros-error").is_some());
    assert_eq!(library(visual).len(), 1);
}

/// Delete asks once more, then removes the macro and what it was bound to.
#[gpui::test]
fn deleting_a_macro_resets_its_bindings(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());

    click(visual, "macros-delete");
    assert!(confirming_delete(&view, visual));
    assert_eq!(library(visual).len(), 1, "the first click only asks");
    click(visual, "macros-delete-cancel");
    assert!(!confirming_delete(&view, visual));
    assert_eq!(library(visual).len(), 1);

    click(visual, "macros-delete");
    click(visual, "macros-delete-confirm");
    assert!(library(visual).is_empty());
    assert_eq!(uses(visual, "Greet"), 0);
    assert!(visual.debug_bounds("macros-row-Greet").is_none());
    assert_eq!(selected(&view, visual), None);
}

/// A deletion can be asked for only while a saved macro is being edited:
/// not for an unsaved macro, and not during an import.
#[gpui::test]
fn delete_requests_are_refused_outside_editing(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());

    click(visual, "macros-new");
    assert!(visual.debug_bounds("macros-delete").is_none());
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.request_delete(cx);
            view.delete(window, cx);
        });
    });
    assert!(!confirming_delete(&view, visual));
    assert_eq!(library(visual).len(), 1);

    import(&view, visual, Ok(vec![smart_action("Other", "tap O")]));
    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.request_delete(cx);
            view.delete(window, cx);
        });
    });
    assert!(!confirming_delete(&view, visual));
    assert!(visual.debug_bounds("macros-import-panel").is_some());
    assert_eq!(library(visual).len(), 1);
}

/// A macro another writer removes while its deletion waits for confirmation
/// leaves nothing to confirm: the window falls back to an unsaved macro.
#[gpui::test]
fn external_deletion_ends_a_pending_confirmation(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());
    click(visual, "macros-delete");
    assert!(confirming_delete(&view, visual));

    visual.update(|_, cx| {
        AppState::apply(cx, |state| state.commit_macro_delete("Greet").0);
    });
    draw(visual);

    assert!(!confirming_delete(&view, visual));
    assert_eq!(selected(&view, visual), None);
    assert!(visual.debug_bounds("macros-delete-confirm").is_none());
    assert!(visual.debug_bounds("macros-delete").is_none());
    assert!(visual.debug_bounds("macros-save").is_some());
}

/// Options+ is read off the window's thread: the panel says so until the
/// read returns, and a result that arrives after Cancel is dropped.
#[gpui::test]
fn an_import_shows_loading_until_the_read_returns(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());

    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.begin_import(|| Ok(vec![smart_action("Other", "tap O")]), cx);
        });
    });
    draw(visual);
    assert!(visual.debug_bounds("macros-import-loading").is_some());
    assert!(visual.debug_bounds("macros-import-row-0").is_none());

    visual.run_until_parked();
    draw(visual);
    assert!(visual.debug_bounds("macros-import-loading").is_none());
    assert!(visual.debug_bounds("macros-import-row-0").is_some());

    // Cancel while a second read is still out: its result changes nothing.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.begin_import(|| Ok(vec![smart_action("Late", "tap L")]), cx);
        });
    });
    draw(visual);
    click(visual, "macros-import-cancel");
    visual.run_until_parked();
    draw(visual);
    assert!(visual.debug_bounds("macros-import-panel").is_none());
    assert_eq!(selected(&view, visual).as_deref(), Some("Greet"));
}

/// The names of the Smart Actions the import panel lists.
fn listed(view: &Entity<MacrosView>, visual: &mut VisualTestContext) -> Vec<String> {
    view.read_with(visual, |view, _| match &view.mode {
        Mode::Import {
            panel: import::ImportPanel::Found(rows),
            ..
        } => rows.iter().map(|row| row.label().to_string()).collect(),
        _ => Vec::new(),
    })
}

/// An import cancelled and started again shows the second read's result,
/// whichever order the two reads finish in: the first read's reply belongs
/// to an attempt nobody is waiting for any more.
#[gpui::test]
fn cancelled_import_cannot_complete_a_new_attempt(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());

    // Two reads are out at once; neither has run yet.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.begin_import(|| Ok(vec![smart_action("First", "tap F")]), cx);
            view.cancel_import(cx);
            view.begin_import(|| Ok(vec![smart_action("Second", "tap S")]), cx);
        });
    });
    draw(visual);
    assert!(visual.debug_bounds("macros-import-loading").is_some());

    visual.run_until_parked();
    draw(visual);
    assert_eq!(listed(&view, visual), ["Second"]);

    // The same when the old reply is the last to arrive.
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            let stale = view.import_attempts;
            view.begin_import(|| Ok(vec![smart_action("Third", "tap T")]), cx);
            view.deliver_import(stale, Ok(vec![smart_action("Stale", "tap X")]), cx);
        });
    });
    assert!(
        listed(&view, visual).is_empty(),
        "still waiting for the new read"
    );
    visual.run_until_parked();
    draw(visual);
    assert_eq!(listed(&view, visual), ["Third"]);
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.deliver_import(1, Ok(vec![smart_action("Stale", "tap X")]), cx);
        });
    });
    assert_eq!(listed(&view, visual), ["Third"]);
}

/// The import panel ticks what can be imported, leaves out what is unticked,
/// and never replaces a macro the library already holds.
#[gpui::test]
fn chosen_smart_actions_are_added_to_the_library(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());
    import(
        &view,
        visual,
        Ok(vec![
            smart_action("Greet", "tap 4 delay=100\ntap Up"),
            smart_action("Skip me", "tap S"),
            SmartAction {
                name: "Launcher".into(),
                outcome: Err(Unusable::NoKeys),
                skipped: vec!["OPEN_WEB_PAGE".into()],
            },
            smart_action("Third", "tap T"),
        ]),
    );
    assert!(visual.debug_bounds("macros-import-panel").is_some());

    // Untick one; clicking the one that cannot be imported changes nothing.
    click(visual, "macros-import-row-1");
    click(visual, "macros-import-row-2");
    click(visual, "macros-import-confirm");

    assert_eq!(
        library(visual),
        vec![
            ("Greet".to_string(), "tap H".to_string()),
            (
                "Greet (2)".to_string(),
                "tap 4 delay=100\ntap Up".to_string()
            ),
            ("Third".to_string(), "tap T".to_string()),
        ]
    );
    assert_eq!(
        uses(visual, "Greet"),
        1,
        "the existing macro keeps its binding"
    );
    assert!(visual.debug_bounds("macros-import-panel").is_none());
    assert!(visual.debug_bounds("macros-row-Greet (2)").is_some());
    assert_eq!(selected(&view, visual).as_deref(), Some("Greet (2)"));
}

/// A Smart Action the library refuses stays in the panel with the reason,
/// while the ones that fit are added.
#[gpui::test]
fn a_refused_import_stays_listed_with_its_reason(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let long = "n".repeat(MACRO_NAME_MAX);
    let mut config = Config::ephemeral();
    config
        .save_macro(None, &long, "tap N".parse().unwrap())
        .unwrap();
    let (view, visual) = open_window(cx, config);
    import(
        &view,
        visual,
        Ok(vec![
            smart_action("Fits", "tap F"),
            smart_action(&long, "tap X"),
            smart_action("Later", "tap L"),
        ]),
    );

    click(visual, "macros-import-row-2");
    click(visual, "macros-import-confirm");

    let names: Vec<String> = library(visual).into_iter().map(|(name, _)| name).collect();
    assert_eq!(names, ["Fits".to_string(), long.clone()]);
    assert!(
        visual.debug_bounds("macros-import-panel").is_some(),
        "the panel stays open on what was refused"
    );
    assert!(visual.debug_bounds("macros-import-row-0").is_some());
    view.read_with(visual, |view, _| {
        let Mode::Import {
            panel: import::ImportPanel::Found(rows),
            ..
        } = &view.mode
        else {
            panic!("the import is still open");
        };
        let labels: Vec<_> = rows.iter().map(import::Row::label).collect();
        assert_eq!(labels, [long.as_str(), "Later"], "only `Fits` landed");
        assert!(!rows[0].is_chosen());
        assert_eq!(rows[0].refusal(), Some(&MacroLibraryError::NameTooLong));
    });
    // Nothing is ticked, so there is nothing to import until something is.
    click(visual, "macros-import-confirm");
    assert_eq!(library(visual).len(), 2);
    click(visual, "macros-import-row-1");
    click(visual, "macros-import-confirm");
    assert_eq!(library(visual).len(), 3);
}

/// A missing Options+ is said plainly, with nothing to import.
#[gpui::test]
fn a_missing_options_plus_is_reported(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());
    import(&view, visual, Err(ReadError::NotFound));
    assert!(visual.debug_bounds("macros-import-failed").is_some());
    click(visual, "macros-import-confirm");
    assert_eq!(library(visual).len(), 1);
    click(visual, "macros-import-cancel");
    assert!(visual.debug_bounds("macros-import-panel").is_none());
    assert_eq!(selected(&view, visual).as_deref(), Some("Greet"));
}

/// At 125% scale in the smallest window the Macros window opens at, every
/// control is still reachable: Save, the delete and discard confirmations, the
/// last row of a long library and the import footer are all inside the window.
#[gpui::test]
fn every_control_is_reachable_at_125_percent_in_the_minimum_window(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut config = Config::ephemeral();
    config.app_settings.ui_scale = UiScale::ExtraLarge;
    for index in 0..40 {
        config
            .save_macro(None, &format!("Macro {index:02}"), "tap A".parse().unwrap())
            .unwrap();
    }
    install_state(cx, config, false);
    let mut view = None;
    let handle = cx.open_window(WINDOW_SIZE, |window, cx| {
        let macros = cx.new(|cx| MacrosView::new(window, cx));
        view = Some(macros.clone());
        Root::new(macros, window, cx)
    });
    let view = view.unwrap();
    let mut visual = VisualTestContext::from_window(handle.into(), cx);
    let visual = &mut visual;
    visual.update(|window, cx| {
        theme::apply_scale(window, UiScale::ExtraLarge);
        window.draw(cx).clear(cx);
    });
    draw(visual);
    // The window's size in the scaled layout's own units.
    let viewport = visual.update(|window, _| window.viewport_size());
    let click_inside = |visual: &mut VisualTestContext, selector: &'static str| {
        let bounds = visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("`{selector}` is drawn"));
        assert!(
            bounds.left() >= px(0.)
                && bounds.top() >= px(0.)
                && bounds.right() <= viewport.width
                && bounds.bottom() <= viewport.height,
            "`{selector}` at {bounds:?} is outside the {viewport:?} window"
        );
        visual.simulate_click(bounds.center(), Modifiers::none());
        draw(visual);
    };

    // Save, with the tall editor above it.
    fill(&view, visual, "Macro 00", "tap A\ntap B");
    click_inside(visual, "macros-save");
    assert_eq!(library(visual)[0].1, "tap A\ntap B");

    // The prompt before unsaved changes are lost, and its Cancel.
    fill(&view, visual, "Macro 00", "tap C");
    click_inside(visual, "macros-new");
    click_inside(visual, "macros-discard-cancel");
    assert_eq!(selected(&view, visual).as_deref(), Some("Macro 00"));
    click_inside(visual, "macros-row-Macro 01");
    click_inside(visual, "macros-discard-confirm");
    assert_eq!(selected(&view, visual).as_deref(), Some("Macro 01"));

    // The delete confirmation and its Cancel.
    click_inside(visual, "macros-delete");
    click_inside(visual, "macros-delete-cancel");
    click_inside(visual, "macros-delete");
    click_inside(visual, "macros-delete-confirm");
    assert_eq!(library(visual).len(), 39);

    // The last row of the library, after scrolling the list to it.
    let list = visual
        .debug_bounds("macros-list")
        .expect("the list is drawn");
    visual.simulate_event(ScrollEvent {
        position: list.center(),
        delta: ScrollDelta::Lines(point(0., -200.)),
        modifiers: Modifiers::none(),
        touch_phase: TouchPhase::Moved,
        source: gpui::ScrollSource::Pointer,
    });
    draw(visual);
    click_inside(visual, "macros-row-Macro 39");
    assert_eq!(selected(&view, visual).as_deref(), Some("Macro 39"));

    // The import footer, under more rows than fit.
    let found = || {
        (0..30)
            .map(|index| smart_action(&format!("Imported {index:02}"), "tap I"))
            .collect()
    };
    import(&view, visual, Ok(found()));
    click_inside(visual, "macros-import-cancel");
    import(&view, visual, Ok(found()));
    click_inside(visual, "macros-import-confirm");
    assert_eq!(library(visual).len(), 69);
}

/// The lines "Used by" shows for a saved macro.
fn use_texts(cx: &mut TestAppContext, name: &str) -> Vec<String> {
    cx.update(|cx| {
        let state = AppState::try_read(cx).unwrap();
        state
            .macro_uses(name)
            .iter()
            .map(|row| use_text(state, row).to_string())
            .collect()
    })
}

/// "Used by" calls an application what its profile tab does: the alias's
/// name, or for an executable its name without path or extension.
#[gpui::test]
fn macro_uses_name_applications_as_the_profile_tabs_do(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    std::fs::write(
        &path,
        "schema_version = 9\n[apps.editor]\nname = \"Studio\"\nwindows = \"editor-id\"\n",
    )
    .unwrap();
    let mut config = Config::load_from_path(&path).unwrap();
    config
        .save_macro(None, "Greet", "tap H".parse().unwrap())
        .unwrap();
    for app in ["app:editor", r"c:\tools\sharex.exe"] {
        config.set_per_app_binding(
            DEVICE,
            app,
            ButtonId::Back,
            Some(Action::SavedMacro("Greet".into())),
        );
    }
    install_state(cx, config, false);

    let texts = use_texts(cx, "Greet");
    assert_eq!(texts.len(), 2);
    assert!(
        texts.iter().any(|text| text.contains("Studio")),
        "{texts:?}"
    );
    assert!(
        texts
            .iter()
            .any(|text| text.contains("sharex") && !text.contains(".exe")),
        "{texts:?}"
    );
}

/// "Used by" names a control in the interface language, not in English.
#[gpui::test]
fn macro_uses_localize_control_names(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("de");
    let english = rust_i18n::t!(ButtonId::Back.translation_key(), locale = "en").to_string();
    let german = rust_i18n::t!(ButtonId::Back.translation_key(), locale = "de").to_string();
    assert_ne!(english, german, "the catalog translates this control");

    let mut config = config();
    config.set_gshift_binding(
        DEVICE,
        ButtonId::Back,
        Some(Action::SavedMacro("Greet".into())),
    );
    install_state(cx, config, false);
    let texts = use_texts(cx, "Greet");
    assert_eq!(texts.len(), 2);
    for text in &texts {
        assert!(text.contains(&german), "{text}");
        assert!(!text.contains(&english), "{text}");
    }
    rust_i18n::set_locale("en");
}
