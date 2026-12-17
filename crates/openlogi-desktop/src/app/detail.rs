//! The device-detail screen: the header (back + name + section tabs), and the
//! section bodies (Buttons, Keys, Pointer, Lighting, Camera, Device).

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Rems, Role, SharedString,
    StatefulInteractiveElement as _, Styled, div, prelude::FluentBuilder as _, px, rems,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonGroup},
    description_list::{DescriptionItem, DescriptionList},
    h_flex,
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use openlogi_core::config::{OnboardMemory, ScrollResolution};
use openlogi_core::device::DeviceKind;

use super::widgets::{
    Connectivity, agent_live, back_button, bar_action, connection_summary, kind_label,
    sidebar_action, status_badge, top_bar,
};
use super::{AppView, DetailTab};
use crate::app::menu::open_config_folder;
use crate::features::action_ring::ActionRingPanel;
use crate::features::audio::{AUDIO_ICON, AudioPanel};
use crate::features::camera::controls::{CameraControlsPanel, CameraPanelPart};
use crate::features::camera::preview::{CameraPreview, PREVIEW_W};
use crate::features::eq::EqPanel;
use crate::features::keyboard::disable_keys::DisableKeysPanel;
use crate::features::keyboard::function_row::FunctionRowView;
use crate::features::lighting::keyboard_rgb::LightingPanel;
use crate::features::lighting::standalone::LightPanel;
use crate::features::lighting::visual as light_visual;
use crate::features::mouse::view::MouseModelView;
use crate::features::pointer::dpi::DpiPanel;
use crate::features::pointer::momentum::{MomentumPanel, confirm_turning_off_with_smooth_wheel};
use crate::features::pointer::smartshift::SmartShiftPanel;
use crate::features::profiles::{
    AppCatalogPicker, ProfileIconCache, action_ring_profile_scope_bar, button_profile_scope_bar,
};
use crate::state::{AppState, BindingLayer, DeviceRecord, Load, StateEvents};
use crate::ui::battery::BatteryIndicator;
use crate::ui::components::{PanelCard, Toggle, toggle_row};
use crate::ui::section::section_label;
use crate::ui::theme::{
    self, ContentWidth, DETAIL_RAIL_W, Palette, PressableStyle as _, SCREEN_PAD,
    SelectableStyle as _, Typography as _,
};

mod backlight;
mod easy_switch;

/// The preview plus the card's padding and its 1 px border. The border stays
/// one pixel at every interface scale, so keep a little slack for it below 100 %.
const LIGHT_CONTROLS_W: Rems = rems(25.);
const LIGHT_CONTROLS_MIN_W: Rems = rems(22.5);
const POINTER_CARD_MIN_W: Rems = rems(20.75);

/// Compact device identity bar. Section navigation belongs to the workspace
/// rail below; pairing belongs to the Devices screen, so neither competes with
/// the device name and status here.
pub(super) fn detail_header(
    record: Option<&DeviceRecord>,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    let pal = theme::palette(cx);
    let name = record.map_or_else(
        || tr!("device.device").to_string(),
        |r| r.display_name.clone(),
    );
    let online = record.map(DeviceRecord::is_online);
    // Connected is the usual case and stays quiet. Offline and a lost agent
    // (the device still reads online) are the exceptions the badge exists for.
    let agent_live = AppState::try_read(cx).is_some_and(agent_live);
    let battery = record
        .and_then(|r| r.battery.as_ref())
        .map(BatteryIndicator::inline);
    // The name takes the room the status leaves and truncates only when
    // that runs out, at any interface scale.
    top_bar(pal)
        .child(bar_action().child(back_button(cx)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_heading()
                .child(name),
        )
        .children(battery)
        // Only the exception earns a badge: a device on this page is usually
        // connected, and saying so on every page is noise. A lost agent still
        // reports the device online, so that case has to be named too.
        .when(
            online.is_some_and(|online| {
                Connectivity::new(online, agent_live) != Connectivity::Connected
            }),
            |this| this.child(status_badge(online == Some(true), pal)),
        )
}

/// Long-lived child panels rendered by the device workspace.
pub(super) struct DetailPanels<'a> {
    pub mouse_model: &'a gpui::Entity<MouseModelView>,
    pub action_ring: &'a gpui::Entity<ActionRingPanel>,
    pub keyboard_model: &'a gpui::Entity<FunctionRowView>,
    pub disable_keys_panel: &'a gpui::Entity<DisableKeysPanel>,
    pub dpi_panel: &'a gpui::Entity<DpiPanel>,
    pub smartshift_panel: &'a gpui::Entity<SmartShiftPanel>,
    pub momentum_panel: &'a gpui::Entity<MomentumPanel>,
    pub lighting_panel: &'a gpui::Entity<LightingPanel>,
    pub camera_preview: &'a gpui::Entity<CameraPreview>,
    pub camera_controls: &'a gpui::Entity<CameraControlsPanel>,
    pub camera_presets: &'a gpui::Entity<CameraPanelPart>,
    pub camera_lens: &'a gpui::Entity<CameraPanelPart>,
    pub light_panel: &'a gpui::Entity<LightPanel>,
    pub audio_panel: &'a gpui::Entity<AudioPanel>,
    pub eq_panel: &'a gpui::Entity<EqPanel>,
}

/// The device-detail workspace below the identity bar: stable navigation rail
/// beside the active section. `active` arrives pre-resolved against this
/// device's tab set.
pub(super) fn detail_content(
    panels: &DetailPanels<'_>,
    profile_icons: &ProfileIconCache,
    app_catalog: &gpui::Entity<AppCatalogPicker>,
    tabs: &[DetailTab],
    active: DetailTab,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    let pal = theme::palette(cx);
    let online = AppState::try_read(cx)
        .and_then(AppState::current_record)
        .is_some_and(DeviceRecord::is_online);
    let content = match active {
        DetailTab::Buttons => {
            buttons_tab(panels.mouse_model, profile_icons, app_catalog, cx).into_any_element()
        }
        DetailTab::ActionsRing => {
            action_ring_tab(panels.action_ring, profile_icons, app_catalog, cx).into_any_element()
        }
        DetailTab::Keys => {
            keys_tab(panels.keyboard_model, profile_icons, app_catalog, cx).into_any_element()
        }
        DetailTab::Pointer => pointer_tab(
            panels.dpi_panel,
            panels.smartshift_panel,
            panels.momentum_panel,
            cx,
        )
        .into_any_element(),
        DetailTab::Lighting => lighting_tab(panels.lighting_panel).into_any_element(),
        DetailTab::Camera => camera_tab(
            panels.camera_preview,
            panels.camera_presets,
            panels.camera_lens,
            panels.camera_controls,
            cx,
        )
        .into_any_element(),
        DetailTab::Light => light_tab(panels.light_panel, cx).into_any_element(),
        DetailTab::Audio => audio_tab(panels.audio_panel).into_any_element(),
        DetailTab::Equalizer => eq_tab(panels.eq_panel).into_any_element(),
        DetailTab::Device => device_tab(panels.disable_keys_panel, cx).into_any_element(),
    };
    let navigation = detail_navigation(tabs, active, cx);
    v_flex()
        .flex_1()
        .min_h_0()
        .w_full()
        .when(!online, |this| {
            this.child(
                h_flex()
                    .flex_shrink_0()
                    .w_full()
                    .items_center()
                    .gap_2()
                    .border_b_1()
                    .border_color(pal.border)
                    .bg(pal.panel)
                    .px_5()
                    .py_2()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(Icon::new(IconName::Info).size_4())
                    .child(tr!("device.device_offline_changes_pending")),
            )
        })
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_stretch()
                .bg(pal.page)
                .child(navigation)
                .child(content),
        )
}

