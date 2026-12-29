//! The keyboard key remapper view — the Keys tab body.
//!
//! A two-pane inspector model (the "pro-tool" layout): the keyboard photo,
//! with an icon callout over each key, beside a fixed inspector column. With
//! no key selected the column lists every key by its full name with what it
//! does now — the callouts have one key pitch of room, the list has the
//! column's. Clicking a key **selects** it (no popover) and the column fades
//! in its config panel in place, so the board never moves under the pointer.
//! Only one key is selected at a time.
//!
//! Which keys appear is the asset's call (see [`key_points::key_surface`]): a
//! depot with control markers shows the keyboard's own HID++ controls on the
//! photo, each bound per device through [`AppState::commit_binding`] and
//! diverted by the agent while bound; a keypad whose depot marks its keys,
//! or whose render is the stock one OpenLogi measured, has its keys drawn on
//! the device render itself, the way Options+ shows it; any other keypad
//! shows its own keycaps drawn from the device model beside the render, bound
//! the same per-device way; a dialpad is drawn from its model — the dial's and
//! the roller's turning directions and its four keys — bound per device too;
//! any other markerless device shows the OS-hook F-row,
//! bound globally through [`AppState::commit_keyboard_binding`]. The panel
//! lists the same action catalog the mouse picker uses, plus a Power User
//! section.

#![expect(
    clippy::needless_pass_by_value,
    reason = "GPUI builders take owned Copy palette values"
)]

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, BoxShadow, Context, Entity, FocusHandle, FontWeight,
    Hsla, InteractiveElement, IntoElement, ParentElement, PathBuilder, Refineable as _, Render,
    RenderOnce, Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, TextStyle, Window, canvas, div, hsla, linear_color_stop, linear_gradient, point,
    prelude::FluentBuilder as _, px, rems, rgb, svg,
};
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::slider::{Slider, SliderState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    Selectable as _, h_flex, input::InputState, scroll::ScrollableElement as _, v_flex,
};
use openlogi_core::binding::{
    Action, ActionRingIcon, ButtonId, GKeyProfile, KeypadPage, WorkflowStep,
};
use openlogi_core::config::{
    GamingKeyMode, KeyDisplayBrightness, KeyFaceStyle, PictureRevisions, ThumbwheelSensitivity,
};

use super::editors::{
    PowerUserKind, text_editor_placeholder, text_editor_seed, workflow_editor_seed,
};
use crate::app::{glow_canvas, keyboard_glow};
use crate::features::binding_editor::{
    ActionOffer, PickFn, action_icon_path, action_rows_with, compact_panel, divider,
    editor_scroll_list, editor_section,
};
use crate::features::mouse::geometry::asset_dimensions_for_png;
use crate::features::profiles::profile_name;
use crate::services::assets::{GlowGeometry, ResolvedAsset};
use crate::state::{AppState, DeviceKey, DeviceRecord, GamingKeys, StateEvent, StateEvents};
use crate::ui::action::localized_action_label;
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::components::{MenuRow, control_button};
use crate::ui::theme::{
    self, ACCENT_BLUE, Palette, PressableStyle as _, SCREEN_PAD, Typography as _,
};
use gpui::{Animation, AnimationExt, ease_out_quint};
use openlogi_core::hid::{DialpadDescriptor, KeypadDescriptor};

mod callout_layout;
mod dialpad;
mod gaming;
mod key_colors;
mod key_face;
mod key_points;
mod key_shortcut;
mod key_symbol;
mod keypad;
mod live_key;

use callout_layout::{CalloutLayout, CardRect, callout_layout, side_bands_width};
use dialpad::{DialpadPane, DialpadPhotoPane, DialpadRender, dialpad_canvas};
use gaming::gaming_bar;
use key_face::{AppearanceState, KeyPanelTab, panel_tabs};
pub(crate) use key_points::KeyTarget;
#[cfg(test)]
use key_points::{EVEN_SPACING_END, EVEN_SPACING_START, key_x_fractions};
use key_points::{
    KeySlotLayout, KeySurface, KeypadRender, StoredAs, key_surface, keypad_canvas,
    photo_keypad_render, shows_g_keys,
};
use key_shortcut::ShortcutDraft;
use keypad::{
    KeypadPane, KeypadPhotoPane, LastPage, keypad_page_bar, keypad_photo_render_size,
    reload_replaced_pictures,
};

/// How often the pictures on key faces are checked for a file replaced on
/// disk — the agent redraws the keys on the same one-second schedule.
const PICTURE_POLL: std::time::Duration = std::time::Duration::from_secs(1);

/// Narrowest width of the inspector column beside the device: the key
/// overview, or the selected key's config panel. The column grows past it
/// to keep every key's name and binding on one line (see
/// [`inspector_width`]).
const PANEL_W: f32 = 320.;
/// Widest the inspector column grows; past this a long name wraps instead.
/// The board gives up what the column takes past [`PANEL_W`].
const PANEL_MAX_W: f32 = 440.;
/// Space between the device pane and the inspector column.
const INSPECTOR_GAP: f32 = 20.;
/// What the narrowest inspector column takes from the row.
const INSPECTOR_W: f32 = PANEL_W + INSPECTOR_GAP;
/// The Keys tab's content width: the widest board beside the narrowest
/// inspector column.
const KEYS_CONTENT_W: f32 = KEYBOARD_W + INSPECTOR_W;
/// The inspector column's height while the key overview needs no more: room
/// for the key panel's action list. The column keeps one height whatever it
/// shows, so swapping the overview for a panel never resizes the row; a
/// longer overview grows it up to the height the Keys tab has (see
/// [`inspector_height`]).
const INSPECTOR_H: f32 = 540.;
/// The least the column shrinks to in a short window, which then scrolls the
/// tab instead.
const INSPECTOR_MIN_H: f32 = 240.;
/// Height of the fade over the overview's cut-off bottom edge, the Actions
/// Ring library's treatment. The list then ends with as much padding, so its
/// last row can scroll clear of the fade.
const OVERVIEW_FADE_H: f32 = 24.;
/// An overview row's binding icon, and the gap after it, in rems.
const OVERVIEW_ICON: f32 = 0.875;
const OVERVIEW_ICON_GAP: f32 = 0.375;
/// What an overview row adds around its key name and binding, in rems: the
/// card's padding and the row's either side (`compact_panel`'s `p_1p5`,
/// `MenuRow`'s `px_2`), the row's `gap_2` between the two, and the binding's
/// icon and gap.
const OVERVIEW_ROW_CHROME: f32 = 2. * 0.375 + 2. * 0.5 + 0.5 + OVERVIEW_ICON + OVERVIEW_ICON_GAP;
/// What it adds in pixels: the card's border either side, and the pixel each
/// of the two texts can lose when layout snaps it to whole pixels.
const OVERVIEW_ROW_PX: f32 = 2. + 2.;
/// How long the config panel takes to fade in when a key is selected.
const PANEL_ENTER: std::time::Duration = std::time::Duration::from_millis(160);
/// How far the config panel travels while it fades in: out of the gap beside
/// the board, never over the board itself.
const PANEL_ENTER_SHIFT: f32 = 12.;
/// Maximum keyboard render width in the Keys inspector — with the inspector
/// column, the Keys tab's full content width.
const KEYBOARD_W: f32 = 700.;
/// Narrowest the board pane gets to keep the inspector beside it; a narrower
/// window wraps the inspector under the board instead.
const KEYBOARD_MIN_BESIDE_W: f32 = 520.;
/// Render size when no asset resolved: the placeholder box.
const FALLBACK_KEYBOARD_SIZE: (f32, f32) = (KEYBOARD_W, 220.);
/// Space above the keyboard reserved for function-key callouts.
const CALLOUT_BAND_H: f32 = 84.;
/// Vertical chrome around the keyboard pane (header, tab strip, screen
/// padding, footer) — the viewport height minus this and the callout band is
/// what the render may occupy before it scales down to fit.
const KEYS_VERTICAL_RESERVE: f32 = 224.;
/// Horizontal chrome around the Keys tab body: the device rail and the tab's
/// padding.
const KEYS_HORIZONTAL_RESERVE: f32 = crate::ui::theme::DETAIL_RAIL_W + 48.;
/// Floor on the render height so a tiny window still shows a usable model.
const KEYBOARD_MIN_IMG_H: f32 = 160.;
/// A callout carries one icon: a key pitch holds no readable name.
const KEY_CALLOUT_H: f32 = 28.;
const KEY_CALLOUT_ICON: f32 = 14.;
/// The quiet mark a callout carries while its key keeps its own function —
/// the glyph printed on the key already says what that is.
const KEY_CALLOUT_DOT: f32 = 5.;
const KEY_CALLOUT_TOP_UPPER: f32 = 2.;
const KEY_CALLOUT_TOP_LOWER: f32 = KEY_CALLOUT_TOP_UPPER + KEY_CALLOUT_H + 8.;
const KEY_TARGET_W: f32 = 30.;
const KEY_TARGET_H: f32 = 30.;
const KEY_HOTSPOT_DOT: f32 = 12.;
/// The glyph for a key on its own function, as the panel's Native function
/// row shows it.
const NATIVE_FUNCTION_ICON: &str = "action-icons/keyboard.svg";
/// Width of a setting slider above the device (dial speed, key brightness).
const SETTING_SLIDER_W: f32 = 180.;
/// The LCD brightness a keypad shows until the user picks one here: the
/// level it came with, which OpenLogi leaves alone while the config holds
/// no brightness for it.
const UNSET_KEY_BRIGHTNESS: KeyDisplayBrightness = match KeyDisplayBrightness::try_new(70) {
    Ok(value) => value,
    Err(_) => panic!("valid default key brightness"),
};

/// Plain-string Power User editors that commit directly without input rejection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TextEditorKind {
    TypeText,
    RunAppleScript,
    RunShellCommand,
}

impl TextEditorKind {
    #[must_use]
    pub const fn power_user_kind(self) -> PowerUserKind {
        match self {
            Self::TypeText => PowerUserKind::TypeText,
            Self::RunAppleScript => PowerUserKind::RunAppleScript,
            Self::RunShellCommand => PowerUserKind::RunShellCommand,
        }
    }
}

/// Which key and edit context an open Power User draft belongs to, so saving
/// after the key, page, G-profile, device, or app profile moves is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EditorTarget {
    pub key_idx: usize,
    pub key_target: Option<KeyTarget>,
    scope: EditScope,
    page: KeypadPage,
    g_profile: GKeyProfile,
}

/// Single explicit lifecycle enum for the inspector's Power User editor so
/// drafts, text inputs, workflow steps, and validation errors never span
/// independent fields.
#[derive(Default)]
pub(crate) enum EditorState {
    #[default]
    Closed,
    CustomShortcut {
        target: EditorTarget,
        input: Option<Entity<InputState>>,
        invalid: bool,
    },
    Text {
        target: EditorTarget,
        kind: TextEditorKind,
        input: Option<Entity<InputState>>,
    },
    Application {
        target: EditorTarget,
        input: Option<Entity<InputState>>,
        invalid: bool,
    },
    Workflow {
        target: EditorTarget,
        steps: Vec<WorkflowStep>,
        seeded: bool,
    },
}

pub(crate) enum EditorTransition<'a> {
    Close,
    Open {
        kind: PowerUserKind,
        key_target: Option<KeyTarget>,
    },
    SyncSlot {
        key_idx: usize,
        key_target: KeyTarget,
        current_action: Option<&'a Action>,
    },
    AttachInput(Entity<InputState>),
    MarkInvalid,
    PushWorkflowStep(WorkflowStep),
    RemoveWorkflowStep(usize),
    CommitText {
        expected_target: &'a KeyTarget,
        raw_text: String,
    },
    CommitApplication {
        expected_target: &'a KeyTarget,
        picked: Action,
    },
    CommitWorkflow {
        expected_target: &'a KeyTarget,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum EditorOutcome {
    Applied,
    InvalidInput,
    Refused,
    Commit { target: KeyTarget, action: Action },
}

