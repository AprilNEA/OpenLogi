//! Keypad image and portable-profile management for the open profile.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::profile_name;
use crate::app_assets::action_stencil;
use crate::state::{
    AppState, DeviceKey, KeypadImportOutcome, KeypadImportReview, StateEvent, StateEvents,
};
use crate::ui::theme::{self, Palette, Typography as _};
use gpui::{
    App, Context, Entity, Image, ImageFormat, InteractiveElement, ParentElement, PathPromptOptions,
    SharedString, Styled, Subscription, Task, Window, div, prelude::FluentBuilder as _,
};
use gpui_kit::component::{
    WindowExt as _, button::ButtonVariant, dialog::DialogButtonProps, h_flex, v_flex,
};
use openlogi_core::binding::{ActionRingIcon, ButtonId, GridKey, GridSlot, KeypadPage};
use openlogi_core::config::{KeyImageSource, KeypadProfileMetadata, is_safe_relative_image_path};
use openlogi_core::key_image::render_key_image;
use openlogi_core::keypad_package::{KeypadPackage, materialize_keypad_image, read_keypad_image};
use openlogi_core::paths;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProfileScope {
    key: DeviceKey,
    app: Option<String>,
}

struct ImportConfirmation {
    panel: Entity<ProfilesPanel>,
    operation: u64,
    revision: u64,
    scope: ProfileScope,
    package: Arc<KeypadPackage>,
    metadata: KeypadProfileMetadata,
    target: String,
    review: KeypadImportReview,
    pruned_pages: String,
}

#[derive(Clone, Copy)]
struct ScopeSnapshot {
    keypad: openlogi_core::hid::KeypadDescriptor,
    pages: KeypadPage,
    tile_size: u16,
}

enum PanelScope {
    Unavailable,
    Ready {
        scope: ProfileScope,
        snapshot: ScopeSnapshot,
    },
}

impl PanelScope {
    fn ready(&self) -> Option<(&ProfileScope, &ScopeSnapshot)> {
        match self {
            Self::Unavailable => None,
            Self::Ready { scope, snapshot } => Some((scope, snapshot)),
        }
    }
}

pub(crate) struct KeySnapshot {
    pub(crate) key: GridKey,
    pub(crate) action_icon: Option<&'static str>,
    pub(crate) source: KeyImageSource,
}

pub(crate) struct RenderSnapshot {
    pub(crate) tile_size: u16,
    pub(crate) keys: Vec<KeySnapshot>,
}

#[derive(Clone)]
pub(crate) enum Preview {
    Loading,
    Ready(Arc<Image>),
    Failed(String),
}

enum PreviewEntry {
    Loading { _task: Task<()> },
    Ready(Arc<Image>),
    Failed(String),
}

enum PanelError {
    Action(String),
    Image(String),
    StaleOperation,
}

type ExportOutcome = (Result<KeypadPackage, String>, String);

impl PanelError {
    fn text(&self) -> SharedString {
        match self {
            Self::Action(error) => tr!("profiles.profile_action_failed", error => error.clone()),
            Self::Image(error) => tr!("profiles.image_load_failed", error => error.clone()),
            Self::StaleOperation => tr!("profiles.stale_operation"),
        }
    }
}

fn open_import_confirmation(
    confirmation: ImportConfirmation,
    window: &mut Window,
    cx: &mut Context<ProfilesPanel>,
) {
    let ImportConfirmation {
        panel,
        operation,
        revision,
        scope,
        package,
        metadata,
        target,
        review,
        pruned_pages,
    } = confirmation;
    let cancel_panel = panel.clone();
    window.open_alert_dialog(cx, move |alert, window, cx| {
        let pal = theme::palette(cx);
        // Only trusted text belongs in the fixed header. Kit scrolls the body independently.
        alert
            .width(window.rem_size() * 34.)
            .title(tr!("profiles.activate_profile"))
            .description(import_warnings(&pruned_pages, pal))
            .child(import_review_details(&metadata, &target, &review, pal))
            .button_props(
                DialogButtonProps::default()
                    .ok_text(tr!("profiles.activate_profile"))
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text(tr!("common.cancel"))
                    .show_cancel(true),
            )
            .on_ok({
                let panel = panel.clone();
                let scope = scope.clone();
                let package = package.clone();
                move |_, _, cx| {
                    panel.update(cx, |panel, cx| {
                        panel.complete_import(operation, revision, &scope, &package, cx);
                    });
                    true
                }
            })
            .on_cancel({
                let cancel_panel = cancel_panel.clone();
                move |_, _, cx| {
                    cancel_panel.update(cx, |panel, cx| {
                        panel.cancel_operation(operation, cx);
                    });
                    true
                }
            })
    });
}

fn import_warnings(pruned_pages: &str, pal: Palette) -> gpui::Div {
    v_flex()
        .gap_1()
        .text_caption()
        .child(tr!("profiles.activate_profile_description"))
        .child(
            div()
                .debug_selector(|| "keypad-import-unsigned-warning".into())
                .text_color(pal.text_danger)
                .child(tr!("profiles.import_unsigned_warning")),
        )
        .when(!pruned_pages.is_empty(), |warnings| {
            warnings.child(
                div()
                    .debug_selector(|| "keypad-import-pruned-pages".into())
                    .text_color(pal.text_danger)
                    .child(tr!("profiles.import_prunes_pages", pages => pruned_pages)),
            )
        })
}

fn import_review_details(
    metadata: &KeypadProfileMetadata,
    target: &str,
    review: &KeypadImportReview,
    pal: Palette,
) -> gpui::Div {
    v_flex()
        .debug_selector(|| "keypad-import-details".into())
        .flex_shrink_0()
        .min_w_0()
        .gap_2()
        .child(div().text_body().child(tr!(
            "profiles.activate_profile_question",
            name => metadata.name.as_str()
        )))
        .child(metadata_row(
            tr!("profiles.import_target"),
            target.to_string(),
            pal,
        ))
        .when_some(metadata.author.clone(), |details, author| {
            details.child(metadata_row(tr!("profiles.profile_author"), author, pal))
        })
        .when_some(metadata.description.clone(), |details, description| {
            details.child(metadata_row(
                tr!("profiles.profile_description"),
                description,
                pal,
            ))
        })
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("profiles.import_review_bindings")),
        )
        .child(
            v_flex()
                .gap_1()
                .children(review.bindings.iter().map(|(button, line)| {
                    let button = *button;
                    div()
                        .debug_selector(move || {
                            format!("keypad-import-binding-{}", button.config_name())
                        })
                        .text_caption()
                        .child(line.clone())
                })),
        )
}

/// Image and portable-profile operations for the original Keys inspector.
/// `FunctionRowView` owns page and selection; this entity owns only normalized
/// preview caches and in-flight work.
pub(crate) struct ProfilesPanel {
    scope: PanelScope,
    config_generation: u64,
    scope_revision: u64,
    error: Option<PanelError>,
    previews: HashMap<PathBuf, BTreeMap<u16, PreviewEntry>>,
    tasks: Vec<Task<()>>,
    config_root: Option<PathBuf>,
    next_operation: u64,
    active_operation: Option<u64>,
    _state_subscription: Subscription,
}

impl ProfilesPanel {
    pub(crate) fn new(cx: &mut Context<Self>) -> Self {
        let state_subscription = AppState::repaint_on(cx, profile_content_changed);
        let mut panel = Self {
            scope: PanelScope::Unavailable,
            config_generation: 0,
            scope_revision: 0,
            error: None,
            previews: HashMap::new(),
            tasks: Vec::new(),
            config_root: paths::config_dir().ok(),
            next_operation: 0,
            active_operation: None,
            _state_subscription: state_subscription,
        };
        panel.sync_from_state(KeypadPage::FIRST, cx);
        panel
    }

