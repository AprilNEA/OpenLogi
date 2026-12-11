//! Add-application popover for per-application profiles.

use crate::ui::theme::FocusRingStyle as _;
use std::sync::Arc;

use gpui::{
    Anchor, AnyWeakEntity, App, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Role, StatefulInteractiveElement as _, Styled, UniformListScrollHandle, WeakEntity, div,
    prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, h_flex,
    popover::{Popover, PopoverState},
    scroll::ScrollableElement as _,
    v_flex,
};

use super::catalog::{AppCatalogPicker, ApplicationIconState, ProfileIconCache};
use super::shell::application_mark;
use super::{AddAppChoices, CatalogPresentation, ProfileChoice, ProfileScopeActions};
use crate::features::binding_editor::{compact_panel, divider, title};
use crate::state::{AppState, DeviceKey};
use crate::ui::components::{MenuRow, control_button, control_input};
use crate::ui::theme::{Palette, PressableStyle as _, SelectableStyle as _, Typography as _};

const APP_ROW_H: f32 = 44.;
/// Icon tile edge inside picker rows: the height of the two-line text block,
/// so the 64 px source rendition maps 1:1 at 2× scale.
const ROW_ICON_EDGE: f32 = 32.;

pub(super) fn add_app_popover(
    id_base: &'static str,
    choices: AddAppChoices,
    catalog: Entity<AppCatalogPicker>,
    icons: ProfileIconCache,
    actions: ProfileScopeActions,
    pal: Palette,
) -> impl IntoElement {
    let catalog_on_open = catalog.clone();
    Popover::new(format!("{id_base}:add-app-popover"))
        .anchor(Anchor::TopRight)
        // `compact_panel` is the surface; the popover chrome would wrap it in
        // a second padded, differently-rounded box.
        .appearance(false)
        .trigger(
            control_button(format!("{id_base}:add-app-profile"))
                .outline()
                .icon(IconName::Plus)
                .label(tr!("profiles.add_app")),
        )
        .on_open_change(move |open, window, cx| {
            if *open {
                catalog_on_open.update(cx, |catalog, cx| catalog.clear_search(window, cx));
            }
        })
        .content(move |_state, window, cx| {
            let search = catalog.read(cx).search();
            crate::ui::components::localize_placeholder(
                &search,
                tr!("profiles.search_applications"),
                window,
                cx,
            );
            add_app_content(
                id_base, &choices, &catalog, &icons, &actions, pal, cx,
            )
        })
}

