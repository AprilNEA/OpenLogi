use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, FocusHandle, Focusable, InteractiveElement,
    IntoElement, MouseButton, NavigationDirection, ParentElement, Render, Styled, Subscription,
    Window, div, prelude::FluentBuilder as _, rgb,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, TitleBar,
    button::{Button, ButtonVariants as _},
    v_flex,
};
use openlogi_core::binding::GamingButtons;
use openlogi_core::device::DeviceKind;
use openlogi_ipc::InventoryHealth;
use tracing::info;

use self::menu::{APP_KEY_CONTEXT, NavigateBack};
use crate::features::action_ring::ActionRingPanel;
use crate::features::audio::AudioPanel;
use crate::features::camera::controls::{CameraControlsPanel, CameraPanelPart};
use crate::features::camera::preview::CameraPreview;
use crate::features::eq::EqPanel;
use crate::features::keyboard::disable_keys::DisableKeysPanel;
use crate::features::keyboard::function_row::FunctionRowView;
use crate::features::lighting::keyboard_rgb::LightingPanel;
use crate::features::lighting::standalone::LightPanel;
use crate::features::mouse::view::MouseModelView;
use crate::features::pointer::dpi::DpiPanel;
use crate::features::pointer::momentum::{MomentumPanel, MomentumScope};
use crate::features::pointer::smartshift::SmartShiftPanel;
use crate::features::profiles::{AppCatalogPicker, ProfileIconCache};
use crate::services::assets::user_cache_root;
use crate::state::{AgentLink, AppState, DeviceRecord, RemovalOrigin, StateEvent, StateEvents};
use crate::ui::caption;
use crate::ui::theme::{self, ContentWidth, Typography as _};

pub(crate) mod deeplink;
mod detail;
mod home;
pub(crate) mod menu;
mod status;
mod widgets;

// The mouse diagram paints the same keyboard-lighting glow as the Home
// gallery card, so it reaches these through the crate-stable `crate::app::…`
// path rather than the internal `app::home` submodule.
pub(crate) use home::{glow_canvas, keyboard_glow};
/// Which screen the root view is showing.
///
/// GPUI has no router, so navigation is a tiny view-local enum that selects
/// which subtree [`AppView::render`] builds. It is deliberately *not* in
/// [`AppState`]: the route is pure UI presentation, whereas
/// [`AppState::current_record`] is functional (it drives the hook bindings,
/// DPI, and persisted selection). The detail route is keyed by the record's
/// user-facing identity rather than an index so a hot-plug that reorders
/// or drops the device list can't silently swap the user onto another device —
/// including a same-model camera that shares its settings key. Render validates
/// the key against the live selection and pops back to [`Route::Home`] when it
/// no longer matches.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Route {
    /// The device gallery.
    Home,
    /// A single device's settings, identified by its user-facing record key.
    Device { record_key: String },
}

/// The active section of the device-detail screen. Backs the detail `TabBar`;
/// reset to the device's first tab whenever a device is opened.
///
/// The tab *set* depends on the device kind — see [`DetailTab::tabs_for`]. A
/// mouse gets button-mapping + pointer tuning; a wired keyboard gets RGB
/// lighting; every device gets the info tab. Tailoring the tabs is what keeps a
/// keyboard from rendering a mouse silhouette and an irrelevant DPI panel
/// (issue #19).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DetailTab {
    /// The mouse model with clickable button hotspots.
    Buttons,
    /// Cursor-centred eight-slot action launcher.
    ActionsRing,
    /// The keyboard function-row remapper with clickable F-key bubbles.
    Keys,
    /// Pointer tuning — DPI and presets.
    Pointer,
    /// RGB lighting — color, brightness, on/off.
    Lighting,
    /// Live webcam preview (UVC cameras only).
    Camera,
    /// Standalone light controls driven by a raw-HID device driver.
    Light,
    /// Headset audio — sidetone, inactive time, mic-mute status, firmware
    /// version.
    Audio,
    /// Headset 10-band playback EQ.
    Equalizer,
    /// Device info and configuration.
    Device,
}

