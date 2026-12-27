//! Eight-slot Actions Ring editor for the active device.

mod action_icons;
mod editor;

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Window, div, prelude::FluentBuilder as _, px, rgb, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::{
    Icon, IconName, Selectable as _,
    button::{Button, ButtonGroup},
    h_flex,
    input::InputState,
    tooltip::Tooltip,
    v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingConfig, ActionRingEntry, ActionRingIcon, ActionRingLayout, ActionRingSize,
    ActionRingSlot, KeyCombo, RingAction, ShortcutLabel,
};
use openlogi_ui::action_icons::RING_CANCEL_ICON;

use self::action_icons::action_icon_path;
use self::editor::{PowerUserInputs, SlotDrafts, action_library};
use crate::features::binding_editor::{
    Recording, RecordsShortcut, ShortcutError, ShortcutRecorder,
};
use crate::features::keyboard::editors::{PowerUserKind, text_editor_placeholder};
use crate::state::{AppState, StateEvent};
use crate::ui::action::localized_action_label;
use crate::ui::components::{Toggle, stacked_row, toggle_row};
use crate::ui::theme::{self, Palette, PressableStyle as _, SelectableStyle as _, Typography as _};

/// Stateful Actions Ring editor. Ring configuration itself lives in
/// [`AppState`]; this entity owns selection and editor input state.
pub struct ActionRingPanel {
    focus_handle: FocusHandle,
    selected_slot: ActionRingSlot,
    application_input: Option<Entity<InputState>>,
    shortcut_input: Option<Entity<InputState>>,
    label_input: Option<Entity<InputState>>,
    /// The Record button's area; a recording lasts while focus stays in it.
    shortcut_record_focus: FocusHandle,
    /// The recording in progress, if any. Dropping it stops the recording.
    shortcut_recorder: Option<ShortcutRecorder>,
    /// Why the custom shortcut field was rejected, until it next changes.
    shortcut_error: Option<ShortcutError>,
    /// Why the name field was rejected, until it next changes.
    label_error: Option<ShortcutError>,
    /// The profile, slot, action and name the shortcut and name fields were
    /// last filled from. See [`ActionRingPanel::seed_slot_drafts`].
    seeded_from: Option<SeedKey>,
    type_text_input: Option<Entity<InputState>>,
    applescript_input: Option<Entity<InputState>>,
    shell_command_input: Option<Entity<InputState>>,
    library_scroll: ScrollHandle,
    #[expect(dead_code, reason = "held to keep the AppState subscription alive")]
    state_obs: Subscription,
}

impl ActionRingPanel {
    /// Create the editor and repaint it after any config/device change.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs =
            AppState::repaint_on(cx, |event| matches!(event, StateEvent::BindingsChanged(_)));
        Self {
            focus_handle: cx.focus_handle(),
            selected_slot: ActionRingSlot::Top,
            application_input: None,
            shortcut_input: None,
            label_input: None,
            shortcut_record_focus: cx.focus_handle(),
            shortcut_recorder: None,
            shortcut_error: None,
            label_error: None,
            seeded_from: None,
            type_text_input: None,
            applescript_input: None,
            shell_command_input: None,
            library_scroll: ScrollHandle::new(),
            state_obs,
        }
    }

    /// Get-or-create the three Power User text inputs, split out of `render`
    /// to keep it under clippy's line budget.
    fn power_user_inputs(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> PowerUserInputs {
        PowerUserInputs {
            type_text: editor_input(
                &mut self.type_text_input,
                text_editor_placeholder(PowerUserKind::TypeText),
                window,
                cx,
            ),
            applescript: editor_input(
                &mut self.applescript_input,
                text_editor_placeholder(PowerUserKind::RunAppleScript),
                window,
                cx,
            ),
            shell_command: editor_input(
                &mut self.shell_command_input,
                text_editor_placeholder(PowerUserKind::RunShellCommand),
                window,
                cx,
            ),
        }
    }
}

/// What the slot editor's shortcut and name fields were filled from.
#[derive(Clone, PartialEq, Eq)]
struct SeedKey {
    /// The device and application profile being edited, as
    /// [`AppState::action_ring_editor_owner`] names it.
    owner: (Option<String>, Option<String>),
    slot: ActionRingSlot,
    action: Option<Action>,
    label: Option<String>,
}

