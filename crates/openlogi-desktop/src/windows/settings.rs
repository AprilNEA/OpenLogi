//! The Settings window — a standalone OS window (⌘, / menu bar / the right
//! panel's Configuration card) exposing the app-wide preferences in
//! [`openlogi_core::config::AppSettings`].
//!
//! Uses gpui-component's Settings widget so page navigation, search, and the
//! left sidebar share the same behaviour as the rest of that component set.

// Shared imports for the whole Settings module, re-exported so each page
// submodule can pull them in with `use super::{…}`. Traits are imported by name
// (not `as _`) so the re-export carries their methods to the submodules; the
// `.on_click` / track-focus methods need them on every platform.
pub(super) use std::rc::Rc;

pub(super) use gpui::{
    App, AppContext, Axis, ClipboardItem, Context, Entity, FocusHandle, FontWeight, Hsla,
    InteractiveElement, IntoElement, ParentElement, Render, SharedString, Size,
    StatefulInteractiveElement, Styled, Subscription, Window, div, img, prelude::FluentBuilder, px,
    rgb,
};
pub(super) use gpui_kit::component::{
    ActiveTheme, Disableable, Icon, IconName, IndexPath, Selectable, Sizable, TITLE_BAR_HEIGHT,
    Theme, ThemeColor, ThemeMode, ThemeRegistry,
    button::{Button, ButtonGroup, ButtonVariants},
    group_box::GroupBoxVariant,
    h_flex,
    input::{InputEvent, InputState},
    select::{SelectEvent, SelectItem, SelectState},
    setting::{SelectIndex, SettingField, SettingGroup, SettingItem, SettingPage, Settings},
    slider::{Slider, SliderState},
    tag::Tag,
    theme::ThemeConfig,
    v_flex,
};
pub(super) use gpui_updater::{UpdateStatus, Updater};
pub(super) use openlogi_core::brand::{HELP_URL, RELEASES_URL, REPO_URL};
#[cfg(target_os = "macos")]
pub(super) use openlogi_core::config::PanSensitivity;
pub(super) use openlogi_core::config::{
    Appearance, AssetSourcePreference, ThumbwheelSensitivity, UiScale, VerticalScrollSensitivity,
};

use crate::features::pointer::momentum::{MomentumPanel, MomentumScope};
pub(super) use crate::services::assets::sync::{AssetCommand, AssetControl};
pub(super) use crate::state::{AppState, RemovalOrigin, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
pub(super) use crate::ui::theme::{self, Palette};
#[cfg(target_os = "macos")]
pub(super) use openlogi_permissions::Permission;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(super) use openlogi_permissions::PermissionStatus;

use crate::windows::{self, AuxWindow};

mod about;
mod appearance;
mod assets;
// Event-tap enumeration is a macOS (`CGEventTap`) concept; the Diagnostics page
// that surfaces it is macOS-only.
#[cfg(target_os = "macos")]
mod diagnostics;
mod general;
mod language;
// Windows needs no privacy grants — the WH_MOUSE_LL hook and raw HID access
// work without one — so there the page would render empty; register it only
// where it has content. `SettingsPage::index` tracks the shift.
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod permissions;
mod receivers;
mod updates;

/// Which sidebar page the window opens to. Maps to the page order in
/// [`SettingsView::render`]; menu items deep-link here (About / Updates).
#[derive(Clone, Copy, Default)]
pub enum SettingsPage {
    #[default]
    General,
    Updates,
    /// Where Linux shows input-device access, which the agent needs to run.
    #[cfg(target_os = "linux")]
    Permissions,
    About,
}

impl SettingsPage {
    /// Sidebar index — must track the `.page(...)` order in `render`.
    fn index(self) -> usize {
        match self {
            Self::General => 0,
            Self::Updates => 1,
            #[cfg(target_os = "linux")]
            Self::Permissions => 2,
            // One lower on Windows: the Permissions page isn't registered
            // there (see the `mod permissions` cfg).
            Self::About => {
                if cfg!(any(target_os = "macos", target_os = "linux")) {
                    6
                } else {
                    5
                }
            }
        }
    }
}

/// Appearance-page theme-grid filter. View-local (not persisted) UI state.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum ThemeFilter {
    #[default]
    All,
    Light,
    Dark,
}