    fn scope_from_state(state: &AppState) -> Option<(ProfileScope, ScopeSnapshot)> {
        if !state.current_device_is_persistent() {
            return None;
        }
        let keypad = state.current_keypad()?;
        let key = state.current_record()?.device_key();
        Some((
            ProfileScope {
                key,
                app: state.editing_app().map(str::to_string),
            },
            ScopeSnapshot {
                keypad: *keypad,
                pages: state.current_keypad_pages(),
                tile_size: keypad.key_display.key_size,
            },
        ))
    }

    fn transition_scope(&mut self, current: Option<(ProfileScope, ScopeSnapshot)>) {
        let changed = match (&self.scope, &current) {
            (PanelScope::Unavailable, None) => false,
            (
                PanelScope::Ready {
                    scope: current_scope,
                    snapshot: current_snapshot,
                },
                Some((scope, snapshot)),
            ) => {
                current_scope != scope
                    || current_snapshot.keypad != snapshot.keypad
                    || current_snapshot.pages != snapshot.pages
                    || current_snapshot.tile_size != snapshot.tile_size
            }
            _ => true,
        };
        if !changed {
            return;
        }
        self.scope = match current {
            Some((scope, snapshot)) => PanelScope::Ready { scope, snapshot },
            None => PanelScope::Unavailable,
        };
        self.advance_revision();
        self.error = None;
    }

    fn advance_revision(&mut self) {
        self.scope_revision += 1;
        // Hand-authored images can change at the same path; no cache entry survives a generation.
        self.previews.clear();
    }

    fn config_root(&self) -> Result<PathBuf, String> {
        if let Some(root) = &self.config_root {
            return Ok(root.clone());
        }
        paths::config_dir().map_err(|error| error.to_string())
    }

    #[cfg(test)]
    pub(crate) fn set_config_root(&mut self, root: PathBuf) {
        self.config_root = Some(root);
    }

    pub(crate) fn sync_from_state(&mut self, page: KeypadPage, cx: &mut Context<Self>) {
        let (generation, current) = AppState::try_read(cx)
            .map_or((self.config_generation, None), |state| {
                (state.config_generation(), Self::scope_from_state(state))
            });
        if generation != self.config_generation {
            self.config_generation = generation;
            self.advance_revision();
        }
        self.transition_scope(current);
        if self.scope.ready().is_none() {
            return;
        }
        self.schedule_current_previews(page, cx);
    }

    fn schedule_current_previews(&mut self, page: KeypadPage, cx: &mut Context<Self>) {
        let tile_size = match &self.scope {
            PanelScope::Ready { snapshot, .. } => snapshot.tile_size,
            PanelScope::Unavailable => return,
        };
        let loads = {
            let Some(state) = AppState::try_read(cx) else {
                return;
            };
            let actions = state.keypad_key_actions();
            GridKey::ALL
                .into_iter()
                .filter_map(|key| {
                    let button = grid_button(page, key);
                    if !actions.contains_key(&button) {
                        return None;
                    }
                    match state.keypad_key_image_source(button) {
                        KeyImageSource::Custom(path) => Some((path, tile_size)),
                        KeyImageSource::ActionIcon => None,
                    }
                })
                .collect::<Vec<_>>()
        };
        if loads.is_empty() {
            return;
        }
        let root = match self.config_root() {
            Ok(root) => root,
            Err(error) => {
                self.error = Some(PanelError::Image(error));
                cx.notify();
                return;
            }
        };
        for (path, tile_size) in loads {
            if self
                .previews
                .get(&path)
                .is_some_and(|versions| versions.contains_key(&tile_size))
            {
                continue;
            }
            let key = path.clone();
            let root = root.clone();
            let revision = self.scope_revision;
            let task = cx.spawn(async move |panel, cx| {
                let load_path = path.clone();
                let loaded = cx
                    .background_executor()
                    .spawn(async move { load_preview(&root, &load_path, tile_size) })
                    .await;
                panel
                    .update(cx, |panel, cx| {
                        panel.finish_preview(&path, tile_size, revision, loaded, cx);
                    })
                    .ok();
            });
            self.previews
                .entry(key)
                .or_default()
                .insert(tile_size, PreviewEntry::Loading { _task: task });
        }
    }

    fn finish_preview(
        &mut self,
        path: &Path,
        tile_size: u16,
        revision: u64,
        loaded: Result<Vec<u8>, String>,
        cx: &mut Context<Self>,
    ) {
        if self.scope_revision != revision
            || AppState::try_read(cx)
                .is_none_or(|state| state.config_generation() != self.config_generation)
        {
            return;
        }
        let Some(entry) = self
            .previews
            .get_mut(path)
            .and_then(|versions| versions.get_mut(&tile_size))
        else {
            return;
        };
        if !matches!(&*entry, PreviewEntry::Loading { .. }) {
            return;
        }
        *entry = match loaded {
            Ok(jpeg) => PreviewEntry::Ready(Arc::new(Image::from_bytes(ImageFormat::Jpeg, jpeg))),
            Err(error) => PreviewEntry::Failed(error),
        };
        cx.notify();
    }

    pub(crate) fn render_snapshot(page: KeypadPage, cx: &App) -> Option<RenderSnapshot> {
        let state = AppState::try_read(cx)?;
        let (_, snapshot) = Self::scope_from_state(state)?;
        let page = page.min(snapshot.pages);
        let actions = state.keypad_key_actions();
        let keys = GridKey::ALL
            .into_iter()
            .map(|key| {
                let button = grid_button(page, key);
                let action = actions.get(&button);
                KeySnapshot {
                    key,
                    action_icon: action
                        .map(|action| ActionRingIcon::for_action(action).asset_path()),
                    source: if action.is_some() {
                        state.keypad_key_image_source(button)
                    } else {
                        KeyImageSource::ActionIcon
                    },
                }
            })
            .collect();
        Some(RenderSnapshot {
            tile_size: snapshot.tile_size,
            keys,
        })
    }

    pub(crate) fn preview(&self, path: &Path, tile_size: u16) -> Preview {
        match self
            .previews
            .get(path)
            .and_then(|versions| versions.get(&tile_size))
        {
            Some(PreviewEntry::Ready(image)) => Preview::Ready(image.clone()),
            Some(PreviewEntry::Failed(error)) => Preview::Failed(error.clone()),
            Some(PreviewEntry::Loading { .. }) | None => Preview::Loading,
        }
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.active_operation.is_some()
    }

    fn begin_operation(&mut self) -> u64 {
        self.tasks.retain(|task| !task.is_ready());
        self.next_operation += 1;
        self.active_operation = Some(self.next_operation);
        self.error = None;
        self.next_operation
    }

    fn finish_operation(&mut self, operation: u64) {
        if self.active_operation == Some(operation) {
            self.active_operation = None;
        }
    }

    fn cancel_operation(&mut self, operation: u64, cx: &mut Context<Self>) {
        self.finish_operation(operation);
        cx.notify();
    }

    fn fail_operation(&mut self, operation: u64, error: PanelError, cx: &mut Context<Self>) {
        self.finish_operation(operation);
        self.error = Some(error);
        cx.notify();
    }

    fn scope_is_current(&self, revision: u64, scope: &ProfileScope, cx: &App) -> bool {
        self.scope_revision == revision
            && self
                .scope
                .ready()
                .is_some_and(|(current, _)| current == scope)
            && AppState::try_read(cx).is_some_and(|state| {
                state.config_generation() == self.config_generation
                    && state.require_current_keypad(&scope.key).is_ok()
                    && state.editing_app() == scope.app.as_deref()
            })
    }

    /// Only the rendered keypad, profile and config can authorize a pending action.
    pub(crate) fn current_revision(&self, cx: &App) -> Option<u64> {
        let (scope, _) = self.scope.ready()?;
        self.scope_is_current(self.scope_revision, scope, cx)
            .then_some(self.scope_revision)
    }

    fn bound_scope(&self, button: ButtonId, cx: &App) -> Option<ProfileScope> {
        let state = AppState::try_read(cx)?;
        let ButtonId::Grid(slot) = button else {
            return None;
        };
        if slot.page > state.current_keypad_pages()
            || !state.keypad_key_actions().contains_key(&button)
        {
            return None;
        }
        let (scope, _) = self.scope.ready()?;
        let scope = scope.clone();
        self.scope_is_current(self.scope_revision, &scope, cx)
            .then_some(scope)
    }