/// The function-row remapper view.
pub struct FunctionRowView {
    /// The single selected key index (0 = Esc), or `None` when nothing is
    /// selected (no panel shown).
    selected_key: Option<usize>,
    /// The hovered function-row key index, shared by callout bubbles, key hit
    /// zones, and leader lines.
    hovered_key: Option<usize>,
    /// Unified Power User editor state mutated solely through [`Self::transition_editor`].
    editor: EditorState,
    /// The keypad binding page the grid keys are being edited on — this
    /// editor's own choice, independent of the page the keypad is showing.
    keypad_page: KeypadPage,
    /// The M profile whose G-key bindings are being edited — this editor's
    /// own choice, independent of the profile the keyboard is on.
    g_profile: GKeyProfile,
    /// Whether the selected key is an M1–M3 card in profile mode, as of the
    /// last render: such a card makes its profile the edited one.
    selected_profile_card: bool,
    /// The gaming-key mode of the last render. A mode change reorders the
    /// G-series keys (nine-button mode adds MR before G1–G5), so the selected
    /// index and any open draft would land on another key.
    gaming_mode: GamingKeyMode,
    /// The device and app profile being edited: another device starts back
    /// on page 1 and profile M1, and either change drops the open editor.
    edit_scope: EditScope,
    /// The height the Keys tab leaves the inspector column, and the height
    /// the key overview took in it, as the last frame laid them out (see
    /// [`inspector_height`]).
    inspector_room: Option<f32>,
    overview_h: Option<f32>,
    overview_scroll: ScrollHandle,
    /// A dialpad's dial and roller speed: the device's thumb-wheel
    /// sensitivity, which the agent applies to both rotary controls.
    dial_speed: CommitSlider<ThumbwheelSensitivity>,
    /// A keypad's LCD brightness.
    key_brightness: CommitSlider<KeyDisplayBrightness>,
    /// Whether a grid key's panel edits its action or its face.
    panel_tab: KeyPanelTab,
    /// The Appearance editor: the inputs of the grid key whose face is
    /// being edited, and what they reported.
    appearance: AppearanceState,
    /// The Live tab's fields for the grid key being edited.
    live: Option<live_key::LiveDraft>,
    /// The selected key's custom shortcut editor.
    shortcut: Option<ShortcutDraft>,
    /// The shortcut Record button's area, which holds focus while recording.
    shortcut_record_focus: FocusHandle,
    /// The versions of the key-face pictures as last read, and the task that
    /// reads them off the UI thread (see [`Self::watch_pictures`]).
    picture_revisions: PictureRevisions,
    _picture_watch: gpui::Task<()>,
    _state_obs: Subscription,
}

/// Which device's bindings, in which app profile, the view edits — beside
/// the key and the page, what a draft was started for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct EditScope {
    device: Option<DeviceKey>,
    /// The open app profile, `None` for the device's global one.
    profile: Option<String>,
}

