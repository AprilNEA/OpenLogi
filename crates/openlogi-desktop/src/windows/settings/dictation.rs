//! The General page's dictation-toggle card: the switch, the button, and the
//! applications with the shortcut that starts and ends each one's dictation.

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px, rems,
};
use gpui_kit::component::{
    Disableable as _, IconName, IndexPath, Selectable as _,
    button::ButtonVariants as _,
    h_flex,
    select::{SelectEvent, SelectItem, SelectState},
    v_flex,
};
use openlogi_core::app::{executable_name, executable_profile_key};
use openlogi_core::binding::ButtonId;
use openlogi_core::config::{DictationApp, DictationConflict, DictationError, DictationToggle};

use crate::features::binding_editor::{Recording, RecordsShortcut, ShortcutRecorder};
use crate::features::profiles::{
    AppCatalogPicker, ProfileIconCache, add_application_popover, profile_name,
};
use crate::state::{AppState, DeviceRecord, StateEvent};
use crate::ui::action::localized_action_label;
use crate::ui::components::{Toggle, control_button, control_select, toggle_row};
use crate::ui::theme::{self, Palette, Typography as _};

/// Width of the button picker, in rems so it follows the interface scale.
const PICKER_W: f32 = 11.25;
/// Narrowest the application's name column gets before its row wraps.
const NAME_MIN_W: f32 = 9.375;

/// The buttons `record` can be the toggle on, from its measured (or last
/// known) capabilities alone. Only a device that measured a pointer sensor,
/// adjustable DPI (`0x2201` / `0x2202`) or motion scaling (`0x2205`), has the
/// middle and side buttons the OS hook remaps; a keyboard reports neither.
/// On such a device the gesture and DPI buttons follow HID++ reprogrammable
/// controls (`0x1b00`-`0x1b04`), and the haptic panel its `0x01a0` control.
/// Nothing while the capabilities are not known: which buttons the device
/// has is not known either.
fn offered_buttons(record: &DeviceRecord) -> Vec<ButtonId> {
    let Some(caps) = record.capabilities else {
        return Vec::new();
    };
    if !(caps.pointer || caps.pointer_scaling) {
        return Vec::new();
    }
    let mut buttons = Vec::new();
    if caps.haptic_panel {
        buttons.push(ButtonId::HapticPanel);
    }
    if caps.buttons {
        buttons.extend([ButtonId::GestureButton, ButtonId::DpiToggle]);
    }
    buttons.extend([ButtonId::MiddleClick, ButtonId::Back, ButtonId::Forward]);
    buttons
}

#[derive(Clone, PartialEq)]
struct ButtonOption(ButtonId);

impl SelectItem for ButtonOption {
    type Value = ButtonId;

