//! Shared action-catalog rows and menu surfaces used by binding editors.

use std::rc::Rc;

use gpui::{
    App, Entity, InteractiveElement, IntoElement, ParentElement, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled, Window, div, prelude::FluentBuilder as _, px, rems,
    rgb, svg,
};
use gpui_kit::component::{
    Icon, IconName, Selectable as _, Sizable as _,
    button::Button,
    h_flex,
    input::{Enter, Input, InputState},
    scroll::ScrollableElement,
    v_flex,
};
use openlogi_core::binding::{Action, ApplicationTarget, Category, GestureDirection};

#[cfg(test)]
pub(crate) use self::shortcut_field::ShortcutError;
pub(crate) use self::shortcut_field::{ShortcutField, ShortcutFieldState};
use crate::features::keyboard::editors::{PowerUserKind, text_editor_placeholder};
use crate::ui::action::localized_action_label;
use crate::ui::components::MenuRow;
use crate::ui::section::section_label;
use crate::ui::theme::{ACCENT_BLUE, FocusRingStyle as _, Palette, Typography as _};

mod shortcut_field;
mod shortcut_recorder;

/// Height cap shared by compact inspector and editor lists.
pub(crate) const EDITOR_LIST_MAX_H: f32 = 360.;

/// Commits a single-field editor, from its Add button or the Return key.
type SubmitFn = Rc<dyn Fn(&mut Window, &mut App)>;

/// Commit callback invoked when an action row is clicked.
pub(crate) type PickFn = Rc<dyn Fn(Action, &mut Window, &mut App)>;

/// The action catalog grouped by [`Category`], preserving catalog order within
/// each group and first-seen order across groups.
pub(crate) fn grouped_catalog() -> Vec<(Category, Vec<Action>)> {
    let mut sections: Vec<(Category, Vec<Action>)> = Vec::new();
    for action in Action::catalog() {
        let category = action.category();
        if let Some(section) = sections
            .iter_mut()
            .find(|(existing, _)| *existing == category)
        {
            section.1.push(action);
        } else {
            sections.push((category, vec![action]));
        }
    }
    sections
}

/// Icon for a gesture-mode button's five-direction summary.
pub(crate) const GESTURE_BUTTON_ICON: &str = "action-icons/move.svg";

/// Icon for one gesture direction: an arrow away from the centre, or the
/// centre itself for the click. Four come from gpui-component's bundled set
/// and the dot is vendored, but all five are lucide at the same stroke weight
/// as the action icons they sit above.
pub(crate) fn gesture_direction_icon(direction: GestureDirection) -> Icon {
    match direction {
        GestureDirection::Up => Icon::new(IconName::ArrowUp),
        GestureDirection::Down => Icon::new(IconName::ArrowDown),
        GestureDirection::Left => Icon::new(IconName::ArrowLeft),
        GestureDirection::Right => Icon::new(IconName::ArrowRight),
        GestureDirection::Click => Icon::empty().path("action-icons/circle-dot.svg"),
    }
}

