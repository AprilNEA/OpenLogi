use gpui::{AppContext as _, Bounds, Pixels, TestAppContext, VisualTestContext, point, px};
use openlogi_core::config::{Config, UiScale};
use openlogi_ipc::{AgentSnapshot, AgentStatus, ForegroundApps, InventoryHealth, PROTOCOL_VERSION};
use tokio::sync::mpsc;

use super::{Axis, InputMonitoringRow, PermissionStatus};
use crate::services::assets::AssetResolver;
use crate::services::i18n::LOCALE_LOCK;
use crate::services::ipc::Command;
use crate::state::{AppState, Sources};

/// The Settings window's authored size, which is also its minimum.
const WINDOW: gpui::Size<Pixels> = gpui::Size {
    width: px(920.),
    height: px(640.),
};

fn status(granted: bool, open_failures: bool) -> AgentStatus {
    AgentStatus {
        accessibility_granted: true,
        hook_installed: true,
        launch_at_login: false,
        inventory: InventoryHealth::Ready,
        protocol_version: PROTOCOL_VERSION,
        agent_version: "permissions-test".into(),
        input_monitoring_granted: granted,
        hid_open_failures: open_failures,
        secure_input: openlogi_ipc::SecureInput::Off,
        virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
    }
}

fn snapshot(status: AgentStatus) -> AgentSnapshot {
    AgentSnapshot {
        status,
        inventory: vec![],
        standalone: vec![],
        camera_active: false,
        pairing: None,
        foreground: ForegroundApps::default(),
        lights: Vec::new(),
        flow: openlogi_ipc::FlowStatus::default(),
        config_revision: openlogi_core::config::ConfigRevision::default(),
    }
}

#[test]
fn input_monitoring_stacks_only_to_fit_a_hint() {
    let cases = [
        // A plain grant, or no agent to ask: status and button on the
        // right, like the other permission rows.
        (
            Some(status(true, false)),
            PermissionStatus::Granted,
            Axis::Horizontal,
        ),
        (None, PermissionStatus::Unknown, Axis::Horizontal),
        // Missing (including revoked after launch), or granted yet every
        // open refused: a hint explains it, so the row stacks.
        (
            Some(status(false, false)),
            PermissionStatus::Denied,
            Axis::Vertical,
        ),
        (
            Some(status(true, true)),
            PermissionStatus::Granted,
            Axis::Vertical,
        ),
    ];
    for (status, badge, layout) in cases {
        let row = InputMonitoringRow::from_status(status.as_ref());
        assert_eq!(row.badge, badge, "{status:?}");
        assert_eq!(row.hint.is_some(), layout == Axis::Vertical, "{status:?}");
        assert_eq!(row.layout(), layout, "{status:?}");
    }
}

fn redraw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// The real Settings window for an agent reporting `status`, at its minimum
/// size and 125% scale, showing the Input Monitoring row — reached the way a
/// user would: Tab to the sidebar search, the window's first stop, and type
/// the row's title. The search leaves that row alone on the page.
fn permissions_page(
    cx: &mut TestAppContext,
    status: AgentStatus,
) -> (VisualTestContext, mpsc::UnboundedReceiver<Command>) {
    cx.update(gpui_kit::init);
    cx.update(crate::ui::theme::register_builtin_themes);
    cx.update(crate::app::menu::install);
    let (sender, commands) = mpsc::unbounded_channel();
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let state =
            cx.new(|_| AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, sender)));
        AppState::set_global(state, cx);
        AppState::update(cx, |state, cx| {
            state
                .apply_agent_snapshot(&snapshot(status), &resolver, &[])
                .events
                .emit(cx);
            state.commit_ui_scale(UiScale::ExtraLarge).emit(cx);
        });
        crate::windows::settings::open(cx);
    });
    cx.run_until_parked();
    let handle = cx.update(|cx| {
        cx.global::<crate::windows::WindowRegistry>()
            .settings
            .handle()
            .expect("Settings opened")
    });
    let mut visual = VisualTestContext::from_window(handle.into(), cx);
    visual.simulate_resize(WINDOW);
    redraw(&mut visual);
    let normal = px(16.);
    assert_eq!(
        visual.update(|window, _| window.rem_size()),
        normal * 1.25,
        "the window draws at 125%"
    );
    visual.simulate_keystrokes("tab");
    redraw(&mut visual);
    visual.simulate_input(&tr!("permissions.input_monitoring"));
    redraw(&mut visual);
    (visual, commands)
}

fn viewport() -> Bounds<Pixels> {
    Bounds::new(point(px(0.), px(0.)), WINDOW)
}

fn assert_on_screen(cx: &mut VisualTestContext, selector: &'static str) -> Bounds<Pixels> {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} renders"));
    assert!(
        viewport().contains(&bounds.origin) && viewport().contains(&bounds.bottom_right()),
        "{selector} stays in the minimum window at 125%: {bounds:?}"
    );
    bounds
}

/// Without a hint the Input Monitoring status and Open button sit in the
/// row's right-hand slot, like the other permission rows.
#[gpui::test]
fn a_plain_grant_keeps_input_monitoring_on_the_right(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    rust_i18n::set_locale("en");
    let (mut cx, _commands) = permissions_page(cx, status(true, false));

    let field = assert_on_screen(&mut cx, "perm-input-monitoring-field");
    let open = assert_on_screen(&mut cx, "perm-input-monitoring");
    assert!(cx.debug_bounds("perm-input-monitoring-hint").is_none());
    assert!(
        field.left() > viewport().center().x,
        "the field sits in the right-hand slot: {field:?}"
    );
    assert!(
        field.contains(&open.center()),
        "Open is in the field: {open:?}"
    );
}

/// A missing grant shows the hint, so the row stacks its field under the
/// title — and the Open button and the hint both stay reachable.
#[gpui::test]
fn a_missing_grant_stacks_input_monitoring_over_its_hint(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    rust_i18n::set_locale("en");
    let (mut cx, _commands) = permissions_page(cx, status(false, false));

    let field = assert_on_screen(&mut cx, "perm-input-monitoring-field");
    let open = assert_on_screen(&mut cx, "perm-input-monitoring");
    let hint = assert_on_screen(&mut cx, "perm-input-monitoring-hint");
    assert!(
        field.left() < viewport().center().x,
        "the field leaves the right-hand slot: {field:?}"
    );
    assert!(
        open.bottom() <= hint.top(),
        "the hint follows the button: {open:?}, {hint:?}"
    );
}