/// Whether `record` has an Actions Ring to open: binding the action anywhere
/// else would open a ring nothing can configure.
pub(crate) fn offers_actions_ring(record: &DeviceRecord) -> bool {
    DetailTab::tabs_for(record).contains(&DetailTab::ActionsRing)
}

impl DetailTab {
    /// The detail sections shown for `record`, in tab order. Always non-empty:
    /// every device gets at least the info tab.
    ///
    /// Each panel is gated on the device's actual [`Capabilities`] — the HID++
    /// features it announced — not on its [`DeviceKind`]. A panel shows iff the
    /// device can do that thing, so a misclassified device can't lose its
    /// panels (issue #127). Devices we never probed (offline at startup) have no
    /// measured capabilities; we presume a set from their kind so a sleeping
    /// mouse still shows its (host-side) button bindings. A HID++ 1.0 device
    /// has no table at all; it is presumed only the host-side set, so it gets
    /// no Pointer tab whose DPI control would have no effect (#2161).
    ///
    /// The Buttons panel renders a mouse-model silhouette with hotspots. It is
    /// only useful for pointer-type devices; keyboards get the Keys panel
    /// instead, even when they expose ReprogControls over HID++.
    ///
    /// [`Capabilities`]: openlogi_core::device::Capabilities
    fn tabs_for(record: &DeviceRecord) -> Vec<Self> {
        let caps = record.capabilities_or_presumed();
        // Buttons panel is a mouse-model silhouette — only for pointer devices.
        // Keyboards get the Keys panel instead, even when they expose ReprogControls.
        // `caps.pointer` (a measured HID++ DPI feature) settles it on its own
        // when kind resolution itself is wrong (#1699: a Bluetooth-direct MX
        // Master 3S measured buttons+pointer capabilities but still carried
        // kind=Keyboard, so this function picked Keys over Buttons despite
        // its own stated "gated on Capabilities, not DeviceKind" design) — a
        // real keyboard never reports a pointer sensor, so trusting a
        // positive measured reading here can't misfire the other way.
        let can_show_mouse_model =
            caps.pointer || matches!(record.kind, DeviceKind::Mouse | DeviceKind::Trackball);
        let mut tabs = Vec::new();
        // A webcam is a UVC device with no HID++ capabilities; its detail screen
        // leads with the live preview, then the generic info tab.
        if matches!(record.kind, DeviceKind::Camera) {
            tabs.push(Self::Camera);
        }
        // A G-series mouse has no ReprogControls, but the OS hook still remaps
        // its middle/back/forward, so it gets the panel too. The model draws
        // only what such a mouse can deliver (#392, #730, #877).
        let gaming = GamingButtons::for_device(&record.model_key, Some(&caps)).is_some();
        let buttons = caps.buttons || gaming;
        if buttons && can_show_mouse_model {
            tabs.push(Self::Buttons);
        }
        // The Keys tab needs something to bind: HID++ controls (measured, or
        // last-good for a sleeping keyboard) or the OS-hook F-row a depot
        // without control markers falls back to. A keyboard with neither
        // capability data nor a depot — a receiver slot never probed — gets
        // nothing to configure yet, so no tab. A measured pointer capability
        // rules out Keys even for a kind=Keyboard record — see
        // `can_show_mouse_model` above — so a misclassified mouse gets only
        // the Buttons panel, not both.
        let shows_keys_tab = record.kind.is_keyboard_family()
            && !caps.pointer
            && (caps.buttons || record.asset.is_some());
        // Keys goes first for a keyboard: it's the main screen for that device
        // (and `default_for` picks the first tab), so adding the ring editor
        // below must not reassign a keyboard's opening tab away from it.
        if shows_keys_tab {
            tabs.push(Self::Keys);
        }
        // A key can be bound to the Actions Ring action from the Keys panel
        // (it's in the generic action catalog, not gated on haptics or a
        // mouse model), so any keyboard that gets a Keys tab needs the ring
        // editor too — otherwise the ring opens but has nothing configured
        // in it and no way to configure it (#1833).
        // A G-series mouse gets no ring: its buttons are for games.
        if caps.haptic_panel || (buttons && can_show_mouse_model && !gaming) || shows_keys_tab {
            tabs.push(Self::ActionsRing);
        }
        let has_software_scroll = openlogi_hook::SOFTWARE_SCROLL_INVERSION
            && record.capabilities.is_some()
            && matches!(record.kind, DeviceKind::Mouse | DeviceKind::Trackball);
        if caps.pointer
            || caps.pointer_scaling
            || caps.scroll_inversion
            || caps.hires_wheel
            || has_software_scroll
        {
            tabs.push(Self::Pointer);
        }
        if caps.lighting {
            tabs.push(Self::Lighting);
        }
        if record.light_capabilities.is_some() {
            tabs.push(Self::Light);
        }
        // The Audio panel hosts the headset's own controls: the HID++
        // sidetone feature, and a standalone driver's sidetone or
        // inactive-time controls. A headset whose only headset capability
        // is the battery has nothing to configure here — the battery reads
        // on the card and header, not in a panel.
        if caps.sidetone
            || record.headset_capabilities.is_some_and(|headset| {
                headset.sidetone
                    || headset.inactive_time
                    || headset.mic_mute_status
                    || headset.hardware_version
            })
        {
            tabs.push(Self::Audio);
        }
        // The Equalizer panel is its own tab, separate from Audio: EQ is a
        // distinct enough feature (and the largest control surface of the
        // headset tabs) that folding it into Audio would crowd that page
        // rather than share it meaningfully.
        if record
            .headset_capabilities
            .is_some_and(|headset| headset.eq)
        {
            tabs.push(Self::Equalizer);
        }
        tabs.push(Self::Device);
        tabs
    }