    pub(crate) fn choose_image(
        &mut self,
        button: ButtonId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() {
            return;
        }
        let Some(scope) = self.bound_scope(button, cx) else {
            return;
        };
        let root = match self.config_root() {
            Ok(root) => root,
            Err(error) => {
                self.error = Some(PanelError::Image(error));
                cx.notify();
                return;
            }
        };
        let revision = self.scope_revision;
        let operation = self.begin_operation();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("profiles.choose_image")),
        });
        let task = cx.spawn_in(window, async move |panel, cx| {
            let selected = match receiver.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                Ok(Err(error)) => Err(error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let result = match selected {
                Ok(Some(path)) => cx
                    .background_executor()
                    .spawn(async move { materialize_one(&root, &path) })
                    .await
                    .map(Some),
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            panel
                .update_in(cx, |panel, _, cx| {
                    panel.finish_single_image(operation, revision, &scope, button, result, cx);
                })
                .ok();
        });
        self.tasks.push(task);
        cx.notify();
    }

    pub(crate) fn choose_preset(
        &mut self,
        button: ButtonId,
        bytes: &'static [u8],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.choose_bytes(button, bytes, window, cx);
    }

    pub(crate) fn choose_stencil(
        &mut self,
        button: ButtonId,
        icon: ActionRingIcon,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, bytes)) = action_stencil(icon) else {
            self.error = Some(PanelError::Image(format!(
                "No embedded stencil for {icon:?}"
            )));
            cx.notify();
            return;
        };
        self.choose_bytes(button, bytes, window, cx);
    }

    fn choose_bytes(
        &mut self,
        button: ButtonId,
        bytes: &'static [u8],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_busy() {
            return;
        }
        let Some(scope) = self.bound_scope(button, cx) else {
            return;
        };
        let root = match self.config_root() {
            Ok(root) => root,
            Err(error) => {
                self.error = Some(PanelError::Image(error));
                cx.notify();
                return;
            }
        };
        self.spawn_bytes(button, bytes, root, scope, window, cx);
    }

    fn spawn_bytes(
        &mut self,
        button: ButtonId,
        bytes: &'static [u8],
        root: PathBuf,
        scope: ProfileScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let revision = self.scope_revision;
        let operation = self.begin_operation();
        let task = cx.spawn_in(window, async move |panel, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { materialize_bytes(&root, bytes) })
                .await
                .map(Some);
            panel
                .update_in(cx, |panel, _, cx| {
                    panel.finish_single_image(operation, revision, &scope, button, result, cx);
                })
                .ok();
        });
        self.tasks.push(task);
        cx.notify();
    }

    fn finish_single_image(
        &mut self,
        operation: u64,
        revision: u64,
        scope: &ProfileScope,
        button: ButtonId,
        result: Result<Option<PathBuf>, String>,
        cx: &mut Context<Self>,
    ) {
        let relative = match result {
            Ok(Some(relative)) => relative,
            Ok(None) => return self.cancel_operation(operation, cx),
            Err(error) => return self.fail_operation(operation, PanelError::Image(error), cx),
        };
        if !self.scope_is_current(revision, scope, cx) {
            self.fail_operation(operation, PanelError::StaleOperation, cx);
            return;
        }
        if self.previews.get(&relative).is_some_and(|versions| {
            versions
                .values()
                .any(|entry| !matches!(entry, PreviewEntry::Ready(_)))
        }) {
            // Restoring the same path need not change config. Reject pending pre-restore reads.
            self.advance_revision();
        }
        self.finish_operation(operation);
        AppState::apply(cx, |state| {
            state.commit_keypad_key_image(button, Some(KeyImageSource::Custom(relative)))
        });
        cx.notify();
    }

    pub(crate) fn use_action_icon(&mut self, button: ButtonId, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(scope) = self.bound_scope(button, cx) else {
            return;
        };
        self.error = None;
        AppState::apply(cx, |state| {
            state.commit_keypad_key_image(button, scope.app.map(|_| KeyImageSource::ActionIcon))
        });
        cx.notify();
    }

    pub(crate) fn clear_image_override(&mut self, button: ButtonId, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(scope) = self.scope.ready().map(|(scope, _)| scope.clone()) else {
            return;
        };
        if !self.scope_is_current(self.scope_revision, &scope, cx) {
            return;
        }
        self.error = None;
        AppState::apply(cx, |state| state.commit_keypad_key_image(button, None));
        cx.notify();
    }

    pub(crate) fn import_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(scope) = self.scope.ready().map(|(scope, _)| scope.clone()) else {
            return;
        };
        let revision = self.scope_revision;
        let operation = self.begin_operation();
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some(tr!("profiles.import_profile")),
        });
        let task = cx.spawn_in(window, async move |panel, cx| {
            let selected = match receiver.await {
                Ok(Ok(paths)) => Ok(paths.and_then(|paths| paths.into_iter().next())),
                Ok(Err(error)) => Err(error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let result = match selected {
                Ok(Some(path)) => cx
                    .background_executor()
                    .spawn(async move {
                        KeypadPackage::read_from_path(&path).map_err(|error| error.to_string())
                    })
                    .await
                    .map(Some),
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            panel
                .update_in(cx, |panel, window, cx| {
                    panel.finish_import_read(operation, revision, scope, result, window, cx);
                })
                .ok();
        });
        self.tasks.push(task);
        cx.notify();
    }

    fn finish_import_read(
        &mut self,
        operation: u64,
        revision: u64,
        scope: ProfileScope,
        result: Result<Option<KeypadPackage>, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let package = match result {
            Ok(Some(package)) => package,
            Ok(None) => {
                self.cancel_operation(operation, cx);
                return;
            }
            Err(error) => {
                self.fail_operation(operation, PanelError::Action(error), cx);
                return;
            }
        };
        if !self.scope_is_current(revision, &scope, cx) {
            self.fail_operation(operation, PanelError::StaleOperation, cx);
            return;
        }
        let metadata = package.manifest().profile.metadata.clone();
        let review = {
            let state = AppState::global(cx);
            state.read(cx).keypad_import_review(&scope.key, &package)
        };
        let review = match review {
            Ok(review) => review,
            Err(error) => {
                self.fail_operation(operation, PanelError::Action(error), cx);
                return;
            }
        };
        let target = package
            .manifest()
            .profile
            .app
            .clone()
            .unwrap_or_else(|| tr!("profiles.default_profile").to_string());
        let pruned_pages = review
            .pruned_pages
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
            .join(", ");
        open_import_confirmation(
            ImportConfirmation {
                panel: cx.entity(),
                operation,
                revision,
                scope,
                package: Arc::new(package),
                metadata,
                target,
                review,
                pruned_pages,
            },
            window,
            cx,
        );
        cx.notify();
    }

    fn complete_import(
        &mut self,
        operation: u64,
        revision: u64,
        scope: &ProfileScope,
        package: &Arc<KeypadPackage>,
        cx: &mut Context<Self>,
    ) {
        if !self.scope_is_current(revision, scope, cx) {
            self.fail_operation(operation, PanelError::StaleOperation, cx);
            return;
        }
        let snapshot = {
            let state = AppState::global(cx);
            state.read(cx).keypad_import_snapshot(&scope.key, package)
        };
        let snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.fail_operation(operation, PanelError::Action(error), cx);
                return;
            }
        };
        let background_scope = scope.clone();
        let task = cx.spawn(async move |panel, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { snapshot.prepare() })
                .await;
            panel
                .update(cx, |panel, cx| {
                    panel.finish_import_preparation(
                        operation,
                        revision,
                        &background_scope,
                        result,
                        cx,
                    );
                })
                .ok();
        });
        self.tasks.push(task);
        cx.notify();
    }

    fn finish_import_preparation(
        &mut self,
        operation: u64,
        revision: u64,
        scope: &ProfileScope,
        result: Result<KeypadImportOutcome, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.scope_is_current(revision, scope, cx) {
            self.fail_operation(operation, PanelError::StaleOperation, cx);
            return;
        }
        let result = match result {
            Ok(outcome) => apply_state(cx, |state| state.commit_keypad_import(outcome)),
            Err(error) => Err(error),
        };
        self.finish_operation(operation);
        match result {
            // A reimport can restore missing images without changing the config.
            Ok(()) => self.advance_revision(),
            Err(error) => self.error = Some(PanelError::Action(error)),
        }
        cx.notify();
    }

    pub(crate) fn export_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy() {
            return;
        }
        let Some(scope) = self.scope.ready().map(|(scope, _)| scope.clone()) else {
            return;
        };
        let revision = self.scope_revision;
        let operation = self.begin_operation();
        let panel = cx.entity();
        window.open_alert_dialog(cx, move |alert, _, _| {
            alert
                .title(tr!("profiles.export_profile"))
                .description(
                    div()
                        .debug_selector(|| "keypad-export-warning".into())
                        .child(tr!("profiles.export_warning")),
                )
                .ok_text(tr!("profiles.export_profile"))
                .cancel_text(tr!("common.cancel"))
                .show_cancel(true)
                .on_ok({
                    let panel = panel.clone();
                    let scope = scope.clone();
                    move |_, window, cx| {
                        panel.update(cx, |panel, cx| {
                            panel.begin_export(operation, revision, scope.clone(), window, cx);
                        });
                        true
                    }
                })
                .on_cancel({
                    let panel = panel.clone();
                    move |_, _, cx| {
                        panel.update(cx, |panel, cx| panel.cancel_operation(operation, cx));
                        true
                    }
                })
        });
        cx.notify();
    }

    fn begin_export(
        &mut self,
        operation: u64,
        revision: u64,
        scope: ProfileScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.scope_is_current(revision, &scope, cx) {
            self.fail_operation(operation, PanelError::StaleOperation, cx);
            return;
        }
        let state = AppState::global(cx);
        let state = state.read(cx);
        let name = scope.app.as_deref().map_or_else(
            || tr!("profiles.default_profile").to_string(),
            |app| profile_name(state, app),
        );
        let metadata = KeypadProfileMetadata {
            name: name.clone(),
            author: None,
            description: None,
        };
        let snapshot = state.keypad_export_snapshot(&scope.key);
        let snapshot = match snapshot {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.fail_operation(operation, PanelError::Action(error), cx);
                return;
            }
        };
        let task = cx.spawn_in(window, async move |panel, cx| {
            let (result, scope) = cx
                .background_executor()
                .spawn(async move {
                    let result = snapshot.export_active(&scope.key, scope.app.as_deref(), metadata);
                    (result, scope)
                })
                .await;
            let outcome = (result, name);
            panel
                .update_in(cx, move |panel, window, cx| {
                    panel.finish_export(operation, revision, &scope, outcome, window, cx);
                })
                .ok();
        });
        self.tasks.push(task);
        cx.notify();
    }

    fn finish_export(
        &mut self,
        operation: u64,
        revision: u64,
        scope: &ProfileScope,
        outcome: ExportOutcome,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.scope_is_current(revision, scope, cx) {
            self.fail_operation(operation, PanelError::StaleOperation, cx);
            return;
        }
        let (result, name) = outcome;
        match result {
            Ok(package) => self.export_package(package, &name, operation, window, cx),
            Err(error) => self.fail_operation(operation, PanelError::Action(error), cx),
        }
    }

    fn export_package(
        &mut self,
        package: KeypadPackage,
        name: &str,
        operation: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let directory = match paths::home_dir() {
            Ok(directory) => directory,
            Err(error) => {
                self.fail_operation(operation, PanelError::Action(error.to_string()), cx);
                return;
            }
        };
        let revision = self.scope_revision;
        let suggested_name = export_filename(name);
        let receiver = cx.prompt_for_new_path(&directory, Some(suggested_name.as_str()));
        let task = cx.spawn_in(window, async move |panel, cx| {
            let result = match receiver.await {
                Ok(Ok(Some(path))) => {
                    let Ok(current) =
                        panel.update_in(cx, |panel, _, cx| panel.current_revision(cx))
                    else {
                        return;
                    };
                    if current == Some(revision) {
                        cx.background_executor()
                            .spawn(async move { package.write_to_path(&path) })
                            .await
                            .map_err(|error| PanelError::Action(error.to_string()))
                    } else {
                        Err(PanelError::StaleOperation)
                    }
                }
                Ok(Ok(None)) => Ok(()),
                Ok(Err(error)) => Err(PanelError::Action(error.to_string())),
                Err(error) => Err(PanelError::Action(error.to_string())),
            };
            panel
                .update_in(cx, |panel, _, cx| {
                    panel.finish_operation(operation);
                    if let Err(error) = result {
                        panel.error = Some(error);
                    }
                    cx.notify();
                })
                .ok();
        });
        self.tasks.push(task);
        cx.notify();
    }

    pub(crate) fn render_error(&self, pal: Palette) -> Option<gpui::Div> {
        self.error.as_ref().map(|error| {
            div()
                .debug_selector(|| "keypad-profile-error".into())
                .mx_4()
                .flex_shrink_0()
                .text_caption()
                .text_color(pal.text_danger)
                .child(error.text())
        })
    }
}