impl FunctionRowView {
    /// Create the view.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::BindingsChanged(_)
                    | StateEvent::DeviceConfigChanged(_)
                    | StateEvent::KeyBrightnessChanged(_)
            )
        });
        // Both write on release only: a drag would stream config saves.
        let dial_speed = CommitSlider::new(
            SliderRange::new(ThumbwheelSensitivity::MIN, ThumbwheelSensitivity::MAX),
            ThumbwheelSensitivity::DEFAULT,
            cx,
            |_, sensitivity, cx| {
                AppState::apply(cx, |state| {
                    state
                        .current_record()
                        .map(DeviceRecord::device_key)
                        .map_or_else(StateEvents::none, |key| {
                            state.commit_device_thumbwheel_sensitivity(&key, sensitivity)
                        })
                });
            },
        );
        let key_brightness = CommitSlider::new(
            SliderRange::new(KeyDisplayBrightness::MIN, KeyDisplayBrightness::MAX),
            UNSET_KEY_BRIGHTNESS,
            cx,
            // `commit_key_brightness` resolves the keypad when the thumb is
            // released, and saves the level once the keypad reads it back.
            |_, brightness, cx| {
                AppState::apply(cx, |state| state.commit_key_brightness(brightness));
            },
        );
        Self {
            selected_key: None,
            hovered_key: None,
            editor: EditorState::Closed,
            keypad_page: KeypadPage::FIRST,
            g_profile: GKeyProfile::M1,
            selected_profile_card: false,
            gaming_mode: GamingKeyMode::default(),
            edit_scope: EditScope::default(),
            inspector_room: None,
            overview_h: None,
            overview_scroll: ScrollHandle::new(),
            dial_speed,
            key_brightness,
            panel_tab: KeyPanelTab::default(),
            appearance: AppearanceState::Closed,
            live: None,
            shortcut: None,
            shortcut_record_focus: cx.focus_handle(),
            picture_revisions: PictureRevisions::default(),
            _picture_watch: Self::watch_pictures(cx),
            _state_obs: state_obs,
        }
    }

    /// Reload a key face's picture once its file is replaced on disk, which
    /// saves no config and so repaints nothing on its own. Every
    /// [`PICTURE_POLL`] the versions of the configured pictures are read on
    /// the background executor — never in a render, which a stalled file
    /// system would freeze — and a changed one is loaded again
    /// ([`reload_replaced_pictures`]). One read at a time: the next waits for
    /// the last.
    fn watch_pictures(cx: &mut Context<Self>) -> gpui::Task<()> {
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PICTURE_POLL).await;
                let Some(paths) =
                    cx.update(|cx| AppState::try_read(cx).map(AppState::key_picture_paths))
                else {
                    continue;
                };
                let read = cx
                    .background_executor()
                    .spawn(async move { PictureRevisions::read(paths) })
                    .await;
                let applied = this.update(cx, |view, cx| {
                    let old = std::mem::replace(&mut view.picture_revisions, read);
                    if reload_replaced_pictures(&old, &view.picture_revisions, cx) {
                        cx.notify();
                    }
                });
                if applied.is_err() {
                    break;
                }
            }
        })
    }

    /// The dialpad's dial and roller speed, re-seated on a device switch or
    /// an outside config change but never mid-drag.
    fn dial_speed_control(
        &self,
        committed: ThumbwheelSensitivity,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Div {
        self.dial_speed.sync(committed, window, cx);
        let shown = self.dial_speed.shown(committed);
        setting_slider(
            tr!("dialpad.speed"),
            shown.to_string(),
            self.dial_speed.slider(),
            &theme::palette(cx),
        )
        .debug_selector(|| "dial-speed".into())
    }

    /// The keypad's LCD brightness: what the keypad reads, else the saved
    /// level, else [`UNSET_KEY_BRIGHTNESS`] until either is known. A note
    /// follows when the keypad did not take the last level written.
    fn key_brightness_control(
        &self,
        brightness: Option<KeyDisplayBrightness>,
        refused: bool,
        window: &mut Window,
        cx: &mut App,
    ) -> gpui::Div {
        let committed = brightness.unwrap_or(UNSET_KEY_BRIGHTNESS);
        self.key_brightness.sync(committed, window, cx);
        let shown = self.key_brightness.shown(committed);
        let pal = theme::palette(cx);
        setting_slider(
            tr!("keyboard.key_brightness"),
            format!("{shown}%"),
            self.key_brightness.slider(),
            &pal,
        )
        .debug_selector(|| "key-brightness".into())
        .when(refused, |row| {
            row.child(
                div()
                    .debug_selector(|| "key-brightness-refusal".into())
                    .text_caption()
                    .text_color(pal.text_danger)
                    .child(tr!("keyboard.key_brightness_not_applied")),
            )
        })
    }

    /// What the key panel's custom shortcut opens on: the selected key and
    /// the action it is bound to, read while `state` is still borrowed.
    /// `None` while a power-user editor is open, or a grid key's panel shows
    /// its Appearance or Live tab.
    fn shortcut_seed(
        &self,
        slots: &[KeySlot],
        state: Option<&AppState>,
    ) -> Option<(KeyTarget, Option<Action>)> {
        let target = &slots.get(self.selected_key?)?.target;
        let other_tab = matches!(self.panel_tab, KeyPanelTab::Appearance | KeyPanelTab::Live)
            && matches!(target, KeyTarget::Grid(_));
        (matches!(self.editor, EditorState::Closed) && !other_tab).then(|| {
            (
                target.clone(),
                state.and_then(|state| selected_key_action(state, target)),
            )
        })
    }

    /// Select a key (or deselect with `None`), opening/closing the panel.
    pub(crate) fn select_key(&mut self, idx: Option<usize>, cx: &mut Context<Self>) {
        // Changing selection also drops any open editor + its drafts.
        if self.selected_key != idx {
            self.drop_editor();
        }
        self.selected_key = idx;
        cx.notify();
    }

    /// Close the open editor and discard its drafts. Every change of the key
    /// being edited — another key, page, device, or app profile — calls
    /// this, or a draft started for one would save onto the next.
    fn drop_editor(&mut self) {
        let _ = self.transition_editor(EditorTransition::Close);
        self.appearance.close();
        self.shortcut = None;
        // A live-key draft belongs to the key it was opened on; the next key
        // starts without it.
        self.live = None;
    }

    /// Show the selected grid key's action or its face.
    fn set_panel_tab(&mut self, tab: KeyPanelTab, cx: &mut Context<Self>) {
        if self.panel_tab != tab {
            self.panel_tab = tab;
            self.drop_editor();
            cx.notify();
        }
    }

    /// Edit the grid keys on `page`, dropping any open editor when it moves.
    fn move_keypad_page(&mut self, page: KeypadPage) {
        if self.keypad_page != page {
            self.keypad_page = page;
            self.drop_editor();
        }
    }

    /// Toggle a key selection from a click on either its callout or key hit
    /// target.
    pub(crate) fn click_key(&mut self, idx: usize, cx: &mut Context<Self>) {
        self.select_key(next_selection_after_click(self.selected_key, idx), cx);
    }

    pub(crate) fn set_hovered_key(&mut self, idx: Option<usize>, cx: &mut Context<Self>) {
        if self.hovered_key != idx {
            self.hovered_key = idx;
            cx.notify();
        }
    }

    /// Keep `height`, which the last frame measured into `slot`, and lay the
    /// row out again when it moved.
    fn remeasure(
        &mut self,
        slot: fn(&mut Self) -> &mut Option<f32>,
        height: f32,
        cx: &mut Context<Self>,
    ) {
        let slot = slot(self);
        if slot.is_none_or(|old| (old - height).abs() > 0.5) {
            *slot = Some(height);
            cx.notify();
        }
    }

    /// The inspector column's content and height. The column keeps its place
    /// and size either way, so selecting a key never moves the board: it
    /// lists every key until one is selected, then holds that key's panel.
    fn inspector(
        &self,
        selected: Option<usize>,
        slots: &[KeySlot],
        view: &Entity<Self>,
        pal: &Palette,
        cx: &mut Context<Self>,
    ) -> (Inspector, f32) {
        let room = self
            .inspector_room
            .map_or(INSPECTOR_H, |room| room.max(INSPECTOR_MIN_H));
        let inspector = match selected {
            Some(selected) => Inspector::Panel(self.config_panel(selected, slots, view, cx)),
            None => Inspector::Overview(key_overview(
                slots,
                self.hovered_key,
                &self.overview_scroll,
                room,
                view,
                pal,
            )),
        };
        (inspector, inspector_height(self.overview_h, room))
    }

    /// Follow the selected device and the open app profile — dropping a
    /// draft started for another, and starting a new device on page 1 — keep
    /// the edited page on the device's pages (clamped when pages were
    /// removed), and answer the device's last page and whether removing it
    /// would drop bindings (so removal asks).
    fn sync_edit_scope(&mut self, state: Option<&AppState>) -> LastPage {
        let scope = EditScope {
            device: state
                .and_then(AppState::current_record)
                .map(DeviceRecord::device_key),
            profile: state.and_then(AppState::editing_app).map(str::to_owned),
        };
        if self.edit_scope != scope {
            if self.edit_scope.device != scope.device {
                self.move_keypad_page(KeypadPage::FIRST);
                self.g_profile = GKeyProfile::M1;
            }
            self.drop_editor();
            self.edit_scope = scope;
        }
        let last = state.map_or(KeypadPage::FIRST, AppState::current_keypad_pages);
        self.move_keypad_page(self.keypad_page.min(last));
        // Every profile's keys, faces and live keys, not just the open
        // profile's: removal drops them all.
        let binds_keys = state.is_some_and(|state| state.current_keypad_page_has_settings(last));
        LastPage {
            page: last,
            binds_keys,
        }
    }

    /// Edit the grid keys on `page`.
    pub(crate) fn set_keypad_page(&mut self, page: KeypadPage, cx: &mut Context<Self>) {
        if self.keypad_page != page {
            self.move_keypad_page(page);
            cx.notify();
        }
    }

    /// The keys `layouts` places, as this view edits them: on its keypad page
    /// and G-key profile. A selected profile key in profile mode makes its
    /// profile the edited one first.
    fn edited_slots(
        &mut self,
        layouts: Vec<KeySlotLayout>,
        state: Option<&AppState>,
        gaming: Option<GamingKeys>,
    ) -> Vec<KeySlot> {
        let gaming_mode = gaming.map_or_else(GamingKeyMode::default, |gaming| gaming.mode);
        if gaming_mode != self.gaming_mode {
            self.gaming_mode = gaming_mode;
            self.selected_key = None;
            self.drop_editor();
        }
        let card = self
            .selected_key
            .and_then(|idx| layouts.get(idx))
            .and_then(|layout| profile_key(&layout.target, gaming_mode));
        self.selected_profile_card = card.is_some();
        if let Some(profile) = card
            && profile != self.g_profile
        {
            self.g_profile = profile;
            self.drop_editor();
        }
        key_slots_from_layouts(
            layouts,
            state,
            KeyEditScope {
                page: self.keypad_page,
                g_profile: self.g_profile,
                gaming_mode,
            },
        )
    }

    /// Edit the G-keys of `profile`, dropping any open editor when it moves.
    /// A selected M1–M3 card is deselected: it names the profile it selects,
    /// and would switch the editor straight back on the next render.
    pub(crate) fn set_g_profile(&mut self, profile: GKeyProfile, cx: &mut Context<Self>) {
        if self.g_profile != profile {
            if self.selected_profile_card {
                self.selected_key = None;
                self.selected_profile_card = false;
            }
            self.g_profile = profile;
            self.drop_editor();
            cx.notify();
        }
    }

    fn target_matches_live_context(&self, target: &EditorTarget) -> bool {
        self.selected_key == Some(target.key_idx)
            && self.edit_scope == target.scope
            && self.keypad_page == target.page
            && self.g_profile == target.g_profile
    }

    /// Single transition owner for all [`EditorState`] writes.
    pub(crate) fn transition_editor(&mut self, op: EditorTransition<'_>) -> EditorOutcome {
        match op {
            EditorTransition::Close => {
                self.editor = EditorState::Closed;
                EditorOutcome::Applied
            }
            EditorTransition::Open { kind, key_target } => {
                self.open_editor_transition(kind, key_target)
            }
            EditorTransition::SyncSlot {
                key_idx,
                key_target,
                current_action,
            } => self.sync_editor_slot(key_idx, key_target, current_action),
            EditorTransition::AttachInput(state) => match &mut self.editor {
                EditorState::CustomShortcut { input, .. }
                | EditorState::Text { input, .. }
                | EditorState::Application { input, .. } => {
                    *input = Some(state);
                    EditorOutcome::Applied
                }
                EditorState::Closed | EditorState::Workflow { .. } => EditorOutcome::Refused,
            },
            EditorTransition::MarkInvalid => match &mut self.editor {
                EditorState::CustomShortcut { invalid, .. }
                | EditorState::Application { invalid, .. } => {
                    *invalid = true;
                    EditorOutcome::Applied
                }
                EditorState::Closed | EditorState::Text { .. } | EditorState::Workflow { .. } => {
                    EditorOutcome::Refused
                }
            },
            EditorTransition::PushWorkflowStep(step) => match &mut self.editor {
                EditorState::Workflow { steps, seeded, .. } => {
                    *seeded = true;
                    steps.push(step);
                    EditorOutcome::Applied
                }
                EditorState::Closed
                | EditorState::CustomShortcut { .. }
                | EditorState::Text { .. }
                | EditorState::Application { .. } => EditorOutcome::Refused,
            },
            EditorTransition::RemoveWorkflowStep(idx) => match &mut self.editor {
                EditorState::Workflow { steps, .. } if idx < steps.len() => {
                    steps.remove(idx);
                    EditorOutcome::Applied
                }
                _ => EditorOutcome::Refused,
            },
            EditorTransition::CommitText {
                expected_target,
                raw_text,
            } => self.commit_editor_text(expected_target, raw_text),
            EditorTransition::CommitApplication {
                expected_target,
                picked,
            } => {
                let EditorState::Application { target, .. } = &self.editor else {
                    return EditorOutcome::Refused;
                };
                let target = target.clone();
                self.finish_target_commit(&target, expected_target, picked)
            }
            EditorTransition::CommitWorkflow { expected_target } => {
                let EditorState::Workflow { target, steps, .. } = &self.editor else {
                    return EditorOutcome::Refused;
                };
                let (target, steps) = (target.clone(), steps.clone());
                self.finish_target_commit(&target, expected_target, Action::Workflow(steps))
            }
        }
    }

    fn open_editor_transition(
        &mut self,
        kind: PowerUserKind,
        key_target: Option<KeyTarget>,
    ) -> EditorOutcome {
        let Some(key_idx) = self.selected_key else {
            return EditorOutcome::Refused;
        };
        let target = EditorTarget {
            key_idx,
            key_target,
            scope: self.edit_scope.clone(),
            page: self.keypad_page,
            g_profile: self.g_profile,
        };
        self.editor = match kind {
            PowerUserKind::CustomShortcut => EditorState::CustomShortcut {
                target,
                input: None,
                invalid: false,
            },
            PowerUserKind::TypeText => EditorState::Text {
                target,
                kind: TextEditorKind::TypeText,
                input: None,
            },
            PowerUserKind::RunAppleScript => EditorState::Text {
                target,
                kind: TextEditorKind::RunAppleScript,
                input: None,
            },
            PowerUserKind::RunShellCommand => EditorState::Text {
                target,
                kind: TextEditorKind::RunShellCommand,
                input: None,
            },
            PowerUserKind::OpenApplication => EditorState::Application {
                target,
                input: None,
                invalid: false,
            },
            PowerUserKind::Workflow => EditorState::Workflow {
                target,
                steps: Vec::new(),
                seeded: false,
            },
        };
        EditorOutcome::Applied
    }

    fn sync_editor_slot(
        &mut self,
        key_idx: usize,
        key_target: KeyTarget,
        current_action: Option<&Action>,
    ) -> EditorOutcome {
        let valid = match &self.editor {
            EditorState::Closed => return EditorOutcome::Refused,
            EditorState::CustomShortcut { target, .. }
            | EditorState::Text { target, .. }
            | EditorState::Application { target, .. }
            | EditorState::Workflow { target, .. } => {
                self.target_matches_live_context(target)
                    && target.key_idx == key_idx
                    && target
                        .key_target
                        .as_ref()
                        .is_none_or(|existing| existing == &key_target)
            }
        };
        if !valid {
            self.editor = EditorState::Closed;
            return EditorOutcome::Refused;
        }
        match &mut self.editor {
            EditorState::CustomShortcut { target, .. }
            | EditorState::Text { target, .. }
            | EditorState::Application { target, .. } => {
                target.key_target = Some(key_target);
            }
            EditorState::Workflow {
                target,
                steps,
                seeded,
            } => {
                target.key_target = Some(key_target);
                if !*seeded {
                    *steps = workflow_editor_seed(current_action);
                    *seeded = true;
                }
            }
            EditorState::Closed => {}
        }
        EditorOutcome::Applied
    }

    fn commit_editor_text(
        &mut self,
        expected_target: &KeyTarget,
        raw_text: String,
    ) -> EditorOutcome {
        match &self.editor {
            EditorState::CustomShortcut { target, .. } => {
                let target = target.clone();
                if !self.target_matches_live_context(&target)
                    || target.key_target.as_ref() != Some(expected_target)
                {
                    self.editor = EditorState::Closed;
                    return EditorOutcome::Refused;
                }
                if let Ok(combo) = raw_text.parse::<openlogi_core::binding::KeyCombo>() {
                    self.editor = EditorState::Closed;
                    EditorOutcome::Commit {
                        target: expected_target.clone(),
                        action: Action::CustomShortcut(combo),
                    }
                } else {
                    if let EditorState::CustomShortcut { invalid, .. } = &mut self.editor {
                        *invalid = true;
                    }
                    EditorOutcome::InvalidInput
                }
            }
            EditorState::Text { target, kind, .. } => {
                let (target, kind) = (target.clone(), *kind);
                let action = match kind {
                    TextEditorKind::TypeText => Action::TypeText(raw_text),
                    TextEditorKind::RunAppleScript => Action::RunAppleScript(raw_text),
                    TextEditorKind::RunShellCommand => Action::RunShellCommand(raw_text),
                };
                self.finish_target_commit(&target, expected_target, action)
            }
            EditorState::Closed
            | EditorState::Application { .. }
            | EditorState::Workflow { .. } => EditorOutcome::Refused,
        }
    }

    fn finish_target_commit(
        &mut self,
        target: &EditorTarget,
        expected_target: &KeyTarget,
        action: Action,
    ) -> EditorOutcome {
        if !self.target_matches_live_context(target)
            || target.key_target.as_ref() != Some(expected_target)
        {
            self.editor = EditorState::Closed;
            return EditorOutcome::Refused;
        }
        self.editor = EditorState::Closed;
        EditorOutcome::Commit {
            target: expected_target.clone(),
            action,
        }
    }

    #[cfg(test)]
    pub(crate) fn open_editor(&mut self, kind: PowerUserKind, cx: &mut Context<Self>) {
        if self.transition_editor(EditorTransition::Open {
            kind,
            key_target: None,
        }) == EditorOutcome::Applied
        {
            cx.notify();
        }
    }

    pub(crate) fn open_editor_for_target(
        &mut self,
        kind: PowerUserKind,
        key_target: KeyTarget,
        cx: &mut Context<Self>,
    ) {
        if self.transition_editor(EditorTransition::Open {
            kind,
            key_target: Some(key_target),
        }) == EditorOutcome::Applied
        {
            cx.notify();
        }
    }

    pub(crate) fn close_editor(&mut self, cx: &mut Context<Self>) {
        self.drop_editor();
        cx.notify();
    }

    pub(crate) fn mark_editor_invalid(&mut self, cx: &mut Context<Self>) {
        if self.transition_editor(EditorTransition::MarkInvalid) == EditorOutcome::Applied {
            cx.notify();
        }
    }

    #[must_use]
    pub(crate) fn active_editor_kind(&self) -> Option<PowerUserKind> {
        match &self.editor {
            EditorState::Closed => None,
            EditorState::CustomShortcut { .. } => Some(PowerUserKind::CustomShortcut),
            EditorState::Text { kind, .. } => Some(kind.power_user_kind()),
            EditorState::Application { .. } => Some(PowerUserKind::OpenApplication),
            EditorState::Workflow { .. } => Some(PowerUserKind::Workflow),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub(crate) fn is_editor_invalid(&self) -> bool {
        match &self.editor {
            EditorState::CustomShortcut { invalid, .. }
            | EditorState::Application { invalid, .. } => *invalid,
            EditorState::Closed | EditorState::Text { .. } | EditorState::Workflow { .. } => false,
        }
    }

    pub(crate) fn text_state(&self) -> Option<Entity<InputState>> {
        match &self.editor {
            EditorState::CustomShortcut { input, .. }
            | EditorState::Text { input, .. }
            | EditorState::Application { input, .. } => input.clone(),
            EditorState::Closed | EditorState::Workflow { .. } => None,
        }
    }

    pub(crate) fn new_text_state(
        &mut self,
        seed: String,
        placeholder: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let state = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder(placeholder);
            if !seed.is_empty() {
                s.set_value(seed, window, cx);
            }
            s
        });
        let _ = self.transition_editor(EditorTransition::AttachInput(state.clone()));
        state
    }

    /// Keep the open power-user editor on the selected key: sync its target
    /// (seeding a workflow's steps from the key's current action), then give a
    /// text editor its input and localized placeholder.
    fn sync_power_user_editor(
        &mut self,
        key_idx: usize,
        key_target: KeyTarget,
        kind: PowerUserKind,
        current_action: Option<&Action>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.transition_editor(EditorTransition::SyncSlot {
            key_idx,
            key_target,
            current_action,
        }) != EditorOutcome::Applied
            || kind == PowerUserKind::Workflow
        {
            return;
        }
        if let Some(input_state) = self.text_state() {
            crate::ui::components::localize_placeholder(
                &input_state,
                text_editor_placeholder(kind),
                window,
                cx,
            );
        } else {
            self.new_text_state(
                text_editor_seed(current_action, kind),
                text_editor_placeholder(kind),
                window,
                cx,
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn workflow_draft(&self) -> &[WorkflowStep] {
        match &self.editor {
            EditorState::Workflow { steps, .. } => steps,
            EditorState::Closed
            | EditorState::CustomShortcut { .. }
            | EditorState::Text { .. }
            | EditorState::Application { .. } => &[],
        }
    }

    pub(crate) fn push_workflow_step(&mut self, step: WorkflowStep, cx: &mut Context<Self>) {
        if self.transition_editor(EditorTransition::PushWorkflowStep(step))
            == EditorOutcome::Applied
        {
            cx.notify();
        }
    }

    pub(crate) fn remove_workflow_step(&mut self, idx: usize, cx: &mut Context<Self>) {
        if self.transition_editor(EditorTransition::RemoveWorkflowStep(idx))
            == EditorOutcome::Applied
        {
            cx.notify();
        }
    }
}

impl Render for FunctionRowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = AppState::try_read(cx);
        let asset = state.and_then(|state| state.current_record()?.asset.as_ref());
        // Without a record there is no device surface to trust, and the F-row
        // fallback is as honest as anything that shows.
        let known_keypad = state.and_then(AppState::current_keypad);
        let known_dialpad = state.and_then(AppState::current_dialpad);
        // Read before the view borrows `cx` mutably below.
        let settings = DeviceSettings::read(state);
        let glow = state.and_then(|state| {
            state
                .current_record()
                .and_then(|record| keyboard_glow(state, record))
        });

        let viewport = window.viewport_size();
        let viewport_h = f32::from(viewport.height);
        let image_path = asset.map(|asset| asset.image_path.clone());
        let (surface, gaming) = device_keys(state, asset, known_keypad, known_dialpad);
        let pane = PaneKind::of(&surface, known_keypad.is_some(), asset);
        // The schematic keeps photo and keycaps on one alignment line.
        let photo = asset
            .filter(|asset| asset.png_height > 0)
            .map_or((0., 0.), |asset| {
                let (max_w, h) = pane.photo_box();
                asset_dimensions_for_png(asset, h, max_w)
            });
        let last_page = self.sync_edit_scope(state);
        let slots = self.edited_slots(surface.slots(), state, gaming);
        let panel_w = inspector_width(&slots, window);
        let render_size = if pane.on_picture() {
            keypad_photo_render_size(asset, viewport_h)
        } else {
            let markers: Vec<(f32, f32)> = slots
                .iter()
                .map(|slot| (slot.x_frac, slot.y_frac))
                .collect();
            keyboard_render_size(
                asset,
                viewport_h,
                keyboard_max_width(
                    f32::from(viewport.width),
                    side_bands_width(&markers),
                    panel_w,
                ),
            )
        };

        // A stale selection can outlive a device switch to a shorter F-row;
        // drop it instead of indexing past the new slot list.
        if self.selected_key.is_some_and(|idx| idx >= slots.len()) {
            self.selected_key = None;
            self.drop_editor();
        }
        let selected = self.selected_key;
        let hovered = self.hovered_key;
        let shortcut_seed = self.shortcut_seed(&slots, state);
        if let (Some(selected_idx), Some(kind)) = (selected, self.active_editor_kind())
            && let Some(slot) = slots.get(selected_idx)
        {
            let current_action = state.and_then(|state| bound_action(state, &slot.target));
            self.sync_power_user_editor(
                selected_idx,
                slot.target.clone(),
                kind,
                current_action.as_ref(),
                window,
                cx,
            );
        }
        if let Some((target, current)) = shortcut_seed {
            self.ensure_shortcut_draft(&target, current.as_ref(), window, cx);
        }
        let view = cx.entity();
        let device = pane.render(
            slots.clone(),
            PaneVisuals {
                image_path,
                photo,
                render_size,
                glow,
            },
            (selected, hovered),
            &view,
        );
        if self.active_editor_kind().is_none()
            && let Some(KeyTarget::Grid(grid)) = selected
                .and_then(|idx| slots.get(idx))
                .map(|slot| &slot.target)
        {
            match self.panel_tab {
                KeyPanelTab::Appearance => self.ensure_face_draft(*grid, window, cx),
                KeyPanelTab::Live => self.ensure_live_draft(*grid, window, cx),
                KeyPanelTab::Action => {}
            }
        }
        let (inspector, column_h) =
            self.inspector(selected, &slots, &view, &theme::palette(cx), cx);
        let toolbar = self.setting_toolbar(pane, settings, last_page, gaming, window, cx);
        keys_tab_content(
            toolbar,
            InspectorRow::new(device, inspector, (panel_w, column_h)),
            &view,
        )
    }
}

/// The Keys tab's content — the device's setting bar over the device and its
/// inspector column — reporting to `view` the room the tab's visible height
/// leaves the column once this frame laid it out: the tab body clips to that
/// height, inset by its padding. The next frame fits the column to it.
fn keys_tab_content(
    page_bar: Option<gpui::Div>,
    row: InspectorRow,
    view: &Entity<FunctionRowView>,
) -> gpui::Div {
    let column_h = row.column.1;
    let view = view.clone();
    div().w_full().child(
        v_flex()
            .w_full()
            .items_center()
            .gap_3()
            .children(page_bar)
            .child(row)
            .on_prepaint(move |content, window, cx| {
                let visible = window.content_mask().bounds.size.height;
                let pad = SCREEN_PAD.rems().to_pixels(window.rem_size());
                let free = f32::from(visible - pad * 2. - content.size.height);
                view.update(cx, |view, cx| {
                    view.remeasure(|view| &mut view.inspector_room, column_h + free, cx);
                });
            }),
    )
}

/// Which pane draws the device: the same selection, panel, and editor
/// machinery on every surface.
#[derive(Clone, Copy, Debug, PartialEq)]
enum PaneKind {
    /// The keyboard's photo with callouts.
    Keyboard,
    /// The keypad's drawn keycaps beside its photo.
    Keypad,
    /// The keypad's keys on its photo: the keyboard's callout band cannot
    /// lay eleven bubbles across a portrait render, and the picture itself
    /// is the selector. Carries the measured render the keys are outlined
    /// against.
    KeypadPhoto(&'static KeypadRender),
    /// The dialpad drawn from its model beside its photo.
    Dialpad(&'static DialpadDescriptor),
    /// The dialpad's parts on its measured render.
    DialpadPhoto(&'static DialpadDescriptor, &'static DialpadRender),
}

impl PaneKind {
    fn of(surface: &KeySurface, known_keypad: bool, asset: Option<&ResolvedAsset>) -> Self {
        match surface {
            KeySurface::Dialpad(dialpad, Some(render), _) => Self::DialpadPhoto(dialpad, render),
            KeySurface::Dialpad(dialpad, None, _) => Self::Dialpad(dialpad),
            KeySurface::Keypad(_) => Self::Keypad,
            KeySurface::Photo(_) if known_keypad => Self::KeypadPhoto(photo_keypad_render(asset)),
            KeySurface::Photo(_) => Self::Keyboard,
        }
    }

    /// Whether the keys sit on the device's picture, which is then sized to
    /// the viewport rather than to a schematic beside it.
    fn on_picture(self) -> bool {
        matches!(self, Self::KeypadPhoto(_) | Self::DialpadPhoto(..))
    }

    /// The box a photo beside the drawn schematic fits in: as tall as the
    /// schematic, and narrow enough that the panel still fits beside both —
    /// the dialpad's drawing is wider than the keypad's keycaps.
    fn photo_box(self) -> (f32, f32) {
        match self {
            Self::Dialpad(_) | Self::DialpadPhoto(..) => (280., dialpad_canvas().1),
            Self::Keyboard | Self::Keypad | Self::KeypadPhoto(_) => (360., keypad_canvas().1),
        }
    }

    fn render(
        self,
        slots: Vec<KeySlot>,
        visuals: PaneVisuals,
        (selected, hovered): (Option<usize>, Option<usize>),
        view: &Entity<FunctionRowView>,
    ) -> AnyElement {
        let PaneVisuals {
            image_path,
            photo,
            render_size,
            glow,
        } = visuals;
        let view = view.clone();
        match self {
            Self::Dialpad(dialpad) => DialpadPane::new(slots, dialpad, image_path, photo, view)
                .selected(selected)
                .hovered(hovered)
                .into_any_element(),
            Self::Keypad => KeypadPane::new(slots, image_path, photo, view)
                .selected(selected)
                .hovered(hovered)
                .into_any_element(),
            Self::KeypadPhoto(render) => {
                KeypadPhotoPane::new(slots, render, image_path, render_size, view)
                    .selected(selected)
                    .hovered(hovered)
                    .into_any_element()
            }
            Self::DialpadPhoto(dialpad, render) => {
                DialpadPhotoPane::new(slots, (dialpad, render), image_path, render_size, view)
                    .selected(selected)
                    .hovered(hovered)
                    .into_any_element()
            }
            Self::Keyboard => KeyboardPane::new(slots, image_path, glow, render_size, view)
                .selected(selected)
                .hovered(hovered)
                .into_any_element(),
        }
    }
}

/// What a pane draws the device from beside its keys.
struct PaneVisuals {
    image_path: Option<std::path::PathBuf>,
    /// The photo's size beside a drawn schematic.
    photo: (f32, f32),
    /// The render's size when the keys sit on it.
    render_size: (f32, f32),
    glow: Option<(Arc<GlowGeometry>, Hsla)>,
}

/// The selected device's settings the setting bar shows, read before the
/// view borrows its context mutably.
#[derive(Clone, Copy, Debug)]
struct DeviceSettings {
    dial_speed: ThumbwheelSensitivity,
    key_brightness: KeyBrightnessSetting,
}

/// Whether the setting bar offers a keypad's LCD brightness, and at what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyBrightnessSetting {
    /// The device has not measured the feature that sets it (`0x8040`).
    Unsupported,
    /// The keypad measured it but is offline: a release could not reach
    /// it, so the bar says so instead of offering the slider.
    Offline,
    /// The keypad measured it and is online.
    Offered {
        /// What the keypad reads, else the saved level; `None` while
        /// neither is known.
        brightness: Option<KeyDisplayBrightness>,
        /// The keypad did not take the last level written.
        refused: bool,
    },
}

impl DeviceSettings {
    fn read(state: Option<&AppState>) -> Self {
        let device = state.and_then(|state| Some((state, &state.current_record()?.config_key)));
        Self {
            dial_speed: device.map_or(ThumbwheelSensitivity::DEFAULT, |(state, key)| {
                state.device_thumbwheel_sensitivity(key)
            }),
            key_brightness: match state {
                Some(state) if state.current_key_brightness_writable() => {
                    KeyBrightnessSetting::Offered {
                        brightness: state.current_key_brightness(),
                        refused: state.current_key_brightness_refused(),
                    }
                }
                Some(state) if state.current_key_brightness_supported() => {
                    KeyBrightnessSetting::Offline
                }
                Some(_) | None => KeyBrightnessSetting::Unsupported,
            },
        }
    }
}

impl FunctionRowView {
    /// The device's own settings above it: a keypad's pages and LCD
    /// brightness, a dialpad's rotary speed, a G-series keyboard's gaming
    /// cluster.
    fn setting_toolbar(
        &self,
        pane: PaneKind,
        settings: DeviceSettings,
        last_page: LastPage,
        gaming: Option<GamingKeys>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let view = cx.entity();
        let pal = theme::palette(cx);
        match pane {
            PaneKind::Dialpad(_) | PaneKind::DialpadPhoto(..) => {
                Some(setting_bar().child(self.dial_speed_control(settings.dial_speed, window, cx)))
            }
            PaneKind::Keypad | PaneKind::KeypadPhoto(_) => Some(
                setting_bar()
                    .child(keypad_page_bar(
                        self.keypad_page,
                        last_page,
                        &view,
                        &pal,
                        cx,
                    ))
                    .children(match settings.key_brightness {
                        KeyBrightnessSetting::Offered {
                            brightness,
                            refused,
                        } => Some(self.key_brightness_control(brightness, refused, window, cx)),
                        KeyBrightnessSetting::Offline => Some(key_brightness_offline(&pal)),
                        KeyBrightnessSetting::Unsupported => None,
                    }),
            ),
            PaneKind::Keyboard => gaming.map(|gaming| {
                setting_bar().child(gaming_bar(gaming, self.g_profile, &view, &pal, cx))
            }),
        }
    }
}

/// What the setting bar shows for an offline keypad's brightness: why there
/// is no slider.
fn key_brightness_offline(pal: &Palette) -> gpui::Div {
    h_flex()
        .debug_selector(|| "key-brightness-offline".into())
        .gap_2()
        .items_center()
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("keyboard.key_brightness")),
        )
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("keyboard.key_brightness_offline")),
        )
}