    /// The first (default) tab for `record` — what a freshly opened device shows.
    fn default_for(record: &DeviceRecord) -> Self {
        Self::tabs_for(record)
            .first()
            .copied()
            .unwrap_or(Self::Device)
    }

    /// Whether this tab, on `state`'s selected device, edits per-application
    /// profiles.
    fn edits_app_profiles(self, state: &AppState) -> bool {
        match self {
            Self::Buttons | Self::ActionsRing => true,
            // A keypad's keys all bind per app profile; a keyboard's F-row
            // binds globally, and a profile selector there would mislead.
            Self::Keys => state.current_keypad().is_some(),
            Self::Pointer
            | Self::Lighting
            | Self::Camera
            | Self::Light
            | Self::Audio
            | Self::Equalizer
            | Self::Device => false,
        }
    }

    fn label(self) -> gpui::SharedString {
        match self {
            Self::Buttons => tr!("device.buttons"),
            Self::ActionsRing => tr!("action_ring.actions_ring"),
            Self::Keys => tr!("device.keys"),
            Self::Pointer => tr!("device.pointer"),
            Self::Lighting | Self::Light => tr!("device.lighting"),
            Self::Camera => tr!("camera.camera"),
            Self::Audio => tr!("device.audio"),
            Self::Equalizer => tr!("eq.equalizer"),
            Self::Device => tr!("device.device"),
        }
    }
}

/// Root application view.
pub struct AppView {
    focus_handle: FocusHandle,
    route: Route,
    mouse_model: Entity<MouseModelView>,
    action_ring_panel: Entity<ActionRingPanel>,
    keyboard_model: Entity<FunctionRowView>,
    disable_keys_panel: Entity<DisableKeysPanel>,
    dpi_panel: Entity<DpiPanel>,
    smartshift_panel: Entity<SmartShiftPanel>,
    momentum_panel: Entity<MomentumPanel>,
    lighting_panel: Entity<LightingPanel>,
    camera_preview: Entity<CameraPreview>,
    camera_controls: Entity<CameraControlsPanel>,
    camera_presets: Entity<CameraPanelPart>,
    camera_lens: Entity<CameraPanelPart>,
    light_panel: Entity<LightPanel>,
    audio_panel: Entity<AudioPanel>,
    eq_panel: Entity<EqPanel>,
    profile_icons: ProfileIconCache,
    app_catalog: Entity<AppCatalogPicker>,
    /// Redraw the profile picker after discovery, filtering, or expansion changes.
    _app_catalog_obs: Subscription,
    appearance_obs: Option<Subscription>,
    /// Invalidates the root only for semantic state changes its current route
    /// reads; feature entities subscribe to their own events directly.
    #[expect(dead_code, reason = "held to keep the AppState subscription alive")]
    state_obs: Subscription,
    /// Explains a forget the receiver refused, which needs the window.
    #[expect(dead_code, reason = "held to keep the AppState subscription alive")]
    removal_obs: Subscription,
    /// Whether the last frame was the fail-closed configuration-error screen.
    /// A successful save must redraw that screen even though the error is gone.
    config_issue_visible: bool,
    accessibility_dismissed: bool,
    /// Which section of the device-detail screen is showing.
    active_tab: DetailTab,
}

