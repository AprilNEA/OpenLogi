//! The appearance of a keypad's LCD key: the panel tab that edits the
//! symbol (see [`super::key_symbol`]), label, colours, picture, and icon the
//! agent paints on the key, and the small pure rules behind it.
//!
//! Each face belongs to one grid key on one binding page, like the key's
//! binding, and is saved through [`AppState::commit_key_face`].

use std::path::Path;

use gpui::{
    App, AppContext as _, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    PathPromptOptions, SharedString, Styled, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::component::button::{Button, ButtonGroup, ButtonVariants as _};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{Disableable as _, Selectable as _, Sizable as _, h_flex, v_flex};
use openlogi_core::app::AppProfileKey;
use openlogi_core::binding::GridSlot;
use openlogi_core::config::{ConfigKey, KeyFaceStyle, KeySymbol, is_local_picture_path};
use tracing::debug;

use super::FunctionRowView;
use super::key_colors::{ColorField, background_section, text_and_icon_colors};
use super::key_symbol::{SymbolMode, symbol_section};
use crate::features::binding_editor::editor_section;
use crate::state::AppState;
use crate::ui::components::{Toggle, control_input, localize_placeholder};
use crate::ui::theme::{Palette, SelectableStyle as _, Typography as _};

/// The tallest the Appearance tab grows before it scrolls, in px.
const APPEARANCE_MAX_H: f32 = 520.;

/// Which part of a grid key the config panel edits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum KeyPanelTab {
    /// The action the key runs.
    #[default]
    Action,
    /// How the key's LCD face looks.
    Appearance,
    /// Whether the key shows a live value.
    Live,
}

/// The inputs of the grid key being styled: the label's two lines, the icon
/// search, the emoji field, and the custom colours. The label, the emoji and
/// a colour are saved when their input loses focus or Enter is pressed in
/// it, not per keystroke: every save repaints the key.
pub(super) struct FaceDraft {
    pub(super) slot: GridSlot,
    /// The saved face as these inputs last saw it.
    saved: KeyFaceStyle,
    pub(super) lines: [Entity<InputState>; 2],
    /// The Lucide search query; the grid follows it as it is typed.
    pub(super) search: Entity<InputState>,
    pub(super) emoji: Entity<InputState>,
    /// Which kind of symbol the Symbol section is choosing.
    pub(super) symbol_mode: SymbolMode,
    /// Each colour chooser's custom hex input, in [`ColorField::ALL`] order.
    pub(super) hex: [Entity<InputState>; 5],
    _subscriptions: Vec<Subscription>,
}

impl FaceDraft {
    /// Whether the face now saved as `style` was replaced from outside these
    /// inputs, which then show what is gone: resetting the app profile being
    /// edited removes its faces while the profile stays open.
    fn is_outdated_by(&self, style: &KeyFaceStyle) -> bool {
        style.label != self.saved.label || (style.is_default() && !self.saved.is_default())
    }

    /// Give the inputs their hints in the app's current language.
    fn localize(&self, window: &mut Window, cx: &mut App) {
        let [first, second] = &self.lines;
        let custom = tr!("keyboard.key_color_custom");
        let fields = [
            (first, tr!("keyboard.key_label_first_line")),
            (second, tr!("keyboard.key_label_second_line")),
            (&self.search, tr!("keyboard.key_symbol_search")),
            (&self.emoji, tr!("keyboard.key_symbol_emoji_placeholder")),
        ];
        let hex = self.hex.iter().map(|input| (input, custom.clone()));
        for (input, hint) in fields.into_iter().chain(hex) {
            localize_placeholder(input, hint, window, cx);
        }
    }
}

/// The face's label as the two lines the editor shows; a third line or more
/// is folded into the second, which is the last one the key draws.
pub(super) fn label_lines(style: &KeyFaceStyle) -> [String; 2] {
    let label = style.label.as_deref().unwrap_or_default();
    match label.split_once('\n') {
        Some((first, rest)) => [first.to_owned(), rest.replace('\n', " ")],
        None => [label.to_owned(), String::new()],
    }
}

/// The label two line inputs make: `None` when both are blank, one line
/// when the second is.
pub(super) fn joined_label(first: &str, second: &str) -> Option<String> {
    match (first.trim(), second.trim()) {
        ("", "") => None,
        (first, "") => Some(first.to_owned()),
        ("", second) => Some(second.to_owned()),
        (first, second) => Some(format!("{first}\n{second}")),
    }
}