fn profile_content_changed(event: &StateEvent) -> bool {
    matches!(
        event,
        StateEvent::AgentChanged
            | StateEvent::SettingsChanged
            | StateEvent::BindingsChanged(_)
            | StateEvent::DeviceConfigChanged(_)
    )
}

fn grid_button(page: KeypadPage, key: GridKey) -> ButtonId {
    ButtonId::Grid(GridSlot { page, key })
}

fn load_preview(root: &Path, relative: &Path, tile_size: u16) -> Result<Vec<u8>, String> {
    if !is_safe_relative_image_path(relative) {
        return Err(format!("unsafe image path `{}`", relative.display()));
    }
    let bytes = read_keypad_image(&root.join(relative)).map_err(|error| error.to_string())?;
    render_key_image(&bytes, tile_size).map_err(|error| error.to_string())
}

fn materialize_one(root: &Path, path: &Path) -> Result<PathBuf, String> {
    let bytes = read_keypad_image(path).map_err(|error| error.to_string())?;
    materialize_bytes(root, &bytes)
}

fn materialize_bytes(root: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    materialize_keypad_image(root, bytes).map_err(|error| error.to_string())
}

fn apply_state<T>(
    cx: &mut App,
    operation: impl FnOnce(&mut AppState) -> (StateEvents, Result<T, String>),
) -> Result<T, String> {
    let mut outcome = None;
    AppState::apply(cx, |state| {
        let (events, result) = operation(state);
        outcome = Some(result);
        events
    });
    match outcome {
        Some(outcome) => outcome,
        None => unreachable!("AppState::apply always runs its mutation"),
    }
}

fn metadata_row(label: SharedString, value: String, pal: Palette) -> gpui::Div {
    h_flex()
        .gap_2()
        .items_start()
        .child(
            div()
                .flex_none()
                .text_caption()
                .text_color(pal.text_muted)
                .child(label),
        )
        .child(div().flex_1().min_w_0().text_caption().child(value))
}