    fn title(&self) -> SharedString {
        tr!(self.0.translation_key())
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// What the card is in the middle of. Every transition goes through
/// [`DictationPanel::set_edit`], so no half of one phase outlives it.
enum Edit {
    Idle,
    /// A change was refused; the message says why.
    Refused(SharedString),
    /// An application picked to add, waiting for its shortcut.
    Adding {
        exe: String,
        error: Option<SharedString>,
    },
    /// A shortcut is being recorded for `exe`: a new application when
    /// `adding`. The recorder is held for its drop, which stops it.
    Recording {
        exe: String,
        adding: bool,
        _recorder: ShortcutRecorder,
    },
    /// A change that replaces bindings the user made, asked about against the
    /// toggle and the device it was planned on.
    Confirming {
        next: DictationToggle,
        conflicts: Vec<DictationConflict>,
        base: Option<DictationToggle>,
        device: String,
    },
}

pub(super) struct DictationPanel {
    icons: ProfileIconCache,
    catalog: Entity<AppCatalogPicker>,
    buttons: Entity<SelectState<Vec<ButtonOption>>>,
    offered: Vec<ButtonId>,
    focus: FocusHandle,
    edit: Edit,
    /// The settings key of the device the card last showed.
    shown_device: Option<String>,
    _subscriptions: [Subscription; 3],
}

impl DictationPanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let icons = ProfileIconCache::default();
        let catalog = cx.new(|cx| AppCatalogPicker::new(icons.clone(), window, cx));
        let catalog_obs = cx.observe(&catalog, |_, _, cx| cx.notify());
        let buttons = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let button_sub = cx.subscribe_in(&buttons, window, Self::on_button_select);
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::SettingsChanged
                    | StateEvent::BindingsChanged(_)
                    | StateEvent::InventoryChanged
            )
        });
        Self {
            icons,
            catalog,
            buttons,
            offered: Vec::new(),
            focus: cx.focus_handle(),
            edit: Edit::Idle,
            shown_device: None,
            _subscriptions: [catalog_obs, button_sub, state_obs],
        }
    }

    fn saved(cx: &gpui::App) -> Option<DictationToggle> {
        AppState::try_read(cx).and_then(|state| state.app_settings().dictation_toggle.clone())
    }

    /// The saved toggle, or the one an empty card starts from.
    fn toggle(&self, cx: &gpui::App) -> DictationToggle {
        Self::saved(cx).unwrap_or_else(|| DictationToggle {
            enabled: false,
            button: self
                .offered
                .first()
                .copied()
                .unwrap_or(ButtonId::MiddleClick),
            apps: Vec::new(),
            previous: Vec::new(),
        })
    }

    /// The selected device's settings key, when the toggle can be saved on
    /// it: its bindings are saved and it has a button to offer.
    fn device(cx: &gpui::App) -> Option<String> {
        let state = AppState::try_read(cx)?;
        let record = state.current_record()?;
        (state.current_device_is_persistent() && !offered_buttons(record).is_empty())
            .then(|| record.config_key.clone())
    }

    /// Why the card cannot be edited, or `None` when it can.
    fn lock_reason(cx: &gpui::App) -> Option<SharedString> {
        if Self::device(cx).is_some() {
            return None;
        }
        let unknown = AppState::try_read(cx)
            .and_then(AppState::current_record)
            .is_some_and(|record| record.capabilities.is_none());
        Some(if unknown {
            tr!("app.dictation_buttons_unknown")
        } else {
            tr!("app.dictation_needs_mouse")
        })
    }

    /// Drop an application being added or a shortcut being recorded once
    /// another device is selected: either was begun for the device the card
    /// showed, and would save onto the new one.
    fn follow_device(&mut self, cx: &gpui::App) {
        let selected = AppState::try_read(cx)
            .and_then(AppState::current_record)
            .map(|record| record.config_key.clone());
        if selected == self.shown_device {
            return;
        }
        self.shown_device = selected;
        if matches!(self.edit, Edit::Adding { .. } | Edit::Recording { .. }) {
            self.edit = Edit::Idle;
        }
    }

    fn set_edit(&mut self, edit: Edit, cx: &mut Context<Self>) {
        self.edit = edit;
        cx.notify();
    }

    fn confirming(&self) -> bool {
        matches!(self.edit, Edit::Confirming { .. })
    }

    /// Save `next`, or ask first when it replaces bindings the user made. A
    /// refused change keeps a pending application waiting for another try.
    fn commit(&mut self, next: DictationToggle, cx: &mut Context<Self>) {
        let adding = match &self.edit {
            Edit::Adding { exe, .. }
            | Edit::Recording {
                exe, adding: true, ..
            } => Some(exe.clone()),
            _ => None,
        };
        let Some(device) = Self::device(cx) else {
            return;
        };
        let planned = AppState::try_read(cx).map(|state| state.dictation_conflicts(&next));
        let edit = match planned {
            Some(Err(error)) => {
                let error = error_text(&error, cx);
                match adding {
                    Some(exe) => Edit::Adding {
                        exe,
                        error: Some(error),
                    },
                    None => Edit::Refused(error),
                }
            }
            Some(Ok(conflicts)) if !conflicts.is_empty() => Edit::Confirming {
                next,
                conflicts,
                base: Self::saved(cx),
                device,
            },
            _ => {
                AppState::apply(cx, |state| state.commit_dictation(next));
                Edit::Idle
            }
        };
        self.set_edit(edit, cx);
    }

    /// Change the saved toggle with `edit`, unless a question is open.
    fn edit(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut DictationToggle)) {
        if self.confirming() {
            return;
        }
        let mut next = self.toggle(cx);
        edit(&mut next);
        self.commit(next, cx);
    }

    /// Apply the confirmed change, unless the toggle or the selected device
    /// changed since it was asked about.
    fn replace(&mut self, cx: &mut Context<Self>) {
        let Edit::Confirming {
            next, base, device, ..
        } = std::mem::replace(&mut self.edit, Edit::Idle)
        else {
            return;
        };
        let edit = if Self::saved(cx) == base && Self::device(cx).as_ref() == Some(&device) {
            AppState::apply(cx, |state| state.commit_dictation(next));
            Edit::Idle
        } else {
            Edit::Refused(tr!("app.dictation_changed_meanwhile"))
        };
        self.set_edit(edit, cx);
    }

    fn on_button_select(
        &mut self,
        buttons: &Entity<SelectState<Vec<ButtonOption>>>,
        event: &SelectEvent<Vec<ButtonOption>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(_) = event;
        if let Some(button) = buttons.read(cx).selected_value().copied() {
            self.edit(cx, |toggle| toggle.button = button);
        }
    }

    /// Record `exe`'s shortcut, or stop recording it.
    fn toggle_recording(&mut self, exe: &str, window: &mut Window, cx: &mut Context<Self>) {
        let adding = match &self.edit {
            Edit::Recording {
                exe: recording,
                adding,
                ..
            } if recording == exe => {
                let edit = if *adding {
                    Edit::Adding {
                        exe: exe.to_owned(),
                        error: None,
                    }
                } else {
                    Edit::Idle
                };
                self.set_edit(edit, cx);
                return;
            }
            Edit::Confirming { .. } => return,
            Edit::Adding { exe: draft, .. } => draft == exe,
            _ => false,
        };
        // The old recorder drops first, so its focus-out cannot end this one.
        self.edit = Edit::Idle;
        let recorder = ShortcutRecorder::start(&self.focus, window, cx);
        self.set_edit(
            Edit::Recording {
                exe: exe.to_owned(),
                adding,
                _recorder: recorder,
            },
            cx,
        );
    }

    /// Start adding `exe` by recording its shortcut.
    fn add(&mut self, exe: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirming() {
            return;
        }
        self.edit = Edit::Adding {
            exe: exe.to_owned(),
            error: None,
        };
        self.toggle_recording(exe, window, cx);
    }

    /// Offer the selected device's buttons, and show `button` as chosen when
    /// the device has it. A saved button it lacks is not offered: the card
    /// says it is missing.
    fn sync_buttons(&mut self, button: ButtonId, window: &mut Window, cx: &mut Context<Self>) {
        let offered = AppState::try_read(cx)
            .and_then(AppState::current_record)
            .map_or_else(Vec::new, offered_buttons);
        if offered != self.offered {
            self.offered.clone_from(&offered);
            let items = offered.iter().copied().map(ButtonOption).collect();
            self.buttons
                .update(cx, |buttons, cx| buttons.set_items(items, window, cx));
        }
        let row = offered
            .iter()
            .position(|candidate| *candidate == button)
            .map(|row| IndexPath::default().row(row));
        self.buttons.update(cx, |buttons, cx| {
            if buttons.selected_index(cx) != row {
                buttons.set_selected_index(row, window, cx);
            }
        });
    }

    fn is_recording(&self, exe: &str) -> bool {
        matches!(&self.edit, Edit::Recording { exe: recording, .. } if recording == exe)
    }

    fn app_row(
        &self,
        app: &DictationApp,
        locked: bool,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let name = app_name(&app.exe, cx);
        let recording = self.is_recording(&app.exe);
        let starts = if app.focus {
            tr!("app.dictation_starts_in_own_window")
        } else {
            tr!("app.dictation_starts_elsewhere")
        };
        let (record_exe, focus_exe, remove_exe) =
            (app.exe.clone(), app.exe.clone(), app.exe.clone());
        let id = app.exe.clone();
        h_flex()
            .debug_selector(move || format!("dictation-app-{id}"))
            .w_full()
            .flex_wrap()
            .items_center()
            .gap_3()
            .child(app_text(&name, &app.exe, starts, pal))
            .child(
                control_button(format!("dictation-shortcut-{}", app.exe))
                    .debug_selector({
                        let id = app.exe.clone();
                        move || format!("dictation-shortcut-{id}")
                    })
                    .outline()
                    .selected(recording)
                    .disabled(locked)
                    .label(shortcut_label(app, recording))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_recording(&record_exe, window, cx);
                    })),
            )
            .child(
                div()
                    .debug_selector({
                        let id = app.exe.clone();
                        move || format!("dictation-focus-{id}")
                    })
                    .child(
                        Toggle::new(format!("dictation-focus-{}", app.exe))
                            .label(Some(tr!("app.dictation_bring_to_front")))
                            .selected(app.focus)
                            .disabled(locked)
                            .on_change({
                                let view = cx.entity();
                                move |focus, _, cx| {
                                    let focus = *focus;
                                    let exe = focus_exe.clone();
                                    view.update(cx, |this, cx| {
                                        this.edit(cx, |toggle| {
                                            for app in &mut toggle.apps {
                                                if app.exe == exe {
                                                    app.focus = focus;
                                                }
                                            }
                                        });
                                    });
                                }
                            }),
                    ),
            )
            .child(
                control_button(format!("dictation-remove-{}", app.exe))
                    .debug_selector({
                        let id = app.exe.clone();
                        move || format!("dictation-remove-{id}")
                    })
                    .ghost()
                    .icon(IconName::Close)
                    .disabled(locked)
                    .tooltip(tr!("common.remove_named_item", name => name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let exe = remove_exe.clone();
                        this.edit(cx, |toggle| {
                            toggle.apps.retain(|app| app.exe != exe);
                            toggle.enabled &= !toggle.apps.is_empty();
                        });
                    })),
            )
    }

    /// The application being added, until its shortcut is recorded.
    fn draft_row(
        &self,
        locked: bool,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let (exe, recording) = match &self.edit {
            Edit::Adding { exe, .. } => (exe.clone(), false),
            Edit::Recording {
                exe, adding: true, ..
            } => (exe.clone(), true),
            _ => return None,
        };
        let name = app_name(&exe, cx);
        let detail = if recording {
            tr!("actions.press_the_shortcut_to_record")
        } else {
            tr!("app.dictation_starts_in_own_window")
        };
        Some(
            h_flex()
                .debug_selector(|| "dictation-draft".into())
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_3()
                .child(app_text(&name, &exe, detail, pal))
                .child(
                    control_button("dictation-record-draft")
                        .debug_selector(|| "dictation-record-draft".into())
                        .outline()
                        .selected(recording)
                        .disabled(locked)
                        .label(tr!("actions.record_shortcut"))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_recording(&exe, window, cx);
                        })),
                )
                .child(
                    control_button("dictation-cancel-draft")
                        .debug_selector(|| "dictation-cancel-draft".into())
                        .outline()
                        .label(tr!("common.cancel"))
                        .on_click(cx.listener(|this, _, _, cx| this.set_edit(Edit::Idle, cx))),
                ),
        )
    }

    /// The question before replacing the user's own bindings.
    fn confirmation(
        &self,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let Edit::Confirming {
            next, conflicts, ..
        } = &self.edit
        else {
            return None;
        };
        let button = tr!(next.button.translation_key());
        let questions: Vec<SharedString> = conflicts
            .iter()
            .map(|conflict| conflict_question(conflict, &button, cx))
            .collect();
        Some(
            v_flex()
                .gap_2()
                .children(
                    questions
                        .into_iter()
                        .map(|text| div().text_caption().text_color(pal.text_danger).child(text)),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            control_button("dictation-replace")
                                .debug_selector(|| "dictation-replace".into())
                                .outline()
                                .label(tr!("app.dictation_replace"))
                                .on_click(cx.listener(|this, _, _, cx| this.replace(cx))),
                        )
                        .child(
                            control_button("dictation-keep")
                                .debug_selector(|| "dictation-keep".into())
                                .outline()
                                .label(tr!("common.cancel"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.set_edit(Edit::Idle, cx);
                                })),
                        ),
                ),
        )
    }

    fn button_row(
        &self,
        locked: bool,
        missing: Option<ButtonId>,
        pal: Palette,
    ) -> impl IntoElement + use<> {
        let caption =
            |text: SharedString| div().text_caption().text_color(pal.text_muted).child(text);
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                v_flex()
                    .flex_1()
                    .min_w(rems(NAME_MIN_W))
                    .child(
                        div()
                            .text_body()
                            .text_color(pal.text_primary)
                            .child(tr!("app.dictation_button")),
                    )
                    .child(caption(tr!("app.dictation_button_description")))
                    .children(missing.map(|button| {
                        caption(tr!(
                            "app.dictation_button_missing",
                            button => tr!(button.translation_key())
                        ))
                    })),
            )
            .child(
                div()
                    .debug_selector(|| "dictation-button".into())
                    .flex_shrink_0()
                    .w(rems(PICKER_W))
                    .h_6()
                    .child(
                        control_select(&self.buttons)
                            .w(rems(PICKER_W))
                            .menu_width(rems(PICKER_W))
                            .accessibility_label(tr!("app.dictation_button"))
                            .disabled(locked),
                    ),
            )
    }

    fn applications_row(
        &self,
        toggle: &DictationToggle,
        locked: bool,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let view = cx.entity();
        let taken: Vec<String> = toggle
            .apps
            .iter()
            .map(|app| app.exe.to_lowercase())
            .collect();
        let add = (!locked)
            .then(|| {
                add_application_popover(
                    "dictation",
                    &self.catalog,
                    &self.icons,
                    move |app| executable_name(app).is_some_and(|exe| !taken.contains(&exe)),
                    move |key, window, cx| {
                        let Some(exe) = executable_name(&key) else {
                            return;
                        };
                        // The picker closes after this and takes focus back,
                        // which would cancel a recording started before it.
                        let view = view.clone();
                        window.defer(cx, move |window, cx| {
                            window.defer(cx, move |window, cx| {
                                view.update(cx, |this, cx| this.add(&exe, window, cx));
                            });
                        });
                    },
                    pal,
                    cx,
                )
            })
            .flatten();
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                div()
                    .text_body()
                    .text_color(pal.text_primary)
                    .child(tr!("app.dictation_applications")),
            )
            .children(add)
    }
}