fn add_app_content(
    id_base: &'static str,
    choices: &AddAppChoices,
    catalog: &Entity<AppCatalogPicker>,
    icons: &ProfileIconCache,
    actions: &ProfileScopeActions,
    pal: Palette,
    cx: &mut Context<PopoverState>,
) -> gpui::Div {
    let popover = cx.entity().downgrade();
    let catalog_state = catalog.read(cx);
    let search = catalog_state.search();
    let query = search.read(cx).value().trim().to_lowercase();
    let show_applications = catalog_state.expanded() || !query.is_empty();
    let list_scroll = catalog_state.list_scroll();
    catalog.update(cx, |picker, cx| {
        for choice in &choices.recent {
            picker.ensure_icon(&choice.icon, cx);
        }
    });
    let recent_rows = choices
        .recent
        .iter()
        .filter(|choice| profile_matches_query(choice, &query))
        .cloned()
        .map(|choice| {
            let icon = icons.state(&choice.icon);
            application_row(id_base, choice, icon, actions.clone(), pal, popover.clone())
        })
        .collect::<Vec<_>>();
    let application_rows = match &choices.catalog {
        CatalogPresentation::Ready(applications) => applications
            .iter()
            .filter(|choice| profile_matches_query(choice, &query))
            .cloned()
            .collect::<Vec<_>>(),
        CatalogPresentation::Loading | CatalogPresentation::Failed => Vec::new(),
    };
    let no_matches = matches!(&choices.catalog, CatalogPresentation::Ready(_))
        && application_rows.is_empty()
        && (query.is_empty() || recent_rows.is_empty());
    let catalog_for_toggle = catalog.clone();
    let list_catalog = catalog.clone();
    let list_popover = popover.clone();
    let list_len = application_rows.len();
    let application_rows = Arc::new(application_rows);

    compact_panel(pal)
        .w(px(320.))
        .child(title(tr!("profiles.add_app_profile"), pal))
        .child(divider(pal))
        .child(
            control_input(&search)
                .cleanable(true)
                .prefix(IconName::Search),
        )
        .when(!recent_rows.is_empty(), |card| {
            card.child(
                div()
                    .px_2()
                    .pt_2()
                    .pb_1()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("profiles.recent_applications")),
            )
        })
        .children(recent_rows)
        .child(div().pt_1().w_full().child(divider(pal)))
        .child(applications_toggle(
            id_base,
            show_applications,
            catalog_for_toggle,
            pal,
        ))
        .when(
            show_applications && matches!(&choices.catalog, CatalogPresentation::Loading),
            |card| card.child(catalog_message(tr!("profiles.loading_applications"), pal)),
        )
        .when(
            show_applications && matches!(&choices.catalog, CatalogPresentation::Failed),
            |card| {
                card.child(catalog_message(
                    tr!("profiles.application_catalog_unavailable"),
                    pal,
                ))
            },
        )
        .when(show_applications && list_len > 0, |card| {
            card.child(catalog_list(
                id_base,
                application_rows,
                list_catalog,
                actions.clone(),
                list_popover,
                &list_scroll,
                pal,
            ))
        })
        .when(show_applications && no_matches, |card| {
            card.child(catalog_message(tr!("profiles.no_applications_found"), pal))
        })
        // An application is identified by its executable path on Windows
        // only; elsewhere a file on disk does not name one.
        .when(cfg!(target_os = "windows"), |card| {
            card.child(div().pt_1().w_full().child(divider(pal)))
                .child(browse_row(id_base, actions.clone(), pal, popover))
        })
}

/// The row that opens the system file dialog, for an application the lists
/// above do not hold: a portable tool, a game, a build of one's own.
fn browse_row(
    id_base: &'static str,
    actions: ProfileScopeActions,
    pal: Palette,
    popover: WeakEntity<PopoverState>,
) -> impl IntoElement {
    MenuRow::new(format!("{id_base}:browse-application"))
        .debug_selector(|| "browse-application".into())
        .role(Role::MenuItem)
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .w(px(ROW_ICON_EDGE))
                        .flex_none()
                        .justify_center()
                        .child(Icon::new(IconName::FolderOpen).size_4()),
                )
                .child(
                    div()
                        .truncate()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("profiles.browse_for_application")),
                ),
        )
        .on_click(move |_event, window, cx| {
            if let Some(popover) = popover.upgrade() {
                popover.update(cx, |state, cx| state.dismiss(window, cx));
            }
            let chosen = cx.prompt_for_paths(gpui::PathPromptOptions {
                files: true,
                directories: false,
                multiple: false,
                prompt: Some(tr!("profiles.browse_for_application_prompt")),
            });
            // The dialog can stay open for any length of time; its answer is
            // for the device and editor it was opened from, and for nothing
            // else.
            let scope = BrowseScope {
                device: actions.device().clone(),
                editor: popover.clone().into(),
            };
            let actions = actions.clone();
            cx.spawn(async move |cx| {
                // Cancelling the dialog, or a failure to open it, adds nothing.
                let Ok(Ok(Some(paths))) = chosen.await else {
                    return;
                };
                cx.update(|cx| finish_browse(&scope, &paths, &actions, cx));
            })
            .detach();
        })
}

/// What an application-file dialog was opened for: the device whose profiles
/// it adds to, and the editor that showed the Add app popover.
struct BrowseScope {
    device: DeviceKey,
    editor: AnyWeakEntity,
}

impl BrowseScope {
    /// Whether the dialog's answer can still be applied: the editor it was
    /// opened from is still on screen, showing the same device.
    fn is_current(&self, cx: &App) -> bool {
        self.editor.upgrade().is_some()
            && AppState::try_read(cx)
                .and_then(AppState::current_record)
                .is_some_and(|record| record.device_key() == self.device)
    }
}