/// Standalone Settings window root view.
pub struct SettingsView {
    focus_handle: FocusHandle,
    appearance_obs: Option<Subscription>,
    /// Refreshes host-owned snapshots when Settings becomes active again.
    _activation_obs: Subscription,
    _state_obs: Subscription,
    /// Refreshes installation metadata when the startup probe completes.
    _installation_obs: Subscription,
    /// Which themes the Appearance grid shows (All / Light / Dark).
    theme_filter: ThemeFilter,
    /// Free-text filter for the Appearance theme grid (search 50+ themes by name).
    theme_search: Entity<InputState>,
    /// Page selected when the window first opens. Consumed once by the Settings
    /// widget's keyed state, so it only steers a fresh open (an already-open
    /// window is just focused).
    initial_page: SettingsPage,
    language_select: Entity<SelectState<Vec<language::LanguageOption>>>,
    asset_source_select: Entity<SelectState<Vec<assets::AssetSourceOption>>>,
    thumbwheel_sensitivity: CommitSlider<ThumbwheelSensitivity>,
    vertical_scroll_sensitivity: CommitSlider<VerticalScrollSensitivity>,
    #[cfg(target_os = "macos")]
    pan_sensitivity: CommitSlider<PanSensitivity>,
    /// The General page's momentum-scrolling card: the app-wide default.
    momentum_panel: Entity<MomentumPanel>,
    /// Shared app-wide updater, surfaced on the Updates page. A launch-time
    /// check result is already visible when the window opens.
    updater: Entity<Updater>,
    #[expect(
        dead_code,
        reason = "held to re-render the Updates page on status change"
    )]
    updater_obs: Subscription,
    /// `true` for ~2s after a diagnostics copy, so the About button can flip its
    /// label to a confirmation.
    copied: bool,
    /// Bumped on each copy so a stale reset timer can't clear a newer confirmation.
    copied_gen: u64,
    /// Asset-cache size blurb, computed once when the window opens rather than
    /// re-walking the cache on every render. A snapshot — reopen to refresh
    /// after a Clear.
    asset_cache_desc: SharedString,
    /// Snapshot of the agent service's registration status, taken when the
    /// window opens, regains focus, and after every settings change (the status
    /// read is an XPC round-trip, so it must not run per frame). Drives the
    /// General page's "switched off in System Settings" notice while keeping
    /// the render path on this intentional cache.
    registration_status: crate::platform::registration::ServiceStatus,
    /// The Permissions page's "Grant access…" run, which installs the udev
    /// rules through pkexec.
    #[cfg(target_os = "linux")]
    input_access_grant: permissions::InputAccessGrant,
    /// Drives the debug live event monitor: polls the agent on a timer while the
    /// Settings window is open. Dropping it with the view stops polling, which
    /// lets the agent's idle janitor turn monitoring back off.
    #[cfg(all(target_os = "macos", debug_assertions))]
    _monitor_task: gpui::Task<()>,
}