/// What the user calls the application `exe` names.
fn app_name(exe: &str, cx: &gpui::App) -> String {
    AppState::try_read(cx).map_or_else(
        || exe.to_owned(),
        |state| profile_name(state, &executable_profile_key(exe)),
    )
}

/// What the user calls the device with settings key `device`.
fn device_name(device: &str, cx: &gpui::App) -> String {
    AppState::try_read(cx)
        .and_then(|state| {
            state
                .devices()
                .iter()
                .find(|record| record.config_key == device)
                .map(|record| record.display_name.clone())
        })
        .unwrap_or_else(|| device.to_owned())
}

fn conflict_question(
    conflict: &DictationConflict,
    button: &SharedString,
    cx: &gpui::App,
) -> SharedString {
    let profile = conflict
        .profile
        .as_deref()
        .and_then(|profile| AppState::try_read(cx).map(|state| profile_name(state, profile)))
        .map_or_else(|| tr!("common.default"), SharedString::from);
    tr!(
        "app.dictation_replace_question",
        button => button.clone(),
        action => localized_action_label(&conflict.binding.click_action()),
        app => profile,
        device => device_name(&conflict.device, cx),
        shortcut => localized_action_label(&conflict.replacement)
    )
}

fn shortcut_label(app: &DictationApp, recording: bool) -> SharedString {
    if recording {
        tr!("actions.press_the_shortcut_to_record")
    } else {
        app.shortcut.rendered_label().into()
    }
}

