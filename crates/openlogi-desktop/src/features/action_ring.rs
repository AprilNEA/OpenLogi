//! Eight-slot Actions Ring editor for the active device.

mod action_icons;
mod custom_icons;
mod editor;

use std::rc::Rc;

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    App, AppContext as _, Context, Entity, FocusHandle, Focusable, InteractiveElement, IntoElement,
    ParentElement, PathPromptOptions, Render, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px, rgb, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, Selectable as _,
    button::{Button, ButtonGroup},
    h_flex,
    input::InputState,
    tooltip::Tooltip,
    v_flex,
};
use openlogi_core::binding::{
    ActionRingConfig, ActionRingEntry, ActionRingLayout, ActionRingSize, ActionRingSlot, RingIcon,
};
use openlogi_core::custom_icons::CustomIconScan;
use openlogi_ui::action_icons::RING_CANCEL_ICON;

use self::editor::{CustomIconPicker, PowerUserInputs, action_library};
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
    type_text_input: Option<Entity<InputState>>,
    applescript_input: Option<Entity<InputState>>,
    shell_command_input: Option<Entity<InputState>>,
    library_scroll: ScrollHandle,
    /// Where icons are listed from and imported into.
    icons_dir: custom_icons::IconsDir,
    /// The icons folder as last scanned: when the panel is built, each
    /// time its window becomes active, and after an import.
    custom_icons: CustomIconScan,
    /// Which scan may still replace [`Self::custom_icons`].
    scan_order: custom_icons::ScanOrder,
    /// A rescan in progress. Replacing it cancels the previous one.
    rescan_task: Option<Task<()>>,
    /// Rescans when the window is activated, so a file dropped into the icons
    /// folder from another app shows up on switching back. Subscribed on the
    /// first render, the first moment the panel has a window.
    window_activation: Option<Subscription>,
    /// Why the last import was refused, until the next one starts.
    import_error: Option<SharedString>,
    /// The file dialog and copy of an import in progress. Replacing it
    /// cancels the previous one.
    import_task: Option<Task<()>>,
    #[expect(dead_code, reason = "held to keep the AppState subscription alive")]
    state_obs: Subscription,
}