/// The row of device settings above the device: wraps onto a second line
/// when the window is too narrow for all of them.
fn setting_bar() -> gpui::Div {
    h_flex()
        .flex_wrap()
        .justify_center()
        .items_center()
        .gap_x_6()
        .gap_y_2()
}

/// One titled slider in the setting bar with the value it shows; the title
/// also names the slider.
fn setting_slider(
    label: SharedString,
    value: String,
    slider: &Entity<SliderState>,
    pal: &Palette,
) -> gpui::Div {
    let slider = Slider::new(slider)
        .horizontal()
        .accessibility_label(label.clone());
    h_flex()
        .gap_2()
        .items_center()
        .child(div().text_caption().text_color(pal.text_muted).child(label))
        .child(div().w(px(SETTING_SLIDER_W)).child(slider))
        .child(
            div()
                .min_w(px(36.))
                .text_caption()
                .text_color(pal.text_primary)
                .child(value),
        )
}

/// The keys the selected device shows, and its gaming cluster when the
/// render places its G-keys.
fn device_keys(
    state: Option<&AppState>,
    asset: Option<&ResolvedAsset>,
    keypad: Option<&KeypadDescriptor>,
    dialpad: Option<&'static DialpadDescriptor>,
) -> (KeySurface, Option<GamingKeys>) {
    let gaming = state
        .and_then(AppState::current_gaming_keys)
        .filter(|_| asset.is_some_and(shows_g_keys));
    (key_surface(asset, keypad, dialpad, gaming), gaming)
}