fn error_text(error: &DictationError, cx: &gpui::App) -> SharedString {
    match error {
        DictationError::DuplicateApp(exe) => {
            tr!("app.dictation_duplicate_app", app => app_name(exe, cx))
        }
        DictationError::DuplicateShortcut(exe) => {
            tr!("app.dictation_duplicate_shortcut", app => app_name(exe, cx))
        }
        DictationError::SecondGlobal(exe) => {
            tr!("app.dictation_second_global", app => app_name(exe, cx))
        }
        DictationError::SharedProfile(exe, profile) => {
            let profile = AppState::try_read(cx)
                .map_or_else(|| profile.clone(), |state| profile_name(state, profile));
            tr!(
                "app.dictation_shared_profile",
                app => app_name(exe, cx),
                profile => profile
            )
        }
    }
}

fn app_text(name: &str, exe: &str, detail: SharedString, pal: Palette) -> gpui::Div {
    let caption = |text: SharedString| div().text_caption().text_color(pal.text_muted).child(text);
    v_flex()
        .flex_1()
        .min_w(rems(NAME_MIN_W))
        .child(
            div()
                .text_body()
                .text_color(pal.text_primary)
                .child(name.to_owned()),
        )
        .child(caption(exe.to_owned().into()))
        .child(caption(detail))
}