/// Open the dialog that says why a pairing the user asked to remove stayed —
/// a forgotten device's, or a leftover slot's.
fn explain_refused_removals(
    state: &Entity<AppState>,
    window: &mut Window,
    cx: &mut Context<AppView>,
) -> Subscription {
    cx.subscribe_in(
        state,
        window,
        |_, _, event: &StateEvent, window, cx| match event {
            StateEvent::DeviceRemovalFailed { name, failure } => {
                crate::windows::unpair_failed::open_removal_failed(window, cx, name, failure);
            }
            StateEvent::StalePairingRemovalFailed {
                name,
                failure,
                origin: RemovalOrigin::MainWindow,
            } => {
                crate::windows::unpair_failed::open_stale_pairing_removal_failed(
                    window, cx, name, failure,
                );
            }
            _ => {}
        },
    )
}

impl Focusable for AppView {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl AppView {
    /// Construct the root view and its child entities.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        focus_handle.focus(window, cx);
        // `AppState` is installed as an entity by `main` (with the IPC command
        // sender) before any window opens, so there is no fallback state here.

        let state = AppState::global(cx);
        {
            let state = state.read(cx);
            if let Some(record) = state.current_record() {
                info!(
                    device_key = %record.config_key,
                    display = %record.display_name,
                    "initial device selected"
                );
            } else {
                info!(
                    root = ?user_cache_root(),
                    "no devices with HID++ model info — using synthetic silhouette"
                );
            }
        }

        let mouse_model = cx.new(|cx| MouseModelView::new(window, cx));
        let action_ring_panel = cx.new(ActionRingPanel::new);
        let keyboard_model = cx.new(FunctionRowView::new);
        let disable_keys_panel = cx.new(DisableKeysPanel::new);
        let dpi_panel = cx.new(DpiPanel::new);
        let smartshift_panel = cx.new(SmartShiftPanel::new);
        let momentum_panel = cx.new(|cx| MomentumPanel::new(MomentumScope::SelectedDevice, cx));
        let lighting_panel = cx.new(|cx| LightingPanel::new(window, cx));
        let camera_preview = cx.new(CameraPreview::new);
        let camera_controls = cx.new(CameraControlsPanel::new);
        let camera_presets = cx.new(|cx| CameraPanelPart::presets(camera_controls.clone(), cx));
        let camera_lens = cx.new(|cx| CameraPanelPart::lens(camera_controls.clone(), cx));
        let light_panel = cx.new(LightPanel::new);
        let audio_panel = cx.new(AudioPanel::new);
        let eq_panel = cx.new(EqPanel::new);
        let profile_icons = ProfileIconCache::default();
        let app_catalog = cx.new(|cx| AppCatalogPicker::new(profile_icons.clone(), window, cx));
        let app_catalog_obs = cx.observe(&app_catalog, |_, _, cx| cx.notify());
        let state_obs = cx.subscribe(&state, |view, _, event: &StateEvent, cx| {
            if view.repaints_for(event, cx) {
                cx.notify();
            }
        });
        let removal_obs = explain_refused_removals(&state, window, cx);
        Self {
            focus_handle,
            route: Route::Home,
            mouse_model,
            action_ring_panel,
            keyboard_model,
            disable_keys_panel,
            dpi_panel,
            smartshift_panel,
            momentum_panel,
            lighting_panel,
            camera_preview,
            camera_controls,
            camera_presets,
            camera_lens,
            light_panel,
            audio_panel,
            eq_panel,
            profile_icons,
            app_catalog,
            _app_catalog_obs: app_catalog_obs,
            appearance_obs: None,
            state_obs,
            removal_obs,
            config_issue_visible: false,
            accessibility_dismissed: false,
            active_tab: DetailTab::Buttons,
        }
    }