fn binding_line(
    binding: SharedString,
    icon: Option<&'static str>,
    max_w: f32,
    highlighted: bool,
    pal: &Palette,
) -> gpui::Div {
    h_flex()
        .items_center()
        .justify_center()
        .gap(px(2.))
        .max_w(px(max_w))
        .when_some(icon, |row, icon| {
            row.child(
                svg()
                    .path(icon)
                    .size(px(9.))
                    .flex_none()
                    .text_color(if highlighted {
                        rgb(ACCENT_BLUE).into()
                    } else {
                        pal.text_muted
                    }),
            )
        })
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .whitespace_nowrap()
                .text_caption()
                .text_color(if highlighted {
                    rgb(ACCENT_BLUE).into()
                } else {
                    pal.text_muted
                })
                .child(binding),
        )
}

/// The widest the render may get. The whole pane — the render and any band
/// of cards beside the board — keeps to what [`KEYS_CONTENT_W`] leaves beside
/// a `column_w` inspector column, so the column always fits beside it in the
/// Keys tab, and shrinks further to keep the inspector beside it in a
/// narrower window. Below [`KEYBOARD_MIN_BESIDE_W`] the inspector wraps
/// under the board instead, which then keeps [`KEYBOARD_W`].
fn keyboard_max_width(viewport_w: f32, side_bands_w: f32, column_w: f32) -> f32 {
    let inspector_w = column_w + INSPECTOR_GAP;
    let beside =
        (viewport_w - KEYS_HORIZONTAL_RESERVE - inspector_w).min(KEYS_CONTENT_W - inspector_w);
    let pane_w = if beside >= KEYBOARD_MIN_BESIDE_W {
        beside
    } else {
        KEYBOARD_W
    };
    pane_w - side_bands_w
}

/// The inspector column's width: what the widest overview row — key name,
/// binding icon and binding — takes on one line, from [`PANEL_W`] up to
/// [`PANEL_MAX_W`]. Measured in the rows' own text style, so a language's
/// long key names widen the column instead of being cut off.
fn inspector_width(slots: &[KeySlot], window: &Window) -> f32 {
    let mut style = window.text_style();
    style.refine(div().text_caption().text_style());
    let rem = window.rem_size();
    let font_size = style.font_size.to_pixels(rem);
    let text_w = |text: &SharedString, font_weight: FontWeight| {
        let run = TextStyle {
            font_weight,
            ..style.clone()
        }
        .to_run(text.len());
        let line = window
            .text_system()
            .shape_line(text.clone(), font_size, &[run], None);
        f32::from(line.width)
    };
    let widest = slots
        .iter()
        .map(|slot| {
            let binding_weight = if slot.bound {
                FontWeight::MEDIUM
            } else {
                style.font_weight
            };
            text_w(&slot.label, style.font_weight) + text_w(&slot.binding, binding_weight)
        })
        .fold(0., f32::max);
    let chrome = f32::from(rems(OVERVIEW_ROW_CHROME).to_pixels(rem)) + OVERVIEW_ROW_PX;
    (widest + chrome).clamp(PANEL_W, PANEL_MAX_W)
}

/// The inspector column's height: what the key overview took when it last
/// showed, no less than [`INSPECTOR_H`] for the key panel, and no more than
/// the `room` the Keys tab leaves it.
fn inspector_height(overview_h: Option<f32>, room: f32) -> f32 {
    overview_h.unwrap_or(0.).max(INSPECTOR_H).min(room)
}

/// The keyboard render size: the actual PNG aspect at up to `max_w` wide,
/// shrunk to fit the viewport height. Sizing off the real aspect keeps
/// `ObjectFit::Contain` from letterboxing and keeps the marker overlays
/// registered with the rendered keys — the G513 render (with wrist rest) is
/// nearly twice as tall as an MX Keys render at the same width.
fn keyboard_render_size(asset: Option<&ResolvedAsset>, viewport_h: f32, max_w: f32) -> (f32, f32) {
    let Some(asset) = asset.filter(|a| a.png_height > 0) else {
        return FALLBACK_KEYBOARD_SIZE;
    };
    let target_h = (viewport_h - KEYS_VERTICAL_RESERVE - CALLOUT_BAND_H).max(KEYBOARD_MIN_IMG_H);
    asset_dimensions_for_png(asset, target_h, max_w)
}

/// One key with its resolved layout + binding.
#[derive(Clone)]
struct KeySlot {
    idx: usize,
    label: SharedString,
    target: KeyTarget,
    x_frac: f32,
    y_frac: f32,
    /// What the key does now: the bound action's name, or what it does
    /// unbound (see [`unbound_binding`]).
    binding: SharedString,
    /// The icon for [`Self::binding`].
    binding_icon: &'static str,
    /// Whether an action is bound, rather than the key doing what it does
    /// unbound.
    bound: bool,
    /// The glyph the keypad's LCD shows for this key's binding — the agent
    /// paints exactly this icon on the device, so the render mirrors it.
    lcd_icon: Option<&'static str>,
    /// The face the user styled this LCD key with on the edited page, when
    /// it differs from the default.
    face: Option<KeyFaceStyle>,
}

impl KeySlot {
    /// The key's name with what it does, for a tooltip or an accessible
    /// label: "Brightness Down Key · Native function".
    fn summary(&self) -> SharedString {
        format!("{} · {}", self.label, self.binding).into()
    }
}

/// Which binding of a key with several the view edits: a keypad grid key's
/// page, and a G-key's M profile.
#[derive(Clone, Copy, Debug)]
struct KeyEditScope {
    page: KeypadPage,
    g_profile: GKeyProfile,
    /// What M1–M3 do on a G-series keyboard.
    gaming_mode: GamingKeyMode,
}

/// One [`KeySlot`] per displayed key, each carrying the action it is bound
/// to right now — the panes and the config panel render the same truth
/// from the same source. Grid keys are read on the scope's page, G-keys in
/// its profile.
fn key_slots_from_layouts(
    layouts: Vec<KeySlotLayout>,
    state: Option<&AppState>,
    scope: KeyEditScope,
) -> Vec<KeySlot> {
    let key_actions = state.map_or_else(Default::default, AppState::keypad_key_actions);
    // Nine-button presses run the M1 slots whatever profile was last edited.
    let g_profile = match scope.gaming_mode {
        GamingKeyMode::Profiles => scope.g_profile,
        GamingKeyMode::NineButtons => GKeyProfile::M1,
    };
    layouts
        .into_iter()
        .enumerate()
        .map(|(idx, mut layout)| {
            layout.target = layout.target.on_page(scope.page).on_profile(g_profile);
            if matches!(layout.target, KeyTarget::GKey(_)) {
                layout.legend = layout.target.label();
            }
            // In profile mode M1–M3 switch profiles and bind nothing; the
            // one being edited reads as the active one.
            if let Some(profile) = profile_key(&layout.target, scope.gaming_mode) {
                return KeySlot {
                    idx,
                    label: layout.legend.into(),
                    x_frac: layout.point.x_frac,
                    y_frac: layout.point.y_frac,
                    binding: state
                        .and_then(|state| state.current_g_key_profile_name(profile))
                        .map_or_else(
                            || tr!("keyboard.g_key_profile", profile => profile.label()),
                            |name| SharedString::from(name.to_owned()),
                        ),
                    binding_icon: NATIVE_FUNCTION_ICON,
                    bound: profile == scope.g_profile,
                    lcd_icon: None,
                    face: None,
                    target: layout.target,
                };
            }
            let bound = match &layout.target {
                // The face the keypad shows, which a long press can set
                // without a press action.
                KeyTarget::Grid(slot) => key_actions.get(&ButtonId::Grid(*slot)).cloned(),
                target => state.and_then(|state| bound_action(state, target)),
            };
            let (binding, binding_icon) = match &bound {
                Some(action) => (localized_action_label(action), action_icon_path(action)),
                None => unbound_binding(&layout.target),
            };
            let face = match &layout.target {
                KeyTarget::Grid(slot) => state
                    .map(|state| state.current_key_face(*slot))
                    .filter(|face| !face.is_default()),
                KeyTarget::Control(_)
                | KeyTarget::FunctionKey(_)
                | KeyTarget::GKey(_)
                | KeyTarget::ModeKey(_) => None,
            };
            KeySlot {
                idx,
                label: layout.legend.into(),
                x_frac: layout.point.x_frac,
                y_frac: layout.point.y_frac,
                binding,
                binding_icon,
                bound: bound.is_some(),
                lcd_icon: bound
                    .as_ref()
                    .map(|action| ActionRingIcon::for_action(action).asset_path()),
                face,
                target: layout.target,
            }
        })
        .collect()
}

