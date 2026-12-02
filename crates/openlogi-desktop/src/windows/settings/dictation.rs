//! The General page's dictation-toggle card: the switch, the button, and the
//! applications with the shortcut that starts and ends each one's dictation.

use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, Styled, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    Disableable as _, IconName, IndexPath, Selectable as _,
    button::ButtonVariants as _,
    h_flex,
    select::{SelectEvent, SelectItem, SelectState},
    v_flex,
};
use openlogi_core::binding::ButtonId;
use openlogi_core::config::{DictationApp, DictationConflict, DictationError, DictationToggle};

use crate::features::binding_editor::{Recording, RecordsShortcut, ShortcutRecorder};
use crate::features::profiles::{
    AppCatalogPicker, ProfileIconCache, add_application_popover, profile_name,
};
use crate::state::{AppState, StateEvent};
use crate::ui::action::localized_action_label;
use crate::ui::components::{Toggle, control_button, control_select, toggle_row};
use crate::ui::theme::{self, Palette, Typography as _};

/// The buttons that can be the toggle.
const BUTTONS: [ButtonId; 6] = [
    ButtonId::HapticPanel,
    ButtonId::GestureButton,
    ButtonId::MiddleClick,
    ButtonId::Back,
    ButtonId::Forward,
    ButtonId::DpiToggle,
];

#[derive(Clone)]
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

/// A change waiting for the user to let it replace other bindings.
struct Pending {
    next: DictationToggle,
    conflicts: Vec<DictationConflict>,
}

pub(super) struct DictationPanel {
    icons: ProfileIconCache,
    catalog: Entity<AppCatalogPicker>,
    buttons: Entity<SelectState<Vec<ButtonOption>>>,
    focus: FocusHandle,
    /// The executable whose shortcut is being recorded, with the recorder
    /// held for its drop.
    recording: Option<(String, ShortcutRecorder)>,
    /// The application being added: listed once its shortcut is recorded,
    /// and kept until then even when a recording is cancelled.
    draft: Option<String>,
    error: Option<SharedString>,
    pending: Option<Pending>,
    _subscriptions: [Subscription; 3],
}