/// Stable workspace navigation. Keeping the section names visible makes the
/// device page scan like a settings workspace rather than a toolbar full of
/// modes, while the selected fill supplies one strong location signal.
fn detail_navigation(
    tabs: &[DetailTab],
    active: DetailTab,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    let pal = theme::palette(cx);
    v_flex()
        .w(px(DETAIL_RAIL_W))
        .h_full()
        .flex_shrink_0()
        .gap_1()
        .border_r_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .p_3()
        .children(tabs.iter().copied().enumerate().map(|(index, tab)| {
            let selected = tab == active;
            let label = tab.label();
            let tip = label.clone();
            BaseButton::new(("detail-navigation", index))
                .debug_selector(move || format!("detail-navigation-{tab:?}"))
                .role(Role::Tab)
                .selected(selected)
                .accessibility_label(label.clone())
                .aria_selected(selected)
                // A long localized name at a large scale clips; the tip
                // carries the whole word.
                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                .w_full()
                .flex()
                .items_center()
                .justify_start()
                .gap_2p5()
                .px_3()
                .py_2()
                .rounded(pal.control_radius)
                .cursor_pointer()
                .text_body()
                .text_color(if selected {
                    pal.text_primary
                } else {
                    pal.text_muted
                })
                // Neutral lift, the same idea as a segment: the accent stays
                // for what is switched on. Press and focus still come from
                // the shared owners.
                .when(selected, |row| row.bg(pal.control))
                .pressable_fill(false, pal)
                .focus_visible(move |style| style.focus_ring(pal))
                .child(
                    Icon::empty()
                        .path(detail_tab_icon(tab))
                        .size_4()
                        .flex_none(),
                )
                .child(div().flex_1().min_w_0().truncate().child(label))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.active_tab = tab;
                    if tab == DetailTab::Pointer {
                        AppState::refresh_onboard(cx);
                    }
                    cx.notify();
                }))
        }))
}

fn detail_tab_icon(tab: DetailTab) -> &'static str {
    match tab {
        DetailTab::Buttons => "action-icons/mouse-pointer-click.svg",
        DetailTab::ActionsRing => "action-icons/layout-grid.svg",
        DetailTab::Keys => "action-icons/keyboard.svg",
        DetailTab::Pointer => "action-icons/gauge.svg",
        DetailTab::Lighting | DetailTab::Light => "action-icons/palette.svg",
        DetailTab::Camera => "action-icons/camera.svg",
        DetailTab::Audio | DetailTab::Equalizer => AUDIO_ICON,
        DetailTab::Device => "action-icons/settings.svg",
    }
}

/// Buttons tab: profile context above the selectable device canvas and fixed
/// binding inspector.
fn buttons_tab(
    mouse_model: &gpui::Entity<MouseModelView>,
    profile_icons: &ProfileIconCache,
    app_catalog: &gpui::Entity<AppCatalogPicker>,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .children(button_profile_scope_bar(profile_icons, app_catalog, cx))
        .children(gshift_layer_bar(cx))
        .child(mouse_model.clone())
}

fn gshift_layer_bar(cx: &mut Context<AppView>) -> Option<impl IntoElement> {
    let pal = theme::palette(cx);
    let state = AppState::try_read(cx)?;
    if state.current_gaming_layout().is_none() || !state.current_device_is_persistent() {
        return None;
    }
    let gshift = state.binding_layer() == BindingLayer::GShift;
    Some(
        h_flex()
            .w_full()
            .px_5()
            .pt_3()
            .gap_3()
            .items_center()
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("actions.g_shift_layer_description")),
            )
            .child(
                ButtonGroup::new("gshift-layer")
                    .small()
                    .outline()
                    .child(
                        Button::new("gshift-layer-normal")
                            .label(tr!("actions.g_shift_normal"))
                            .selected(!gshift)
                            .selected_segment(!gshift, cx),
                    )
                    .child(
                        Button::new("gshift-layer-shift")
                            .label(tr!("actions.g_shift"))
                            .selected(gshift)
                            .selected_segment(gshift, cx),
                    )
                    .on_click(|indices, _window, cx| {
                        let layer = if indices.first() == Some(&1) {
                            BindingLayer::GShift
                        } else {
                            BindingLayer::Normal
                        };
                        AppState::apply(cx, |state| state.set_binding_layer(layer));
                    }),
            ),
    )
}

/// `tab`'s scrolling body. A `Scrollable` keys its scroll position by call
/// site, and this one call site serves every tab, so the id carries the tab:
/// each tab gets its own position, dropped while the tab is hidden, and opens
/// at its top instead of at the offset another tab was scrolled to.
fn tab_body(
    tab: DetailTab,
    width: ContentWidth,
    content: impl IntoElement,
) -> gpui_kit::component::scroll::Scrollable<gpui::Div> {
    v_flex()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .items_center()
        .overflow_y_scrollbar()
        .id(("detail-tab-body", tab as usize))
        .debug_selector(|| "detail-tab-body".into())
        .p(SCREEN_PAD.rems())
        .child(div().w_full().max_w(width.rems()).child(content))
}

/// Keys tab: the function-row remapper for a keyboard, with the Buttons tab's
/// profile selector when [`DetailTab::edits_app_profiles`] says a keypad's
/// keys bind per app.
fn keys_tab(
    keyboard_model: &gpui::Entity<FunctionRowView>,
    profile_icons: &ProfileIconCache,
    app_catalog: &gpui::Entity<AppCatalogPicker>,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    let profiles =
        AppState::try_read(cx).is_some_and(|state| DetailTab::Keys.edits_app_profiles(state));
    v_flex()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .when(profiles, |tab| {
            tab.children(button_profile_scope_bar(profile_icons, app_catalog, cx))
        })
        .child(
            tab_body(
                DetailTab::Keys,
                ContentWidth::DoubleExtraLarge,
                keyboard_model.clone(),
            )
            .justify_center(),
        )
}

fn action_ring_tab(
    panel: &gpui::Entity<ActionRingPanel>,
    profile_icons: &ProfileIconCache,
    app_catalog: &gpui::Entity<AppCatalogPicker>,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    v_flex()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h_0()
        .children(action_ring_profile_scope_bar(
            profile_icons,
            app_catalog,
            cx,
        ))
        .child(tab_body(
            DetailTab::ActionsRing,
            ContentWidth::Medium,
            panel.clone(),
        ))
}

/// Pointer tab: the DPI panel, the SmartShift wheel controls, and the
/// scroll-wheel preferences, each in a titled card, then momentum scrolling
/// across the bottom. Use a responsive two-column grid that still fits the
/// window's 720 px minimum width, so these short controls don't force a
/// vertical scroll.
fn pointer_tab(
    dpi_panel: &gpui::Entity<DpiPanel>,
    smartshift_panel: &gpui::Entity<SmartShiftPanel>,
    momentum_panel: &gpui::Entity<MomentumPanel>,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    let pal = theme::palette(cx);
    tab_body(
        DetailTab::Pointer,
        ContentWidth::Large,
        h_flex()
            .w_full()
            .items_stretch()
            .gap_4()
            .flex_wrap()
            .child(pointer_grid_card(
                PanelCard::new(
                    tr!("device.pointer_tuning"),
                    Icon::empty().path("action-icons/gauge.svg"),
                    dpi_panel.clone().into_any_element(),
                )
                .fill(),
            ))
            .child(pointer_grid_card(
                PanelCard::new(
                    tr!("pointer.smartshift"),
                    Icon::empty().path("action-icons/refresh-cw.svg"),
                    smartshift_panel.clone().into_any_element(),
                )
                .fill(),
            ))
            .child(
                div()
                    .min_w(POINTER_CARD_MIN_W)
                    .flex_1()
                    .child(scrolling_card(pal, cx)),
            )
            .children(onboard_card(pal, cx).map(pointer_grid_card))
            // Full width, so it always starts its own row at the bottom.
            .child(
                div().w_full().child(
                    PanelCard::new(
                        tr!("pointer.momentum_title"),
                        Icon::empty().path("action-icons/mouse.svg"),
                        momentum_panel.clone().into_any_element(),
                    ),
                ),
            ),
    )
}