/// Whether the agent can draw `path` on a key: a PNG or JPEG file, by its
/// extension, that is not on a network share or device path the agent never
/// reads ([`is_local_picture_path`]). Decided without touching the file.
pub(super) fn is_key_face_image(path: &Path) -> bool {
    is_local_picture_path(path)
        && path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| {
                ["png", "jpg", "jpeg"]
                    .iter()
                    .any(|known| ext.eq_ignore_ascii_case(known))
            })
}

/// What the Appearance tab's inputs last reported: a picture the keypad
/// cannot show, a custom colour that is no colour. It belongs to the draft
/// it was reported in, so it lives inside [`AppearanceState::Editing`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct AppearanceFeedback {
    /// The last picture chosen was not one the keypad can show.
    pub(super) image_rejected: bool,
    /// Which colour chooser's custom hex input holds no colour.
    pub(super) hex_invalid: Option<ColorField>,
}

/// The Appearance editor: closed, or editing one grid key's face together
/// with what its inputs reported. Its methods are the only writers, so
/// feedback can never outlive the draft it was given for — closing, a reset
/// and a change of key all drop both.
#[derive(Default)]
pub(super) enum AppearanceState {
    /// No face is being edited.
    #[default]
    Closed,
    /// The face of `draft.slot` is being edited.
    Editing {
        draft: Box<FaceDraft>,
        feedback: AppearanceFeedback,
    },
}

impl AppearanceState {
    /// The draft being edited, if any.
    pub(super) fn draft(&self) -> Option<&FaceDraft> {
        match self {
            Self::Closed => None,
            Self::Editing { draft, .. } => Some(draft.as_ref()),
        }
    }

    /// The draft, when it edits `slot`.
    pub(super) fn draft_for(&self, slot: GridSlot) -> Option<&FaceDraft> {
        self.draft().filter(|draft| draft.slot == slot)
    }

    /// The draft, mutably, when it edits `slot`.
    pub(super) fn draft_for_mut(&mut self, slot: GridSlot) -> Option<&mut FaceDraft> {
        match self {
            Self::Editing { draft, .. } if draft.slot == slot => Some(draft.as_mut()),
            Self::Closed | Self::Editing { .. } => None,
        }
    }

    /// What the open draft's inputs reported; nothing while closed.
    pub(super) fn feedback(&self) -> AppearanceFeedback {
        match self {
            Self::Closed => AppearanceFeedback::default(),
            Self::Editing { feedback, .. } => *feedback,
        }
    }

    /// Start editing with `draft`, with nothing reported yet.
    fn open(&mut self, draft: FaceDraft) {
        *self = Self::Editing {
            draft: Box::new(draft),
            feedback: AppearanceFeedback::default(),
        };
    }

    /// Stop editing, dropping the draft and everything it reported.
    pub(super) fn close(&mut self) {
        *self = Self::Closed;
    }

    /// Note whether the picture just chosen was refused. Nothing to note
    /// while closed.
    fn set_image_rejected(&mut self, rejected: bool) {
        if let Self::Editing { feedback, .. } = self {
            feedback.image_rejected = rejected;
        }
    }

    /// Note which custom colour input holds no colour, or none.
    pub(super) fn set_hex_invalid(&mut self, field: Option<ColorField>) {
        if let Self::Editing { feedback, .. } = self {
            feedback.hex_invalid = field;
        }
    }
}

/// A picture asked for one grid key's face on one device, in one profile.
/// The file chooser answers asynchronously, so its answer is applied only
/// while the editor still edits what it was asked for: a device, app profile
/// or key changed meanwhile would otherwise get the picture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct FacePick {
    target: FaceTarget,
    slot: GridSlot,
}

/// Where a key face edit saves to: the device's config key and the app
/// profile open on it (`None`: device-wide).
pub(super) type FaceTarget = (ConfigKey, Option<AppProfileKey>);

impl FacePick {
    /// A pick for `slot` saving to `target`.
    pub(super) fn new(target: FaceTarget, slot: GridSlot) -> Self {
        Self { target, slot }
    }