impl SettingsView {
    fn new(initial_page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        // Reuse the app-wide shared updater installed at launch, so a launch-time
        // check result is already visible. Fall back to a fresh one if it somehow
        // wasn't installed.
        let updater = crate::platform::updater::shared(cx)
            .unwrap_or_else(|| crate::platform::updater::new_entity(cx));
        let updater_obs = cx.observe(&updater, |_, _, cx| cx.notify());
        let installation_obs =
            cx.observe_global::<crate::platform::installation::Installation>(|_, cx| cx.notify());
        let state_obs = Self::observe_state(window, cx);
        let activation_obs = Self::observe_registration_status(window, cx);

        let theme_search =
            cx.new(|cx| InputState::new(window, cx).placeholder(tr!("appearance.filter_themes")));
        cx.subscribe(&theme_search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        let current = AppState::try_read(cx).and_then(|s| s.app_settings().language.clone());
        let options = language::language_options();
        let selected = language::selected_language_index(current.as_deref(), &options);
        let language_select = cx.new(|cx| SelectState::new(options, Some(selected), window, cx));
        cx.subscribe_in(&language_select, window, Self::on_language_select)
            .detach();

        let current_source = AppState::try_read(cx).map_or(AssetSourcePreference::Automatic, |s| {
            s.app_settings().asset_source
        });
        let source_options = assets::asset_source_options();
        let selected_source = assets::selected_source_index(current_source, &source_options);
        let asset_source_select =
            cx.new(|cx| SelectState::new(source_options, Some(selected_source), window, cx));
        cx.subscribe_in(&asset_source_select, window, Self::on_asset_source_select)
            .detach();

        let thumbwheel_sensitivity = Self::thumbwheel_sensitivity_slider(cx);
        let vertical_scroll_sensitivity = Self::vertical_scroll_sensitivity_slider(cx);
        #[cfg(target_os = "macos")]
        let pan_sensitivity = Self::pan_sensitivity_slider(cx);
        let momentum_panel = cx.new(|cx| MomentumPanel::new(MomentumScope::General, cx));

        // Poll the agent's live event monitor while this window is open. The task
        // is held in the view, so closing Settings drops it, polling stops, and
        // the agent disables monitoring on its own.
        #[cfg(all(target_os = "macos", debug_assertions))]
        let monitor_task = cx.spawn(async move |_view, cx| {
            loop {
                // Refresh the event-tap snapshot the Diagnostics page reads, so
                // its per-frame render works off this cache instead of issuing
                // CGGetEventTapList syscalls on every repaint.
                let taps = openlogi_hook::Hook::list_event_taps();
                let sender = cx.update(|cx| AppState::global(cx).read(cx).ipc_sender());
                let (tx, rx) = tokio::sync::oneshot::channel();
                let events = if sender
                    .send(crate::services::ipc::PollEventMonitor { reply: tx }.into())
                    .is_ok()
                {
                    rx.await.unwrap_or_default()
                } else {
                    Vec::new()
                };
                cx.update(|cx| {
                    AppState::apply(cx, |state| state.record_monitor_poll(taps, events));
                });
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(300))
                    .await;
            }
        });

        Self {
            focus_handle,
            appearance_obs: None,
            _activation_obs: activation_obs,
            _state_obs: state_obs,
            _installation_obs: installation_obs,
            theme_filter: ThemeFilter::All,
            theme_search,
            initial_page,
            language_select,
            asset_source_select,
            thumbwheel_sensitivity,
            vertical_scroll_sensitivity,
            #[cfg(target_os = "macos")]
            pan_sensitivity,
            momentum_panel,
            updater,
            updater_obs,
            copied: false,
            copied_gen: 0,
            asset_cache_desc: assets::cache_size_description(),
            registration_status: crate::platform::registration::status(),
            #[cfg(target_os = "linux")]
            input_access_grant: permissions::InputAccessGrant::default(),
            #[cfg(all(target_os = "macos", debug_assertions))]
            _monitor_task: monitor_task,
        }
    }

    fn refresh_registration_status(&mut self, cx: &mut Context<Self>) {
        let status = crate::platform::registration::status();
        if self.registration_status != status {
            self.registration_status = status;
            cx.notify();
        }
    }