    /// Whether `event` changes what the root view draws for the page and tab
    /// on screen. Every event is matched here by name, so a new one has to be
    /// placed; panels that own a surface subscribe to it themselves.
    fn repaints_for(&self, event: &StateEvent, cx: &App) -> bool {
        let is_current =
            |key| AppState::try_read(cx).is_some_and(|state| state.is_current_device(key));
        let on_home = matches!(self.route, Route::Home);
        // The Secure Input bar shows only while a key binding exists, and the
        // Keys tab's own view repaints only itself.
        let footer_tracks_bindings = || {
            AppState::try_read(cx)
                .and_then(AppState::agent_status)
                .is_some_and(status::Attention::depends_on_key_bindings)
        };
        match event {
            StateEvent::AgentChanged
            | StateEvent::InventoryChanged
            | StateEvent::DeviceSelected(_) => true,
            StateEvent::ForegroundChanged => !on_home,
            StateEvent::BindingsChanged(key) => {
                footer_tracks_bindings()
                    || (!on_home
                        && matches!(
                            self.active_tab,
                            DetailTab::Buttons | DetailTab::ActionsRing | DetailTab::Device
                        )
                        && is_current(key))
            }
            StateEvent::DpiChanged(key)
            | StateEvent::FnLockChanged(key)
            | StateEvent::BacklightChanged(key)
            | StateEvent::EasySwitchChanged(key) => {
                !on_home && self.active_tab == DetailTab::Device && is_current(key)
            }
            StateEvent::LightingChanged(key) => {
                on_home || (self.active_tab == DetailTab::Light && is_current(key))
            }
            StateEvent::DeviceConfigChanged(key) => {
                on_home
                    || (matches!(self.active_tab, DetailTab::Pointer | DetailTab::Device)
                        && is_current(key))
            }
            StateEvent::OnboardChanged(key) => {
                !on_home && self.active_tab == DetailTab::Pointer && is_current(key)
            }
            StateEvent::CameraChanged => on_home || self.active_tab == DetailTab::Light,
            // The Home header's Flow button shows Flow's status.
            StateEvent::FlowChanged => on_home,
            // Child entities own these surfaces and subscribe directly. A
            // language switch already refreshes every window, and the root
            // caches no localized text. A refused removal is a dialog,
            // opened through `removal_obs`.
            StateEvent::SmartShiftChanged(_)
            | StateEvent::DisableKeysChanged(_)
            | StateEvent::ReportRateChanged(_)
            | StateEvent::PointerSpeedChanged(_)
            | StateEvent::SidetoneChanged(_)
            | StateEvent::InactiveTimeChanged(_)
            | StateEvent::EqChanged(_)
            | StateEvent::ForceSensingChanged(_)
            | StateEvent::DeviceRemovalFailed { .. }
            | StateEvent::StalePairingRemovalFailed { .. }
            | StateEvent::CameraPermissionChanged
            | StateEvent::DiagnosticsChanged
            | StateEvent::LanguageChanged => false,
            // App-wide settings render in their own window. The root only
            // cares when a persistence/reload failure opens or closes its
            // fail-closed configuration-error screen.
            StateEvent::SettingsChanged => {
                self.config_issue_visible
                    || AppState::try_read(cx).is_some_and(|state| state.config_issue().is_some())
            }
        }
    }

    /// Keep the OS-appearance observer alive.
    pub fn set_appearance_obs(&mut self, sub: Subscription) {
        self.appearance_obs = Some(sub);
    }