/// The action `target` is bound to in the selected device's open profile:
/// a per-device binding (a control or keypad key) or the global F-row map
/// (a function key). `None` when the key is on its native function. A
/// control bound to [`Action::None`] is suppressed, so that is its action; a
/// keypad key is only ever observed, so [`Action::None`] there does nothing.
pub(super) fn bound_action(state: &AppState, target: &KeyTarget) -> Option<Action> {
    match target {
        KeyTarget::Grid(slot) => state
            .button_bindings()
            .get(&ButtonId::Grid(*slot))
            .filter(|action| **action != Action::None)
            .cloned(),
        _ => match target.stored_as() {
            StoredAs::Device(button) => state.button_bindings().get(&button).cloned(),
            StoredAs::Global(trigger) => state.keyboard_bindings().get(trigger).cloned(),
        },
    }
}

/// The profile `target` switches to when it is M1–M3 in profile mode, where
/// it binds nothing.
fn profile_key(target: &KeyTarget, mode: GamingKeyMode) -> Option<GKeyProfile> {
    match target {
        KeyTarget::ModeKey(key) if mode == GamingKeyMode::Profiles => key.profile(),
        _ => None,
    }
}

/// Persist `action` for `target`: controls and keypad keys bind per device
/// (and per open app profile) like any mouse button; a function key binds
/// globally. `None` removes the assignment in this scope (inheriting the
/// device default in an app profile); for a function key it clears the global
/// trigger.
pub(super) fn commit_key_action(
    state: &mut AppState,
    target: &KeyTarget,
    action: Option<Action>,
) -> StateEvents {
    match (target.stored_as(), action) {
        (StoredAs::Device(button), Some(action)) => state.commit_binding(button, action),
        (StoredAs::Device(button), None) => state.clear_binding(button),
        (StoredAs::Global(trigger), action) => {
            state.commit_keyboard_binding(trigger.clone(), action)
        }
    }
}

/// The explicit action in the scope edited by the inspector. In an app profile,
/// an inherited action is not selected; `None` selects the default-profile row.
fn selected_key_action(state: &AppState, target: &KeyTarget) -> Option<Action> {
    let StoredAs::Device(button) = target.stored_as() else {
        return bound_action(state, target);
    };
    if state.editing_app().is_some() {
        state
            .editing_app_overrides()
            .and_then(|overrides| overrides.get(&button))
            .cloned()
    } else {
        bound_action(state, target)
    }
}

/// What the inspector column beside the device shows.
enum Inspector {
    /// Every key and what it does, while no key is selected.
    Overview(gpui::Div),
    /// The selected key's config panel.
    Panel(gpui::Div),
}

/// The two-pane row: keyboard photo (or keypad keycaps) beside the inspector
/// column. The column keeps its size whatever it shows, so the device never
/// moves; a window too narrow for both wraps the column under the device.
#[derive(IntoElement)]
struct InspectorRow {
    device: AnyElement,
    inspector: Inspector,
    /// The column's width and height (see [`inspector_width`] and
    /// [`inspector_height`]).
    column: (f32, f32),
}

impl InspectorRow {
    fn new(device: impl Into<AnyElement>, inspector: Inspector, column: (f32, f32)) -> Self {
        Self {
            device: device.into(),
            inspector,
            column,
        }
    }
}

impl RenderOnce for InspectorRow {
    fn render(self, _window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let content = match self.inspector {
            // The resting state appears at once, the way the panel leaves.
            Inspector::Overview(overview) => overview.into_any_element(),
            // The panel fades in where it will stay, drifting the last few
            // pixels out of the gap beside the board. Only opacity and an
            // offset that leaves layout alone move; selecting another key
            // while it is open keeps this element, so it does not replay.
            Inspector::Panel(panel) => div()
                .relative()
                .size_full()
                .child(panel)
                .with_animation(
                    "key-panel-enter",
                    Animation::new(PANEL_ENTER).with_easing(ease_out_quint()),
                    |panel, delta| {
                        panel
                            .opacity(delta)
                            .left(px(-PANEL_ENTER_SHIFT * (1. - delta)))
                    },
                )
                .into_any_element(),
        };
        let (column_w, column_h) = self.column;
        h_flex()
            .w_full()
            .flex_wrap()
            .items_center()
            .justify_center()
            .gap(px(INSPECTOR_GAP))
            .child(self.device)
            .child(
                v_flex()
                    .flex_none()
                    .w(px(column_w))
                    .h(px(column_h))
                    .child(content),
            )
    }
}

/// Every key the tab shows with what it does now, by full name — the room
/// the callouts over the board do not have. A row shares the hover highlight
/// with its key's callout and leader, and opens the key like a click on
/// either.
///
/// The list takes the height its rows need up to `room`, reporting what it
/// took back to `view` for the column (see [`inspector_height`]); past
/// `room` it scrolls, its cut-off edge fading into the card.
fn key_overview(
    slots: &[KeySlot],
    hovered: Option<usize>,
    scroll: &ScrollHandle,
    room: f32,
    view: &Entity<FunctionRowView>,
    pal: &Palette,
) -> gpui::Div {
    let rows = slots
        .iter()
        .map(|slot| overview_row(slot, hovered == Some(slot.idx), view, pal));
    let overflows = scroll.max_offset().y > px(0.);
    let scroll_for_measure = scroll.clone();
    let view_measure = view.clone();
    compact_panel(*pal)
        .debug_selector(|| "key-overview".into())
        .max_h(px(room))
        .child(inspector_title(tr!("device.keys"), pal))
        .child(divider(*pal))
        .child(
            v_flex()
                .relative()
                .min_h_0()
                .child(
                    v_flex()
                        .id("key-overview-scroll")
                        .min_h_0()
                        .track_scroll(scroll)
                        .overflow_y_scroll()
                        .child(
                            v_flex()
                                .children(rows)
                                .when(overflows, |list| list.pb(px(OVERVIEW_FADE_H))),
                        ),
                )
                .when(overflows, |list| {
                    list.child(
                        div()
                            .debug_selector(|| "key-overview-fade".into())
                            .absolute()
                            .bottom_0()
                            .left_0()
                            .right_0()
                            .h(px(OVERVIEW_FADE_H))
                            .bg(linear_gradient(
                                180.,
                                linear_color_stop(pal.panel.opacity(0.), 0.),
                                linear_color_stop(pal.panel, 1.),
                            )),
                    )
                })
                .vertical_scrollbar(scroll),
        )
        // The card's height is what the column grows to; whether the list
        // scrolls decides its fade, so a change in either lays out again.
        .on_prepaint(move |bounds, _window, cx| {
            let scrolls = scroll_for_measure.max_offset().y > px(0.);
            view_measure.update(cx, |view, cx| {
                view.remeasure(
                    |view| &mut view.overview_h,
                    f32::from(bounds.size.height),
                    cx,
                );
                if scrolls != overflows {
                    cx.notify();
                }
            });
        })
}

/// One key's overview row: its name, and its binding's icon and name.
fn overview_row(
    slot: &KeySlot,
    hovered: bool,
    view: &Entity<FunctionRowView>,
    pal: &Palette,
) -> MenuRow {
    let idx = slot.idx;
    let view_hover = view.clone();
    let view_click = view.clone();
    let binding_color = if slot.bound {
        pal.text_primary
    } else {
        pal.text_muted
    };
    // The column is as wide as the widest row needs, so both texts keep one
    // line; a name too long even for the widest column shares the squeeze
    // with the binding and wraps rather than losing its end.
    MenuRow::new(("key-overview-row", idx))
        .debug_selector(move || format!("key-overview-row-{idx}"))
        .selected(hovered)
        .aria_label(slot.summary())
        .child(
            div()
                .flex_auto()
                .min_w_0()
                .overflow_hidden()
                .text_ellipsis()
                .line_clamp(2)
                .text_caption()
                .debug_selector(move || format!("key-overview-name-{idx}"))
                .child(slot.label.clone()),
        )
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap(rems(OVERVIEW_ICON_GAP))
                .child(
                    svg()
                        .path(slot.binding_icon)
                        .size(rems(OVERVIEW_ICON))
                        .flex_none()
                        .text_color(binding_color),
                )
                .child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .text_ellipsis()
                        .line_clamp(2)
                        .text_caption()
                        .text_color(binding_color)
                        .when(slot.bound, |text| text.font_weight(FontWeight::MEDIUM))
                        .debug_selector(move || format!("key-overview-binding-{idx}"))
                        .child(slot.binding.clone()),
                ),
        )
        .on_hover(move |hovered, _window, cx| {
            let next = (*hovered).then_some(idx);
            view_hover.update(cx, |v, vcx| v.set_hovered_key(next, vcx));
        })
        .on_click(move |_ev, _window, cx| {
            // The key's panel replaces the overview, so this row never
            // sees its hover end.
            view_click.update(cx, |v, vcx| {
                v.set_hovered_key(None, vcx);
                v.click_key(idx, vcx);
            });
        })
}

/// The keyboard photo with callout bubbles above each function key, leader
/// lines, and invisible click-targets over the real keys.
#[derive(IntoElement)]
struct KeyboardPane {
    slots: Vec<KeySlot>,
    image_path: Option<std::path::PathBuf>,
    glow: Option<(Arc<GlowGeometry>, Hsla)>,
    render_size: (f32, f32),
    selected: Option<usize>,
    hovered: Option<usize>,
    view: Entity<FunctionRowView>,
}

impl KeyboardPane {
    fn new(
        slots: Vec<KeySlot>,
        image_path: Option<std::path::PathBuf>,
        glow: Option<(Arc<GlowGeometry>, Hsla)>,
        render_size: (f32, f32),
        view: Entity<FunctionRowView>,
    ) -> Self {
        Self {
            slots,
            image_path,
            glow,
            render_size,
            selected: None,
            hovered: None,
            view,
        }
    }

    #[must_use]
    fn selected(mut self, selected: impl Into<Option<usize>>) -> Self {
        self.selected = selected.into();
        self
    }

    #[must_use]
    fn hovered(mut self, hovered: impl Into<Option<usize>>) -> Self {
        self.hovered = hovered.into();
        self
    }
}

impl RenderOnce for KeyboardPane {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (img_w, img_h) = self.render_size;
        let img_path = self.image_path;
        let view_clone = self.view;
        let selected = self.selected;
        let hovered = self.hovered;
        let pal = theme::palette(cx);
        let markers: Vec<(f32, f32)> = self
            .slots
            .iter()
            .map(|slot| (slot.x_frac, slot.y_frac))
            .collect();
        let layout = callout_layout(&markers, img_w, img_h);
        let image_left = layout.image_left;

        div()
            .relative()
            .w(px(layout.pane_w))
            .h(px(CALLOUT_BAND_H + img_h))
            .child(
                div()
                    .absolute()
                    .top(px(CALLOUT_BAND_H))
                    .left(px(image_left))
                    .w(px(img_w))
                    .h(px(img_h))
                    // The keyboard's RGB paints *behind* the render, so the opaque
                    // keys occlude it and the colour only reads through the
                    // inter-key gaps — same treatment as the home gallery and the
                    // mouse model.
                    .when_some(self.glow, |this, (geom, color)| {
                        this.child(glow_canvas(geom, color))
                    })
                    .child(image_or_fallback(img_path, img_w, img_h, &pal)),
            )
            .child(keyboard_leader_canvas(&layout, selected, hovered, img_h))
            .children({
                let view_for_callouts = view_clone.clone();
                let cards = layout.cards.clone();
                self.slots.iter().cloned().map(move |slot| KeyCallout {
                    card: cards[slot.idx],
                    state: KeyState::of(slot.idx, selected, hovered),
                    slot,
                    view: view_for_callouts.clone(),
                })
            })
            // Click-targets overlay, centered on each key's marker point.
            .child(
                div()
                    .absolute()
                    .top(px(CALLOUT_BAND_H))
                    .left(px(image_left))
                    .w(px(img_w))
                    .h(px(img_h))
                    .children(self.slots.into_iter().map(|slot| {
                        let state = KeyState::of(slot.idx, selected, hovered);
                        key_click_target(slot, state, (img_w, img_h), &view_clone)
                    })),
            )
    }
}

/// One callout, above its key or beside it (see [`callout_layout`]): the icon
/// of the action bound to the key, or a muted dot while the key keeps its own
/// function. A key pitch has no room for a readable name, so the name and
/// binding live in the tooltip and the inspector's overview.
#[derive(IntoElement)]
struct KeyCallout {
    slot: KeySlot,
    card: CardRect,
    state: KeyState,
    view: Entity<FunctionRowView>,
}