/// Asset path of the vendored glyph for an action. Exhaustive so a new action
/// must deliberately choose an icon.
pub(crate) fn action_icon_path(action: &Action) -> &'static str {
    match action {
        Action::None => "action-icons/ban.svg",
        Action::LeftClick | Action::RightClick => "action-icons/mouse-pointer-click.svg",
        Action::MiddleClick => "action-icons/mouse.svg",
        Action::MouseBack => "action-icons/circle-arrow-left.svg",
        Action::MouseForward => "action-icons/circle-arrow-right.svg",
        Action::Copy => "action-icons/copy.svg",
        Action::Paste => "action-icons/clipboard-paste.svg",
        Action::Cut => "action-icons/scissors.svg",
        Action::Undo => "action-icons/undo-2.svg",
        Action::Redo => "action-icons/redo-2.svg",
        Action::SelectAll | Action::Workflow(_) => "action-icons/list-checks.svg",
        Action::Find => "action-icons/search.svg",
        Action::Save => "action-icons/save.svg",
        Action::BrowserBack => "action-icons/arrow-left.svg",
        Action::BrowserForward => "action-icons/arrow-right.svg",
        Action::NewTab => "action-icons/square-plus.svg",
        Action::CloseTab => "action-icons/square-x.svg",
        Action::ReopenTab => "action-icons/rotate-ccw.svg",
        Action::NextTab | Action::NextKeypadPage => "action-icons/chevron-right.svg",
        Action::PrevTab | Action::PreviousKeypadPage => "action-icons/chevron-left.svg",
        Action::ReloadPage => "action-icons/rotate-cw.svg",
        Action::MissionControl | Action::ShowActionsRing => "action-icons/layout-grid.svg",
        Action::AppExpose | Action::GShift => "action-icons/layers.svg",
        Action::PreviousDesktop => "action-icons/square-arrow-left.svg",
        Action::NextDesktop => "action-icons/square-arrow-right.svg",
        Action::ShowDesktop => "action-icons/monitor.svg",
        Action::LaunchpadShow | Action::OpenApplication(_) => "action-icons/grid-3x3.svg",
        Action::LockScreen => "action-icons/lock.svg",
        Action::Screenshot | Action::CaptureRegion => "action-icons/camera.svg",
        Action::Sleep => "action-icons/moon.svg",
        Action::PlayPause => "action-icons/play.svg",
        Action::NextTrack => "action-icons/skip-forward.svg",
        Action::PrevTrack => "action-icons/skip-back.svg",
        Action::VolumeUp => "action-icons/volume-2.svg",
        Action::VolumeDown => "action-icons/volume-1.svg",
        Action::MuteVolume => "action-icons/volume-x.svg",
        Action::CycleDpiPresets
        | Action::SetDpiPreset(_)
        | Action::TogglePrecisionMode
        | Action::DpiShift => "action-icons/gauge.svg",
        Action::ToggleSmartShift => "action-icons/refresh-cw.svg",
        Action::EasySwitchChannel1 => "action-icons/square-1.svg",
        Action::EasySwitchChannel2 => "action-icons/square-2.svg",
        Action::EasySwitchChannel3 => "action-icons/square-3.svg",
        Action::ScrollUp | Action::NextDpiPreset => "action-icons/chevrons-up.svg",
        Action::ScrollDown | Action::PreviousDpiPreset => "action-icons/chevrons-down.svg",
        Action::HorizontalScrollLeft => "action-icons/chevrons-left.svg",
        Action::HorizontalScrollRight => "action-icons/chevrons-right.svg",
        Action::CustomShortcut(_)
        | Action::HoldShortcut(_)
        | Action::TapKeyHoldingModifiers(_)
        | Action::HoldModifier(_)
        | Action::TypeText(_) => "action-icons/keyboard.svg",
        Action::RunAppleScript(_) | Action::RunShellCommand(_) => "action-icons/terminal.svg",
    }
}

/// What a picker offers beyond the catalog, and what of it it leaves out.
#[derive(Clone, Copy, Default)]
pub(crate) struct ActionOffer<'a> {
    pub extra: &'a [Action],
    pub hidden: &'a [Action],
}

pub(crate) fn action_rows_with(
    id_prefix: &'static str,
    current: Option<&Action>,
    query: &str,
    offer: ActionOffer<'_>,
    on_pick: &PickFn,
    pal: Palette,
) -> Vec<gpui::Div> {
    let query = query.trim().to_lowercase();
    let mut catalog_index = 0usize;
    let mut sections = Vec::new();
    for (category, mut actions) in grouped_catalog() {
        actions.extend(
            offer
                .extra
                .iter()
                .filter(|a| a.category() == category)
                .cloned(),
        );
        actions.retain(|action| !offer.hidden.contains(action));
        let category_label = rust_i18n::t!(category.translation_key());
        let category_matches = category_label.to_lowercase().contains(&query);
        // Number the full catalog before filtering so typing in the search box
        // never changes an action row's element identity.
        let actions: Vec<(usize, Action)> = actions
            .into_iter()
            .map(|action| {
                let key = catalog_index;
                catalog_index += 1;
                (key, action)
            })
            .filter(|(_, action)| {
                query.is_empty()
                    || category_matches
                    || localized_action_label(action)
                        .to_lowercase()
                        .contains(&query)
                    || action.label().to_lowercase().contains(&query)
            })
            .collect();
        if actions.is_empty() {
            continue;
        }
        sections.push(
            v_flex()
                .child(editor_section(category_label.into_owned(), pal))
                .children(actions.into_iter().map(|(action_key, action)| {
                    let selected = current == Some(&action);
                    let label = localized_action_label(&action);
                    let accessible_label = label.clone();
                    let icon_path = action_icon_path(&action);
                    let on_pick = on_pick.clone();
                    MenuRow::new((id_prefix, action_key))
                        .debug_selector(|| format!("{id_prefix}-{action:?}"))
                        .selected(selected)
                        .role(Role::MenuItem)
                        .aria_label(accessible_label)
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    svg()
                                        .path(icon_path)
                                        .size_4()
                                        .flex_none()
                                        .text_color(pal.text_muted),
                                )
                                .child(div().child(label)),
                        )
                        .when(selected, |row| {
                            row.child(
                                div()
                                    .debug_selector(|| format!("{id_prefix}-{action:?}-check"))
                                    .flex_none()
                                    .size_3()
                                    .child(
                                        Icon::new(IconName::Check)
                                            .size_3()
                                            .text_color(rgb(ACCENT_BLUE)),
                                    ),
                            )
                        })
                        .on_click(move |_event, window, cx| (on_pick)(action.clone(), window, cx))
                })),
        );
    }
    sections
}