impl DictationPanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let icons = ProfileIconCache::default();
        let catalog = cx.new(|cx| AppCatalogPicker::new(icons.clone(), window, cx));
        let catalog_obs = cx.observe(&catalog, |_, _, cx| cx.notify());
        let buttons = cx.new(|cx| {
            SelectState::new(
                BUTTONS.map(ButtonOption).to_vec(),
                Some(IndexPath::default()),
                window,
                cx,
            )
        });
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
            focus: cx.focus_handle(),
            recording: None,
            draft: None,
            error: None,
            pending: None,
            _subscriptions: [catalog_obs, button_sub, state_obs],
        }
    }

    /// The saved toggle, or the one an empty card starts from.
    fn toggle(cx: &gpui::App) -> DictationToggle {
        AppState::try_read(cx)
            .and_then(|state| state.app_settings().dictation_toggle.clone())
            .unwrap_or_else(|| DictationToggle {
                enabled: false,
                button: BUTTONS[0],
                apps: Vec::new(),
                previous: Vec::new(),
            })
    }

    /// Save `next` and the bindings it owns.
    fn save(&mut self, next: DictationToggle, cx: &mut Context<Self>) {
        let listed = |exe: &String| next.apps.iter().any(|app| app.exe == *exe);
        if self.draft.as_ref().is_some_and(listed) {
            self.draft = None;
        }
        AppState::apply(cx, |state| state.commit_dictation(next));
    }

    /// Save `next`, unless it breaks a rule or would replace a binding the
    /// user made, which the card then asks about.
    fn commit(&mut self, next: DictationToggle, cx: &mut Context<Self>) {
        self.error = None;
        self.pending = None;
        if let Err(error) = next.validate() {
            self.error = Some(error_text(&error, cx));
            cx.notify();
            return;
        }
        let conflicts =
            AppState::try_read(cx).map_or_else(Vec::new, |state| state.dictation_conflicts(&next));
        if conflicts.is_empty() {
            self.save(next, cx);
        } else {
            self.pending = Some(Pending { next, conflicts });
        }
        cx.notify();
    }

    fn edit(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut DictationToggle)) {
        let mut next = Self::toggle(cx);
        edit(&mut next);
        self.commit(next, cx);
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
        self.error = None;
        self.pending = None;
        let stop = self
            .recording
            .take()
            .is_some_and(|(recording, _)| recording == exe);
        if !stop {
            let recorder = ShortcutRecorder::start(&self.focus, window, cx);
            self.recording = Some((exe.to_owned(), recorder));
        }
        cx.notify();
    }

    /// Start adding `exe` by recording its shortcut.
    fn add(&mut self, exe: String, window: &mut Window, cx: &mut Context<Self>) {
        self.recording = None;
        self.toggle_recording(&exe, window, cx);
        self.draft = Some(exe);
    }

    /// Re-seat the button picker after a refused or external change.
    fn sync_button(&self, button: ButtonId, window: &mut Window, cx: &mut Context<Self>) {
        let row = BUTTONS.iter().position(|candidate| *candidate == button);
        let row = row.map(|row| IndexPath::default().row(row));
        self.buttons.update(cx, |buttons, cx| {
            if buttons.selected_index(cx) != row {
                buttons.set_selected_index(row, window, cx);
            }
        });
    }

    /// The button a pending change would move to, else the saved one.
    fn shown_button(&self, toggle: &DictationToggle) -> ButtonId {
        self.pending
            .as_ref()
            .map_or(toggle.button, |pending| pending.next.button)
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
                Toggle::new(format!("dictation-focus-{}", app.exe))
                    .label(Some(tr!("app.dictation_bring_to_front")))
                    .selected(app.focus)
                    .disabled(locked)
                    .on_change({
                        let view = cx.entity();
                        move |focus, _, cx| {
                            let focus = *focus;
                            view.update(cx, |this, cx| {
                                this.edit(cx, |toggle| {
                                    for app in &mut toggle.apps {
                                        if app.exe == focus_exe {
                                            app.focus = focus;
                                        }
                                    }
                                });
                            });
                        }
                    }),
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
                        this.recording = None;
                        this.edit(cx, |toggle| {
                            toggle.apps.retain(|app| app.exe != remove_exe);
                            toggle.enabled &= !toggle.apps.is_empty();
                        });
                    })),
            )
    }

    fn is_recording(&self, exe: &str) -> bool {
        self.recording
            .as_ref()
            .is_some_and(|(recording, _)| recording == exe)
    }

    /// The application being added, until its shortcut is recorded.
    fn draft_row(
        &self,
        locked: bool,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let exe = self.draft.clone()?;
        let name = app_name(&exe, cx);
        let recording = self.is_recording(&exe);
        let detail = if recording {
            tr!("actions.press_the_shortcut_to_record")
        } else {
            tr!("app.dictation_starts_in_own_window")
        };
        Some(
            h_flex()
                .debug_selector(|| "dictation-draft".into())
                .w_full()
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
                        .disabled(locked)
                        .label(tr!("common.cancel"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.recording = None;
                            this.draft = None;
                            this.error = None;
                            cx.notify();
                        })),
                ),
        )
    }

    /// The question before replacing the user's own bindings.
    fn confirmation(
        &self,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let pending = self.pending.as_ref()?;
        let button = tr!(pending.next.button.translation_key());
        let questions: Vec<SharedString> = pending
            .conflicts
            .iter()
            .map(|conflict| {
                let profile = conflict
                    .profile
                    .as_deref()
                    .and_then(|profile| {
                        AppState::try_read(cx)
                            .map(|state| SharedString::from(profile_name(state, profile)))
                    })
                    .unwrap_or_else(|| tr!("common.default"));
                tr!(
                    "app.dictation_replace_question",
                    button => button.clone(),
                    action => localized_action_label(&conflict.binding.click_action()),
                    app => profile,
                    shortcut => localized_action_label(&conflict.replacement)
                )
            })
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
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(pending) = this.pending.take() {
                                        this.save(pending.next, cx);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            control_button("dictation-keep")
                                .debug_selector(|| "dictation-keep".into())
                                .outline()
                                .label(tr!("common.cancel"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.pending = None;
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    fn button_row(&self, locked: bool, pal: Palette) -> impl IntoElement + use<> {
        h_flex()
            .w_full()
            .items_center()
            .justify_between()
            .gap_4()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_body()
                            .text_color(pal.text_primary)
                            .child(tr!("app.dictation_button")),
                    )
                    .child(
                        div()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(tr!("app.dictation_button_description")),
                    ),
            )
            .child(
                div().flex_shrink_0().w(px(180.)).h_6().child(
                    control_select(&self.buttons)
                        .w(px(180.))
                        .menu_width(px(180.))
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
                    move |app| executable(app).is_some_and(|exe| !taken.contains(&exe)),
                    move |key, window, cx| {
                        let Some(exe) = executable(&key) else {
                            return;
                        };
                        // The picker closes after this and takes focus back,
                        // which would cancel a recording started before it.
                        let view = view.clone();
                        window.defer(cx, move |window, cx| {
                            window.defer(cx, move |window, cx| {
                                view.update(cx, |this, cx| this.add(exe, window, cx));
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

/// The lower-case executable file name an application identifier names: an
/// executable path, or an `exe:<filename>` profile key.
fn executable(app: &str) -> Option<String> {
    let name = app
        .strip_prefix("exe:")
        .unwrap_or_else(|| app.rsplit(['\\', '/']).next().unwrap_or(app));
    name.to_ascii_lowercase()
        .ends_with(".exe")
        .then(|| name.to_lowercase())
}

/// What the user calls the application `exe` names.
fn app_name(exe: &str, cx: &gpui::App) -> String {
    AppState::try_read(cx).map_or_else(
        || exe.to_owned(),
        |state| profile_name(state, &format!("exe:{}", exe.to_lowercase())),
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
    }
}

fn app_text(name: &str, exe: &str, detail: SharedString, pal: Palette) -> gpui::Div {
    let caption = |text: SharedString| div().text_caption().text_color(pal.text_muted).child(text);
    v_flex()
        .flex_1()
        .min_w(px(150.))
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
        let Some((exe, _)) = self.recording.take() else {
            return;
        };
        match recording {
            Recording::Chord(shortcut) => self.edit(cx, |toggle| {
                if let Some(app) = toggle.apps.iter_mut().find(|app| app.exe == exe) {
                    app.shortcut = shortcut;
                    return;
                }
                toggle.enabled |= toggle.apps.is_empty();
                toggle.apps.push(DictationApp {
                    exe: exe.clone(),
                    shortcut,
                    focus: true,
                });
            }),
            Recording::Cancelled => {}
            Recording::Unsupported => {
                self.error = Some(tr!("app.dictation_unsupported_shortcut"));
            }
            Recording::ShiftedSymbol => {
                self.error = Some(tr!("app.dictation_shifted_symbol"));
            }
        }
        cx.notify();
    }
}

impl Render for DictationPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let toggle = Self::toggle(cx);
        self.sync_button(self.shown_button(&toggle), window, cx);
        // Bindings belong to a mouse, so without one only the switch works.
        let connected = AppState::try_read(cx).is_some_and(AppState::current_device_is_persistent);
        let locked = !connected || self.pending.is_some();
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
                    .disabled(toggle.apps.is_empty())
                    .on_change(|enabled, _, cx| {
                        let enabled = *enabled;
                        AppState::apply(cx, |state| state.commit_dictation_toggle(enabled));
                    }),
            ))
            .child(divider(pal))
            .child(self.button_row(locked, pal))
            .child(divider(pal))
            .child(self.applications_row(&toggle, locked, pal, cx))
            .children(rows)
            .children(draft)
            .when(empty, |card| {
                card.child(caption(tr!("app.dictation_empty")))
            })
            .when(!connected, |card| {
                card.child(caption(tr!("app.dictation_needs_mouse")))
            })
            .children(self.error.clone().map(|error| {
                div()
                    .text_caption()
                    .text_color(pal.text_danger)
                    .child(error)
            }))
            .children(self.confirmation(pal, cx))
    }
}

#[cfg(test)]
mod tests;