impl ActionRingPanel {
    /// Show `slot` in the slot editor. Callers must `cx.notify()`.
    fn select_slot(&mut self, slot: ActionRingSlot) {
        self.selected_slot = slot;
        // A recording belongs to the slot it was started for.
        self.shortcut_recorder = None;
    }

    /// Fill the shortcut and name fields from the selected slot, so they edit
    /// what the slot holds instead of starting blank. Another profile or slot
    /// refills both, so its drafts never carry over. Within a slot, each field
    /// refills only when its own saved value changes, so saving one keeps the
    /// other's draft.
    fn seed_slot_drafts(
        &mut self,
        entry: Option<&ActionRingEntry>,
        shortcut: &Entity<InputState>,
        label: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = SeedKey {
            owner: AppState::try_read(cx)
                .map_or_else(Default::default, AppState::action_ring_editor_owner),
            slot: self.selected_slot,
            action: entry.map(|entry| entry.action().clone()),
            label: entry.and_then(|entry| entry.custom_label().map(str::to_owned)),
        };
        if self.seeded_from.as_ref() == Some(&key) {
            return;
        }
        if self
            .seeded_from
            .as_ref()
            .is_some_and(|seeded| seeded.owner != key.owner)
        {
            // A recording belongs to the profile it was started for.
            self.shortcut_recorder = None;
        }
        let same_slot = self
            .seeded_from
            .as_ref()
            .filter(|seeded| seeded.owner == key.owner && seeded.slot == key.slot);
        let refill_shortcut = same_slot.is_none_or(|seeded| seeded.action != key.action);
        let refill_label = same_slot.is_none_or(|seeded| seeded.label != key.label);
        if refill_shortcut {
            let chord = match &key.action {
                Some(Action::CustomShortcut(shortcut)) => shortcut.combo().rendered_label(),
                _ => String::new(),
            };
            shortcut.update(cx, |input, cx| input.set_value(chord, window, cx));
            self.shortcut_error = None;
        }
        if refill_label {
            let name = key.label.clone().unwrap_or_default();
            label.update(cx, |input, cx| input.set_value(name, window, cx));
            self.label_error = None;
        }
        self.seeded_from = Some(key);
    }

    /// Commit the shortcut field as the selected slot's action, or show why
    /// it can't be.
    fn submit_shortcut(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.shortcut_input else {
            return;
        };
        let text = input.read(cx).value().to_string();
        match text.parse::<KeyCombo>() {
            Ok(combo) => {
                self.shortcut_error = None;
                let (_, layout) = action_ring_editor_state(cx);
                let replaced = layout
                    .slots
                    .get(&self.selected_slot)
                    .map(ActionRingEntry::action);
                let action = Action::CustomShortcut(combo.into()).keeping_shortcut_name(replaced);
                commit_slot_action(self.selected_slot, action, cx);
            }
            Err(_) => self.shortcut_error = Some(ShortcutError::Unrecognized),
        }
        cx.notify();
    }

    /// Commit the name field as the selected slot's name, or show why it
    /// can't be. A blank field restores the action's own name.
    fn submit_label(&mut self, cx: &mut Context<Self>) {
        let Some(input) = &self.label_input else {
            return;
        };
        let text = input.read(cx).value().to_string();
        match ShortcutLabel::parse_optional(&text) {
            Ok(label) => {
                self.label_error = None;
                let slot = self.selected_slot;
                AppState::apply(cx, |state| state.commit_action_ring_label(slot, label));
            }
            Err(_) => self.label_error = Some(ShortcutError::InvalidName),
        }
        cx.notify();
    }