impl RenderOnce for KeyCallout {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        let idx = self.slot.idx;
        let CardRect { left, top, width } = self.card;
        let view_hover = self.view.clone();
        let view_click = self.view;
        let state = self.state;
        let highlighted = state.is_highlighted();
        let summary = self.slot.summary();
        let tooltip = summary.clone();
        let icon_color = if highlighted {
            rgb(ACCENT_BLUE).into()
        } else if self.slot.bound {
            pal.text_primary
        } else {
            pal.text_muted
        };

        div()
            .id(("key-callout", idx))
            .role(Role::Button)
            .aria_label(summary)
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
            .absolute()
            .top(px(top))
            .left(px(left))
            .w(px(width))
            .h(px(KEY_CALLOUT_H))
            .flex()
            .justify_center()
            .items_center()
            .rounded_md()
            .key_state_surface(state, &pal)
            .cursor_pointer()
            .pressable_fill(highlighted, pal)
            .child(if self.slot.bound {
                svg()
                    .path(self.slot.binding_icon)
                    .size(px(KEY_CALLOUT_ICON))
                    .flex_none()
                    .text_color(icon_color)
                    .into_any_element()
            } else {
                div()
                    .size(px(KEY_CALLOUT_DOT))
                    .rounded_full()
                    .bg(icon_color)
                    .into_any_element()
            })
            .on_hover(move |hovered, _window, cx| {
                let next = (*hovered).then_some(idx);
                view_hover.update(cx, |v, vcx| v.set_hovered_key(next, vcx));
            })
            .on_click(move |_ev, _window, cx| {
                view_click.update(cx, |v, vcx| v.click_key(idx, vcx));
            })
    }
}

/// One invisible click-target over a function key. Selecting it opens the
/// panel; hover/selection draws only a subtle keycap ring on the photo.
fn key_click_target(
    slot: KeySlot,
    state: KeyState,
    (img_w, img_h): (f32, f32),
    view: &Entity<FunctionRowView>,
) -> impl IntoElement {
    let idx = slot.idx;
    let x_frac = slot.x_frac;
    let y_frac = slot.y_frac;
    let view_hover = view.clone();
    let view_click = view.clone();
    let left = key_target_left_px(x_frac, img_w, KEY_TARGET_W);
    let top = key_target_top_px(y_frac, img_h, KEY_TARGET_H);

    div()
        .id(("key-target", idx))
        .debug_selector(move || format!("key-target-{idx}"))
        .absolute()
        .top(px(top))
        .left(px(left))
        .w(px(KEY_TARGET_W))
        .h(px(KEY_TARGET_H))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .when(state.is_highlighted(), |el| {
            el.child(
                div()
                    .w_full()
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        div()
                            .w(px(KEY_HOTSPOT_DOT))
                            .h(px(KEY_HOTSPOT_DOT))
                            .rounded_full()
                            .border_1()
                            .border_color(gpui::Hsla::from(rgb(ACCENT_BLUE)))
                            .bg(gpui::Hsla::from(rgb(ACCENT_BLUE))),
                    )
                    .rounded_full()
                    .border_1()
                    .border_color(theme::accent_tint_hover())
                    .bg(theme::accent_tint())
                    .when(state == KeyState::Selected, |ring| {
                        ring.border_2()
                            .border_color(rgb(ACCENT_BLUE))
                            .shadow(selected_ring())
                    }),
            )
        })
        .on_hover(move |hovered, _window, cx| {
            let next = (*hovered).then_some(idx);
            view_hover.update(cx, |v, vcx| v.set_hovered_key(next, vcx));
        })
        .on_click(move |_ev, _window, cx| {
            view_click.update(cx, |v, vcx| v.click_key(idx, vcx));
        })
}

/// What an unbound key does, as its binding line reads: a keyboard key keeps
/// its own function, the way the panel's Native function row puts it — not
/// "Off", which reads as if every key were switched off; a keypad grid key
/// has no function of its own and does nothing until something is bound.
fn unbound_binding(target: &KeyTarget) -> (SharedString, &'static str) {
    match target {
        // A G-key or M key OpenLogi runs has no onboard action left.
        KeyTarget::Grid(_) | KeyTarget::GKey(_) | KeyTarget::ModeKey(_) => {
            (tr!("common.off"), action_icon_path(&Action::None))
        }
        KeyTarget::Control(_) | KeyTarget::FunctionKey(_) => {
            (tr!("keyboard.native_function"), NATIVE_FUNCTION_ICON)
        }
    }
}

/// The panel row that removes a key's assignment: back to its native
/// function, or — for a G-key or M key OpenLogi runs, which has none left —
/// off.
fn resting_row(target: &KeyTarget) -> (SharedString, &'static str) {
    match target {
        KeyTarget::GKey(_) | KeyTarget::ModeKey(_) => unbound_binding(target),
        KeyTarget::Control(_) | KeyTarget::Grid(_) | KeyTarget::FunctionKey(_) => {
            (tr!("keyboard.native_function"), NATIVE_FUNCTION_ICON)
        }
    }
}

fn keyboard_leader_canvas(
    layout: &CalloutLayout,
    selected: Option<usize>,
    hovered: Option<usize>,
    img_h: f32,
) -> impl IntoElement {
    let leaders = layout.leaders.clone();
    canvas(
        move |_bounds, _, _| (leaders, selected, hovered),
        move |bounds, payload, window, _app| {
            let (leaders, selected, hovered) = payload;
            paint_keyboard_leaders(bounds, &leaders, selected, hovered, window);
        },
    )
    .absolute()
    .inset_0()
    .w(px(layout.pane_w))
    .h(px(CALLOUT_BAND_H + img_h))
}

fn paint_keyboard_leaders(
    bounds: Bounds<gpui::Pixels>,
    leaders: &[Vec<(f32, f32)>],
    selected: Option<usize>,
    hovered: Option<usize>,
    window: &mut Window,
) {
    for (idx, corners) in leaders.iter().enumerate() {
        let state = KeyState::of(idx, selected, hovered);
        let mut path = PathBuilder::stroke(match state {
            KeyState::Selected => px(3.),
            KeyState::Hovered => px(1.5),
            KeyState::Rest => px(1.),
        });
        for (i, &(x, y)) in corners.iter().enumerate() {
            let corner = bounds.origin + point(px(x), px(y));
            if i == 0 {
                path.move_to(corner);
            } else {
                path.line_to(corner);
            }
        }
        if let Ok(path) = path.build() {
            match state {
                KeyState::Selected => window.paint_path(path, rgb(ACCENT_BLUE)),
                KeyState::Hovered => window.paint_path(path, accent_alpha(0.6)),
                KeyState::Rest => window.paint_path(path, hsla(0., 0., 0.55, 0.35)),
            }
        }
    }
}

fn next_selection_after_click(current: Option<usize>, clicked: usize) -> Option<usize> {
    (current != Some(clicked)).then_some(clicked)
}

/// How a bindable key is drawn right now. One key is selected — its panel is
/// open — while the pointer may preview another.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum KeyState {
    Rest,
    Hovered,
    Selected,
}

impl KeyState {
    pub(super) fn of(idx: usize, selected: Option<usize>, hovered: Option<usize>) -> Self {
        if selected == Some(idx) {
            Self::Selected
        } else if hovered == Some(idx) {
            Self::Hovered
        } else {
            Self::Rest
        }
    }

    /// Whether the key draws its text and glyph in the accent: selected, or
    /// previewed under the pointer.
    pub(super) fn is_highlighted(self) -> bool {
        self != Self::Rest
    }
}

/// Spread of the accent ring around a selected key button, in px.
const SELECTED_BUTTON_RING: f32 = 3.;
/// Spread of the solid accent ring around the selected key on the device
/// picture, in px — stronger than on a button, since a ring on a photo has no
/// fill to carry it.
const SELECTED_PICTURE_RING: f32 = 4.;

/// The one look of a bindable key's surface in each [`KeyState`], shared by
/// keyboard callouts, keypad keycaps and dialpad parts: the selected key —
/// the one being configured — carries a 2px accent border, a deeper tint and
/// a thin accent ring, so it stays recognisable while the pointer previews
/// another key with the lighter hover look. The key on the device picture
/// gets the stronger [`selected_ring`].
pub(super) trait KeySurfaceStyle: Styled + Sized {
    #[must_use]
    fn key_state_surface(self, state: KeyState, pal: &Palette) -> Self {
        match state {
            KeyState::Rest => self.border_1().border_color(pal.border).bg(pal.control),
            KeyState::Hovered => self
                .border_1()
                .border_color(rgb(ACCENT_BLUE))
                .bg(theme::accent_tint()),
            KeyState::Selected => self
                .border_2()
                .border_color(rgb(ACCENT_BLUE))
                .bg(theme::accent_tint_configured())
                .shadow(vec![BoxShadow {
                    color: accent_alpha(0.35),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(SELECTED_BUTTON_RING),
                    inset: false,
                }]),
        }
    }
}

impl<E: Styled> KeySurfaceStyle for E {}

/// The accent at `alpha`.
fn accent_alpha(alpha: f32) -> Hsla {
    Hsla::from(rgb(ACCENT_BLUE)).opacity(alpha)
}

/// A light wash over the hardware, which is dark in either theme: a hovered
/// control's outline, or text laid over the device.
fn device_highlight(alpha: f32) -> Hsla {
    hsla(0., 0., 1., alpha)
}

/// A dark wash behind text laid over the hardware; at `0.` nothing is drawn.
fn device_scrim(alpha: f32) -> Hsla {
    hsla(0., 0., 0., alpha)
}

/// Width of the translucent halo just outside a selected key's ring on the
/// device picture, in px.
const PICTURE_HALO_W: f32 = 5.;

/// The translucent accent halo around the selected key on the device
/// picture, laid just outside its `ring_w` px ring and following its
/// corners `radii` (top left, top right, bottom right, bottom left) one halo
/// further out. The keys on a picture are transparent where the photo shows
/// the physical key, so a box shadow — painted under the whole box — would
/// cover the key; this halo is a ring and leaves it visible.
pub(super) fn selected_picture_halo(radii: [f32; 4], ring_w: f32) -> gpui::Div {
    let out = px(-PICTURE_HALO_W - ring_w);
    let [tl, tr, br, bl] = radii.map(|r| px(if r > 0. { r + PICTURE_HALO_W } else { 0. }));
    div()
        .absolute()
        .top(out)
        .left(out)
        .right(out)
        .bottom(out)
        .rounded_tl(tl)
        .rounded_tr(tr)
        .rounded_br(br)
        .rounded_bl(bl)
        .border(px(PICTURE_HALO_W))
        .border_color(accent_alpha(0.35))
}

/// The solid accent ring and the soft glow drawn around the selected key on
/// the device picture, without shifting layout.
pub(super) fn selected_ring() -> Vec<BoxShadow> {
    vec![
        BoxShadow {
            color: accent_alpha(0.6),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(SELECTED_PICTURE_RING),
            inset: false,
        },
        BoxShadow {
            color: accent_alpha(0.35),
            offset: point(px(0.), px(0.)),
            blur_radius: px(14.),
            spread_radius: px(SELECTED_PICTURE_RING),
            inset: false,
        },
    ]
}

fn key_target_left_px(x_frac: f32, img_w: f32, target_w: f32) -> f32 {
    (x_frac * img_w - target_w / 2.0).clamp(0.0, img_w - target_w)
}

fn key_target_top_px(y_frac: f32, img_h: f32, target_h: f32) -> f32 {
    (y_frac * img_h - target_h / 2.0).clamp(0.0, img_h - target_h)
}

fn binding_after_pick(current: Option<&Action>, picked: Action) -> Option<Action> {
    (current != Some(&picked)).then_some(picked)
}

