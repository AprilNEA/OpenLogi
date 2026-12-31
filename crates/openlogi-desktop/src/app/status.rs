use gpui::{App, Div, IntoElement, ParentElement, SharedString, Styled, div, px, rgb};
use gpui_kit::component::{
    Icon, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    spinner::Spinner,
    v_flex,
};
use openlogi_ipc::AgentStatus;

use crate::app::menu::open_config_folder;
use crate::state::AppState;
use crate::ui::theme::{self, ContentWidth, FOOTER_H, Palette, Typography as _};

/// Shared by the pre-connection frame and the scanning state, so the two
/// loading phases render as one continuous frame with only the caption
/// changing. The spinner's repeating animation re-renders the window every
/// frame while mounted, which is fine *because* both loading states are
/// bounded: the connecting frame downgrades to the static [`unreachable_body`]
/// when no snapshot arrives, and the scanning state ends with the agent
/// reporting `Ready` or `Unavailable`.
pub(super) fn loading_body(caption: SharedString, cx: &App) -> Div {
    let pal = theme::palette(cx);
    v_flex()
        .items_center()
        .justify_center()
        .gap_3()
        .child(Spinner::new().large().color(pal.text_muted))
        .child(div().text_body().text_color(pal.text_muted).child(caption))
}

/// Unlike [`loading_body`] there is deliberately no animation: these frames can
/// stay up indefinitely, and an infinite animation would pin the render loop
/// for as long as they do.
pub(super) fn notice_body(headline: SharedString, caption: SharedString, cx: &App) -> Div {
    let pal = theme::palette(cx);
    v_flex()
        .items_center()
        .justify_center()
        .gap_4()
        .p_8()
        .child(
            Icon::new(IconName::TriangleAlert)
                .size_8()
                .text_color(rgb(theme::STATUS_CONNECTING)),
        )
        .child(div().text_title().child(headline))
        .child(
            div()
                .max_w(ContentWidth::Narrow.rems())
                .text_body()
                .text_center()
                .text_color(pal.text_muted)
                .child(caption),
        )
}

/// Normally up for a fraction of a second. Deliberately neutral: no chrome, no
/// claims about permissions or devices.
pub(super) fn connecting_body(cx: &App) -> Div {
    loading_body(tr!("agent.connecting_to_the_background_service"), cx).size_full()
}

/// Well past startup or a loss, a spinner would be a lie. This sits under the
/// Home header, so Settings — where the usual causes are checked — stays
/// reachable even where there is no menu bar. Only while `retrying` does the
/// frame animate, and the IPC client answers every retry within its unreachable
/// window.
pub(super) fn unreachable_body(retrying: bool, cx: &App) -> Div {
    use gpui::InteractiveElement as _;

    notice_body(
        tr!("agent.cant_reach_the_background_service"),
        unreachable_advice(),
        cx,
    )
    .flex_1()
    .w_full()
    .min_h_0()
    .child(
        h_flex()
            .gap_2()
            .child(
                Button::new("agent-open-settings")
                    .label(tr!("agent.open_settings"))
                    .on_click(|_, _, cx| open_agent_settings(cx)),
            )
            .child(
                Button::new("agent-retry")
                    .primary()
                    .icon(IconName::RotateCw)
                    .label(tr!("agent.retry_now"))
                    .loading(retrying)
                    .debug_selector(|| "agent-retry".into())
                    .on_click(|_, _, cx| AppState::apply(cx, AppState::retry_agent_connection)),
            ),
    )
}

fn unreachable_advice() -> SharedString {
    if cfg!(target_os = "macos") {
        tr!("agent.agent_unreachable_macos")
    } else if cfg!(target_os = "linux") {
        tr!("agent.agent_unreachable_linux")
    } else {
        tr!("agent.agent_unreachable_windows")
    }
}

/// Linux's Permissions page has input-device access; on macOS the General page
/// shows when the login item is switched off.
fn open_agent_settings(cx: &mut App) {
    use crate::windows::settings::{SettingsPage, open_at};

    #[cfg(target_os = "linux")]
    let page = SettingsPage::Permissions;
    #[cfg(not(target_os = "linux"))]
    let page = SettingsPage::General;
    open_at(page, cx);
}

/// The app bundle was updated while this window stayed open, and only a
/// relaunch loads the new GUI. Without this frame the window would keep showing
/// live-looking but frozen state.
pub(super) fn outdated_gui_body(cx: &App) -> Div {
    notice_body(
        tr!("agent.openlogi_was_updated"),
        tr!("agent.updated_window_requires_relaunch"),
        cx,
    )
    .size_full()
    .child(
        Button::new("relaunch-gui")
            .primary()
            .label(tr!("agent.relaunch_openlogi"))
            .on_click(|_, _, cx| cx.restart()),
    )
}