    /// Start recording the custom shortcut, or stop the recording in
    /// progress.
    fn toggle_shortcut_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_recorder = match self.shortcut_recorder.take() {
            Some(_) => None,
            None => Some(ShortcutRecorder::start(
                &self.shortcut_record_focus,
                window,
                cx,
            )),
        };
        cx.notify();
    }

    /// The custom shortcut and name drafts the slot editor shows.
    fn slot_drafts(
        &mut self,
        label_placeholder: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<InputState>, Entity<InputState>) {
        let shortcut = slot_input(
            &mut self.shortcut_input,
            crate::features::binding_editor::shortcut_placeholder(),
            DraftField::Shortcut,
            window,
            cx,
        );
        let label = slot_input(
            &mut self.label_input,
            label_placeholder,
            DraftField::Label,
            window,
            cx,
        );
        (shortcut, label)
    }
}

impl RecordsShortcut for ActionRingPanel {
    /// A recorded chord fills the shortcut field, and Add commits it, as in
    /// the button picker. A key the recorder cannot turn into a chord shows
    /// the field's error and leaves the field as it was.
    fn shortcut_recorded(
        &mut self,
        recording: Recording,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.shortcut_recorder = None;
        match recording {
            Recording::Chord(combo) => {
                if let Some(input) = &self.shortcut_input {
                    input.update(cx, |input, cx| {
                        input.set_value(combo.rendered_label(), window, cx);
                    });
                }
                self.shortcut_error = None;
            }
            Recording::Cancelled => {}
            Recording::Unsupported => self.shortcut_error = Some(ShortcutError::Unrecognized),
            Recording::ShiftedSymbol => self.shortcut_error = Some(ShortcutError::ShiftedSymbol),
        }
        cx.notify();
    }
}

/// Which slot-editor draft a field holds.
#[derive(Clone, Copy)]
enum DraftField {
    Shortcut,
    Label,
}

/// Get-or-create a draft field. Editing it clears its error, and Enter
/// commits it like its button.
fn slot_input(
    state: &mut Option<Entity<InputState>>,
    placeholder: SharedString,
    field: DraftField,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    if let Some(input) = state {
        let input = input.clone();
        crate::ui::components::localize_placeholder(&input, placeholder, window, cx);
        return input;
    }
    let input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
    cx.subscribe_in(
        &input,
        window,
        move |panel, _, event: &InputEvent, _, cx| match (event, field) {
            (InputEvent::Change, DraftField::Shortcut) => {
                if panel.shortcut_error.take().is_some() {
                    cx.notify();
                }
            }
            (InputEvent::Change, DraftField::Label) => {
                if panel.label_error.take().is_some() {
                    cx.notify();
                }
            }
            (InputEvent::PressEnter { .. }, DraftField::Shortcut) => panel.submit_shortcut(cx),
            (InputEvent::PressEnter { .. }, DraftField::Label) => panel.submit_label(cx),
            _ => {}
        },
    )
    .detach();
    *state = Some(input.clone());
    input
}

fn commit_slot_action(slot: ActionRingSlot, action: Action, cx: &mut App) {
    if let Ok(action) = RingAction::new(action) {
        AppState::apply(cx, |state| {
            state.commit_action_ring_slot(slot, Some(action))
        });
    }
}

impl Focusable for ActionRingPanel {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for ActionRingPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let (ring, layout) = action_ring_editor_state(cx);
        let haptics_supported = current_device_supports_haptics(cx);
        let application_input = editor_input(
            &mut self.application_input,
            tr!("action_ring.application_folder_path_or_url"),
            window,
            cx,
        );
        let entry = layout.slots.get(&self.selected_slot);
        // The name field previews the name a blank field falls back to.
        let label_placeholder = entry.map_or_else(
            || tr!("action_ring.slot_name"),
            |entry| localized_action_label(entry.action()),
        );
        let (shortcut_input, label_input) = self.slot_drafts(label_placeholder, window, cx);
        self.seed_slot_drafts(entry, &shortcut_input, &label_input, window, cx);
        let power_user = self.power_user_inputs(window, cx);
        let view = cx.entity();
        let drafts = SlotDrafts {
            view: &view,
            shortcut: &shortcut_input,
            label: &label_input,
            shortcut_record_focus: &self.shortcut_record_focus,
            recording: self.shortcut_recorder.is_some(),
            shortcut_error: self.shortcut_error,
            label_error: self.label_error,
        };