/// Shared card surface for compact binding panels and menus.
pub(crate) fn compact_panel(pal: Palette) -> gpui::Div {
    v_flex()
        .bg(pal.panel)
        .border_1()
        .border_color(pal.border)
        .rounded(pal.card_radius)
        .shadow_md()
        .p_1p5()
}

/// A group heading inset to line up with the rows under it.
pub(crate) fn editor_section(label: impl Into<gpui::SharedString>, pal: Palette) -> gpui::Div {
    section_label(label, pal).w_full().px_2().pt_2().pb_0p5()
}

/// Compact editor title.
pub(crate) fn title(text: impl Into<gpui::SharedString>, pal: Palette) -> impl IntoElement {
    div()
        .px_2()
        .pb_1()
        .text_subheading()
        .text_color(pal.text_muted)
        .child(text.into())
}

/// Hairline separating compact editor regions.
pub(crate) fn divider(pal: Palette) -> impl IntoElement {
    div().mb_1().h(px(1.)).w_full().bg(pal.border)
}

/// Height-capped scroll region for compact editor rows, with the app's
/// scrollbar so a list taller than the cap shows that it scrolls.
///
/// The cap sits on a wrapper, not on the scrolled element:
/// [`ScrollableElement::overflow_y_scrollbar`] keeps that element as the
/// scrolled content, so a `max_h` on it would clamp the content to the
/// viewport and leave nothing to scroll.
pub(crate) fn editor_scroll_list(
    id: &'static str,
    rows: impl IntoIterator<Item = impl IntoElement>,
) -> impl IntoElement {
    v_flex().max_h(px(EDITOR_LIST_MAX_H)).child(
        div()
            .overflow_y_scrollbar()
            // Every list shares this call site, which is the default
            // scroll-state key; the caller's id keeps each list's position.
            .id(id)
            .children(rows),
    )
}

/// [`application_field`] under its own heading, for a panel whose title does
/// not name the field already.
pub(crate) fn application_editor(
    id_prefix: &'static str,
    input: &Entity<InputState>,
    invalid: bool,
    on_invalid: Rc<dyn Fn(&mut App)>,
    on_pick: &PickFn,
    pal: Palette,
) -> impl IntoElement {
    v_flex()
        .w_full()
        .gap_1p5()
        .child(section_label(
            tr!("action_ring.open_application_or_folder"),
            pal,
        ))
        .child(application_field(
            id_prefix, input, invalid, on_invalid, on_pick, pal,
        ))
}

/// The "Open Application or Folder" field, without a heading. `on_pick`
/// receives the validated target, `on_invalid` runs when Add is pressed on a
/// blank path so the owner can set `invalid`.
pub(crate) fn application_field(
    id_prefix: &'static str,
    input: &Entity<InputState>,
    invalid: bool,
    on_invalid: Rc<dyn Fn(&mut App)>,
    on_pick: &PickFn,
    pal: Palette,
) -> gpui::Div {
    let on_pick = on_pick.clone();
    add_field(
        FieldSpec {
            id_prefix,
            field: "application",
            label: tr!("action_ring.open_application_or_folder"),
            placeholder: tr!("action_ring.application_folder_path_or_url"),
        },
        input,
        invalid,
        move |path, window, cx| match ApplicationTarget::new(path, "") {
            Ok(target) => (on_pick)(Action::OpenApplication(target), window, cx),
            Err(_) => (on_invalid)(cx),
        },
        pal,
    )
}