    fn observe_state(window: &mut Window, cx: &mut Context<Self>) -> Subscription {
        cx.subscribe_in(
            &AppState::global(cx),
            window,
            |this, _, event: &StateEvent, window, cx| {
                if let StateEvent::StalePairingRemovalFailed {
                    name,
                    failure,
                    origin: RemovalOrigin::Settings,
                } = event
                {
                    // This window sent the request, so this window explains
                    // the failure even when the main window is closed.
                    crate::windows::unpair_failed::open_stale_pairing_removal_failed(
                        window, cx, name, failure,
                    );
                }
                if matches!(event, StateEvent::LanguageChanged) {
                    // The cache-size line is localized text cached in view
                    // state (it interpolates an IO-derived size); rebuild it
                    // in the new locale.
                    this.asset_cache_desc = assets::cache_size_description();
                }
                if matches!(
                    event,
                    StateEvent::AgentChanged
                        | StateEvent::DiagnosticsChanged
                        | StateEvent::InventoryChanged
                        | StateEvent::CameraPermissionChanged
                        | StateEvent::SettingsChanged
                        | StateEvent::LanguageChanged
                ) {
                    // A settings change may have run the opportunistic
                    // registration ensure, so re-read the status snapshot.
                    if matches!(event, StateEvent::SettingsChanged) {
                        this.refresh_registration_status(cx);
                    }
                    cx.notify();
                }
            },
        )
    }

    fn observe_registration_status(window: &mut Window, cx: &mut Context<Self>) -> Subscription {
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.refresh_registration_status(cx);
            }
        })
    }

    /// The thumb-wheel sensitivity slider. The label tracks the live slider
    /// value while it is dragged; persistence happens once on release.
    fn thumbwheel_sensitivity_slider(
        cx: &mut Context<Self>,
    ) -> CommitSlider<ThumbwheelSensitivity> {
        let current = AppState::try_read(cx).map_or(ThumbwheelSensitivity::DEFAULT, |state| {
            state.app_settings().thumbwheel_sensitivity
        });
        CommitSlider::new(
            SliderRange::new(ThumbwheelSensitivity::MIN, ThumbwheelSensitivity::MAX),
            current,
            cx,
            |_, sensitivity, cx| {
                AppState::apply(cx, |state| state.commit_thumbwheel_sensitivity(sensitivity));
            },
        )
    }

    /// The `Pan` hold-and-move speed slider, committed once it is released.
    #[cfg(target_os = "macos")]
    fn pan_sensitivity_slider(cx: &mut Context<Self>) -> CommitSlider<PanSensitivity> {
        let current = AppState::try_read(cx).map_or(PanSensitivity::DEFAULT, |state| {
            state.app_settings().pan_sensitivity
        });
        CommitSlider::new(
            SliderRange::new(PanSensitivity::MIN, PanSensitivity::MAX),
            current,
            cx,
            |_, sensitivity, cx| {
                AppState::apply(cx, |state| state.commit_pan_sensitivity(sensitivity));
            },
        )
    }

    /// The vertical scroll sensitivity slider, committed once it is released.
    fn vertical_scroll_sensitivity_slider(
        cx: &mut Context<Self>,
    ) -> CommitSlider<VerticalScrollSensitivity> {
        let current = AppState::try_read(cx).map_or(VerticalScrollSensitivity::DEFAULT, |state| {
            state.app_settings().vertical_scroll_sensitivity
        });
        CommitSlider::new(
            SliderRange::new(
                VerticalScrollSensitivity::MIN,
                VerticalScrollSensitivity::MAX,
            ),
            current,
            cx,
            |_, sensitivity, cx| {
                AppState::apply(cx, |state| {
                    state.commit_vertical_scroll_sensitivity(sensitivity)
                });
            },
        )
    }

    fn on_language_select(
        &mut self,
        _: &Entity<SelectState<Vec<language::LanguageOption>>>,
        event: &SelectEvent<Vec<language::LanguageOption>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(_) = event;
        let language = self
            .language_select
            .read(cx)
            .selected_value()
            .copied()
            .filter(|code| !code.is_empty())
            .map(ToOwned::to_owned);

        AppState::apply(cx, |state| state.commit_language(language));
    }

    fn on_asset_source_select(
        &mut self,
        _: &Entity<SelectState<Vec<assets::AssetSourceOption>>>,
        event: &SelectEvent<Vec<assets::AssetSourceOption>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(_) = event;
        let source = self
            .asset_source_select
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or_default();
        let refresh = AppState::try_read(cx).is_some_and(|state| {
            state.app_settings().asset_source != source && state.app_settings().auto_download_assets
        });

        AppState::apply(cx, |state| state.commit_asset_source(source));
        if refresh {
            assets::send_asset_command(cx, AssetCommand::Refresh);
        }
    }
}