fn onboard_card(pal: Palette, cx: &mut Context<AppView>) -> Option<impl IntoElement> {
    let state = AppState::try_read(cx)?;
    if !state.current_onboard_supported() {
        return None;
    }
    let reading = match state.current_onboard_load() {
        Load::Ready(reading) => Some(reading),
        _ => None,
    };
    let memory = state.current_onboard_active();
    let host = memory == Some(OnboardMemory::Off);
    let mapped = state.current_gaming_layout().is_some();
    let profiles = reading.as_ref().map_or_else(Vec::new, |r| {
        r.profiles
            .iter()
            .filter(|p| p.enabled)
            .map(|p| {
                let label = p.name.clone().unwrap_or_else(|| {
                    tr!("pointer.onboard_profile_number", number => p.index.to_string()).to_string()
                });
                (OnboardMemory::Profile(p.index), label)
            })
            .collect()
    });

    // Without a known layout, host mode captures no buttons.
    let memory_description = match (host, mapped) {
        (true, true) => tr!("pointer.onboard_host_description"),
        (true, false) => tr!("pointer.onboard_host_unmapped_description"),
        (false, true) => tr!("pointer.onboard_profile_description"),
        (false, false) => tr!("pointer.onboard_profile_unmapped_description"),
    };
    let openlogi = (
        OnboardMemory::Off,
        tr!("pointer.onboard_openlogi").to_string(),
    );
    Some(
        PanelCard::new(
            tr!("pointer.onboard_memory"),
            Icon::empty().path("action-icons/mouse.svg"),
            v_flex().gap_4().child(setting_row(
                tr!("pointer.onboard_active"),
                memory_description,
                onboard_memory_control(
                    memory,
                    std::iter::once(openlogi).chain(profiles).collect(),
                    cx,
                ),
                pal,
            )),
        )
        .fill(),
    )
}

fn setting_row(
    title: impl Into<SharedString>,
    description: impl Into<SharedString>,
    control: impl IntoElement,
    pal: Palette,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(
            v_flex()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(title.into()),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(description.into()),
                ),
        )
        .child(control)
}

fn onboard_memory_control(
    selected: Option<OnboardMemory>,
    choices: Vec<(OnboardMemory, String)>,
    cx: &gpui::App,
) -> impl IntoElement {
    let values: Vec<OnboardMemory> = choices.iter().map(|(value, _)| *value).collect();
    ButtonGroup::new("onboard-memory")
        .w_full()
        .outline()
        .children(
            choices
                .into_iter()
                .enumerate()
                .map(|(index, (value, label))| {
                    Button::new(("onboard-memory", index))
                        .flex_1()
                        .label(label)
                        .selected(selected == Some(value))
                        .selected_segment(selected == Some(value), cx)
                }),
        )
        .on_click(move |indices, _window, cx| {
            if let Some(value) = indices.first().and_then(|i| values.get(*i)) {
                AppState::apply(cx, |state| state.commit_onboard_memory(*value));
                AppState::refresh_onboard_later(cx);
            }
        })
}

fn pointer_grid_card(card: impl IntoElement) -> impl IntoElement {
    // At 100%, two cards plus one 16 px gap fit exactly inside the 720 px
    // window minimum after this tab's 20 px side insets, while still leaving a
    // usable slider: 332·2 + 16 + 20·2 = 720. In rems, the whole relationship
    // scales together.
    div()
        .min_w(POINTER_CARD_MIN_W)
        .flex_1()
        .h_full()
        .child(card)
}

/// What the scrolling card shows for the selected device — `Default` is the
/// no-device (or unreadable-state) blank.
#[derive(Default)]
struct ScrollingFacts {
    /// The persisted inversion setting. Independent of
    /// `inversion_supported` — a configured inversion on a link without
    /// support still renders, checked and disabled — so these are two named
    /// fields, not a sum type.
    inverted: bool,
    /// Whether the current link reports HID++ inversion support — native or
    /// software (see `inversion_is_software`).
    inversion_supported: bool,
    /// Whether `inversion_supported` is true only because OpenLogi reverses
    /// the wheel itself as it captures it (the device's own firmware has no
    /// invert bit). Meaningless when `inversion_supported` is false.
    inversion_is_software: bool,
    resolution: Option<openlogi_core::config::ScrollResolution>,
    hires: HiresWheel,
}

/// Where the device offers hi-res wheel control.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum HiresWheel {
    /// On the current link.
    Here,
    /// Only on another of its links.
    Elsewhere,
    /// Nowhere.
    #[default]
    Nowhere,
}

/// Explains the scrolling card's inversion toggle for the three cases a
/// device can be in — and the middle one has to say so: a device whose
/// firmware has no invert bit is reversed by OpenLogi's own capture layer,
/// which is a different guarantee from the device doing it itself.
fn inversion_description(supported: bool, is_software: bool) -> gpui::SharedString {
    match (supported, is_software) {
        (false, _) => tr!("pointer.scroll_inversion_unsupported"),
        (true, false) => tr!("pointer.scroll_direction_description"),
        (true, true) => tr!("pointer.scroll_direction_software_description"),
    }
}

/// Scrolling card: per-device inversion, wheel-resolution and smooth-wheel controls.
/// Pure config — no hardware read — so it is a plain settings block rather than
/// an `Entity` panel like DPI / SmartShift.
fn scrolling_card(pal: Palette, cx: &mut Context<AppView>) -> impl IntoElement {
    let ScrollingFacts {
        inverted,
        inversion_supported,
        inversion_is_software,
        resolution,
        hires,
    } = AppState::try_read(cx).map_or_else(ScrollingFacts::default, |state| ScrollingFacts {
        inverted: state.current_invert_scroll(),
        inversion_supported: state.current_scroll_inversion_available(),
        inversion_is_software: state.current_scroll_inversion_is_software(),
        resolution: state.current_scroll_resolution(),
        hires: if state.current_hires_wheel_supported() {
            HiresWheel::Here
        } else if state.hires_wheel_supported_on_another_link() {
            HiresWheel::Elsewhere
        } else {
            HiresWheel::Nowhere
        },
    });
    let smooth_wheel = AppState::try_read(cx).is_some_and(AppState::current_smooth_wheel);
    let inversion_description = inversion_description(inversion_supported, inversion_is_software);
    let inversion_row = h_flex()
        .justify_between()
        .items_center()
        .gap_4()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("pointer.invert_scroll_direction")),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(inversion_description),
                ),
        )
        .child(
            Toggle::new("invert-scroll-toggle")
                .selected(inverted)
                .disabled(!inversion_supported)
                .accessibility_label(tr!("pointer.invert_scroll_direction"))
                .label((!inversion_supported).then(|| tr!("common.unavailable")))
                .on_change(|inverted, _window, cx| {
                    AppState::apply(cx, |state| state.commit_invert_scroll(*inverted));
                }),
        );
    let resolution_description = match hires {
        HiresWheel::Here => match resolution {
            None => tr!("pointer.wheel_resolution_device_default_description"),
            Some(ScrollResolution::Low) => tr!("pointer.scrolls_once_per_physical_ratchet_step"),
            Some(ScrollResolution::High) => {
                tr!("pointer.high_resolution_scrolling_description")
            }
        },
        HiresWheel::Elsewhere => {
            tr!("pointer.wheel_resolution_other_connection")
        }
        HiresWheel::Nowhere => tr!("pointer.wheel_resolution_unsupported"),
    };
    let resolution_row = v_flex()
        .gap_2()
        .child(
            v_flex()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("pointer.wheel_resolution")),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(resolution_description),
                ),
        )
        .child(wheel_resolution_control(
            resolution,
            hires == HiresWheel::Here,
            cx,
        ));
    PanelCard::new(
        tr!("pointer.scrolling"),
        Icon::empty().path("action-icons/mouse.svg"),
        v_flex()
            .gap_4()
            .child(inversion_row)
            .child(resolution_row)
            .child(smooth_wheel_row(pal, smooth_wheel, hires)),
    )
}

/// The scrolling card's smooth-wheel switch. It follows the wheel-resolution
/// control's reasons for being unavailable, since both need `0x2121` on this
/// link. A smooth wheel that is already on stays switchable, so a setting made
/// on another link can always be turned off from here. With Glide on free
/// spin on, turning it off asks to turn both off.
fn smooth_wheel_row(pal: Palette, smooth_wheel: bool, hires: HiresWheel) -> impl IntoElement {
    let available = hires == HiresWheel::Here || smooth_wheel;
    toggle_row(
        "smooth-wheel-row",
        pal,
        tr!("pointer.smooth_wheel"),
        smooth_wheel_caption(hires),
        Toggle::new("smooth-wheel-toggle")
            .selected(smooth_wheel)
            .disabled(!available)
            .label((!available).then(|| tr!("common.unavailable")))
            .on_change(|enabled, window, cx| {
                let gliding = AppState::try_read(cx)
                    .is_some_and(|state| state.current_momentum_scrolling().enabled);
                if !*enabled && gliding {
                    confirm_turning_off_with_smooth_wheel(window, cx);
                } else {
                    AppState::apply(cx, |state| state.commit_smooth_wheel(*enabled));
                }
            }),
    )
}