fn export_filename(name: &str) -> String {
    let stem: String = name
        .trim()
        .chars()
        .map(|character| {
            if character.is_control() || "<>:\"/\\|?*".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect();
    if stem.is_empty() {
        "profile.openlogi".to_string()
    } else {
        format!("{stem}.openlogi")
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use gpui::{
        Context, Entity, Image, ImageFormat, IntoElement, Render, TestAppContext,
        VisualTestContext, Window,
    };
    use gpui_kit::component::v_flex;
    use openlogi_core::app::ForegroundApp;
    use openlogi_core::binding::{Action, ActionRingIcon, GridKey, KeypadPage};
    use openlogi_core::config::{KeyImageSource, KeypadProfileMetadata};
    use openlogi_core::device::DeviceKind;
    use openlogi_core::hid::Dpi;
    use openlogi_core::keypad_package::{KeypadPackage, materialize_keypad_image};
    use openlogi_ipc::ForegroundApps;

    use super::{
        AppState, PanelError, PanelScope, Preview, PreviewEntry, ProfileScope, ProfilesPanel,
        export_filename, grid_button,
    };
    use crate::app_assets::{KEYPAD_PRESETS, action_stencil};
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::{direct_inventory, keypad_pages::keypad_state};

    struct RestoreLocale(String);

    impl Drop for RestoreLocale {
        fn drop(&mut self) {
            rust_i18n::set_locale(&self.0);
        }
    }

    struct PanelHost(Entity<ProfilesPanel>);

    impl Render for PanelHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            self.0.update(cx, |panel, cx| {
                panel.sync_from_state(KeypadPage::FIRST, cx);
            });
            v_flex()
        }
    }

    fn show_panel(
        cx: &mut TestAppContext,
        state: AppState,
    ) -> (Entity<ProfilesPanel>, &mut VisualTestContext) {
        use gpui::AppContext as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::register_builtin_themes(cx);
            let state = cx.new(|_| state);
            AppState::set_global(state, cx);
        });
        let host = cx.update(|cx| cx.new(|cx| PanelHost(cx.new(ProfilesPanel::new))));
        let (_, cx) = cx
            .add_window_view(|window, cx| gpui_kit::component::Root::new(host.clone(), window, cx));
        let panel = host.read_with(cx, |host, _| host.0.clone());
        (panel, cx)
    }

    fn ready_scope(panel: &ProfilesPanel) -> ProfileScope {
        panel
            .scope
            .ready()
            .map(|(scope, _)| scope.clone())
            .expect("keypad scope")
    }

    fn community_package(state: &AppState) -> KeypadPackage {
        let key = state.current_record().unwrap().device_key();
        state
            .keypad_export_snapshot(&key)
            .unwrap()
            .export_active(
                &key,
                None,
                KeypadProfileMetadata {
                    name: "Community".to_string(),
                    author: None,
                    description: None,
                },
            )
            .unwrap()
    }

    fn leave_ready_scope(panel: &Entity<ProfilesPanel>, cx: &mut VisualTestContext) {
        let inventory = direct_inventory([1, 2, 3, 4]);
        cx.update(|_, cx| {
            AppState::apply(cx, |state| {
                let events =
                    state.refresh_inventories(&[inventory], &[], &AssetResolver::new(), &[]);
                let mouse = state
                    .devices()
                    .iter()
                    .position(|record| record.kind == DeviceKind::Mouse)
                    .expect("mouse inventory");
                events.and(state.select_device(mouse))
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        panel.read_with(cx, |panel, _| {
            assert!(matches!(&panel.scope, PanelScope::Unavailable));
        });
    }

    fn assert_stale(panel: &Entity<ProfilesPanel>, cx: &VisualTestContext) {
        panel.read_with(cx, |panel, _| {
            assert!(!panel.is_busy());
            assert!(matches!(&panel.error, Some(PanelError::StaleOperation)));
        });
    }

    #[gpui::test]
    fn preset_and_stencil_bytes_materialize_without_config_lookup(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let preset_button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let stencil_button = grid_button(KeypadPage::FIRST, GridKey::TopMiddle);
        let _ = state.commit_binding(preset_button, Action::Copy);
        let _ = state.commit_binding(stencil_button, Action::Paste);
        let (panel, cx) = show_panel(cx, state);
        let directory = tempfile::tempdir().unwrap();
        let stencil = action_stencil(ActionRingIcon::Copy).unwrap().1;

        for (button, expected) in [
            (preset_button, KEYPAD_PRESETS[0].bytes),
            (stencil_button, stencil),
        ] {
            let scope = panel.read_with(cx, |panel, cx| {
                panel.bound_scope(button, cx).expect("bound keypad key")
            });
            panel.update_in(cx, |panel, window, cx| {
                panel.spawn_bytes(
                    button,
                    expected,
                    directory.path().to_path_buf(),
                    scope,
                    window,
                    cx,
                );
            });
            cx.run_until_parked();

            let relative = cx.update(|_, cx| {
                let state = AppState::global(cx);
                let state = state.read(cx);
                match state.stored_keypad_key_image_source(button) {
                    Some(KeyImageSource::Custom(path)) => path,
                    other => panic!("expected a custom image, got {other:?}"),
                }
            });
            assert_eq!(
                std::fs::read(directory.path().join(relative)).unwrap(),
                expected
            );
            assert!(!panel.read_with(cx, |panel, _| panel.is_busy()));
        }
    }

    #[gpui::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "Locale must stay fixed across awaits to serialize parallel tests"
    )]
    async fn restoring_a_failed_preview_reloads_the_same_asset(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let relative = materialize_keypad_image(directory.path(), KEYPAD_PRESETS[0].bytes).unwrap();
        std::fs::remove_file(directory.path().join(&relative)).unwrap();
        let (mut state, _commands) = keypad_state();
        let tile_size = state.current_keypad().unwrap().key_display.key_size;
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let _ =
            state.commit_keypad_key_image(button, Some(KeyImageSource::Custom(relative.clone())));
        let (panel, cx) = show_panel(cx, state);
        panel.update(cx, |panel, cx| {
            panel.advance_revision();
            panel.set_config_root(directory.path().to_path_buf());
            panel.sync_from_state(KeypadPage::FIRST, cx);
        });
        cx.cx
            .condition(&panel, |panel, _| {
                matches!(panel.preview(&relative, tile_size), Preview::Failed(_))
            })
            .await;

        std::fs::write(directory.path().join(&relative), KEYPAD_PRESETS[0].bytes).unwrap();
        let (operation, revision, scope) = panel.update(cx, |panel, _| {
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            (operation, panel.scope_revision, scope)
        });
        panel.update(cx, |panel, cx| {
            panel.finish_single_image(
                operation,
                revision,
                &scope,
                button,
                Ok(Some(relative.clone())),
                cx,
            );
            panel.sync_from_state(KeypadPage::FIRST, cx);
        });
        cx.cx
            .condition(&panel, |panel, _| {
                matches!(panel.preview(&relative, tile_size), Preview::Ready(_))
            })
            .await;
    }

    #[gpui::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "Locale must stay fixed across awaits to serialize parallel tests"
    )]
    async fn restoring_an_image_rejects_a_pending_missing_file_result(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let bytes = KEYPAD_PRESETS[0].bytes;
        let relative = materialize_keypad_image(directory.path(), bytes).unwrap();
        std::fs::remove_file(directory.path().join(&relative)).unwrap();
        let (mut state, _commands) = keypad_state();
        let tile_size = state.current_keypad().unwrap().key_display.key_size;
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let (panel, cx) = show_panel(cx, state);

        // Hold the foreground callback until the same path is restored and scheduled again.
        panel.update(cx, |panel, cx| {
            panel.set_config_root(directory.path().to_path_buf());
            AppState::apply(cx, |state| {
                state
                    .commit_keypad_key_image(button, Some(KeyImageSource::Custom(relative.clone())))
            });
            panel.sync_from_state(KeypadPage::FIRST, cx);
            let missing = super::load_preview(directory.path(), &relative, tile_size).unwrap_err();
            let generation = panel.config_generation;
            let revision = panel.scope_revision;
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            let restored = materialize_keypad_image(directory.path(), bytes).unwrap();
            panel.finish_single_image(operation, revision, &scope, button, Ok(Some(restored)), cx);
            panel.sync_from_state(KeypadPage::FIRST, cx);
            assert_eq!(panel.config_generation, generation);
            panel.finish_preview(&relative, tile_size, revision, Err(missing), cx);
        });
        cx.cx
            .condition(&panel, |panel, _| {
                !matches!(panel.preview(&relative, tile_size), Preview::Loading)
            })
            .await;
        panel.update(cx, |panel, cx| {
            let Preview::Ready(image) = panel.preview(&relative, tile_size) else {
                panic!("a pre-restoration error replaced the restored image");
            };
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            panel.finish_single_image(
                operation,
                panel.scope_revision,
                &scope,
                button,
                Ok(Some(relative.clone())),
                cx,
            );
            assert!(matches!(
                panel.preview(&relative, tile_size),
                Preview::Ready(current) if Arc::ptr_eq(&current, &image)
            ));
        });
    }

    #[gpui::test]
    fn clearing_an_image_cannot_target_a_scope_changed_after_render(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let _ = state.commit_keypad_key_image(
            button,
            Some(KeyImageSource::Custom("images/keypad/default.png".into())),
        );
        let (panel, cx) = show_panel(cx, state);
        let zoom = KeyImageSource::Custom("images/keypad/zoom.png".into());
        cx.update(|_, cx| {
            // A click can arrive before the repaint from this state change.
            let _ = AppState::update(cx, |state, _| {
                let _ = state.set_editing_app(Some("app:zoom".into()));
                state.commit_keypad_key_image(button, Some(zoom.clone()))
            });
        });
        panel.update(cx, |panel, cx| panel.clear_image_override(button, cx));
        cx.update(|_, cx| {
            let state = AppState::global(cx);
            assert_eq!(
                state.read(cx).stored_keypad_key_image_source(button),
                Some(zoom)
            );
        });
    }

    #[test]
    fn export_names_cannot_escape_the_save_dialog() {
        assert_eq!(export_filename(" ../My:Profile "), ".._My_Profile.openlogi");
        assert_eq!(export_filename(" \t "), "profile.openlogi");
    }

    #[gpui::test]
    fn single_image_completion_rejects_a_key_unbound_after_capture(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let _restore = RestoreLocale(rust_i18n::locale().to_string());
        rust_i18n::set_locale("de");
        let (mut state, _commands) = keypad_state();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let (panel, cx) = show_panel(cx, state);
        let (operation, revision, scope) = panel.update(cx, |panel, cx| {
            assert!(panel.bound_scope(button, cx).is_some());
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            (operation, panel.scope_revision, scope)
        });

        cx.update(|_, cx| AppState::apply(cx, |state| state.clear_binding(button)));
        panel.update(cx, |panel, cx| {
            panel.finish_single_image(
                operation,
                revision,
                &scope,
                button,
                Ok(Some(PathBuf::from("images/keypad/stale.png"))),
                cx,
            );
        });

        assert_stale(&panel, cx);
        panel.read_with(cx, |panel, _| {
            assert_eq!(
                panel.error.as_ref().unwrap().text().as_ref(),
                "Das ausgewählte Keypad wurde geändert, bevor der Vorgang abgeschlossen wurde"
            );
        });
        cx.update(|_, cx| {
            let state = AppState::global(cx);
            assert_eq!(state.read(cx).stored_keypad_key_image_source(button), None);
        });
    }

    #[gpui::test]
    fn single_image_completion_rejects_an_unavailable_scope(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, mut commands) = keypad_state();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let directory = tempfile::tempdir().unwrap();
        let bytes = KEYPAD_PRESETS[0].bytes;
        let relative = materialize_keypad_image(directory.path(), bytes).unwrap();
        let path = directory.path().join(&relative);
        let other = grid_button(KeypadPage::FIRST, GridKey::Middle);
        let _ = state.commit_binding(other, Action::Paste);
        let _ = state.commit_keypad_key_image(other, Some(KeyImageSource::Custom(relative)));
        std::fs::remove_file(&path).unwrap();
        let (panel, cx) = show_panel(cx, state);
        let (operation, revision, scope) = panel.update(cx, |panel, _| {
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            (operation, panel.scope_revision, scope)
        });

        leave_ready_scope(&panel, cx);
        while commands.try_recv().is_ok() {}
        let restored = materialize_keypad_image(directory.path(), bytes).unwrap();
        panel.update(cx, |panel, cx| {
            panel.finish_single_image(operation, revision, &scope, button, Ok(Some(restored)), cx);
        });

        cx.run_until_parked();
        assert_stale(&panel, cx);
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert!(commands.try_recv().is_err());
    }

    #[gpui::test]
    fn config_changes_invalidate_ready_previews_and_old_completions(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let tile_size = state.current_keypad().unwrap().key_display.key_size;
        let path = PathBuf::from("images/keypad/external.png");
        let _ = state.commit_binding(button, Action::Copy);
        let (panel, cx) = show_panel(cx, state);
        panel.update(cx, |panel, _| {
            panel.previews.entry(path.clone()).or_default().insert(
                tile_size,
                PreviewEntry::Ready(Arc::new(Image::from_bytes(ImageFormat::Jpeg, Vec::new()))),
            );
        });

        cx.update(|_, cx| {
            AppState::apply(cx, |state| state.commit_dpi(Dpi::new(1600)));
            AppState::apply(cx, |state| {
                state.set_foreground(ForegroundApps {
                    current: Some(ForegroundApp {
                        id: "other-app".to_string(),
                        display_name: "Other App".to_string(),
                    }),
                    recent: Vec::new(),
                })
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        panel.read_with(cx, |panel, _| {
            assert!(
                matches!(
                    panel
                        .previews
                        .get(&path)
                        .and_then(|versions| versions.get(&tile_size)),
                    Some(PreviewEntry::Ready(_))
                ),
                "unrelated device events preserve cached previews"
            );
        });
        let old_revision = panel.read_with(cx, |panel, _| panel.scope_revision);
        let custom_path = path.clone();
        cx.update(|_, cx| {
            AppState::apply(cx, |state| {
                state.commit_keypad_key_image(button, Some(KeyImageSource::Custom(custom_path)))
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        panel.read_with(cx, |panel, _| {
            assert!(
                matches!(
                    panel
                        .previews
                        .get(&path)
                        .and_then(|versions| versions.get(&tile_size)),
                    Some(PreviewEntry::Loading { .. })
                ),
                "a config change replaces the ready entry with a fresh load"
            );
        });

        panel.update(cx, |panel, cx| {
            panel.finish_preview(&path, tile_size, old_revision, Ok(Vec::new()), cx);
        });
        panel.read_with(cx, |panel, _| {
            assert!(
                matches!(
                    panel
                        .previews
                        .get(&path)
                        .and_then(|versions| versions.get(&tile_size)),
                    Some(PreviewEntry::Loading { .. })
                ),
                "an old generation cannot overwrite the fresh load"
            );
        });
    }

    #[gpui::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "Locale must stay fixed across awaits to serialize parallel tests"
    )]
    async fn duplicate_preview_starts_and_completions_are_rejected(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let tile_size = state.current_keypad().unwrap().key_display.key_size;
        let path = PathBuf::from("images/keypad/duplicate.png");
        let _ = state.commit_binding(button, Action::Copy);
        let (panel, cx) = show_panel(cx, state);
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        for root in [&first, &second] {
            std::fs::create_dir_all(root.path().join("images/keypad")).unwrap();
        }
        std::fs::write(first.path().join(&path), KEYPAD_PRESETS[0].bytes).unwrap();
        std::fs::write(second.path().join(&path), b"not an image").unwrap();
        panel.update(cx, |panel, _| {
            panel.set_config_root(first.path().to_path_buf());
        });
        cx.update(|_, cx| {
            AppState::apply(cx, |state| {
                state.commit_keypad_key_image(button, Some(KeyImageSource::Custom(path.clone())))
            });
        });
        panel.update(cx, |panel, cx| {
            panel.sync_from_state(KeypadPage::FIRST, cx);
            panel.set_config_root(second.path().to_path_buf());
            panel.schedule_current_previews(KeypadPage::FIRST, cx);
        });

        cx.cx
            .condition(&panel, |panel, _| {
                !matches!(panel.preview(&path, tile_size), Preview::Loading)
            })
            .await;
        panel.read_with(cx, |panel, _| {
            assert!(
                matches!(panel.preview(&path, tile_size), Preview::Ready(_)),
                "a duplicate start replaced the first load"
            );
        });

        let revision = panel.read_with(cx, |panel, _| panel.scope_revision);
        panel.update(cx, |panel, cx| {
            panel.finish_preview(&path, tile_size, revision, Err("duplicate".to_string()), cx);
        });
        panel.read_with(cx, |panel, _| {
            assert!(
                matches!(panel.preview(&path, tile_size), Preview::Ready(_)),
                "a duplicate completion replaced a ready preview"
            );
        });

        let failed = PathBuf::from("images/keypad/failed.png");
        panel.update(cx, |panel, cx| {
            panel
                .previews
                .entry(failed.clone())
                .or_default()
                .insert(tile_size, PreviewEntry::Failed("original".to_string()));
            panel.finish_preview(&failed, tile_size, revision, Ok(Vec::new()), cx);
        });
        panel.read_with(cx, |panel, _| {
            let entry = panel
                .previews
                .get(&failed)
                .and_then(|versions| versions.get(&tile_size));
            match entry {
                Some(PreviewEntry::Failed(error)) => assert_eq!(error, "original"),
                _ => panic!("a duplicate completion replaced a failed preview"),
            }
        });
    }

    #[gpui::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "Locale must stay fixed across awaits to serialize parallel tests"
    )]
    async fn reimporting_unchanged_profile_reloads_restored_preview(cx: &mut TestAppContext) {
        use openlogi_core::binding::Binding;
        use openlogi_core::config::Config;

        let _locale = LOCALE_LOCK.lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let bytes = KEYPAD_PRESETS[0].bytes;
        let relative = materialize_keypad_image(directory.path(), bytes).unwrap();
        let (mut state, _commands) = keypad_state();
        let keypad = state.current_keypad().unwrap();
        let tile_size = keypad.key_display.key_size;
        let key = state.current_record().unwrap().device_key();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let mut source = Config::ephemeral();
        source.set_binding(key.as_str(), button, Binding::Single(Action::Copy));
        source.set_key_image_source(
            key.as_str(),
            None,
            button,
            Some(KeyImageSource::Custom(relative.clone())),
        );
        let package = Arc::new(
            source
                .export_active_keypad_package(
                    key.as_str(),
                    keypad,
                    None,
                    KeypadProfileMetadata {
                        name: "Community".to_string(),
                        author: None,
                        description: None,
                    },
                    directory.path(),
                )
                .unwrap(),
        );
        let prepare = |state: &AppState| {
            state
                .keypad_import_snapshot(&key, &package)
                .unwrap()
                .prepare_in(directory.path())
                .unwrap()
        };
        let first = prepare(&state);
        std::fs::remove_file(directory.path().join(&relative)).unwrap();
        let (panel, cx) = show_panel(cx, state);
        panel.update(cx, |panel, cx| {
            panel.set_config_root(directory.path().to_path_buf());
            super::apply_state(cx, |state| state.commit_keypad_import(first)).unwrap();
            panel.sync_from_state(KeypadPage::FIRST, cx);
        });
        cx.cx
            .condition(&panel, |panel, _| {
                matches!(panel.preview(&relative, tile_size), Preview::Failed(_))
            })
            .await;

        panel.update(cx, |panel, cx| {
            let operation = panel.begin_operation();
            let revision = panel.scope_revision;
            let scope = ready_scope(panel);
            let state = AppState::global(cx);
            let generation = state.read(cx).config_generation();
            let outcome = prepare(state.read(cx));
            panel.finish_import_preparation(operation, revision, &scope, Ok(outcome), cx);
            assert!(panel.error.is_none());
            assert_eq!(state.read(cx).config_generation(), generation);
            panel.sync_from_state(KeypadPage::FIRST, cx);
            panel.finish_preview(&relative, tile_size, revision, Err("stale".to_string()), cx);
        });
        assert_eq!(
            std::fs::read(directory.path().join(&relative)).unwrap(),
            bytes
        );
        cx.cx
            .condition(&panel, |panel, _| {
                matches!(panel.preview(&relative, tile_size), Preview::Ready(_))
            })
            .await;
    }

    #[gpui::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "Locale must stay fixed across awaits to serialize parallel tests"
    )]
    async fn noop_config_edit_does_not_stale_import(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let package = community_package(&state);
        let (panel, cx) = show_panel(cx, state);
        let (operation, revision, scope) = panel.update(cx, |panel, _| {
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            (operation, panel.scope_revision, scope)
        });

        cx.update(|_, cx| {
            AppState::apply(cx, |state| state.commit_keypad_pages(KeypadPage::FIRST));
        });
        panel.update(cx, |panel, cx| {
            panel.complete_import(operation, revision, &scope, &Arc::new(package), cx);
            assert!(panel.is_busy(), "import remains active during preparation");
        });
        cx.cx.condition(&panel, |panel, _| !panel.is_busy()).await;

        panel.read_with(cx, |panel, _| {
            assert!(!panel.is_busy());
            assert!(panel.error.is_none(), "a no-op edit stale-dated the import");
        });
        cx.update(|_, cx| {
            let state = AppState::global(cx);
            let state = state.read(cx);
            assert_eq!(state.button_bindings().get(&button), Some(&Action::Copy));
            assert!(state.keypad_profile_library().unwrap().is_empty());
        });
    }

    #[gpui::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "Locale must stay fixed across awaits to serialize parallel tests"
    )]
    async fn import_preparation_discards_an_outcome_after_leaving_ready(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let package = community_package(&state);
        let (panel, cx) = show_panel(cx, state);
        let (operation, revision, scope) = panel.update(cx, |panel, _| {
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            (operation, panel.scope_revision, scope)
        });

        panel.update(cx, |panel, cx| {
            panel.complete_import(operation, revision, &scope, &Arc::new(package), cx);
            assert!(panel.is_busy(), "import remains active during preparation");
        });
        leave_ready_scope(&panel, cx);
        cx.cx
            .condition(&panel, |panel, _| {
                matches!(&panel.error, Some(PanelError::StaleOperation))
            })
            .await;

        assert_stale(&panel, cx);
    }

    #[gpui::test]
    fn unavailable_scope_refuses_image_import_and_export_starts(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let button = grid_button(KeypadPage::FIRST, GridKey::TopLeft);
        let _ = state.commit_binding(button, Action::Copy);
        let (panel, cx) = show_panel(cx, state);
        leave_ready_scope(&panel, cx);

        panel.update_in(cx, |panel, window, cx| {
            panel.choose_image(button, window, cx);
            panel.import_profile(window, cx);
            panel.export_active(window, cx);
        });

        panel.read_with(cx, |panel, _| {
            assert!(!panel.is_busy());
            assert_eq!(panel.next_operation, 0);
            assert!(panel.tasks.is_empty());
            assert!(panel.error.is_none());
        });
    }

    #[gpui::test]
    fn export_confirmation_cancels_or_rejects_a_changed_profile(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let _ = state.commit_binding(
            grid_button(KeypadPage::FIRST, GridKey::TopLeft),
            Action::Copy,
        );
        let (panel, cx) = show_panel(cx, state);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        panel.update_in(cx, ProfilesPanel::export_active);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("keypad-export-warning").is_some());
        assert!(!cx.did_prompt_for_new_path());
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        assert!(!panel.read_with(cx, |panel, _| panel.is_busy()));
        assert!(!cx.did_prompt_for_new_path());

        panel.update_in(cx, ProfilesPanel::export_active);
        cx.update(|_, cx| {
            AppState::apply(cx, |state| state.commit_keypad_pages(KeypadPage::MAX));
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        assert_stale(&panel, cx);
        assert!(!cx.did_prompt_for_new_path());
    }

    #[gpui::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "Locale must stay fixed across awaits to serialize parallel tests"
    )]
    async fn export_completion_rejects_an_unavailable_scope(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let _ = state.commit_binding(
            grid_button(KeypadPage::FIRST, GridKey::TopLeft),
            Action::Copy,
        );
        let (panel, cx) = show_panel(cx, state);
        panel.update_in(cx, |panel, window, cx| {
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            panel.begin_export(operation, panel.scope_revision, scope, window, cx);
            assert!(panel.is_busy());
        });
        leave_ready_scope(&panel, cx);
        cx.cx
            .condition(&panel, |panel, _| {
                matches!(&panel.error, Some(PanelError::StaleOperation))
            })
            .await;

        assert_stale(&panel, cx);
    }

    #[gpui::test]
    #[expect(
        clippy::await_holding_lock,
        reason = "Locale must stay fixed across awaits to serialize parallel tests"
    )]
    async fn stale_export_picker_preserves_the_selected_file(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut state, _commands) = keypad_state();
        let _ = state.commit_binding(
            grid_button(KeypadPage::FIRST, GridKey::TopLeft),
            Action::Copy,
        );
        let (panel, cx) = show_panel(cx, state);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        panel.update_in(cx, ProfilesPanel::export_active);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.simulate_keystrokes("enter");
        let test_cx = cx.cx.clone();
        cx.cx
            .condition(&panel, move |_, _| test_cx.did_prompt_for_new_path())
            .await;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("existing.openlogi");
        std::fs::write(&path, b"existing profile").unwrap();
        cx.update(|_, cx| {
            AppState::apply(cx, |state| {
                state.set_editing_app(Some("com.apple.Safari".into()))
            });
        });
        cx.simulate_new_path_selection(|_| Some(path.clone()));
        cx.cx.condition(&panel, |panel, _| !panel.is_busy()).await;
        assert_eq!(std::fs::read(path).unwrap(), b"existing profile");
        assert_stale(&panel, cx);
    }

    #[gpui::test]
    fn import_confirmation_fits_and_scrolls_at_125_percent_in_the_minimum_window(
        cx: &mut TestAppContext,
    ) {
        review_large_import(cx, KeypadPage::MAX, "en");
    }

    #[gpui::test]
    fn import_confirmation_shows_exact_bindings_and_pruning_before_activation(
        cx: &mut TestAppContext,
    ) {
        review_large_import(cx, KeypadPage::FIRST, "en");
    }

    #[gpui::test]
    fn localized_import_keeps_all_pruned_pages_and_actions_reachable(cx: &mut TestAppContext) {
        review_large_import(cx, KeypadPage::FIRST, "de");
    }

    fn review_large_import(cx: &mut TestAppContext, pages: KeypadPage, locale: &str) {
        use gpui::px;
        use openlogi_core::config::UiScale;

        let _locale = LOCALE_LOCK.lock().unwrap();
        let _restore = RestoreLocale(rust_i18n::locale().to_string());
        rust_i18n::set_locale(locale);
        let (mut state, _commands) = keypad_state();
        let _ = state.commit_binding(
            grid_button(KeypadPage::FIRST, GridKey::TopLeft),
            Action::RunShellCommand("echo review".to_string()),
        );
        let _ = state.commit_keypad_pages(pages);
        let key = state.current_record().unwrap().device_key();
        let package = state
            .keypad_export_snapshot(&key)
            .unwrap()
            .export_active(
                &key,
                Some(&"a".repeat(512)),
                KeypadProfileMetadata {
                    name: "x\n".repeat(128),
                    author: Some("Author, ".repeat(512)),
                    description: Some("Description text".repeat(256)),
                },
            )
            .unwrap();
        let _ = state.commit_keypad_pages(KeypadPage::MAX);
        for page in KeypadPage::MAX.through().skip(1) {
            let _ = state.commit_binding(grid_button(page, GridKey::TopRight), Action::Copy);
        }
        let _ = state.commit_ui_scale(UiScale::ExtraLarge);
        let (panel, cx) = show_panel(cx, state);
        cx.simulate_resize(gpui::size(px(720.), px(680.)));
        cx.simulate_scale_factor_change(1.25);
        cx.update(|window, cx| {
            cx.set_reduce_motion(true);
            crate::ui::theme::apply_ui_scale(window, cx);
            gpui_kit::component::Theme::global_mut(cx).font_size = window.rem_size();
        });
        panel.update_in(cx, |panel, window, cx| {
            let operation = panel.begin_operation();
            let scope = ready_scope(panel);
            let revision = panel.scope_revision;
            panel.finish_import_read(operation, revision, scope, Ok(Some(package)), window, cx);
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(cx.update(|window, _| window.rem_size()), px(20.));
        assert_import_review_scrolls(cx, pages);
        cx.simulate_keystrokes("escape");
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.debug_bounds("dialog-0").is_none());
        assert!(!panel.read_with(cx, |panel, _| panel.is_busy()));
        cx.update(|_, cx| {
            let state = AppState::global(cx);
            let state = state.read(cx);
            assert_eq!(state.current_keypad_pages(), KeypadPage::MAX);
            assert_eq!(
                state
                    .keypad_key_actions()
                    .get(&grid_button(KeypadPage::MAX, GridKey::TopRight)),
                Some(&Action::Copy)
            );
        });
    }

    fn assert_import_review_scrolls(cx: &mut VisualTestContext, pages: KeypadPage) {
        use gpui::{ScrollDelta, ScrollEvent, point, px};
        use gpui_kit::test::TestWindowExt as _;

        let dialog = cx.debug_bounds("dialog-0").expect("import dialog");
        assert!(
            dialog.left() >= px(0.)
                && dialog.right() <= px(720.)
                && dialog.top() >= px(0.)
                && dialog.bottom() <= px(680.),
            "import dialog escaped the minimum window: {dialog:?}"
        );
        let viewport = cx
            .debug_bounds("scrollbar-overlay")
            .expect("review viewport");
        let details = cx.debug_bounds("keypad-import-details").unwrap();
        assert!(viewport.size.height > px(0.) && details.size.height > viewport.size.height);
        assert!(details.top() >= viewport.top());
        assert!(
            cx.debug_bounds("keypad-import-binding-gridTopLeft")
                .is_some()
        );
        let warnings = |cx: &mut VisualTestContext| {
            let trust = cx.debug_bounds("keypad-import-unsigned-warning").unwrap();
            let pruning = cx.debug_bounds("keypad-import-pruned-pages");
            assert_eq!(pruning.is_some(), pages < KeypadPage::MAX);
            for warning in [Some(trust), pruning].into_iter().flatten() {
                assert!(
                    warning.size.height > px(0.)
                        && warning.top() >= dialog.top()
                        && warning.bottom() <= viewport.top()
                        && warning.left() >= dialog.left()
                        && warning.right() <= dialog.right(),
                    "warning {warning:?} must stay above {viewport:?} in {dialog:?}"
                );
            }
            cx.update(|window, _| {
                for id in ["cancel", "ok"] {
                    let button = window.find(id);
                    let bounds = button.bounds();
                    assert!(button.visible() && bounds.top() >= viewport.bottom());
                    assert!(
                        dialog.contains(&bounds.origin) && dialog.contains(&bounds.bottom_right())
                    );
                }
            });
            (trust, pruning)
        };
        let before = warnings(cx);
        cx.simulate_event(ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(0.) - details.size.height)),
            ..Default::default()
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert_eq!(warnings(cx), before);
        assert!(cx.debug_bounds("keypad-import-details").unwrap().top() < viewport.top());
        let button = grid_button(pages, GridKey::BottomRight);
        let last = cx
            .debug_bounds(format!("keypad-import-binding-{}", button.config_name()).leak())
            .expect("last binding");
        assert!(
            last.size.height > px(0.)
                && last.top() >= viewport.top()
                && last.bottom() <= viewport.bottom() + px(1.)
                && last.left() >= viewport.left()
                && last.right() <= viewport.right(),
            "last binding is unreachable: viewport {viewport:?}, last {last:?}"
        );
    }
}