    /// Drill into a device's settings from the gallery. Makes it the
    /// functionally active device too (hook bindings, DPI, and the persisted
    /// selection follow [`AppState::select_device`]) and switches the
    /// route to its detail screen.
    fn open_device(&mut self, record_key: String, cx: &mut Context<Self>) {
        AppState::apply(cx, |state| {
            state
                .devices()
                .iter()
                .position(|record| record.record_key() == record_key)
                .map_or_else(StateEvents::none, |idx| state.select_device(idx))
        });
        AppState::load_current_device_reads(cx);
        self.route = Route::Device { record_key };
        // Land on the device's first relevant tab — Buttons for a mouse,
        // Lighting for a wired keyboard, Device for everything else.
        self.active_tab = AppState::try_global(cx)
            .map(|state| state.read(cx))
            .and_then(AppState::current_record)
            .map_or(DetailTab::Device, DetailTab::default_for);
        cx.notify();
    }

    /// Return to the device gallery. Leaves the active-device selection
    /// untouched — the route is purely presentational.
    fn go_home(&mut self, cx: &mut Context<Self>) {
        self.route = Route::Home;
        cx.notify();
    }

    /// Attach the window-level back-navigation listeners to `root`: a mouse
    /// configurator should honor the hardware it configures. Two routes reach
    /// us — the native navigate button (its default binding never diverts, so
    /// the OS still sees it), and the contextual [`NavigateBack`] action, bound
    /// to Alt+Left (what a rebound BrowserBack action injects on Linux and what
    /// keyboard users expect).
    fn with_back_navigation(root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root.on_mouse_down(
            MouseButton::Navigate(NavigationDirection::Back),
            cx.listener(|this, _, _, cx| {
                if !matches!(this.route, Route::Home) {
                    this.go_home(cx);
                }
            }),
        )
        .on_action(cx.listener(|this, _: &NavigateBack, _, cx| {
            if !matches!(this.route, Route::Home) {
                this.go_home(cx);
            }
        }))
    }

    fn accessibility_gate(cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        v_flex()
            .size_full()
            .bg(pal.page)
            .text_color(pal.text_primary)
            .items_center()
            .justify_center()
            .gap_4()
            .p_8()
            .child(
                Icon::new(IconName::TriangleAlert)
                    .size_8()
                    .text_color(rgb(theme::STATUS_CONNECTING)),
            )
            .child(
                div()
                    .text_title()
                    .child(tr!("permissions.accessibility_permission_required")),
            )
            .child(
                div()
                    .max_w(ContentWidth::Narrow.rems())
                    .text_body()
                    .text_color(pal.text_muted)
                    .child(tr!("permissions.accessibility_permission_description")),
            )
            .child(
                div()
                    .max_w(ContentWidth::Narrow.rems())
                    .text_body()
                    .text_color(pal.text_muted)
                    .child(tr!("permissions.accessibility_agent_instructions")),
            )
            .child(
                Button::new("open-accessibility")
                    .primary()
                    .icon(IconName::Settings)
                    .label(tr!("permissions.open_system_settings_to_grant_access"))
                    .on_click(request_accessibility),
            )
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("permissions.permission_applies_without_restart")),
            )
            .child(
                BaseButton::new("skip-accessibility")
                    .accessibility_label(tr!("permissions.not_now_use_dpi_and_other_features_only"))
                    .text_caption()
                    .text_color(pal.text_muted)
                    .cursor_pointer()
                    .hover(|s| s.text_color(pal.text_primary))
                    .focus_visible(move |s| s.focus_ring(pal))
                    .child(tr!("permissions.not_now_use_dpi_and_other_features_only"))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.accessibility_dismissed = true;
                        cx.notify();
                    })),
            )
    }
}

fn request_accessibility(origin: &ClickEvent, window: &mut Window, cx: &mut App) {
    // Ask the *agent* to fire the prompt (it owns the hook, so the system dialog
    // must name and authorize openlogi-agent — prompting in the GUI would grant
    // the wrong binary), then open the System Settings pane so the user can flip
    // the switch, or drag the agent in when its row is missing. Shared by the
    // gate button, the footer, and the Settings window.
    if let Some(state) = AppState::try_global(cx) {
        state.read(cx).request_accessibility_prompt();
    }
    #[cfg(target_os = "macos")]
    crate::platform::permission_guide::open(
        openlogi_permissions::Permission::Accessibility,
        origin,
        window,
        cx,
    );
    // No other platform has a pane to open.
    #[cfg(not(target_os = "macos"))]
    let _ = (origin, window);
}