        v_flex()
            .w_full()
            .gap_4()
            .tab_group()
            .track_focus(&self.focus_handle)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        div()
                            .text_subheading()
                            .child(tr!("action_ring.actions_ring")),
                    )
                    .child(
                        div()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(tr!("action_ring.action_ring_description")),
                    ),
            )
            .child(
                // The editor wraps below the ring when the window is too narrow
                // for both, rather than clipping them. The ring's own switches
                // sit under it, beside the taller editor, so the page fits one
                // screen at the larger interface scales.
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_start()
                    .justify_center()
                    .gap_4()
                    .child(
                        v_flex()
                            .flex_none()
                            .w(px(PREVIEW_SIZE))
                            .gap_4()
                            .child(ring_preview(&layout, self.selected_slot, &view, pal))
                            .child(ring_switches(&ring, haptics_supported, pal, cx)),
                    )
                    .child(action_library(
                        self.selected_slot,
                        entry,
                        &application_input,
                        &drafts,
                        &power_user,
                        &self.library_scroll,
                        pal,
                    )),
            )
    }
}

/// The settings that apply to the whole ring: whether a button press opens
/// it, its size, and its haptics on a device that has them.
fn ring_switches(
    ring: &ActionRingConfig,
    haptics_supported: bool,
    pal: Palette,
    cx: &App,
) -> impl IntoElement {
    v_flex()
        .gap_3()
        .child(toggle_row(
            "ring-enabled-row",
            pal,
            tr!("action_ring.enable_ring"),
            tr!("action_ring.open_at_the_current_cursor_position"),
            Toggle::new("ring-enabled-toggle")
                .selected(ring.enabled)
                .on_change(|enabled, _, cx| {
                    AppState::apply(cx, |state| state.commit_action_ring_enabled(*enabled));
                }),
        ))
        // Three segments beside the caption leave it a few words per line in
        // this column, so the segment goes under the text instead.
        .child(stacked_row(
            "ring-size-row",
            pal,
            tr!("action_ring.ring_size"),
            tr!("action_ring.ring_size_description"),
            size_segment(ring.size, cx),
        ))
        .when(haptics_supported, |switches| {
            switches.child(toggle_row(
                "ring-haptics-row",
                pal,
                tr!("action_ring.haptic_feedback"),
                tr!("action_ring.action_ring_haptic_description"),
                Toggle::new("ring-haptics-toggle")
                    .selected(ring.haptics)
                    .on_change(|haptics, _, cx| {
                        AppState::apply(cx, |state| state.commit_action_ring_haptics(*haptics));
                    }),
            ))
        })
}

fn action_ring_editor_state(cx: &Context<ActionRingPanel>) -> (ActionRingConfig, ActionRingLayout) {
    AppState::try_read(cx).map_or_else(
        || {
            let ring = ActionRingConfig::default();
            let layout = ring.default.clone();
            (ring, layout)
        },
        |state| {
            let ring = state.current_action_ring();
            let layout = state.current_action_ring_layout();
            (ring, layout)
        },
    )
}

fn editor_input(
    state: &mut Option<Entity<InputState>>,
    placeholder: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut Context<ActionRingPanel>,
) -> Entity<InputState> {
    let placeholder = placeholder.into();
    let state = state
        .get_or_insert_with(|| {
            cx.new(|cx| InputState::new(window, cx).placeholder(placeholder.clone()))
        })
        .clone();
    // Callers pass a per-render `tr!` string, so a cached input follows a live
    // language switch instead of keeping the placeholder it was built with.
    crate::ui::components::localize_placeholder(&state, placeholder, window, cx);
    state
}

/// Small / Medium / Large. Each button commits its own size: the group's own
/// `on_click` hears only pointer clicks, so Enter and Space on a focused
/// segment would not reach it.
fn size_segment(current: ActionRingSize, cx: &App) -> ButtonGroup {
    ButtonGroup::new("ring-size")
        .outline()
        .children(ActionRingSize::ALL.map(|size| {
            let (id, label) = match size {
                ActionRingSize::Small => ("ring-size-small", tr!("action_ring.size_small")),
                ActionRingSize::Medium => ("ring-size-medium", tr!("action_ring.size_medium")),
                ActionRingSize::Large => ("ring-size-large", tr!("action_ring.size_large")),
            };
            Button::new(id)
                .label(label)
                .selected(current == size)
                .selected_segment(current == size, cx)
                .on_click(move |_, _, cx| {
                    AppState::apply(cx, |state| state.commit_action_ring_size(size));
                })
        }))
}