/// A single-field "Run Shell Command" editor, matching the Action Ring
/// editor's Power User text field. Shared the same way as
/// [`application_editor`]: `on_pick` receives the command, `on_invalid` runs
/// when Add is pressed on a blank command so the owner can set `invalid`.
pub(crate) fn command_editor(
    id_prefix: &'static str,
    input: &Entity<InputState>,
    invalid: bool,
    on_invalid: Rc<dyn Fn(&mut App)>,
    on_pick: &PickFn,
    pal: Palette,
) -> impl IntoElement {
    let on_pick = on_pick.clone();
    add_field_editor(
        FieldSpec {
            id_prefix,
            field: "command",
            label: tr!("actions.run_shell_command_heading"),
            placeholder: text_editor_placeholder(PowerUserKind::RunShellCommand),
        },
        input,
        invalid,
        move |command, window, cx| match run_command_action(command) {
            Some(action) => (on_pick)(action, window, cx),
            None => (on_invalid)(cx),
        },
        pal,
    )
}

/// The action a Run Command field commits, or `None` for a blank command,
/// which would run nothing.
fn run_command_action(command: String) -> Option<Action> {
    if command.trim().is_empty() {
        None
    } else {
        Some(Action::RunShellCommand(command))
    }
}

/// The recessed box custom-action fields are entered in: content on the left,
/// and the command that commits it inside the trailing edge.
pub(crate) fn field_well<E: Styled>(element: E, pal: Palette) -> E {
    element
        .flex()
        .items_center()
        .w_full()
        .h(rems(2.5))
        .pl_2p5()
        .pr_1()
        .gap_1()
        .rounded(pal.control_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.muted)
        .text_body()
}

/// Identity and copy for a single-field custom-action editor.
pub(crate) struct FieldSpec {
    pub id_prefix: &'static str,
    pub field: &'static str,
    pub label: SharedString,
    pub placeholder: SharedString,
}

/// A borderless [`Input`] inside a [`field_well`], painting its placeholder
/// with [`Styled::truncate`] so long hints end in an ellipsis instead of
/// clipping mid-character. Callers leave [`InputState`]'s own placeholder empty
/// so the two never paint over each other.
#[derive(IntoElement)]
pub(crate) struct WellInput {
    input: Entity<InputState>,
    placeholder: SharedString,
    label: SharedString,
    cleanable: bool,
    pal: Palette,
}

impl WellInput {
    pub(crate) fn new(
        input: &Entity<InputState>,
        placeholder: impl Into<SharedString>,
        label: impl Into<SharedString>,
        pal: Palette,
    ) -> Self {
        Self {
            input: input.clone(),
            placeholder: placeholder.into(),
            label: label.into(),
            cleanable: false,
            pal,
        }
    }

    #[must_use]
    pub(crate) fn cleanable(mut self, cleanable: bool) -> Self {
        self.cleanable = cleanable;
        self
    }

    fn render_with_layout(self, cx: &App) -> (gpui::Div, Option<gpui::TextLayout>) {
        let state = self.input.read(cx);
        debug_assert!(
            state.presentation().placeholder().is_empty(),
            "WellInput paints the placeholder itself so it can ellipsize; leave InputState's placeholder empty"
        );
        let placeholder = (!self.placeholder.is_empty() && state.value().is_empty())
            .then(|| gpui::StyledText::new(self.placeholder));
        let layout = placeholder.as_ref().map(|text| text.layout().clone());
        let element = div()
            .relative()
            .w_full()
            .min_w_0()
            .when_some(placeholder, |slot, text| {
                slot.child(
                    div()
                        .debug_selector(|| "well-input-placeholder".into())
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .overflow_hidden()
                        .child(
                            div()
                                .min_w_0()
                                .w_full()
                                .truncate()
                                .text_body()
                                .text_color(self.pal.text_muted)
                                .child(text),
                        ),
                )
            })
            .child(
                Input::new(&self.input)
                    .small()
                    .appearance(false)
                    .px_0()
                    .cleanable(self.cleanable)
                    .aria_label(self.label),
            );
        (element, layout)
    }
}