/// Client-side main-window titlebar: window controls (minimize / maximize /
/// close on Linux + Windows), the drag region, and the app name centred.
/// Replaces the native titlebar so Linux — where the compositor declines
/// server-side decorations and gpui falls back to client-side ones it doesn't
/// paint — still gets a titlebar and window controls. On macOS the widget
/// reserves the traffic-light space.
fn app_title_bar(cx: &App) -> impl IntoElement {
    let pal = theme::palette(cx);
    TitleBar::new().child(
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_body()
            .text_color(pal.text_muted)
            .child("OpenLogi"),
    )
}

impl Render for AppView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.render_content(window, cx);
        // The kit's Root paints sheets and dialogs above this view. The window
        // controls stay the last thing in the view so page layout cannot push
        // them out of the corner.
        div()
            .relative()
            .size_full()
            .child(content)
            .when(crate::windows::CAPTION_IN_HEADER, |this| {
                this.child(caption::window_controls(window, theme::palette(cx)))
            })
    }
}

impl AppView {
    #[expect(
        clippy::too_many_lines,
        reason = "root view assembles every screen branch inline"
    )]
    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        theme::apply_ui_scale(window, cx);
        let pal = theme::palette(cx);

        let root = v_flex()
            .size_full()
            .bg(pal.page)
            .text_color(pal.text_primary)
            .tab_group()
            .track_focus(&self.focus_handle)
            .key_context(APP_KEY_CONTEXT)
            // Drawn only where the compositor left the chrome to us — as the
            // first row of every frame, including the pre-connection and error
            // frames, so it is present from the first frame on. A compositor
            // that decorates the window itself (KWin, and macOS / Windows)
            // reports `Server` and this stays out of the way.
            .when(crate::windows::needs_client_titlebar(window), |this| {
                this.child(app_title_bar(cx))
            });
        let root = Self::with_back_navigation(root, cx);
        // Frames without a top bar still need a way to move the window, and a
        // row for the window controls to sit on.
        let bare = |root: gpui::Div, pal: theme::Palette| {
            root.when(crate::windows::CAPTION_IN_HEADER, |this| {
                this.child(caption::caption_row(pal))
            })
        };

        let config_issue = AppState::try_global(cx)
            .map(|state| state.read(cx))
            .and_then(AppState::config_issue)
            .map(gpui::SharedString::from);
        self.config_issue_visible = config_issue.is_some();
        if let Some(issue) = config_issue {
            window.set_window_title("OpenLogi");
            return bare(root, pal)
                .child(status::config_issue_body(issue, cx))
                .into_any_element();
        }

        // The agent is the source of truth for both the permission state and
        // the device list; `AgentLink` is everything the GUI knows about it.
        // Until the first snapshot lands, hold a neutral connecting frame:
        // rendering the permission gate (and then the empty state) off
        // assumed-denied defaults flashed both screens at every already-set-up
        // user on launch. A missing global reads the same way — "nothing is
        // known yet".
        let link = AppState::try_global(cx)
            .map(|state| state.read(cx))
            .map_or(AgentLink::Connecting, |s| s.agent_link().clone());
        // A lost connection keeps the last status on screen, marked as not
        // live by the reconnecting bar; an unreachable agent replaces only the
        // content, so the header's Settings stays reachable.
        let (status, reconnecting) = match link {
            AgentLink::Connecting => {
                window.set_window_title("OpenLogi");
                return bare(root, pal)
                    .child(status::connecting_body(cx))
                    .into_any_element();
            }
            AgentLink::Unreachable { retrying } => {
                window.set_window_title("OpenLogi");
                return bare(root, pal)
                    .child(home::home_header(cx))
                    .child(status::unreachable_body(retrying, cx))
                    .into_any_element();
            }
            AgentLink::OutdatedGui => {
                window.set_window_title("OpenLogi");
                return bare(root, pal)
                    .child(status::outdated_gui_body(cx))
                    .into_any_element();
            }
            AgentLink::Reconnecting(status) => (status, true),
            AgentLink::Ready(status) => (status, false),
        };

        let granted = status.accessibility_granted;
        if !granted && !self.accessibility_dismissed {
            window.set_window_title("OpenLogi");
            return bare(root, pal)
                .child(Self::accessibility_gate(cx))
                .into_any_element();
        }

        let has_device = AppState::try_global(cx)
            .map(|state| state.read(cx))
            .is_some_and(|s| !s.devices().is_empty());

        // Resolve the route. A detail route lives only while its device is
        // still the live selection; if a hot-plug dropped or reordered it (or
        // the selection fell back to another device) pop quietly back to the
        // gallery rather than render a different device under the same screen.
        let show_device = match &self.route {
            Route::Home => false,
            Route::Device { record_key } => AppState::try_global(cx)
                .map(|state| state.read(cx))
                .and_then(AppState::current_record)
                .is_some_and(|record| record.record_key() == *record_key),
        };
        if !show_device {
            self.route = Route::Home;
        }

        window.set_window_title(&widgets::main_window_title(show_device, cx));

        let (header_el, content_el) = if show_device {
            // Resolve the active section once for both the navigation rail and
            // its workspace. The stored tab may not belong to this device — it
            // can linger across a hot-plug onto a different kind — so fall back
            // to the device's first tab without mutating `active_tab`.
            let record = AppState::try_read(cx)
                .and_then(AppState::current_record)
                .cloned();
            let tabs = record
                .as_ref()
                .map_or_else(|| vec![DetailTab::Device], DetailTab::tabs_for);
            let active = if tabs.contains(&self.active_tab) {
                self.active_tab
            } else {
                tabs.first().copied().unwrap_or(DetailTab::Device)
            };
            // Run the camera only while its live-preview tab is the one on screen;
            // any other tab, device, or Home tears the session down (LED off).
            // Use capture_id (OS open id), not config_key — the latter prefers
            // the port-stable USB serial and is not a valid AVFoundation id.
            let camera_target = if active == DetailTab::Camera {
                record
                    .as_ref()
                    .filter(|r| matches!(r.kind, DeviceKind::Camera))
                    .and_then(|r| r.capture_id.clone())
            } else {
                None
            };
            self.camera_preview
                .update(cx, |preview, cx| preview.set_target(camera_target, cx));
            (
                detail::detail_header(record.as_ref(), cx).into_any_element(),
                detail::detail_content(
                    &detail::DetailPanels {
                        mouse_model: &self.mouse_model,
                        action_ring: &self.action_ring_panel,
                        keyboard_model: &self.keyboard_model,
                        disable_keys_panel: &self.disable_keys_panel,
                        dpi_panel: &self.dpi_panel,
                        smartshift_panel: &self.smartshift_panel,
                        momentum_panel: &self.momentum_panel,
                        lighting_panel: &self.lighting_panel,
                        camera_preview: &self.camera_preview,
                        camera_controls: &self.camera_controls,
                        camera_presets: &self.camera_presets,
                        camera_lens: &self.camera_lens,
                        light_panel: &self.light_panel,
                        audio_panel: &self.audio_panel,
                        eq_panel: &self.eq_panel,
                    },
                    &self.profile_icons,
                    &self.app_catalog,
                    &tabs,
                    active,
                    cx,
                )
                .into_any_element(),
            )
        } else {
            self.camera_preview
                .update(cx, |preview, cx| preview.set_target(None, cx));
            (
                home::home_header(cx).into_any_element(),
                if has_device {
                    home::device_gallery(window, cx).into_any_element()
                } else {
                    match status.inventory {
                        InventoryHealth::Scanning => home::device_scanning_state(cx),
                        InventoryHealth::Unavailable => home::scanning_unavailable_state(cx),
                        InventoryHealth::Ready => home::device_empty_state(cx),
                    }
                    .into_any_element()
                },
            )
        };

        let has_key_bindings =
            AppState::try_read(cx).is_some_and(|state| !state.keyboard_bindings().is_empty());
        let attention = if reconnecting {
            Some(status::Attention::Reconnecting)
        } else {
            status::Attention::for_status(&status, has_key_bindings)
        };
        root.child(header_el)
            .child(content_el)
            .when_some(attention, |this, attention| {
                this.child(status::attention_footer(attention, cx))
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