/// The scrollable config panel for the selected key. Lists the same action
/// catalog the mouse picker uses, plus a Power User section. Renders the rows
/// directly (no popover) in a tall card.
impl FunctionRowView {
    fn config_panel(
        &self,
        selected_idx: usize,
        slots: &[KeySlot],
        view: &Entity<Self>,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let pal = theme::palette(cx);
        let slot = &slots[selected_idx];
        let target = slot.target.clone();
        let key_name = slot.label.clone();

        // If an editor is active, render it instead of the list.
        if !matches!(self.editor, EditorState::Closed) {
            return super::editors::editor_card(target, &self.editor, view, pal);
        }

        // A keypad's grid key also has a face: the panel offers it as a
        // second tab. It belongs to the device, not to an app profile.
        let grid = match &target {
            KeyTarget::Grid(grid) => Some(*grid),
            KeyTarget::Control(_)
            | KeyTarget::FunctionKey(_)
            | KeyTarget::GKey(_)
            | KeyTarget::ModeKey(_) => None,
        };
        let tabs = grid.map(|_| {
            div()
                .px_2()
                .pb_1()
                .child(panel_tabs(self.panel_tab, view, cx))
        });
        if let Some(grid) = grid
            && self.panel_tab == KeyPanelTab::Appearance
        {
            return compact_panel(pal)
                .w(px(PANEL_W))
                .child(title_header(&key_name, None, &pal))
                .children(tabs)
                .child(divider(pal))
                .child(self.appearance_panel(grid, view, pal, cx));
        }
        if let Some(grid) = grid
            && self.panel_tab == KeyPanelTab::Live
        {
            // The fields grow with every battery source; like the Action
            // tab's list, they give up height and scroll inside the panel.
            return compact_panel(pal)
                .debug_selector(|| "live-key-panel".into())
                .w(px(PANEL_W))
                .max_h_full()
                .child(title_header(&key_name, None, &pal))
                .children(tabs)
                .child(divider(pal))
                .child(editor_scroll_list(
                    "live-key-scroll",
                    [self.live_panel(grid, pal, cx)],
                ));
        }

        let state = AppState::try_read(cx);
        if let Some(panel) =
            state.and_then(|state| profile_key_panel(state, &target, &key_name, &pal))
        {
            return panel;
        }
        let current = state.and_then(|state| selected_key_action(state, &target));
        let uses_default = current.is_none();
        let app = state.and_then(|state| binding_app(state, &target));

        let view_for_pick = view.clone();
        let target_for_pick = target.clone();
        let current_for_pick = current.clone();
        let on_pick: PickFn = Rc::new(move |action, _window, cx| {
            AppState::apply(cx, |state| {
                commit_key_action(
                    state,
                    &target_for_pick,
                    binding_after_pick(current_for_pick.as_ref(), action),
                )
            });
            view_for_pick.update(cx, |_, vcx| vcx.notify());
        });

        let mut rows = vec![native_row(&target, uses_default, app.is_some(), view, &pal)];
        rows.extend(panel_action_rows(
            &target,
            current.as_ref(),
            &on_pick,
            view,
            &pal,
        ));

        let shortcut = self.shortcut_section(&target, current.as_ref(), view, pal);
        compact_panel(pal)
            .debug_selector(|| "key-panel".into())
            .max_h_full()
            .child(title_header(&key_name, app.as_deref(), &pal))
            .children(tabs)
            .child(divider(pal))
            .children(shortcut.map(|section| section.child(divider(pal))))
            .child(editor_scroll_list("key-panel-scroll", rows))
    }
}

/// The panel's first row: back to the key's own function. Unbound is not a
/// catalog action. A control rests on its firmware function (#1172); a
/// function key rests on the key itself. The row clears the assignment,
/// inheriting the device default in an app profile.
fn native_row(
    target: &KeyTarget,
    uses_default: bool,
    in_app_profile: bool,
    view: &Entity<FunctionRowView>,
    pal: &Palette,
) -> gpui::Div {
    let view_for_native = view.clone();
    let target_for_native = target.clone();
    let (resting, resting_icon) = resting_row(target);
    v_flex().child(
        MenuRow::new("panel-native")
            .debug_selector(|| "key-panel-native".into())
            .selected(uses_default)
            .role(Role::MenuItem)
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        svg()
                            .path(resting_icon)
                            .size_4()
                            .flex_none()
                            .text_color(pal.text_muted),
                    )
                    .child(div().child(if in_app_profile {
                        tr!("profiles.use_the_default_profile")
                    } else {
                        resting
                    })),
            )
            .when(uses_default, |row| {
                row.child(
                    div()
                        .debug_selector(|| "key-panel-native-check".into())
                        .flex_none()
                        .size_3()
                        .child(
                            gpui_kit::component::Icon::new(gpui_kit::component::IconName::Check)
                                .size_3()
                                .text_color(rgb(ACCENT_BLUE)),
                        ),
                )
            })
            .on_click(move |_ev, _window, cx| {
                AppState::apply(cx, |state| {
                    commit_key_action(state, &target_for_native, None)
                });
                view_for_native.update(cx, |_, vcx| vcx.notify());
            }),
    )
}

/// The app profile `target` binds in: the open one for a per-device key,
/// which binds inside it like a mouse button; none for an F-row trigger,
/// which binds across apps.
fn binding_app(state: &AppState, target: &KeyTarget) -> Option<String> {
    match target.stored_as() {
        StoredAs::Device(_) => state.editing_app().map(|app| profile_name(state, app)),
        StoredAs::Global(_) => None,
    }
}

/// The panel of M1–M3 in profile mode, or `None` for any other key: they
/// bind nothing, they switch which profile G1–G5 run, selecting one edits
/// that profile's G-keys, and the panel names the profile.
fn profile_key_panel(
    state: &AppState,
    target: &KeyTarget,
    key_name: &SharedString,
    pal: &Palette,
) -> Option<gpui::Div> {
    let profile = profile_key(target, state.current_gaming_keys()?.mode)?;
    let name = state.current_g_key_profile_name(profile).map(str::to_owned);
    // A named profile reads as its key and its name: "M2 · Work".
    let title = name.as_ref().map_or_else(
        || key_name.clone(),
        |name| format!("{key_name} · {name}").into(),
    );
    let rename = control_button("g-key-profile-rename")
        .outline()
        .label(tr!("keyboard.set_profile_name", profile => profile.label()))
        .on_click(move |_, window, cx| {
            gaming::open_profile_name_dialog(window, cx, profile, name.clone().unwrap_or_default());
        });
    let panel =
        compact_panel(*pal)
            .max_h_full()
            .child(inspector_title(title, pal))
            .child(divider(*pal))
            .child(
                v_flex()
                    .px_2()
                    .py_2()
                    .gap_3()
                    .child(div().text_color(pal.text_muted).child(
                        tr!("keyboard.g_key_profile_description", profile => profile.label()),
                    ))
                    .child(rename),
            );
    Some(panel)
}

/// The panel's title — which key is selected, e.g. "F1" or "Screen Capture
/// Key", and the app profile it binds in when one is open.
fn title_header(key_name: &SharedString, app: Option<&str>, pal: &Palette) -> impl IntoElement {
    let title = match app {
        Some(app) => tr!("actions.bind_control_in_app", name => key_name.clone(), app => app),
        None => tr!("actions.bind_control", name => key_name.clone()),
    };
    inspector_title(title, pal)
}

/// A heading in the inspector column, over the overview or a key's panel.
fn inspector_title(title: SharedString, pal: &Palette) -> impl IntoElement {
    h_flex()
        .items_center()
        .justify_between()
        .px_2()
        .pb_1()
        .child(
            div()
                .text_caption()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(pal.text_muted)
                .child(title),
        )
}

/// The action rows + a Power User section, mirroring the picker's list but
/// adapted for the panel context (no popover dismissal).
fn panel_action_rows(
    target: &KeyTarget,
    current: Option<&Action>,
    on_pick: &PickFn,
    view: &Entity<FunctionRowView>,
    pal: &Palette,
) -> Vec<gpui::Div> {
    // A function key binds globally, so the agent cannot tell which keyboard
    // pressed it; every other target belongs to its device.
    let hidden: &[Action] = match target {
        KeyTarget::FunctionKey(_) => &Action::NEEDS_FIRING_DEVICE,
        _ => &[],
    };
    let mut children = action_rows_with(
        "panel-action",
        current,
        "",
        ActionOffer {
            hidden,
            ..ActionOffer::default()
        },
        on_pick,
        *pal,
    );

    let power_user_actions: &[(PowerUserKind, SharedString, &'static str)] = &[
        (
            PowerUserKind::CustomShortcut,
            tr!("action_ring.custom_shortcut"),
            "action-icons/keyboard.svg",
        ),
        (
            PowerUserKind::OpenApplication,
            tr!("action_ring.open_application_or_folder"),
            "action-icons/grid-3x3.svg",
        ),
        (
            PowerUserKind::TypeText,
            tr!("actions.type_text"),
            "action-icons/keyboard.svg",
        ),
        (
            PowerUserKind::RunAppleScript,
            tr!("actions.run_applescript"),
            "action-icons/terminal.svg",
        ),
        (
            PowerUserKind::RunShellCommand,
            tr!("actions.run_shell_command"),
            "action-icons/terminal.svg",
        ),
        (
            PowerUserKind::Workflow,
            tr!("actions.workflow"),
            "action-icons/list-checks.svg",
        ),
    ];

    children.push(
        v_flex()
            .child(editor_section(tr!("actions.power_user").to_string(), *pal))
            .children(power_user_actions.iter().enumerate().map(
                |(idx, (kind, label, icon_path))| {
                    let kind = *kind;
                    let view = view.clone();
                    let row_target = target.clone();
                    let selected = power_user_selected(current, kind);
                    MenuRow::new(format!("panel-power-{idx}"))
                        .selected(selected)
                        .role(Role::MenuItem)
                        .aria_label(label.clone())
                        .child(
                            h_flex()
                                .items_center()
                                .gap_2()
                                .child(
                                    svg()
                                        .path(*icon_path)
                                        .size_4()
                                        .flex_none()
                                        .text_color(pal.text_muted),
                                )
                                .child(div().child(label.clone())),
                        )
                        .when(selected, |s| {
                            s.child(
                                gpui_kit::component::Icon::new(
                                    gpui_kit::component::IconName::Check,
                                )
                                .size_3()
                                .text_color(rgb(ACCENT_BLUE)),
                            )
                        })
                        .on_click(move |_ev, _window, cx| {
                            let row_target = row_target.clone();
                            view.update(cx, |v, vcx| {
                                v.open_editor_for_target(kind, row_target, vcx);
                            });
                        })
                },
            )),
    );
    children
}

/// Whether `current` is the action the `kind` editor makes, so its row reads
/// as the key's binding.
fn power_user_selected(current: Option<&Action>, kind: PowerUserKind) -> bool {
    matches!(
        (current, kind),
        (
            Some(Action::CustomShortcut(_)),
            PowerUserKind::CustomShortcut
        ) | (
            Some(Action::OpenApplication(_)),
            PowerUserKind::OpenApplication
        ) | (Some(Action::TypeText(_)), PowerUserKind::TypeText)
            | (
                Some(Action::RunAppleScript(_)),
                PowerUserKind::RunAppleScript
            )
            | (
                Some(Action::RunShellCommand(_)),
                PowerUserKind::RunShellCommand
            )
            | (Some(Action::Workflow(_)), PowerUserKind::Workflow)
    )
}

/// The keyboard image, or a labeled placeholder when no asset resolved. The
/// element is sized to the PNG's own aspect (see [`keyboard_render_size`]), so
/// the contain-fit paints edge to edge and the marker overlays stay registered.
fn image_or_fallback(
    img_path: Option<std::path::PathBuf>,
    img_w: f32,
    img_h: f32,
    pal: &Palette,
) -> AnyElement {
    match img_path {
        Some(path) if path.exists() => {
            crate::services::assets::ScaledImage::exact(path, img_w, img_h).into_any_element()
        }
        Some(_) | None => div()
            .w(px(img_w))
            .h(px(160.))
            .rounded_md()
            .border_1()
            .border_color(pal.border)
            .bg(pal.panel)
            .flex()
            .items_center()
            .justify_center()
            .text_color(pal.text_muted)
            .child(tr!("keyboard.no_keyboard_image_available"))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests;