/// The smooth-wheel row's caption: what the switch does when this link has
/// `0x2121`, otherwise why it can't be turned on here.
fn smooth_wheel_caption(hires: HiresWheel) -> gpui::SharedString {
    match hires {
        HiresWheel::Here => tr!("pointer.smooth_wheel_description"),
        HiresWheel::Elsewhere => tr!("pointer.smooth_wheel_other_connection"),
        HiresWheel::Nowhere => tr!("pointer.smooth_wheel_unsupported"),
    }
}

fn wheel_resolution_control(
    selected: Option<ScrollResolution>,
    enabled: bool,
    cx: &gpui::App,
) -> impl IntoElement {
    let values = [
        None,
        Some(ScrollResolution::Low),
        Some(ScrollResolution::High),
    ];
    ButtonGroup::new("wheel-resolution")
        .w_full()
        .outline()
        .disabled(!enabled)
        .child(
            Button::new("wheel-resolution-default")
                .flex_1()
                .label(tr!("pointer.device_default"))
                .selected(selected.is_none())
                .selected_segment(enabled && selected.is_none(), cx),
        )
        .child(
            Button::new("wheel-resolution-low")
                .flex_1()
                .label(tr!("pointer.standard"))
                .selected(selected == Some(ScrollResolution::Low))
                .selected_segment(enabled && selected == Some(ScrollResolution::Low), cx),
        )
        .child(
            Button::new("wheel-resolution-high")
                .flex_1()
                .label(tr!("pointer.high_resolution"))
                .selected(selected == Some(ScrollResolution::High))
                .selected_segment(enabled && selected == Some(ScrollResolution::High), cx),
        )
        .on_click(move |indices, _window, cx| {
            let Some(value) = indices.first().and_then(|index| values.get(*index)) else {
                return;
            };
            AppState::apply(cx, |state| state.commit_scroll_resolution(*value));
        })
}

/// Audio tab: the headset's sidetone in one untitled card — the rail already
/// names the page "Audio", as with Lighting.
fn audio_tab(audio_panel: &gpui::Entity<AudioPanel>) -> impl IntoElement {
    tab_body(
        DetailTab::Audio,
        ContentWidth::Small,
        PanelCard::new(
            SharedString::default(),
            Icon::empty().path(AUDIO_ICON),
            audio_panel.clone().into_any_element(),
        ),
    )
}

/// Equalizer tab: the headset's ten EQ bands in one untitled card — the
/// rail already names the page "Equalizer". Shown when the device reports
/// an EQ capability — see [`DetailTab::tabs_for`]. Wider than a typical
/// single-panel page ([`ContentWidth::Small`]): ten parallel fader columns
/// read as a mixing console, not a settings list, and want the room.
fn eq_tab(eq_panel: &gpui::Entity<EqPanel>) -> impl IntoElement {
    tab_body(
        DetailTab::Equalizer,
        ContentWidth::Large,
        PanelCard::new(
            SharedString::default(),
            Icon::empty().path(AUDIO_ICON),
            eq_panel.clone().into_any_element(),
        ),
    )
}

/// Lighting tab: the RGB controls (swatches, on/off, brightness) in an
/// untitled card — the rail already names the page "Lighting", so a card
/// title would only repeat it. Shown when the device reports a lighting
/// capability — see [`DetailTab::tabs_for`].
fn lighting_tab(lighting_panel: &gpui::Entity<LightingPanel>) -> impl IntoElement {
    tab_body(
        DetailTab::Lighting,
        ContentWidth::Small,
        PanelCard::new(
            SharedString::default(),
            Icon::new(IconName::Palette),
            lighting_panel.clone().into_any_element(),
        ),
    )
}

/// Camera tab: the live webcam preview over the lens controls that frame it,
/// beside the presets and the controls that shape its light and colour. Side by side at the default window width so every
/// control is visible without scrolling; the columns wrap to a stack when the
/// window is too narrow. The preview drives the capture session via
/// [`CameraPreview::set_target`] (called from `AppView`'s [`Render::render`](gpui::Render::render));
/// the controls panel reads/writes UVC settings directly on the device.
fn camera_tab(
    camera_preview: &gpui::Entity<CameraPreview>,
    camera_presets: &gpui::Entity<CameraPanelPart>,
    camera_lens: &gpui::Entity<CameraPanelPart>,
    camera_controls: &gpui::Entity<CameraControlsPanel>,
    cx: &gpui::App,
) -> impl IntoElement {
    let pal = theme::palette(cx);
    v_flex()
        .flex_1()
        .w_full()
        .min_h_0()
        .child(camera_presets.clone())
        .child(tab_body(
            DetailTab::Camera,
            ContentWidth::DoubleExtraLarge,
            h_flex()
                .w_full()
                .flex_wrap()
                .justify_center()
                .items_start()
                .gap_6()
                .child(
                    v_flex()
                        .w(PREVIEW_W)
                        .flex_shrink_0()
                        .gap_6()
                        .child(
                            v_flex()
                                .w_full()
                                .gap_2()
                                .child(section_label(tr!("camera.camera"), pal).px_4())
                                .child(camera_preview.clone()),
                        )
                        .child(camera_lens.clone()),
                )
                .child(
                    div()
                        .w(PREVIEW_W)
                        .flex_shrink_0()
                        .child(camera_controls.clone()),
                ),
        ))
}

/// Standalone-light controls in a separate panel from HID++ keyboard RGB. The
/// controls card is untitled for the same reason as [`lighting_tab`]'s.
fn light_tab(
    light_panel: &gpui::Entity<LightPanel>,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    let pal = theme::palette(cx);
    let (asset, online, enabled, settings) = AppState::try_read(cx).map_or_else(
        || {
            (
                None,
                false,
                false,
                openlogi_core::config::LightSettings::default(),
            )
        },
        |state| {
            let record = state.current_record();
            (
                record.and_then(|record| record.asset.as_ref()),
                record.is_some_and(DeviceRecord::is_online),
                state.light_enabled(),
                state.light(),
            )
        },
    );
    tab_body(
        DetailTab::Light,
        ContentWidth::ExtraLarge,
        h_flex()
            .w_full()
            .gap_4()
            .flex_wrap()
            .items_start()
            .child(light_visual::detail(
                asset,
                light_visual::LightView { online, enabled },
                settings,
                pal,
            ))
            .child(
                div()
                    .w(LIGHT_CONTROLS_W)
                    .min_w(LIGHT_CONTROLS_MIN_W)
                    .child(PanelCard::new(
                        SharedString::default(),
                        Icon::new(IconName::Sun),
                        light_panel.clone().into_any_element(),
                    )),
            ),
    )
}

/// Device tab: device details and configuration cards stacked.
fn device_tab(
    disable_keys_panel: &gpui::Entity<DisableKeysPanel>,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    let pal = theme::palette(cx);
    let keyboard = AppState::try_read(cx)
        .and_then(AppState::current_record)
        .is_some_and(|record| record.kind == DeviceKind::Keyboard);
    let host_switch_keyboard = AppState::try_read(cx)
        .and_then(AppState::current_record)
        .is_some_and(DeviceRecord::is_host_switch_keyboard);
    let show_disable_keys = AppState::try_read(cx)
        .and_then(AppState::current_record)
        .and_then(|record| record.capabilities)
        .is_some_and(|capabilities| capabilities.disable_keys);
    tab_body(
        DetailTab::Device,
        ContentWidth::Small,
        v_flex()
            .w_full()
            .gap_3()
            .child(device_details_card(pal, cx))
            .when(keyboard, |column| column.child(keyboard_card(pal, cx)))
            .children(backlight::backlight_card(
                backlight::BacklightFacts::current(cx),
                pal,
            ))
            .children(easy_switch::easy_switch_card(
                easy_switch::EasySwitchFacts::current(cx),
                pal,
            ))
            .when(host_switch_keyboard, |column| {
                column.child(PanelCard::new(
                    tr!("device.switch_together"),
                    Icon::empty().path("action-icons/refresh-cw.svg"),
                    crate::features::keyboard::host_switch::target_table(cx),
                ))
            })
            .child(configuration_card(pal, cx))
            .children(show_disable_keys.then(|| disable_keys_panel.clone())),
    )
}

