use gpui::{AppContext as _, Modifiers, TestAppContext, VisualTestContext};
use gpui_kit::component::Root;
use openlogi_core::binding::{Action, Binding, ButtonId};

use super::*;
use crate::services::assets::AssetResolver;
use crate::services::i18n::LOCALE_LOCK;
use crate::state::Sources;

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

fn open_window(
    cx: &mut TestAppContext,
    config: Config,
) -> (Entity<MacrosView>, &mut VisualTestContext) {
    cx.update(gpui_kit::init);
    cx.update(theme::register_builtin_themes);
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let (sender, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let state = cx.new(|_| AppState::new(Sources::in_memory(config, &resolver, sender)));
        AppState::set_global(state, cx);
    });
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
    assert_eq!(
        library(visual),
        vec![("Greet".to_string(), "tap H".to_string())]
    );
}

/// Delete asks once more, then removes the macro and what it was bound to.
#[gpui::test]
fn deleting_a_macro_resets_its_bindings(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (_view, visual) = open_window(cx, config());

    click(visual, "macros-delete");
    assert_eq!(library(visual).len(), 1, "the first click only asks");
    click(visual, "macros-delete-confirm");
    assert!(library(visual).is_empty());
    assert_eq!(uses(visual, "Greet"), 0);
    assert!(visual.debug_bounds("macros-row-Greet").is_none());
}

fn smart_action(name: &str, text: &str) -> crate::services::options_plus::SmartAction {
    crate::services::options_plus::SmartAction {
        name: name.to_string(),
        outcome: Ok(text.parse().unwrap()),
        skipped: Vec::new(),
    }
}

/// The import panel ticks what can be imported, leaves out what is unticked,
/// and never replaces a macro the library already holds.
#[gpui::test]
fn chosen_smart_actions_are_added_to_the_library(cx: &mut TestAppContext) {
    use crate::services::options_plus::{SmartAction, Unusable};

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.begin_import(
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
                cx,
            );
        });
    });
    draw(visual);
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
}

/// A missing Options+ is said plainly, with nothing to import.
#[gpui::test]
fn a_missing_options_plus_is_reported(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, visual) = open_window(cx, config());
    visual.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.begin_import(Err(crate::services::options_plus::ReadError::NotFound), cx);
        });
    });
    draw(visual);
    assert!(visual.debug_bounds("macros-import-failed").is_some());
    click(visual, "macros-import-confirm");
    assert_eq!(library(visual).len(), 1);
    click(visual, "macros-import-cancel");
    assert!(visual.debug_bounds("macros-import-panel").is_none());
}