fn divider(pal: Palette) -> gpui::Div {
    div().h(px(1.)).w_full().bg(pal.border)
}

impl RecordsShortcut for DictationPanel {
    /// A recorded chord becomes the application's shortcut, adding the
    /// application when it is new.
    fn shortcut_recorded(&mut self, recording: Recording, _: &mut Window, cx: &mut Context<Self>) {
        let Edit::Recording { exe, adding, .. } = std::mem::replace(&mut self.edit, Edit::Idle)
        else {
            return;
        };
        let waiting = |error| {
            if adding {
                Edit::Adding {
                    exe: exe.clone(),
                    error,
                }
            } else {
                error.map_or(Edit::Idle, Edit::Refused)
            }
        };
        match recording {
            Recording::Chord(shortcut) => {
                // `commit` reads the phase to keep a refused new application.
                self.edit = waiting(None);
                let exe = exe.clone();
                self.edit(cx, |toggle| {
                    if let Some(app) = toggle.apps.iter_mut().find(|app| app.exe == exe) {
                        app.shortcut = shortcut;
                        return;
                    }
                    toggle.enabled |= toggle.apps.is_empty();
                    toggle.apps.push(DictationApp {
                        exe,
                        shortcut,
                        focus: true,
                    });
                });
            }
            Recording::Cancelled => self.set_edit(waiting(None), cx),
            Recording::Unsupported => {
                let edit = waiting(Some(tr!("app.dictation_unsupported_shortcut")));
                self.set_edit(edit, cx);
            }
            Recording::ShiftedSymbol => {
                let edit = waiting(Some(tr!("app.dictation_shifted_symbol")));
                self.set_edit(edit, cx);
            }
        }
    }
}