impl ActionRingPanel {
    /// Create the editor and repaint it after any config/device change.
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_icons_dir(custom_icons::user_icons_dir(), cx)
    }

    fn with_icons_dir(icons_dir: custom_icons::IconsDir, cx: &mut Context<Self>) -> Self {
        let state_obs =
            AppState::repaint_on(cx, |event| matches!(event, StateEvent::BindingsChanged(_)));
        Self {
            focus_handle: cx.focus_handle(),
            selected_slot: ActionRingSlot::Top,
            application_input: None,
            shortcut_input: None,
            type_text_input: None,
            applescript_input: None,
            shell_command_input: None,
            library_scroll: ScrollHandle::new(),
            custom_icons: custom_icons::scan_and_register(icons_dir.as_deref()),
            icons_dir,
            scan_order: custom_icons::ScanOrder::default(),
            rescan_task: None,
            window_activation: None,
            import_error: None,
            import_task: None,
            state_obs,
        }
    }

    /// Read the icons folder again off the main thread.
    fn rescan_custom_icons(&mut self, cx: &mut Context<Self>) {
        let ticket = self.scan_order.issue();
        let dir = self.icons_dir.clone();
        self.rescan_task = Some(cx.spawn(async move |this, cx| {
            let scan = cx
                .background_executor()
                .spawn(async move { custom_icons::scan_and_register(dir.as_deref()) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                if panel.scan_order.is_latest(ticket) && panel.custom_icons != scan {
                    panel.custom_icons = scan;
                    cx.notify();
                }
            });
        }));
    }

    fn observe_window_activation(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.window_activation.is_none() {
            self.window_activation =
                Some(cx.observe_window_activation(window, |panel, window, cx| {
                    if window.is_window_active() {
                        panel.rescan_custom_icons(cx);
                    }
                }));
        }
    }

    /// Ask for an SVG, copy it into the icons folder once it passes the
    /// format check, and give it to `slot`. A refusal is shown under the
    /// picker instead.
    fn import_icon(&mut self, slot: ActionRingSlot, cx: &mut Context<Self>) {
        self.import_error = None;
        // The dialog and the copy take a while; the icon belongs to the layout
        // showing now, not to whichever one is open when they finish.
        let Some(target) = AppState::try_read(cx).and_then(AppState::action_ring_edit_target)
        else {
            return;
        };
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("action_ring.import_icon")),
        });
        self.import_task = Some(cx.spawn(async move |this, cx| {
            let path = match chosen.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                Ok(Ok(None)) | Err(_) => None,
                Ok(Err(error)) => {
                    tracing::warn!(%error, "cannot open the icon file dialog");
                    None
                }
            };
            let Some(path) = path else {
                return;
            };
            let Ok((ticket, dir)) = this.update(cx, |panel, _| {
                (panel.scan_order.issue(), panel.icons_dir.clone())
            }) else {
                return;
            };
            let outcome = cx
                .background_executor()
                .spawn(async move { custom_icons::import(dir.as_deref(), &path) })
                .await;
            let _ = this.update(cx, |panel, cx| {
                match outcome {
                    Ok((scan, name)) => {
                        panel.settle_import_scan(ticket, scan, cx);
                        AppState::apply(cx, |state| {
                            state.commit_action_ring_icon_to(
                                &target,
                                slot,
                                Some(RingIcon::Custom(name)),
                            )
                        });
                    }
                    Err(message) => panel.import_error = Some(message),
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    /// Show the scan an import took right after writing its file, unless a
    /// rescan started since. That rescan may have read the folder before the
    /// file existed, so a fresh one replaces it: the list never ends up
    /// missing an icon the import just added.
    fn settle_import_scan(
        &mut self,
        ticket: custom_icons::ScanTicket,
        scan: CustomIconScan,
        cx: &mut Context<Self>,
    ) {
        if self.scan_order.is_latest(ticket) {
            self.custom_icons = scan;
        } else {
            self.rescan_custom_icons(cx);
        }
    }

    /// Split out of `render` to keep it under clippy's line budget.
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
        let shortcut_input = editor_input(
            &mut self.shortcut_input,
            tr!("action_ring.shortcut_e_g_cmd_plus_shift_plus_p"),
            window,
            cx,
        );
        let power_user = self.power_user_inputs(window, cx);
        self.observe_window_activation(window, cx);
        let view = cx.entity();
        let import_view = view.downgrade();
        let custom_icon_picker = CustomIconPicker {
            scan: &self.custom_icons,
            import_error: self.import_error.clone(),
            on_import: Rc::new(move |slot, cx| {
                let _ = import_view.update(cx, |panel, cx| panel.import_icon(slot, cx));
            }),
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
                            .child(ring_preview(
                                &layout,
                                &self.custom_icons,
                                self.selected_slot,
                                &view,
                                pal,
                            ))
                            .child(ring_switches(&ring, haptics_supported, pal, cx)),
                    )
                    .child(action_library(
                        self.selected_slot,
                        layout.slots.get(&self.selected_slot),
                        &custom_icon_picker,
                        &application_input,
                        &shortcut_input,
                        &power_user,
                        &self.library_scroll,
                        pal,
                    )),
            )
    }
}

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

/// Each button commits its own size: the group's own `on_click` hears only
/// pointer clicks, so Enter and Space on a focused segment would not reach it.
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
    user_icons: &CustomIconScan,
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
                user_icons,
                selected_slot == slot,
                view,
                pal,
            )
        }))
}

fn slot_button(
    slot: ActionRingSlot,
    entry: Option<&ActionRingEntry>,
    user_icons: &CustomIconScan,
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
    let icon_path = entry.map(|entry| custom_icons::slot_icon_path(entry, user_icons));
    let has_icon = icon_path.is_some();
    let accessible_label = label.clone();
    let selected_view = view.clone();

    BaseButton::new(("action-ring-slot", index))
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
        .when(!has_icon, |button| {
            button.child(Icon::new(IconName::Plus).size_4())
        })
        .pressable_fill(selected, pal)
        .focus_visible(move |style| style.focus_ring(pal))
        .on_click(move |_, _, cx| {
            selected_view.update(cx, |panel, cx| {
                panel.selected_slot = slot;
                cx.notify();
            });
        })
}

/// The agent makes the same choice for the ring itself, so the preview and the
/// ring name a slot alike.
fn entry_caption(entry: &ActionRingEntry) -> SharedString {
    entry.custom_label().map_or_else(
        || localized_action_label(entry.action()),
        |label| SharedString::from(label.to_owned()),
    )
}

#[cfg(test)]
mod tests;