pub(super) fn config_issue_body(message: SharedString, cx: &App) -> Div {
    use gpui::InteractiveElement as _;

    notice_body(tr!("device.configuration"), message, cx)
        .size_full()
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("open-config-folder")
                        .label(tr!("app.open_configuration_folder"))
                        .debug_selector(|| "open-config-folder".into())
                        .on_click(|_, _, cx| open_config_folder(cx)),
                )
                .child(
                    Button::new("restart-after-config-error")
                        .primary()
                        .label(tr!("agent.relaunch_openlogi"))
                        .on_click(|_, _, cx| cx.restart()),
                ),
        )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Attention {
    Reconnecting,
    Accessibility,
    /// macOS Secure Event Input is hiding key presses from the hook, so the
    /// user's OS-hook key bindings do not fire. Carries the name of the app
    /// macOS attributes it to, when it names one.
    SecureInput(Option<SharedString>),
}

impl Attention {
    /// Secure Event Input pauses only OS-hook key bindings (the Keys tab's F-row):
    /// mouse buttons, scrolling, gestures and HID++-diverted controls keep working.
    /// So it shows only when such a binding exists and the hook that would run it
    /// is installed. A missing Accessibility grant comes first: without it no
    /// binding fires at all.
    pub(super) fn for_status(status: &AgentStatus, has_key_bindings: bool) -> Option<Self> {
        if !status.accessibility_granted {
            return Some(Self::Accessibility);
        }
        status
            .secure_input_pausing_keys(has_key_bindings)
            .map(|app| Self::SecureInput(app.map(|app| app.display_name.clone().into())))
    }

    /// Only the root view draws the bar, so it repaints on binding edits while this
    /// holds.
    pub(super) fn depends_on_key_bindings(status: &AgentStatus) -> bool {
        Self::for_status(status, true) != Self::for_status(status, false)
    }
}

/// The reconnecting spinner animates for as long as it shows, which is bounded:
/// the IPC client either reconnects or declares the agent unreachable.
pub(super) fn attention_footer(attention: Attention, cx: &App) -> impl IntoElement {
    let pal = theme::palette(cx);
    h_flex()
        .h(px(FOOTER_H))
        .flex_shrink_0()
        .w_full()
        .px_5()
        .items_center()
        .border_t_1()
        .border_color(pal.border)
        .child(match attention {
            Attention::Reconnecting => reconnecting_status(pal).into_any_element(),
            Attention::Accessibility => accessibility_status(pal).into_any_element(),
            Attention::SecureInput(app) => secure_input_status(app, pal).into_any_element(),
        })
}

/// The window's state is the agent's last, not a live one. Nothing to click:
/// the IPC client is already reconnecting.
fn reconnecting_status(pal: Palette) -> impl IntoElement {
    use gpui::InteractiveElement as _;

    h_flex()
        .gap_2()
        .items_center()
        .text_caption()
        .text_color(pal.text_primary)
        .child(Spinner::new().xsmall().color(pal.text_muted))
        .child(
            div()
                .debug_selector(|| "agent-reconnecting".into())
                .child(tr!("agent.reconnecting_to_the_background_service")),
        )
}

/// Nothing to click: Secure Event Input ends when the app that turned it on
/// turns it off.
fn secure_input_status(app: Option<SharedString>, pal: Palette) -> impl IntoElement {
    use gpui::InteractiveElement as _;

    let message = match app {
        Some(app) => tr!("keyboard.secure_input_pauses_remapping_for_app", app => app),
        None => tr!("keyboard.secure_input_pauses_remapping"),
    };
    h_flex()
        .gap_2()
        .items_center()
        .text_caption()
        .text_color(pal.text_primary)
        .child(
            div()
                .size_1p5()
                .rounded_full()
                .bg(rgb(theme::STATUS_CONNECTING)),
        )
        .child(
            div()
                .debug_selector(|| "secure-input-notice".into())
                .child(message),
        )
}

#[cfg(target_os = "macos")]
fn accessibility_status(pal: Palette) -> impl IntoElement {
    // Scoped here rather than at module level: these traits' only user is this
    // macOS-gated affordance (`.hover()` + `.on_click()`), so an ungated import
    // would be unused — and a hard error under `-D warnings` — on Linux/Windows.
    use gpui::InteractiveElement as _;
    use gpui_kit::base::Button as BaseButton;

    use crate::ui::theme::FocusRingStyle as _;

    BaseButton::new("footer-accessibility")
        .accessibility_label(tr!("permissions.accessibility_not_granted_click_to_grant"))
        .flex()
        .gap_2()
        .items_center()
        .text_caption()
        .text_color(pal.text_primary)
        .cursor_pointer()
        .hover(|style| style.text_color(pal.text_muted))
        .focus_visible(move |style| style.focus_ring(pal))
        .child(
            div()
                .size_1p5()
                .rounded_full()
                .bg(rgb(theme::STATUS_CONNECTING)),
        )
        .child(div().child(tr!("permissions.accessibility_not_granted_click_to_grant")))
        .on_click(super::request_accessibility)
}

#[cfg(not(target_os = "macos"))]
fn accessibility_status(_pal: Palette) -> impl IntoElement {
    div()
}