impl Render for DictationPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        self.follow_device(cx);
        let toggle = self.toggle(cx);
        let shown = match &self.edit {
            Edit::Confirming { next, .. } => next.button,
            _ => toggle.button,
        };
        self.sync_buttons(shown, window, cx);
        // Bindings belong to a mouse, so without one only the switch works.
        let lock_reason = Self::lock_reason(cx);
        let usable = lock_reason.is_none();
        let locked = !usable || self.confirming();
        let missing = (usable && !toggle.apps.is_empty() && !self.offered.contains(&toggle.button))
            .then_some(toggle.button);
        let rows: Vec<_> = toggle
            .apps
            .iter()
            .map(|app| {
                v_flex()
                    .gap_3()
                    .child(self.app_row(app, locked, pal, cx))
                    .child(divider(pal))
            })
            .collect();
        let draft = self.draft_row(locked, pal, cx);
        let empty = rows.is_empty() && draft.is_none();
        let caption = |text| div().text_caption().text_color(pal.text_muted).child(text);
        let error = match &self.edit {
            Edit::Refused(error)
            | Edit::Adding {
                error: Some(error), ..
            } => Some(error.clone()),
            _ => None,
        };
        let confirming = self.confirming();
        v_flex()
            .track_focus(&self.focus)
            .gap_4()
            .w_full()
            .child(toggle_row(
                "dictation-toggle",
                pal,
                tr!("app.dictation_toggle"),
                tr!("app.dictation_toggle_description"),
                Toggle::new("dictation-toggle-switch")
                    .selected(toggle.enabled && !toggle.apps.is_empty())
                    .disabled(toggle.apps.is_empty() || confirming)
                    .on_change(|enabled, _, cx| {
                        let enabled = *enabled;
                        AppState::apply(cx, |state| state.commit_dictation_toggle(enabled));
                    }),
            ))
            .child(divider(pal))
            .child(self.button_row(locked, missing, pal))
            .child(divider(pal))
            .child(self.applications_row(&toggle, locked, pal, cx))
            .children(rows)
            .children(draft)
            .when(empty, |card| {
                card.child(caption(tr!("app.dictation_empty")))
            })
            .children(lock_reason.map(caption))
            .children(error.map(|error| {
                div()
                    .debug_selector(|| "dictation-error".into())
                    .text_caption()
                    .text_color(pal.text_danger)
                    .child(error)
            }))
            .children(self.confirmation(pal, cx))
    }
}

#[cfg(test)]
mod tests;