/// What the keyboard card knows: whether the keyboard has an Fn-lock control
/// and which state to show (the keyboard's own reading once it lands, else the
/// persisted preference — see `AppState::current_fn_lock_shown`), and whether
/// its key layout can be kept on the host OS and is.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent facts the card renders, not a state machine"
)]
struct KeyboardFacts {
    fn_lock_supported: bool,
    fn_lock: bool,
    os_layout_supported: bool,
    keep_os_layout: bool,
}

/// Keyboard card: the Fn-lock and keep-OS-layout toggles. Fn lock is written
/// to `config.toml` and pushed to the keyboard by the agent; the state shown
/// is the keyboard's own reading once it lands, so a change made on the
/// keyboard (Fn+Esc) is visible too. Keep OS layout is an agent setting: the
/// agent sets the host OS's layout and restores it after a layout shortcut.
fn keyboard_card(pal: Palette, cx: &mut Context<AppView>) -> impl IntoElement {
    let facts = AppState::try_read(cx).map_or_else(KeyboardFacts::default, |state| KeyboardFacts {
        fn_lock_supported: state.current_fn_lock_supported(),
        fn_lock: state.current_fn_lock_shown(),
        os_layout_supported: state.current_os_layout_supported(),
        keep_os_layout: state.current_keep_os_layout(),
    });
    let fn_lock_description = if facts.fn_lock_supported {
        tr!("device.fn_lock_description")
    } else {
        tr!("device.fn_lock_unsupported")
    };
    let fn_lock_row = toggle_row(
        "fn-lock-row",
        pal,
        tr!("device.fn_lock"),
        fn_lock_description,
        Toggle::new("fn-lock-toggle")
            .selected(facts.fn_lock)
            .disabled(!facts.fn_lock_supported)
            .label((!facts.fn_lock_supported).then(|| tr!("common.unavailable")))
            .on_change(|fn_lock, _window, cx| {
                AppState::apply(cx, |state| state.commit_fn_lock(*fn_lock));
            }),
    );
    let os_layout_description = if facts.os_layout_supported {
        tr!("device.keep_os_layout_description")
    } else {
        tr!("device.keep_os_layout_unsupported")
    };
    let os_layout_row = toggle_row(
        "keep-os-layout-row",
        pal,
        tr!("device.keep_os_layout"),
        os_layout_description,
        Toggle::new("keep-os-layout-toggle")
            .selected(facts.os_layout_supported && facts.keep_os_layout)
            .disabled(!facts.os_layout_supported)
            .label((!facts.os_layout_supported).then(|| tr!("common.unavailable")))
            .on_change(|keep, _window, cx| {
                AppState::apply(cx, |state| state.commit_keep_os_layout(*keep));
            }),
    );
    PanelCard::new(
        tr!("device.keys"),
        Icon::empty().path("action-icons/keyboard.svg"),
        v_flex().gap_4().child(fn_lock_row).child(os_layout_row),
    )
}

fn device_details_card(pal: Palette, cx: &mut Context<AppView>) -> impl IntoElement {
    let content = AppState::try_read(cx)
        .and_then(AppState::current_record)
        .cloned()
        .map_or_else(
            || {
                div()
                    .text_body()
                    .text_color(pal.text_muted)
                    .child(tr!("device.no_active_device"))
                    .into_any_element()
            },
            |record| {
                v_flex()
                    .gap_3()
                    .child(device_summary(
                        &record.display_name,
                        &record.model_name,
                        record.kind,
                        record.is_online(),
                        pal,
                    ))
                    .when_some(record.battery.as_ref(), |this, battery| {
                        this.child(BatteryIndicator::summary(battery))
                    })
                    .child(device_description_list(record, pal))
                    .into_any_element()
            },
        );

    PanelCard::new(
        tr!("device.device_details"),
        Icon::new(IconName::Info),
        content,
    )
}

fn configuration_card(pal: Palette, cx: &mut Context<AppView>) -> impl IntoElement {
    let device_enabled = AppState::try_read(cx)
        .and_then(|state| {
            state
                .current_record()
                .map(|r| state.device_enabled(&r.config_key))
        })
        .unwrap_or(true);
    let (binding_count, gesture_count, preset_count, app_profile) = AppState::try_read(cx)
        .map_or_else(
            || (0, 0, 0, tr!("profiles.default_profile").to_string()),
            |state| {
                (
                    state.button_bindings().len(),
                    // Device-level, not scope-level: this card describes the
                    // device, and a per-app profile holds no gestures at all.
                    state.device_gesture_binding_count(),
                    state.dpi_presets().len(),
                    state.active_profile_name().map_or_else(
                        || tr!("profiles.default_profile").to_string(),
                        str::to_owned,
                    ),
                )
            },
        );

    let content = v_flex()
        .gap_3()
        .child(device_enabled_row(device_enabled, pal))
        .child(detail_list(
            [
                (tr!("profiles.active_profile"), app_profile),
                (tr!("profiles.button_bindings"), binding_count.to_string()),
                (tr!("profiles.gesture_bindings"), gesture_count.to_string()),
                (tr!("pointer.dpi_presets"), preset_count.to_string()),
            ],
            pal,
        ))
        .child(
            h_flex()
                .gap_2()
                .pt_1()
                .child(sidebar_action(
                    "right-panel-settings",
                    IconName::Settings,
                    tr!("app.settings"),
                    |_event, _window, cx| crate::windows::settings::open(cx),
                ))
                .child(sidebar_action(
                    "right-panel-config-folder",
                    IconName::Folder,
                    tr!("profiles.config_folder"),
                    |_event, _window, cx| open_config_folder(cx),
                )),
        );

    PanelCard::new(
        tr!("device.configuration"),
        Icon::new(IconName::Folder),
        content,
    )
}

/// "Manage this device": the device-wide switch, labelled On/Off like every
/// other setting toggle.
fn device_enabled_row(device_enabled: bool, pal: Palette) -> impl IntoElement {
    toggle_row(
        "device-enabled-row",
        pal,
        tr!("device.manage_this_device"),
        tr!("actions.native_controls_when_disabled"),
        Toggle::new("device-enabled")
            .selected(device_enabled)
            .on_change(|enabled, _window, cx| {
                let enabled = *enabled;
                AppState::apply(cx, |state| {
                    state
                        .current_record()
                        .map(DeviceRecord::device_key)
                        .map_or_else(StateEvents::none, |key| {
                            state.commit_device_enabled(&key, enabled)
                        })
                });
            }),
    )
}

fn device_summary(
    name: &str,
    model_name: &str,
    kind: DeviceKind,
    online: bool,
    pal: Palette,
) -> impl IntoElement {
    let subtitle = if name == model_name {
        kind_label(kind)
    } else {
        format!("{model_name} · {}", kind_label(kind))
    };
    h_flex()
        .justify_between()
        .gap_3()
        .child(
            v_flex()
                .gap_1()
                .flex_1()
                .min_w_0()
                .child(div().text_subheading().child(name.to_string()))
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(subtitle),
                ),
        )
        .child(status_badge(online, pal))
}

fn device_description_list(record: DeviceRecord, pal: Palette) -> impl IntoElement {
    // Cameras are plain UVC over the cable — no HID++ route, and their slot is
    // a synthetic 0 that would only mislead next to real receiver slots.
    let is_camera = matches!(record.kind, DeviceKind::Camera);
    let connection = if is_camera {
        tr!("device.usb").to_string()
    } else {
        connection_summary(&record)
    };
    let mut rows = vec![
        (tr!("device.connection"), connection),
        (tr!("device.device_key"), elided_key(&record.config_key)),
    ];
    if let Some(serial) = record.serial_number {
        rows.push((tr!("device.serial"), serial));
    }
    detail_list(rows, pal)
}