impl AuxWindow for SettingsView {
    fn set_appearance_obs(&mut self, sub: Subscription) {
        self.appearance_obs = Some(sub);
    }
}

/// Open the Settings window on its default (General) page, or focus it if it's
/// already open.
pub fn open(cx: &mut App) {
    open_at(SettingsPage::General, cx);
}

/// Open the Settings window on a specific page, or focus it if it's already
/// open. The page only steers a *fresh* open — an already-open window is just
/// focused on whatever page it last showed (the Settings widget owns selection).
/// The window's native title — one definition for open and the live-language
/// retitle ([`windows::retitle_open`]), so the two cannot drift.
pub(crate) fn window_title() -> SharedString {
    tr!("app.settings")
}

pub fn open_at(page: SettingsPage, cx: &mut App) {
    windows::open_or_focus(
        |reg| &mut reg.settings,
        window_title(),
        // Wide enough that the pages' custom rows keep slack under fonts wider
        // than the macOS system font (Segoe UI tipped the old 840 into
        // clipping the hero rows' trailing buttons on Windows).
        Size::new(px(920.), px(640.)),
        move |window, cx| SettingsView::new(page, window, cx),
        cx,
    );
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply_ui_scale(window, cx);
        crate::ui::components::localize_placeholder(
            &self.theme_search,
            tr!("appearance.filter_themes"),
            window,
            cx,
        );
        // A failed write restores AppState's persisted configuration. Re-seat
        // these independently owned sliders so neither can keep presenting the
        // rejected value after that rollback.
        if let Some(settings) = AppState::try_read(cx).map(AppState::app_settings) {
            let (vertical_scroll, thumbwheel) = (
                settings.vertical_scroll_sensitivity,
                settings.thumbwheel_sensitivity,
            );
            #[cfg(target_os = "macos")]
            let pan = settings.pan_sensitivity;
            self.vertical_scroll_sensitivity
                .sync(vertical_scroll, window, cx);
            self.thumbwheel_sensitivity.sync(thumbwheel, window, cx);
            #[cfg(target_os = "macos")]
            self.pan_sensitivity.sync(pan, window, cx);
        }
        let pal = theme::palette(cx);
        let view = cx.entity();
        let receivers = AppState::try_read(cx).map_or_default(|state| state.receivers().to_vec());
        // Only surface the Camera permission when a webcam is actually present,
        // so people without a Logitech camera are never asked for camera access.
        // Gated to the platforms that register the permission page below (macOS
        // consent is the AVFoundation gate; Windows has no such page).
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let has_camera = AppState::try_read(cx).is_some_and(AppState::has_camera);

        // Filled group boxes use the theme's content-surface token, keeping
        // settings groups distinct from the page without borrowing a control
        // colour for a large card.
        let settings = Settings::new("settings")
            .with_group_variant(GroupBoxVariant::Fill)
            .sidebar_width(px(210.))
            .default_selected_index(SelectIndex {
                page_ix: self.initial_page.index(),
                group_ix: None,
            })
            .page(general::general_page(
                general::SensitivitySliders {
                    vertical_scroll: self.vertical_scroll_sensitivity.slider().clone(),
                    thumbwheel: self.thumbwheel_sensitivity.slider().clone(),
                    #[cfg(target_os = "macos")]
                    pan: self.pan_sensitivity.slider().clone(),
                },
                self.momentum_panel.clone(),
                self.registration_status,
            ))
            .page(updates::updates_page(self.updater.clone()));
        // Registered only where grants exist to manage — see the `mod
        // permissions` cfg for why Windows skips it.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        let settings = settings.page(permissions::permissions_page(view.clone(), has_camera, cx));
        let settings = settings
            .page(appearance::appearance_page(
                view.clone(),
                self.theme_filter,
                self.theme_search.clone(),
                self.language_select.clone(),
            ))
            .page(assets::assets_page(
                view.clone(),
                self.asset_source_select.clone(),
                self.asset_cache_desc.clone(),
            ))
            .page(receivers::receivers_page(&receivers))
            .page(about::about_page(view, self.copied));
        // Surfaces competing macOS event taps (a pointer-lag cause) and, in debug
        // builds, the full tap list and a live event monitor. Appended after
        // About so [`SettingsPage::index`] stays platform-independent.
        #[cfg(target_os = "macos")]
        let settings = settings.page(diagnostics::diagnostics_page());

        div()
            .size_full()
            .relative()
            .bg(pal.page)
            .text_color(pal.text_primary)
            .track_focus(&self.focus_handle)
            // Only where the compositor left the chrome to us, and as an
            // absolute overlay (with matching top padding) rather than a
            // flex-column row — the `Settings` sidebar uses `h_resizable`
            // percentage sizing, which a flex column would break.
            .when(windows::needs_client_titlebar(window), |this| {
                this.pt(TITLE_BAR_HEIGHT).child(
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .child(windows::aux_title_bar(tr!("app.settings"), cx)),
                )
            })
            .child(settings)
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};
    use openlogi_core::config::Config;
    use openlogi_core::hid::DeviceRoute;
    use openlogi_ipc::PairingFailure;

    use super::*;
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::services::ipc::{UnpairFailure, UnpairIntent};
    use crate::state::Sources;

    /// A refused unpair is explained by the window that sent it: Settings
    /// shows its own failure even though the main window owns the card
    /// dialog, and stays silent about the main window's.
    #[gpui::test]
    fn a_refused_unpair_is_explained_in_the_settings_window_that_sent_it(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::register_builtin_themes(cx);
            let (commands, _) = tokio::sync::mpsc::unbounded_channel();
            let state = cx.new(|_| {
                AppState::new(Sources::in_memory(
                    Config::ephemeral(),
                    &AssetResolver::new(),
                    commands,
                ))
            });
            AppState::set_global(state, cx);
        });

        let handle = cx.open_window(gpui::size(px(920.), px(640.)), |window, cx| {
            let settings = cx.new(|cx| SettingsView::new(SettingsPage::General, window, cx));
            gpui_kit::component::Root::new(settings, window, cx)
        });
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        visual.update(|window, cx| window.draw(cx).clear(cx));

        let route = DeviceRoute::Bolt {
            receiver_uid: "TEST-UID".to_string(),
            slot: 2,
        };
        let failure = UnpairFailure::Refused(PairingFailure::ReceiverBusy);
        let intent = |origin| UnpairIntent::StalePairing {
            name: "MX Mechanical".to_string(),
            origin,
        };

        visual.update(|_window, cx| {
            AppState::apply(cx, |state| {
                state.apply_unpaired(
                    &route,
                    intent(RemovalOrigin::MainWindow),
                    Err(failure.clone()),
                )
            });
        });
        assert!(
            !visual.update(gpui_kit::component::WindowExt::has_active_dialog),
            "a failure sent from the main window belongs there, not in Settings"
        );

        visual.update(|_window, cx| {
            AppState::apply(cx, |state| {
                state.apply_unpaired(
                    &route,
                    intent(RemovalOrigin::Settings),
                    Err(failure.clone()),
                )
            });
        });
        assert!(
            visual.update(gpui_kit::component::WindowExt::has_active_dialog),
            "Settings must explain an unpair it sent"
        );
    }

    fn bolt_keyboard_leftovers_inventory() -> openlogi_core::device::DeviceInventory {
        use openlogi_core::device::{
            Capabilities, DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports,
            PairedDevice, ReceiverInfo,
        };
        DeviceInventory {
            receiver: ReceiverInfo {
                name: "Bolt Receiver".to_string(),
                vendor_id: 0x046d,
                product_id: 0xc548,
                unique_id: Some("OL-BOLT-UID-0002".to_string()),
            },
            paired: [2u8, 3, 4]
                .into_iter()
                .map(|slot| PairedDevice {
                    slot,
                    codename: Some("MX MCHNCL".to_string()),
                    wpid: Some(0xb366),
                    kind: DeviceKind::Keyboard,
                    online: slot == 4,
                    battery: None,
                    model_info: Some(DeviceModelInfo {
                        entity_count: 1,
                        serial_number: Some("OLKB00000001".to_string()),
                        unit_id: [0x4f, 0x4c, 0x4b, 0x01],
                        transports: DeviceTransports::default(),
                        model_ids: [0xb366, 0, 0],
                        extended_model_id: 0,
                    }),
                    capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Keyboard)),
                    settings_revision: 0,
                    hidpp10: false,
                })
                .collect(),
        }
    }

    #[gpui::test]
    fn receivers_page_unpair_controls_fit_at_125_percent(cx: &mut TestAppContext) {
        use gpui::{AppContext as _, Bounds, Modifiers, point, px, size};
        use gpui_kit::component::setting::Settings;
        use openlogi_core::config::UiScale;

        struct ReceiversHarness;

        impl gpui::Render for ReceiversHarness {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                cx: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                let receivers =
                    AppState::try_read(cx).map_or_default(|state| state.receivers().to_vec());
                Settings::new("settings-receivers-test")
                    .with_group_variant(GroupBoxVariant::Fill)
                    .page(receivers::receivers_page(&receivers))
            }
        }

        let inventory = bolt_keyboard_leftovers_inventory();
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let (commands, mut ipc) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::ui::theme::register_builtin_themes(cx);
            let mut config = Config::ephemeral();
            config.app_settings.ui_scale = UiScale::ExtraLarge;
            AppState::set_global(
                cx.new(|_| {
                    AppState::new(Sources {
                        inventories: std::slice::from_ref(&inventory),
                        ..Sources::in_memory(config, &AssetResolver::new(), commands)
                    })
                }),
                cx,
            );
        });
        let handle = cx.open_window(size(px(920.), px(640.)), |window, cx| {
            let harness = cx.new(|_| ReceiversHarness);
            gpui_kit::component::Root::new(harness, window, cx)
        });
        let mut visual = VisualTestContext::from_window(handle.into(), cx);
        cx.run_until_parked();
        visual.update(|window, cx| {
            crate::ui::theme::apply_scale(window, UiScale::ExtraLarge);
            window.draw(cx).clear(cx);
        });
        for _ in 0..2 {
            visual.simulate_event(gpui::ScrollEvent {
                position: point(px(700.), px(500.)),
                delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-1000.))),
                ..Default::default()
            });
            visual.update(|window, cx| window.draw(cx).clear(cx));
        }
        let viewport = Bounds::new(point(px(0.), px(0.)), size(px(920.), px(640.)));
        let button = visual
            .debug_bounds("receiver-0-unpair-3")
            .expect("slot 3's Unpair button renders in Settings");
        assert!(
            viewport.contains(&button.origin) && viewport.contains(&button.bottom_right()),
            "the last leftover Unpair control fits the Settings window at 125%"
        );
        visual.simulate_click(button.center(), Modifiers::default());
        assert!(
            ipc.try_recv().is_ok(),
            "the page wires the button to the agent"
        );
    }
}