impl RenderOnce for WellInput {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        self.render_with_layout(cx).0
    }
}

/// [`add_field`] under its own heading.
pub(crate) fn add_field_editor(
    spec: FieldSpec,
    input: &Entity<InputState>,
    invalid: bool,
    on_add: impl Fn(String, &mut Window, &mut App) + 'static,
    pal: Palette,
) -> impl IntoElement {
    let heading = spec.label.clone();
    v_flex()
        .w_full()
        .gap_1p5()
        .child(section_label(heading, pal))
        .child(add_field(spec, input, invalid, on_add, pal))
}

/// The text field, Add button and inline error every single-field
/// custom-action editor shares. `spec.label` names it to accessibility clients,
/// and `on_add` receives the field's text when Add or Return is pressed.
/// `spec.field` names the debug selectors `{id_prefix}-custom-{field}-input`,
/// `-add` and `-error`.
pub(crate) fn add_field(
    spec: FieldSpec,
    input: &Entity<InputState>,
    invalid: bool,
    on_add: impl Fn(String, &mut Window, &mut App) + 'static,
    pal: Palette,
) -> gpui::Div {
    let FieldSpec {
        id_prefix,
        field,
        label,
        placeholder,
    } = spec;
    let submit: SubmitFn = Rc::new({
        let input = input.clone();
        move |window, cx| on_add(input.read(cx).value().to_string(), window, cx)
    });
    let submit_on_return = submit.clone();
    v_flex()
        .w_full()
        .gap_1p5()
        .child(
            field_well(div().id(format!("{id_prefix}-custom-{field}")), pal)
                .when(invalid, |well| {
                    well.border_color(pal.text_danger)
                        .halo(pal.text_danger.opacity(0.12))
                })
                .capture_action(move |_: &Enter, window, cx| submit_on_return(window, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .debug_selector(move || format!("{id_prefix}-custom-{field}-input"))
                        .child(WellInput::new(input, placeholder, label, pal).cleanable(true)),
                )
                .child(
                    Button::new(format!("{id_prefix}-custom-{field}-add"))
                        .debug_selector(move || format!("{id_prefix}-custom-{field}-add"))
                        .small()
                        .h(rems(1.75))
                        .label(tr!("common.add"))
                        .on_click(move |_, window, cx| submit(window, cx)),
                ),
        )
        .when(invalid, |editor| {
            editor.child(
                div()
                    .debug_selector(move || format!("{id_prefix}-custom-{field}-error"))
                    .text_caption()
                    .text_color(pal.text_danger)
                    .child(tr!("action_ring.custom_action_invalid_input")),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gesture_action_catalog_includes_actions_ring() {
        let actions = grouped_catalog()
            .into_iter()
            .flat_map(|(_, actions)| actions)
            .collect::<Vec<_>>();
        assert!(actions.contains(&Action::ShowActionsRing));
    }

    #[test]
    fn run_command_field_commits_its_text_and_rejects_a_blank_command() {
        assert_eq!(
            run_command_action("snipaste snip".to_string()),
            Some(Action::RunShellCommand("snipaste snip".to_string()))
        );
        assert_eq!(run_command_action(String::new()), None);
        assert_eq!(run_command_action("  \t".to_string()), None);
    }

    /// [`action_icon_path`] is exhaustive over [`Action`], so the compiler
    /// catches a missing arm — but nothing checks that the path an arm names is
    /// actually embedded, and an unembedded path renders as a blank slot with
    /// no error anywhere. [`Action::catalog`] misses the parameterised arms,
    /// which hold the only references to the keyboard and terminal glyphs.
    #[test]
    fn every_reachable_action_icon_is_embedded() {
        use gpui::AssetSource as _;
        use openlogi_core::binding::ApplicationTarget;
        use openlogi_ui::action_icons::ActionIcons;

        let combo = || "Ctrl+A".parse().expect("Ctrl+A is a valid combo");
        let uncataloged = [
            Action::SetDpiPreset(0),
            Action::CustomShortcut(combo()),
            Action::HoldShortcut(combo()),
            Action::TapKeyHoldingModifiers(combo()),
            Action::HoldModifier("Ctrl".parse().expect("Ctrl is a valid modifier")),
            Action::TypeText(String::new()),
            Action::RunShellCommand(String::new()),
            Action::RunAppleScript(String::new()),
            Action::Workflow(Vec::new()),
            Action::OpenApplication(
                ApplicationTarget::new("/usr/bin/true", "true").expect("non-empty path"),
            ),
        ];
        for action in Action::catalog().into_iter().chain(uncataloged) {
            let path = action_icon_path(&action);
            assert!(
                matches!(ActionIcons.load(path), Ok(Some(_))),
                "{path}, bound to {action:?}, is not embedded"
            );
        }
    }

    const LONG_PLACEHOLDER: &str = "Application or folder path, or URL";

    struct WellInputHarness {
        input: Entity<InputState>,
        placeholder_layout: Option<gpui::TextLayout>,
    }

    impl gpui::Render for WellInputHarness {
        fn render(
            &mut self,
            _window: &mut Window,
            cx: &mut gpui::Context<Self>,
        ) -> impl IntoElement {
            let pal = crate::ui::theme::palette(cx);
            let (well, layout) = WellInput::new(
                &self.input,
                LONG_PLACEHOLDER,
                "Open Application or Folder",
                pal,
            )
            .cleanable(true)
            .render_with_layout(cx);
            self.placeholder_layout = layout;
            div()
                .w(px(140.))
                .child(field_well(div().id("well-input-test"), pal).child(well))
        }
    }

    /// `WellInput` truncates long placeholders with an ellipsis while empty
    /// (distinguishing ellipsis from plain clipping), hides the placeholder
    /// during both typed text and IME composition, and restores it once cleared.
    #[gpui::test]
    fn well_input_shows_truncating_placeholder_only_while_empty(cx: &mut gpui::TestAppContext) {
        use gpui::{AppContext as _, EntityInputHandler as _};

        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|window, cx| {
            let input = cx.new(|cx| InputState::new(window, cx));
            cx.subscribe(
                &input,
                |_, _, event: &gpui_kit::component::input::InputEvent, cx| {
                    if matches!(event, gpui_kit::component::input::InputEvent::Change) {
                        cx.notify();
                    }
                },
            )
            .detach();
            WellInputHarness {
                input,
                placeholder_layout: None,
            }
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let layout = view
            .read_with(cx, |view, _| view.placeholder_layout.clone())
            .expect("empty well builds placeholder layout");
        let rendered = layout.text();
        assert!(
            rendered.ends_with('…') && rendered != LONG_PLACEHOLDER,
            "narrow well must ellipsize the placeholder, got {rendered:?}"
        );
        assert!(
            rendered.starts_with("Application"),
            "ellipsized placeholder must keep its leading words, got {rendered:?}"
        );
        assert!(
            layout.bounds().size.width <= px(140.),
            "shaped placeholder {:?} must fit inside the 140px well",
            layout.bounds()
        );

        // IME preedit (uncommitted marked text) must hide the placeholder too.
        let input = view.read_with(cx, |view, _| view.input.clone());
        cx.update(|window, cx| {
            input.update(cx, |state, cx| {
                state.replace_and_mark_text_in_range(None, "ni", None, window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            view.read_with(cx, |view, _| view.placeholder_layout.is_none())
                && cx.debug_bounds("well-input-placeholder").is_none(),
            "IME marked text must hide the placeholder"
        );

        // Ordinary typed/set value hides the placeholder, clearing restores it.
        cx.update(|window, cx| {
            input.update(cx, |state, cx| {
                state.set_value("/Applications/Safari.app", window, cx);
            });
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(
            view.read_with(cx, |view, _| view.placeholder_layout.is_none())
                && cx.debug_bounds("well-input-placeholder").is_none(),
            "non-empty input must hide the placeholder"
        );

        cx.update(|window, cx| {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let restored = view
            .read_with(cx, |view, _| view.placeholder_layout.clone())
            .expect("clearing the input restores the placeholder");
        assert!(
            restored.text().ends_with('…'),
            "restored placeholder must still ellipsize, got {:?}",
            restored.text()
        );

        drop(view);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
    }
}