fn current_device_supports_haptics(cx: &Context<ActionRingPanel>) -> bool {
    AppState::try_read(cx).is_some_and(|state| {
        state
            .current_record()
            .is_some_and(|record| record.capabilities_or_presumed().haptic_feedback)
    })
}

const PREVIEW_SIZE: f32 = 320.0;
const PREVIEW_RADIUS: f32 = 106.0;
const PREVIEW_SLOT_SIZE: f32 = 50.0;

fn ring_preview(
    layout: &ActionRingLayout,
    selected_slot: ActionRingSlot,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    div()
        .relative()
        .flex_none()
        .size(px(PREVIEW_SIZE))
        .child(
            div()
                .absolute()
                .left(px(24.0))
                .top(px(24.0))
                .size(px(PREVIEW_SIZE - 48.0))
                .rounded_full()
                .border_1()
                .border_color(pal.border)
                .bg(pal.panel),
        )
        .child(
            div()
                .absolute()
                .left(px(PREVIEW_SIZE / 2.0 - 24.0))
                .top(px(PREVIEW_SIZE / 2.0 - 24.0))
                .size(px(48.0))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .bg(pal.muted)
                // An `svg` paints only with its own text colour.
                .child(
                    svg()
                        .path(RING_CANCEL_ICON)
                        .size(px(20.0))
                        .flex_none()
                        .text_color(pal.text_muted),
                ),
        )
        .children(ActionRingSlot::ALL.into_iter().map(|slot| {
            slot_button(
                slot,
                layout.slots.get(&slot),
                selected_slot == slot,
                view,
                pal,
            )
        }))
}

fn slot_button(
    slot: ActionRingSlot,
    entry: Option<&ActionRingEntry>,
    selected: bool,
    view: &Entity<ActionRingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let index = slot.index();
    let (left, top) = slot.placement(PREVIEW_SIZE, PREVIEW_RADIUS, PREVIEW_SLOT_SIZE);
    let label = entry.map_or_else(
        || tr!("action_ring.empty_slot").to_string(),
        |entry| entry_caption(entry).to_string(),
    );
    let icon_path = entry.map(|entry| {
        entry.custom_icon().map_or_else(
            || action_icon_path(entry.action()),
            ActionRingIcon::asset_path,
        )
    });
    let accessible_label = label.clone();
    let selected_view = view.clone();

    BaseButton::new(("action-ring-slot", index))
        .debug_selector(move || format!("ring-slot-{index}"))
        .selected(selected)
        .absolute()
        .left(px(left))
        .top(px(top))
        .size(px(PREVIEW_SLOT_SIZE))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .border_2()
        .border_color(if selected {
            rgb(theme::ACCENT_BLUE).into()
        } else {
            pal.border
        })
        .bg(if selected {
            theme::accent_tint()
        } else {
            pal.control
        })
        .text_color(if selected {
            pal.text_primary
        } else {
            pal.text_muted
        })
        .cursor_pointer()
        .accessibility_label(accessible_label)
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .when_some(icon_path, |button, path| {
            button.child(svg().path(path).size(px(20.0)).text_color(if selected {
                pal.text_primary
            } else {
                pal.text_muted
            }))
        })
        .when(icon_path.is_none(), |button| {
            button.child(Icon::new(IconName::Plus).size_4())
        })
        .pressable_fill(selected, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .on_click(move |_, _, cx| {
            selected_view.update(cx, |panel, cx| {
                panel.select_slot(slot);
                cx.notify();
            });
        })
}

/// The name a populated slot shows in the preview: the label the user gave it,
/// verbatim, or its action's localized name. The agent makes the same choice
/// for the ring itself, so the preview and the ring name a slot alike.
fn entry_caption(entry: &ActionRingEntry) -> SharedString {
    entry.custom_label().map_or_else(
        || localized_action_label(entry.action()),
        |label| SharedString::from(label.to_owned()),
    )
}

#[cfg(test)]
mod tests;