    /// Whether the selected `target` and the face being `editing` are still
    /// the ones this pick was asked for.
    pub(super) fn is_current(
        &self,
        target: Option<&FaceTarget>,
        editing: Option<GridSlot>,
    ) -> bool {
        target == Some(&self.target) && editing == Some(self.slot)
    }
}

/// Which events of a field save its text: Enter always, leaving the field
/// only when it was typed in since the last save. A preset picked or a profile
/// reset meanwhile leaves the field's text as it was, so an untouched field
/// must not save that older value over it.
fn saves_typed_text() -> impl FnMut(&InputEvent) -> bool {
    let mut typed = false;
    move |event| match event {
        InputEvent::Change => {
            typed = true;
            false
        }
        InputEvent::PressEnter { .. } => {
            typed = false;
            true
        }
        InputEvent::Blur => std::mem::take(&mut typed),
        InputEvent::Focus => false,
    }
}

/// Where a key face edit saves to now: the device
/// ([`AppState::key_face_device`]) and the profile open on it.
fn selected_target(cx: &App) -> Option<FaceTarget> {
    let state = AppState::try_read(cx)?;
    let device = state.key_face_device()?.to_owned();
    Some((device, state.editing_app().cloned()))
}

impl FunctionRowView {
    /// Make sure the label inputs edit `slot`, seeding them from its saved
    /// face when they were made for another key (or none), or for a face that
    /// is gone ([`FaceDraft::is_outdated_by`]).
    pub(super) fn ensure_face_draft(
        &mut self,
        slot: GridSlot,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let style = AppState::try_read(cx).map_or_default(|state| state.current_key_face(slot));
        if let Some(draft) = self.appearance.draft_for_mut(slot)
            && !draft.is_outdated_by(&style)
        {
            draft.saved = style;
            draft.localize(window, cx);
            return;
        }
        let [first, second] = label_lines(&style);
        let line = |seed: String, window: &mut Window, cx: &mut Context<Self>| {
            let input = cx.new(|cx| {
                let mut input = InputState::new(window, cx);
                if !seed.is_empty() {
                    input.set_value(seed, window, cx);
                }
                input
            });
            let mut saves = saves_typed_text();
            let subscription = cx.subscribe(&input, move |view, _, event: &InputEvent, cx| {
                if saves(event) {
                    view.commit_face_label(cx);
                }
            });
            (input, subscription)
        };
        let (first, first_sub) = line(first, window, cx);
        let (second, second_sub) = line(second, window, cx);
        let search = cx.new(|cx| InputState::new(window, cx));
        let search_sub = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let emoji_seed = match &style.symbol {
            Some(KeySymbol::Emoji(text)) => text.clone(),
            Some(KeySymbol::Lucide(_)) | None => String::new(),
        };
        let emoji = cx.new(|cx| {
            let mut input = InputState::new(window, cx);
            if !emoji_seed.is_empty() {
                input.set_value(emoji_seed, window, cx);
            }
            input
        });
        let mut saves = saves_typed_text();
        let emoji_sub = cx.subscribe(&emoji, move |view, _, event: &InputEvent, cx| {
            if saves(event) {
                view.commit_face_emoji(cx);
            }
        });
        let mut subscriptions = vec![first_sub, second_sub, search_sub, emoji_sub];
        let hex = ColorField::ALL.map(|field| {
            let input = cx.new(|cx| InputState::new(window, cx));
            let mut saves = saves_typed_text();
            subscriptions.push(
                cx.subscribe(&input, move |view, _, event: &InputEvent, cx| {
                    if saves(event) {
                        view.commit_face_hex(field, cx);
                        cx.notify();
                    }
                }),
            );
            input
        });
        let draft = FaceDraft {
            slot,
            lines: [first, second],
            search,
            emoji,
            symbol_mode: SymbolMode::of(style.symbol.as_ref()),
            saved: style,
            hex,
            _subscriptions: subscriptions,
        };
        draft.localize(window, cx);
        self.appearance.open(draft);
    }

    /// Save the label the two line inputs hold.
    fn commit_face_label(&mut self, cx: &mut Context<Self>) {
        let Some(draft) = self.appearance.draft() else {
            return;
        };
        let slot = draft.slot;
        let [first, second] = &draft.lines;
        let label = joined_label(&first.read(cx).value(), &second.read(cx).value());
        AppState::apply(cx, |state| {
            let style = KeyFaceStyle {
                label,
                ..state.current_key_face(slot)
            };
            state.commit_key_face(slot, style)
        });
        let saved = AppState::try_read(cx).map_or_default(|state| state.current_key_face(slot));
        if let Some(draft) = self.appearance.draft_for_mut(slot) {
            draft.saved = saved;
        }
    }