/// The Device tab's label/value lists. Label and value share the body size,
/// so each row reads on one baseline; the muted label carries the hierarchy.
/// The label column is in rems: a fixed 100 px cut "Geräteschlüssel" and
/// longer translations into their values (#1856), and rems keep them intact
/// as the interface scale grows.
fn detail_list(
    rows: impl IntoIterator<Item = (SharedString, String)>,
    pal: Palette,
) -> impl IntoElement {
    DescriptionList::new()
        .columns(1)
        .label_width(rems(12.))
        .bordered(false)
        .children(rows.into_iter().map(|(label, value)| {
            DescriptionItem::new(
                div()
                    .text_body()
                    .text_color(pal.text_muted)
                    .child(label)
                    .into_any_element(),
            )
            .value(
                div()
                    .text_body()
                    .text_color(pal.text_primary)
                    .child(value)
                    .into_any_element(),
            )
        }))
}

/// Show long machine keys (a camera's config key embeds the OS device path)
/// as head…tail instead of wrapping the details card; short HID++ keys pass
/// through whole. The full key stays in the config file for copying.
fn elided_key(key: &str) -> String {
    const HEAD: usize = 40;
    const TAIL: usize = 8;
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= HEAD + TAIL + 1 {
        return key.to_string();
    }
    let head: String = chars[..HEAD].iter().collect();
    let tail: String = chars[chars.len() - TAIL..].iter().collect();
    format!("{head}…{tail}")
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, IntoElement, ParentElement as _, Render, ScrollDelta, ScrollEvent, Styled as _,
        TestAppContext, Window, div, point, px, size,
    };

    use gpui::{AppContext as _, Modifiers, VisualTestContext};
    use gpui_kit::component::WindowExt;
    use openlogi_core::config::{Config, MomentumScrolling};

    use super::{
        HiresWheel, device_enabled_row, elided_key, smooth_wheel_caption, smooth_wheel_row,
    };
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::{KNOWN_MOUSE_KEY, direct_inventory};
    use crate::state::{AppState, Sources};
    use crate::ui::theme;

    /// The camera page, as the window root: presets, preview, and every control.
    struct CameraPage {
        preview: gpui::Entity<crate::features::camera::preview::CameraPreview>,
        presets: gpui::Entity<crate::features::camera::controls::CameraPanelPart>,
        lens: gpui::Entity<crate::features::camera::controls::CameraPanelPart>,
        controls: gpui::Entity<crate::features::camera::controls::CameraControlsPanel>,
    }

    impl Render for CameraPage {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            theme::apply_ui_scale(window, cx);
            gpui_kit::component::v_flex()
                .size_full()
                .child(super::camera_tab(
                    &self.preview,
                    &self.presets,
                    &self.lens,
                    &self.controls,
                    cx,
                ))
        }
    }

    /// The main window's minimum size. At 125% the two camera columns wrap, so
    /// the last control starts below the fold and has to be scrolled into view.
    const MIN_WINDOW: gpui::Size<gpui::Pixels> = size(px(720.), px(680.));

    #[gpui::test]
    fn the_camera_page_scrolls_to_its_last_control_in_the_minimum_window(cx: &mut TestAppContext) {
        use openlogi_camera::Camera;
        use openlogi_core::config::{CameraControls, UiScale};

        use crate::features::camera::controls::{CameraControlsPanel, CameraPanelPart};
        use crate::features::camera::preview::CameraPreview;

        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        cx.update(gpui_kit::init);
        let camera = Camera {
            name: "Logitech BRIO".into(),
            unique_id: "0x1123000046d0893".into(),
            serial_number: None,
            vendor_id: 0x046d,
            product_id: 0x0893,
            max_resolution: None,
            max_fps: None,
        };
        let key = camera.config_key();
        cx.update(|cx| {
            let resolver = AssetResolver::new();
            let (commands, _sent) = tokio::sync::mpsc::unbounded_channel();
            let mut config = Config::ephemeral();
            config.app_settings.ui_scale = UiScale::ExtraLarge;
            let state = cx.new(|_| {
                let mut state = AppState::new(Sources {
                    cameras: std::slice::from_ref(&camera),
                    ..Sources::in_memory(config, &resolver, commands)
                });
                let _ = state.select_device(0);
                state
            });
            AppState::set_global(state, cx);
            // Enough saved presets to fill a narrow window if their bar cannot
            // shrink. The bar has to scroll instead of hiding the controls.
            for index in 0..80 {
                AppState::apply(cx, |state| {
                    state.save_camera_profile(
                        &key,
                        &format!("Conference lighting {index:02}"),
                        CameraControls::default(),
                    )
                });
            }
        });
        let (_view, cx) = cx.add_window_view(|_window, cx| {
            let controls = cx.new(|cx| CameraControlsPanel::reporting(reported_camera(), cx));
            CameraPage {
                presets: cx.new(|cx| CameraPanelPart::presets(controls.clone(), cx)),
                lens: cx.new(|cx| CameraPanelPart::lens(controls.clone(), cx)),
                preview: cx.new(CameraPreview::new),
                controls,
            }
        });
        cx.simulate_resize(MIN_WINDOW);
        draw(cx);
        cx.run_until_parked();
        draw(cx);

        let last = "camera-control-row-14";
        let before = cx.debug_bounds(last).expect("the last control renders");
        let body_before = cx.debug_bounds("detail-tab-body");
        assert!(
            before.bottom() > MIN_WINDOW.height,
            "the last control starts on screen, so scrolling proves nothing: {before:?} body {body_before:?}"
        );
        scroll_camera_page(cx);
        let after = cx
            .debug_bounds(last)
            .expect("the last control stays rendered");
        let body_after = cx.debug_bounds("detail-tab-body");
        assert!(
            after.top() >= px(0.) && after.bottom() <= MIN_WINDOW.height + px(1.),
            "scrolling the camera page did not reach the last control: {after:?} from {before:?} body {body_before:?} -> {body_after:?}"
        );
    }

    fn reported_camera() -> openlogi_camera::CameraState {
        use openlogi_camera::{CameraControl, CameraState, ControlRange};
        let range = ControlRange {
            min: 0,
            max: 255,
            default: 128,
            current: 40,
            value_mask: None,
        };
        CameraState {
            controls: CameraControl::ALL
                .into_iter()
                .map(|control| (control, range))
                .collect(),
            autos: Vec::new(),
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn scroll_camera_page(cx: &mut VisualTestContext) {
        for _ in 0..2 {
            let body = cx
                .debug_bounds("detail-tab-body")
                .expect("the camera page scrolls");
            // A point inside the window, on the scrolling body. The body's
            // center can sit past the window once the columns have wrapped.
            cx.simulate_event(ScrollEvent {
                position: point(body.left() + px(8.), px(300.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                ..Default::default()
            });
            draw(cx);
        }
    }

    /// The Equalizer tab beside the rail, laid out as the main window does.
    struct EqPage {
        panel: gpui::Entity<crate::features::eq::EqPanel>,
    }

    impl Render for EqPage {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            theme::apply_ui_scale(window, cx);
            gpui_kit::component::h_flex()
                .size_full()
                .child(div().w(px(super::DETAIL_RAIL_W)).flex_shrink_0())
                .child(super::eq_tab(&self.panel))
        }
    }

    /// Open the Equalizer tab for a selected PRO X3 at `scale`, returning the
    /// commands the panel sends the agent.
    fn eq_page(
        scale: openlogi_core::config::UiScale,
        window: gpui::Size<gpui::Pixels>,
        cx: &mut TestAppContext,
    ) -> (
        tokio::sync::mpsc::UnboundedReceiver<crate::services::ipc::Command>,
        &mut VisualTestContext,
    ) {
        use openlogi_core::device::{
            DeviceKind, HeadsetCapabilities, RawDeviceAddress, StandaloneDevice,
        };
        rust_i18n::set_locale("en");
        cx.update(gpui_kit::init);
        let headset = StandaloneDevice {
            address: RawDeviceAddress {
                vendor_id: 0x046d,
                product_id: 0x0b45,
                usage_page: 0xffa0,
                usage_id: 0x0001,
                identity: "serial:eq-page".into(),
            },
            display_name: "G PRO X3 LIGHTSPEED Gaming Headset".into(),
            manufacturer: Some("Logitech".into()),
            serial_number: Some("eq-page".into()),
            unit_id: [0; 4],
            kind: DeviceKind::Headset,
            online: true,
            capabilities: None,
            light_capabilities: None,
            headset_capabilities: Some(HeadsetCapabilities {
                eq: true,
                ..HeadsetCapabilities::default()
            }),
            battery: None,
            mic_mute_status: None,
            hardware_version: None,
            driver_id: "logitech-gaming-headset".into(),
            registry_model_id: Some("0b45".into()),
        };
        let receiver = cx.update(|cx| {
            let resolver = AssetResolver::new();
            let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut config = Config::ephemeral();
            config.app_settings.ui_scale = scale;
            let state = cx.new(|_| {
                AppState::new(Sources {
                    standalone: std::slice::from_ref(&headset),
                    ..Sources::in_memory(config, &resolver, commands)
                })
            });
            AppState::set_global(state, cx);
            receiver
        });
        let (_view, cx) = cx.add_window_view(|_window, cx| EqPage {
            panel: cx.new(crate::features::eq::EqPanel::new),
        });
        cx.simulate_resize(window);
        draw(cx);
        cx.run_until_parked();
        draw(cx);
        (receiver, cx)
    }

    /// Each band fader's debug selector, as `fader_column` names it.
    const EQ_BANDS: [&str; 10] = [
        "eq-band-0",
        "eq-band-1",
        "eq-band-2",
        "eq-band-3",
        "eq-band-4",
        "eq-band-5",
        "eq-band-6",
        "eq-band-7",
        "eq-band-8",
        "eq-band-9",
    ];

    fn band(index: usize, cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
        cx.debug_bounds(EQ_BANDS[index])
            .expect("every band's fader renders")
    }

    /// At the main window's minimum size and the largest interface scale the
    /// card is far narrower than ten readable fader columns. The card stays
    /// inside the window, its description wraps, and the strip scrolls
    /// sideways, so the last band — off screen at first — can be reached.
    #[gpui::test]
    fn every_eq_band_is_reachable_in_the_minimum_window_at_125_percent(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (_commands, cx) = eq_page(openlogi_core::config::UiScale::ExtraLarge, MIN_WINDOW, cx);

        // The card's content box: what of the strip can be seen.
        let view = cx.debug_bounds("eq-panel").expect("the panel renders");
        let description = cx
            .debug_bounds("eq-description")
            .expect("the description renders");
        assert!(
            description.right() <= view.right(),
            "the description {description:?} must wrap inside the card {view:?}"
        );
        assert!(
            view.right() <= MIN_WINDOW.width,
            "the card {view:?} must end inside the window"
        );
        let first = band(0, cx);
        assert!(
            first.left() >= view.left() && first.right() <= view.right(),
            "the first band {first:?} starts in view of {view:?}"
        );
        let last = band(9, cx);
        assert!(
            last.right() > view.right(),
            "the last band {last:?} starts out of view, so scrolling proves nothing"
        );

        cx.simulate_event(ScrollEvent {
            position: point(view.left() + px(8.), last.center().y),
            delta: ScrollDelta::Pixels(point(px(-4000.), px(0.))),
            ..Default::default()
        });
        draw(cx);
        let last = band(9, cx);
        assert!(
            last.left() >= view.left() && last.right() <= view.right() + px(1.),
            "scrolling the strip did not reach the last band: {last:?} in {view:?}"
        );
        for index in 0..10 {
            let fader = band(index, cx);
            assert!(
                fader.size.width > px(0.) && fader.size.height > px(0.),
                "band {index} has room to drag: {fader:?}"
            );
        }
    }

    /// Band 6's pushed curves while the pointer presses at `press`, travels
    /// to `release` in drawn steps, and lets go. A drag starts on the first
    /// pressed move and follows the pointer from the next frame, as a real
    /// one does.
    fn drag_band(
        press: gpui::Point<gpui::Pixels>,
        release: gpui::Point<gpui::Pixels>,
        commands: &mut tokio::sync::mpsc::UnboundedReceiver<crate::services::ipc::Command>,
        cx: &mut VisualTestContext,
    ) -> Vec<openlogi_core::hid::EqBands> {
        use gpui::MouseButton;

        while commands.try_recv().is_ok() {}
        cx.simulate_mouse_move(press, None, Modifiers::none());
        cx.simulate_mouse_down(press, MouseButton::Left, Modifiers::none());
        if release != press {
            for step in 1..=4u8 {
                let share = f32::from(step) / 4.;
                let at = point(release.x, press.y + (release.y - press.y) * share);
                cx.simulate_mouse_move(at, Some(MouseButton::Left), Modifiers::none());
                draw(cx);
            }
        }
        cx.simulate_mouse_up(release, MouseButton::Left, Modifiers::none());
        cx.run_until_parked();
        std::iter::from_fn(|| commands.try_recv().ok())
            .filter_map(|command| match command {
                crate::services::ipc::Command::SetEq(write) => Some(write.eq),
                _ => None,
            })
            .collect()
    }

    /// A band's track spans its whole column: a press a quarter of the way
    /// down lands on exactly +3 dB, halfway between flat and the top. A
    /// vertical `Slider` left at its own built-in height would sit in part
    /// of the column and put that press somewhere else.
    #[gpui::test]
    fn a_press_a_quarter_down_a_band_sets_plus_3_db(cx: &mut TestAppContext) {
        use openlogi_core::hid::{EqBands, EqGainSteps};

        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut commands, cx) = eq_page(
            openlogi_core::config::UiScale::Normal,
            size(px(1280.), px(820.)),
            cx,
        );
        let fader = band(6, cx);
        let press = point(fader.center().x, fader.top() + fader.size.height / 4.);
        let pushed = drag_band(press, press, &mut commands, cx);
        let plus_3_db = EqGainSteps::try_new(60).expect("+3 dB is in range");
        assert_eq!(pushed, [EqBands::default().with_band(6, plus_3_db)]);
    }

    /// The faders take real input: pressing a band's track above its thumb
    /// and dragging to the top boosts just that band, and the release sends
    /// the whole curve to the headset. The press alone would land near
    /// +3 dB, so a drag that never moved the thumb fails here.
    #[gpui::test]
    fn dragging_a_band_to_the_top_sends_the_boosted_curve(cx: &mut TestAppContext) {
        use openlogi_core::hid::{EqBands, EqGainSteps};

        let _locale = LOCALE_LOCK.lock().unwrap();
        let (mut commands, cx) = eq_page(
            openlogi_core::config::UiScale::Normal,
            size(px(1280.), px(820.)),
            cx,
        );
        let fader = band(6, cx);
        let press = point(fader.center().x, fader.top() + fader.size.height / 4.);
        let pushed = drag_band(press, point(press.x, fader.top()), &mut commands, cx);
        let expected = EqBands::default().with_band(6, EqGainSteps::MAX);
        assert_eq!(
            pushed.last(),
            Some(&expected),
            "the release sends band 6 at the top and every other band flat: {pushed:?}"
        );
        let shown = cx.read(|cx| AppState::try_read(cx).expect("state").eq());
        assert_eq!(shown, expected, "the page shows the curve it sent");
    }

    /// The workspace row: the rail beside a tab body whose card holds a
    /// caption long enough to wrap, as the Device tab's does.
    struct TabBodyBesideRailHost;

    impl Render for TabBodyBesideRailHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            gpui_kit::component::h_flex()
                .size_full()
                .child(div().w(px(super::DETAIL_RAIL_W)).flex_shrink_0())
                .child(super::tab_body(
                    super::DetailTab::Device,
                    super::ContentWidth::Small,
                    device_enabled_row(true, theme::palette(cx)),
                ))
        }
    }

    #[gpui::test]
    fn a_tab_body_ends_inside_a_narrow_window(cx: &mut TestAppContext) {
        // Without a zero minimum width the body took the whole row's width
        // and ran its right side, past the rail's width, out of the window.
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        cx.update(gpui_kit::init);
        let (_view, cx) = cx.add_window_view(|_, _| TabBodyBesideRailHost);
        // The main window's minimum width.
        let window_w = px(720.);
        cx.simulate_resize(size(window_w, px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let body = cx
            .debug_bounds("detail-tab-body")
            .expect("the tab body renders");
        let switch = cx
            .debug_bounds("device-enabled-row-control")
            .expect("the card renders its switch");
        assert!(
            body.right() <= window_w && switch.right() <= window_w,
            "body {body:?} and switch {switch:?} must end inside the {window_w:?} window"
        );
    }

    /// Hosts the row at a card-like width so a long caption has to wrap.
    struct DeviceEnabledRowHost;

    impl Render for DeviceEnabledRowHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(360.))
                .child(device_enabled_row(true, theme::palette(cx)))
        }
    }

    #[gpui::test]
    fn a_long_device_enabled_caption_keeps_the_switch_in_the_row(cx: &mut TestAppContext) {
        // French carries the longest `native_controls_when_disabled` caption.
        // Without a shrinkable caption column the switch is pushed past the
        // row's right edge, out of the Configuration card.
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("fr");
        cx.update(gpui_kit::init);
        let (_view, cx) = cx.add_window_view(|_, _| DeviceEnabledRowHost);
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let row = cx
            .debug_bounds("device-enabled-row")
            .expect("the row renders");
        let switch = cx
            .debug_bounds("device-enabled-row-control")
            .expect("the row renders its switch");
        assert!(
            row.size.width <= px(360.),
            "row {row:?} must fit its 360px host"
        );
        assert!(
            switch.left() >= row.left() && switch.right() <= row.right(),
            "switch {switch:?} must sit inside its row {row:?}"
        );
    }

    /// Hosts the smooth-wheel row at a card-like width for a device whose
    /// hi-res wheel sits where `hires` says.
    struct SmoothWheelRowHost {
        hires: HiresWheel,
    }

    impl Render for SmoothWheelRowHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let smooth_wheel = AppState::try_read(cx).is_some_and(AppState::current_smooth_wheel);
            div().w(px(360.)).child(smooth_wheel_row(
                theme::palette(cx),
                smooth_wheel,
                self.hires,
            ))
        }
    }

    /// Installs the known mouse over `config` — its link measuring `0x2121`
    /// when `link_hires` says so — and opens the smooth-wheel row for it as
    /// `hires` describes. Callers hold `LOCALE_LOCK`, so no other test
    /// reflows the row between a click's mouse-down and mouse-up.
    fn smooth_wheel_row_view(
        cx: &mut TestAppContext,
        hires: HiresWheel,
        link_hires: bool,
        config: Config,
    ) -> &mut VisualTestContext {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let resolver = AssetResolver::new();
            let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
            inventory.paired[0]
                .capabilities
                .as_mut()
                .expect("the fixture mouse has capabilities")
                .hires_wheel = link_hires;
            let state = cx.new(|_| {
                AppState::new(Sources {
                    inventories: &[inventory],
                    ..Sources::in_memory(config, &resolver, commands)
                })
            });
            AppState::set_global(state, cx);
        });
        // Rooted, so the row's confirmation dialog has somewhere to open.
        let (_view, cx) = cx.add_window_view(move |window, cx| {
            let host = cx.new(|_| SmoothWheelRowHost { hires });
            gpui_kit::component::Root::new(host, window, cx)
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx
    }

    fn click_switch(cx: &mut VisualTestContext) {
        let bounds = cx
            .debug_bounds("smooth-wheel-row-control")
            .expect("the row renders its switch");
        cx.simulate_click(bounds.center(), Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn smooth_wheel_on(cx: &mut VisualTestContext) -> bool {
        cx.update(|_, cx| {
            AppState::try_read(cx)
                .expect("state is installed")
                .current_smooth_wheel()
        })
    }

    #[gpui::test]
    fn the_smooth_wheel_switch_turns_the_setting_on_and_off(cx: &mut TestAppContext) {
        // Greek carries the longest caption; it must wrap rather than push the
        // switch out of the card.
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("el");
        let cx = smooth_wheel_row_view(cx, HiresWheel::Here, true, Config::ephemeral());
        let row = cx
            .debug_bounds("smooth-wheel-row")
            .expect("the row renders");
        let switch = cx
            .debug_bounds("smooth-wheel-row-control")
            .expect("the row renders its switch");
        assert!(row.size.width <= px(360.), "row {row:?} must fit its host");
        assert!(
            switch.left() >= row.left() && switch.right() <= row.right(),
            "switch {switch:?} must sit inside its row {row:?}"
        );
        assert!(!smooth_wheel_on(cx));
        click_switch(cx);
        assert!(smooth_wheel_on(cx));
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    /// The row itself refuses the click: the record still measures `0x2121`,
    /// so a switch drawn enabled by mistake would get past the state guard.
    #[gpui::test]
    fn an_unavailable_smooth_wheel_switch_changes_nothing(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let cx = smooth_wheel_row_view(cx, HiresWheel::Nowhere, true, Config::ephemeral());
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    /// Likewise when only another link of the device has `0x2121`.
    #[gpui::test]
    fn a_switch_whose_wheel_is_on_another_link_changes_nothing(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let cx = smooth_wheel_row_view(cx, HiresWheel::Elsewhere, true, Config::ephemeral());
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    #[gpui::test]
    fn a_smooth_wheel_set_on_another_link_can_be_turned_off_here(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let mut config = Config::ephemeral();
        config.set_smooth_wheel(KNOWN_MOUSE_KEY, true);
        let cx = smooth_wheel_row_view(cx, HiresWheel::Elsewhere, false, config);
        assert!(smooth_wheel_on(cx));
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    /// With the glide on, turning the smooth wheel off asks first instead of
    /// switching it off under the glide. What confirming does is
    /// `commit_glide_with_smooth_wheel`'s state test.
    #[gpui::test]
    fn turning_off_the_smooth_wheel_under_the_glide_asks_first(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let mut config = Config::ephemeral();
        config.set_smooth_wheel(KNOWN_MOUSE_KEY, true);
        config.set_device_momentum_scrolling(
            KNOWN_MOUSE_KEY,
            Some(MomentumScrolling {
                enabled: true,
                ..MomentumScrolling::default()
            }),
        );
        let cx = smooth_wheel_row_view(cx, HiresWheel::Here, true, config);
        let gliding = |cx: &mut VisualTestContext| {
            cx.update(|_, cx| {
                AppState::try_read(cx)
                    .expect("state is installed")
                    .current_momentum_scrolling()
                    .enabled
            })
        };

        click_switch(cx);
        assert!(cx.update(WindowExt::has_active_dialog), "it asks");
        assert!(smooth_wheel_on(cx) && gliding(cx), "asked, not changed");
    }

    #[test]
    fn the_smooth_wheel_caption_says_why_it_cannot_be_turned_on() {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        assert_eq!(
            smooth_wheel_caption(HiresWheel::Here),
            tr!("pointer.smooth_wheel_description")
        );
        assert_eq!(
            smooth_wheel_caption(HiresWheel::Elsewhere),
            tr!("pointer.smooth_wheel_other_connection")
        );
        assert_eq!(
            smooth_wheel_caption(HiresWheel::Nowhere),
            tr!("pointer.smooth_wheel_unsupported")
        );
    }

    #[test]
    fn short_hid_keys_pass_through_whole() {
        let key = "direct:046d:b023:unit:a393cae0";
        assert_eq!(elided_key(key), key);
    }

    #[test]
    fn long_camera_keys_show_head_and_tail() {
        let key = r"camera-\?\usb#vid_046d&pid_0893&mi_00#9&56d9c30&0&0000#{65e8773d-8f56-11d0-a3b9-00a0c9223196}\global";
        let shown = elided_key(key);
        assert!(shown.contains('…'));
        assert!(shown.starts_with(r"camera-\?\usb#vid_046d&pid_0893"));
        assert!(shown.ends_with(r"}\global"));
        assert!(shown.chars().count() < 55);
    }

    #[test]
    fn exactly_at_the_threshold_is_not_elided() {
        let key = "k".repeat(49);
        assert_eq!(elided_key(&key), key);
    }
}