/// Open the profile of the executable the dialog returned, unless the dialog
/// has outlived what it was opened for. Returns whether a profile was opened.
fn finish_browse(
    scope: &BrowseScope,
    paths: &[std::path::PathBuf],
    actions: &ProfileScopeActions,
    cx: &mut App,
) -> bool {
    if !scope.is_current(cx) {
        return false;
    }
    let Some(app) = paths.first().and_then(|path| executable_identifier(path)) else {
        return false;
    };
    actions.select(Some(app), cx);
    true
}

/// The application identifier of the executable at `path`: the form Windows
/// reports for a foreground application, its full path in lower case. `None`
/// for a file that is not an `.exe`, which can never be in the foreground.
fn executable_identifier(path: &std::path::Path) -> Option<String> {
    let is_executable = path
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"));
    let path = path.to_str()?;
    // The dialog can return an extended-length path; the foreground lookup
    // never does.
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    is_executable.then(|| path.replace('/', r"\").to_lowercase())
}

/// The scrollable catalog body: a `uniform_list` capped at six rows, with a
/// scrollbar signalling position in the full inventory. Rows resolve their
/// icons as they enter the viewport.
fn catalog_list(
    id_base: &'static str,
    rows: Arc<Vec<ProfileChoice>>,
    catalog: Entity<AppCatalogPicker>,
    actions: ProfileScopeActions,
    popover: WeakEntity<PopoverState>,
    scroll: &UniformListScrollHandle,
    pal: Palette,
) -> gpui::Div {
    let count = rows.len();
    div()
        .relative()
        .h(px(application_list_height(count)))
        .w_full()
        .child(
            uniform_list(format!("{id_base}:application-catalog-list"), count, {
                move |visible_range, _window, cx| {
                    catalog.update(cx, |picker, cx| {
                        visible_range
                            .map(|index| {
                                let choice = rows[index].clone();
                                picker.ensure_icon(&choice.icon, cx);
                                let icon = picker.icon_state(&choice.icon);
                                application_row(
                                    id_base,
                                    choice,
                                    icon,
                                    actions.clone(),
                                    pal,
                                    popover.clone(),
                                )
                            })
                            .collect::<Vec<_>>()
                    })
                }
            })
            .track_scroll(scroll)
            .h_full()
            .w_full(),
        )
        .vertical_scrollbar(scroll)
}

fn applications_toggle(
    id_base: &'static str,
    expanded: bool,
    catalog: Entity<AppCatalogPicker>,
    pal: Palette,
) -> impl IntoElement {
    BaseButton::new(format!("{id_base}:all-applications-toggle"))
        .role(Role::Button)
        .aria_expanded(expanded)
        .w_full()
        .flex()
        .items_center()
        .justify_start()
        .gap_2()
        .px_2()
        .py_1p5()
        .rounded(pal.control_radius)
        .text_body()
        // Muted while collapsed so the section control reads apart from the
        // application rows; primary once open, over the accent fill.
        .text_color(if expanded {
            pal.text_primary
        } else {
            pal.text_muted
        })
        .selected_fill(expanded)
        .pressable_fill(expanded, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .child(
            // The chevron sits centred in a row-icon-wide slot so the label
            // starts where the application names below do.
            h_flex()
                .w(px(ROW_ICON_EDGE))
                .flex_none()
                .justify_center()
                .child(
                    Icon::new(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size_4(),
                ),
        )
        .child(tr!("profiles.all_applications"))
        .on_click(move |_event, _window, cx| {
            catalog.update(cx, AppCatalogPicker::toggle_expanded);
        })
}

fn profile_matches_query(choice: &ProfileChoice, query: &str) -> bool {
    query.is_empty()
        || choice.name.to_lowercase().contains(query)
        || choice.app.to_lowercase().contains(query)
}

fn application_row(
    id_base: &'static str,
    choice: ProfileChoice,
    icon: ApplicationIconState,
    actions: ProfileScopeActions,
    pal: Palette,
    popover: WeakEntity<PopoverState>,
) -> gpui::Div {
    let app = choice.app.clone();
    let aria_label = format!("{}: {}", choice.name, choice.app);
    div().h(px(APP_ROW_H)).child(
        MenuRow::new(format!("{id_base}:catalog-app:{}", choice.app))
            .role(Role::MenuItem)
            .aria_label(aria_label)
            .child(
                h_flex()
                    .min_w_0()
                    .items_center()
                    .gap_2()
                    .child(application_mark(icon, &choice.name, ROW_ICON_EDGE, pal))
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().truncate().text_body().child(choice.name))
                            .child(
                                div()
                                    .truncate()
                                    .text_caption()
                                    .text_color(pal.text_muted)
                                    .child(choice.app),
                            ),
                    ),
            )
            .on_click(move |_event, window, cx| {
                actions.select(Some(app.clone()), cx);
                if let Some(popover) = popover.upgrade() {
                    popover.update(cx, |state, cx| state.dismiss(window, cx));
                }
            }),
    )
}

fn catalog_message(message: gpui::SharedString, pal: Palette) -> impl IntoElement {
    div()
        .px_2()
        .py_2()
        .text_caption()
        .text_color(pal.text_muted)
        .child(message)
}

fn application_list_height(rows: usize) -> f32 {
    match rows.min(6) {
        0 => 0.,
        1 => APP_ROW_H,
        2 => APP_ROW_H * 2.,
        3 => APP_ROW_H * 3.,
        4 => APP_ROW_H * 4.,
        5 => APP_ROW_H * 5.,
        _ => APP_ROW_H * 6.,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::{
        Context, InteractiveElement as _, IntoElement, Modifiers, ParentElement as _, Render,
        ScrollDelta, ScrollEvent, Styled as _, TestAppContext, TouchPhase, Window, div, point, px,
        uniform_list,
    };
    use gpui_kit::component::button::Button;
    use gpui_kit::component::popover::Popover;

    use super::{APP_ROW_H, executable_identifier};
    use crate::features::binding_editor::compact_panel;
    use crate::ui::components::MenuRow;
    use crate::ui::theme;

    /// The Add-app popover structure — unstyled popover, `compact_panel`
    /// surface, `uniform_list` catalog — with rows that record activation
    /// instead of touching `AppState`.
    struct PickerScrollHarness {
        clicked: Rc<RefCell<Option<usize>>>,
    }

    impl Render for PickerScrollHarness {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let pal = theme::palette(cx);
            let clicked = self.clicked.clone();
            Popover::new("add-app-popover")
                .appearance(false)
                .trigger(Button::new("add-app-profile").label("Add app"))
                .content(move |_state, _window, _cx| {
                    let clicked = clicked.clone();
                    compact_panel(pal).w(px(320.)).child(
                        uniform_list(
                            "application-catalog-list",
                            30,
                            move |range, _window, _cx| {
                                range
                                    .map(|index| {
                                        let clicked = clicked.clone();
                                        div()
                                            .h(px(APP_ROW_H))
                                            .debug_selector(move || format!("app-row-{index}"))
                                            .child(
                                                MenuRow::new(("catalog-app", index))
                                                    .child(format!("App {index}"))
                                                    .on_click(move |_, _, _| {
                                                        clicked.replace(Some(index));
                                                    }),
                                            )
                                    })
                                    .collect::<Vec<_>>()
                            },
                        )
                        .h(px(APP_ROW_H * 6.))
                        .w_full(),
                    )
                })
        }
    }

    #[gpui::test]
    fn catalog_list_scrolls_inside_the_picker_popover(cx: &mut TestAppContext) {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(gpui_kit::init);
        let clicked: Rc<RefCell<Option<usize>>> = Rc::default();
        let (_, cx) = cx.add_window_view({
            let clicked = clicked.clone();
            move |_, _| PickerScrollHarness { clicked }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Open through the trigger, then let the deferred popup capture its
        // anchor and paint the content on the following frame.
        cx.simulate_click(point(px(20.), px(10.)), Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let first_row = cx
            .debug_bounds("app-row-0")
            .expect("the catalog list renders in the popover");
        let cursor = first_row.center();
        cx.simulate_click(cursor, Modifiers::default());
        assert_eq!(*clicked.borrow(), Some(0));

        cx.simulate_event(ScrollEvent {
            position: cursor,
            delta: ScrollDelta::Lines(point(0., -5.)),
            modifiers: Modifiers::default(),
            touch_phase: TouchPhase::Moved,
            source: gpui::ScrollSource::Pointer,
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        assert_ne!(
            cx.debug_bounds("app-row-0"),
            Some(first_row),
            "wheel over the catalog list must scroll it"
        );
        cx.simulate_click(cursor, Modifiers::default());
        assert_ne!(
            *clicked.borrow(),
            Some(0),
            "after scrolling a different row sits under the cursor"
        );
    }

    #[test]
    fn a_chosen_executable_is_keyed_like_a_foreground_application() {
        use std::path::Path;
        assert_eq!(
            executable_identifier(Path::new(r"D:\Games\Tool\My Tool.EXE")).as_deref(),
            Some(r"d:\games\tool\my tool.exe")
        );
        assert_eq!(
            executable_identifier(Path::new(r"\\?\C:\Apps\Run.exe")).as_deref(),
            Some(r"c:\apps\run.exe")
        );
        assert_eq!(
            executable_identifier(Path::new("C:/Apps/run.exe")).as_deref(),
            Some(r"c:\apps\run.exe")
        );
        assert_eq!(executable_identifier(Path::new(r"C:\Apps\notes.txt")), None);
        assert_eq!(executable_identifier(Path::new(r"C:\Apps\run")), None);
    }

    /// The file dialog's answer is applied only to what it was opened for:
    /// not after the selected device changed, and not after the editor that
    /// opened it went away.
    #[gpui::test]
    fn application_browse_discards_changed_scope(cx: &mut TestAppContext) {
        use gpui::AppContext as _;

        use super::{BrowseScope, finish_browse};
        use crate::features::profiles::ProfileScopeActions;
        use crate::services::assets::AssetResolver;
        use crate::state::tests::direct_inventory;
        use crate::state::{AppState, Sources};

        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        cx.update(|cx| {
            let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let resolver = AssetResolver::new();
            let inventories = [
                direct_inventory([0xa3, 0x93, 0xca, 1]),
                direct_inventory([0xa3, 0x93, 0xca, 2]),
            ];
            let state = cx.new(|_| {
                AppState::new(Sources {
                    inventories: &inventories,
                    ..Sources::in_memory(
                        openlogi_core::config::Config::ephemeral(),
                        &resolver,
                        commands,
                    )
                })
            });
            AppState::set_global(state, cx);
        });
        let select = |index: usize, cx: &mut TestAppContext| {
            cx.update(|cx| AppState::apply(cx, |state| state.select_device(index)));
        };
        select(0, cx);
        let device = cx.update(|cx| {
            AppState::try_read(cx)
                .and_then(AppState::current_record)
                .expect("a device is selected")
                .device_key()
        });
        let opened: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
        let actions = ProfileScopeActions::new(
            device.clone(),
            {
                let opened = opened.clone();
                move |app, _| opened.borrow_mut().push(app)
            },
            |_, _, _| {},
            |_, _, _| {},
            |_, _, _| {},
        );
        let editor = cx.update(|cx| cx.new(|_| ()));
        let scope = BrowseScope {
            device,
            editor: editor.downgrade().into(),
        };
        let paths = [std::path::PathBuf::from(r"C:\Games\Tool.exe")];

        // Unchanged scope: the profile opens.
        assert!(cx.update(|cx| finish_browse(&scope, &paths, &actions, cx)));
        assert_eq!(*opened.borrow(), [Some(r"c:\games\tool.exe".to_string())]);

        // Another device was selected while the dialog was open.
        select(1, cx);
        assert!(!cx.update(|cx| finish_browse(&scope, &paths, &actions, cx)));
        assert_eq!(opened.borrow().len(), 1);

        // Back on the device, but the editor that opened the dialog is gone.
        select(0, cx);
        assert!(cx.update(|cx| finish_browse(&scope, &paths, &actions, cx)));
        drop(editor);
        cx.run_until_parked();
        assert!(!cx.update(|cx| finish_browse(&scope, &paths, &actions, cx)));
        assert_eq!(opened.borrow().len(), 2);
    }
}