    /// Ask for a picture and put it on `slot`'s face; a file the agent
    /// cannot draw is refused with a note instead. The answer is dropped
    /// when the selected device, its open profile or the key being edited
    /// changed while the chooser was open (see [`FacePick`]).
    fn choose_face_image(slot: GridSlot, cx: &mut Context<Self>) {
        let Some(target) = selected_target(cx) else {
            return;
        };
        let pick = FacePick::new(target, slot);
        let selected = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("keyboard.key_choose_image")),
        });
        cx.spawn(async move |view, cx| {
            let Ok(Ok(Some(paths))) = selected.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            let _ = view.update(cx, |view, cx| {
                let target = selected_target(cx);
                let editing = view.appearance.draft().map(|draft| draft.slot);
                if !pick.is_current(target.as_ref(), editing) {
                    debug!(
                        ?pick,
                        "key picture chosen for a face no longer edited — dropped"
                    );
                    return;
                }
                let accepted = is_key_face_image(&path);
                view.appearance.set_image_rejected(!accepted);
                if accepted {
                    commit_face(cx, slot, |style| style.image = Some(path));
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The Appearance tab for grid key `slot`, scrolling within the panel:
    /// with the icon grid open it is taller than the window allows.
    pub(super) fn appearance_panel(
        &self,
        slot: GridSlot,
        view: &Entity<Self>,
        pal: Palette,
        cx: &App,
    ) -> impl IntoElement {
        let style = AppState::try_read(cx).map_or_default(|state| state.current_key_face(slot));
        let draft = self.appearance.draft_for(slot);
        let feedback = self.appearance.feedback();
        let symbol = draft.map(|draft| symbol_section(draft, style.symbol.as_ref(), view, pal, cx));
        let label = draft.map(|draft| {
            let [first, second] = &draft.lines;
            v_flex()
                .gap_1()
                .child(control_input(first))
                .child(control_input(second))
        });
        let icon = style.icon;
        let is_default = style.is_default();
        let view_for_reset = view.clone();

        let content = v_flex()
            .gap_1()
            .px_1()
            .pb_1()
            .child(editor_section(tr!("keyboard.key_symbol"), pal))
            .children(symbol)
            // Whether the action icon shows sits with the symbol that replaces it.
            .child(icon_row(slot, icon, pal))
            .child(editor_section(tr!("keyboard.key_label"), pal))
            .children(label.map(|label| div().px_2().child(label)))
            .child(editor_section(tr!("keyboard.key_background"), pal))
            .children(draft.map(|draft| {
                background_section(slot, &style, &draft.hex, feedback.hex_invalid, pal, cx)
            }))
            // A picture fills the key, so its background shows only behind
            // the label band; say so instead of letting a pick look ignored.
            .when(style.image.is_some(), |column| {
                column.child(
                    div()
                        .px_2()
                        .text_caption()
                        .text_color(pal.text_danger)
                        .child(tr!("keyboard.key_background_behind_image")),
                )
            })
            .children(draft.map(|draft| {
                text_and_icon_colors(slot, &style, &draft.hex, feedback.hex_invalid, pal)
            }))
            .child(editor_section(tr!("keyboard.key_image"), pal))
            .child(image_section(
                slot,
                style.image.as_deref(),
                feedback.image_rejected,
                view,
                pal,
            ))
            .child(
                div().px_1().pt_1().child(
                    Button::new("key-face-reset")
                        .debug_selector(|| "key-face-reset".into())
                        .ghost()
                        .small()
                        .label(tr!("keyboard.key_reset_appearance"))
                        .disabled(is_default)
                        .on_click(move |_, _, cx| {
                            AppState::apply(cx, |state| {
                                state.commit_key_face(slot, KeyFaceStyle::default())
                            });
                            // The label went too: reseed the inputs from the
                            // reset face on the next render, without what the
                            // old inputs reported.
                            view_for_reset.update(cx, |view, cx| {
                                view.appearance.close();
                                cx.notify();
                            });
                        }),
                ),
            );
        // The cap sits on a wrapper that may shrink, as in
        // `editor_scroll_list`: in a short window the panel's header keeps
        // its room and the controls scroll in what is left.
        v_flex().min_h_0().max_h(px(APPEARANCE_MAX_H)).child(
            div()
                .overflow_y_scrollbar()
                .id("key-face-scroll")
                .child(content),
        )
    }
}

/// The picture's name, and the buttons that choose or remove it.
fn image_section(
    slot: GridSlot,
    image: Option<&Path>,
    rejected: bool,
    view: &Entity<FunctionRowView>,
    pal: Palette,
) -> gpui::Div {
    let view = view.clone();
    v_flex()
        .px_2()
        .gap_1()
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .child(image.map_or_else(|| tr!("keyboard.key_no_image"), file_name)),
        )
        .child(
            h_flex()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("key-face-choose-image")
                        .outline()
                        .small()
                        .label(tr!("keyboard.key_choose_image"))
                        .on_click(move |_, _, cx| {
                            view.update(cx, |_, cx| FunctionRowView::choose_face_image(slot, cx));
                        }),
                )
                .child(
                    Button::new("key-face-remove-image")
                        .ghost()
                        .small()
                        .label(tr!("keyboard.key_remove_image"))
                        .disabled(image.is_none())
                        .on_click(move |_, _, cx| {
                            commit_face(cx, slot, |style| style.image = None);
                        }),
                ),
        )
        .when(rejected, |column| {
            column.child(
                div()
                    .debug_selector(|| "key-face-image-rejected".into())
                    .text_caption()
                    .text_color(pal.text_danger)
                    .child(tr!("keyboard.key_image_unsupported")),
            )
        })
}

/// Whether the key draws its action's icon.
fn icon_row(slot: GridSlot, icon: bool, pal: Palette) -> gpui::Div {
    h_flex()
        .px_2()
        .pt_2()
        .justify_between()
        .items_center()
        .child(
            div()
                .text_body()
                .text_color(pal.text_primary)
                .child(tr!("keyboard.key_show_icon")),
        )
        .child(
            div().debug_selector(|| "key-face-icon".into()).child(
                Toggle::new("key-face-icon")
                    .accessibility_label(tr!("keyboard.key_show_icon"))
                    .selected(icon)
                    .on_change(move |icon, _window, cx| {
                        let icon = *icon;
                        commit_face(cx, slot, |style| style.icon = icon);
                    }),
            ),
        )
}

/// Change one thing about `slot`'s saved face.
pub(super) fn commit_face(cx: &mut App, slot: GridSlot, change: impl FnOnce(&mut KeyFaceStyle)) {
    AppState::apply(cx, |state| {
        let mut style = state.current_key_face(slot);
        change(&mut style);
        state.commit_key_face(slot, style)
    });
}

/// The picture's file name, for the line that says which one the key shows.
fn file_name(path: &Path) -> SharedString {
    path.file_name()
        .map_or_else(
            || path.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        )
        .into()
}

/// The panel's tabs for a grid key: what it does, how it looks, and whether
/// it shows a live value.
pub(super) fn panel_tabs(
    tab: KeyPanelTab,
    view: &Entity<FunctionRowView>,
    cx: &App,
) -> impl IntoElement {
    let view = view.clone();
    let tabs = [
        KeyPanelTab::Action,
        KeyPanelTab::Appearance,
        KeyPanelTab::Live,
    ];
    ButtonGroup::new("key-panel-tabs")
        .outline()
        .small()
        .children(tabs.iter().map(|candidate| {
            Button::new(match candidate {
                KeyPanelTab::Action => "key-panel-tab-action",
                KeyPanelTab::Appearance => "key-panel-tab-appearance",
                KeyPanelTab::Live => "key-panel-tab-live",
            })
            .label(match candidate {
                KeyPanelTab::Action => tr!("keyboard.key_tab_action"),
                KeyPanelTab::Appearance => tr!("keyboard.key_appearance"),
                KeyPanelTab::Live => tr!("keyboard.live_tab"),
            })
            .selected(*candidate == tab)
            .selected_segment(*candidate == tab, cx)
        }))
        .on_click(move |indices: &Vec<usize>, _, cx| {
            if let Some(tab) = indices.first().and_then(|index| tabs.get(*index)) {
                view.update(cx, |view, cx| view.set_panel_tab(*tab, cx));
            }
        })
}
