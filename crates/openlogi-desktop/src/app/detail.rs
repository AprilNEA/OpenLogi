//! The device-detail screen: the header (back + name + section tabs), and the
//! section bodies (Buttons, Keys, Pointer, Lighting, Camera, Device).

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, Rems, Role,
    SharedString, StatefulInteractiveElement as _, Styled, Window, div,
    prelude::FluentBuilder as _, px, rems,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonGroup},
    h_flex,
    scroll::ScrollableElement as _,
    tooltip::Tooltip,
    v_flex,
};
use openlogi_core::config::{OnboardMemory, ScrollResolution, WheelZoom, ZoomModifier};
use openlogi_core::device::DeviceKind;

use super::widgets::{Connectivity, agent_live, back_button, bar_action, status_badge, top_bar};
use super::{AppView, DetailTab};
use crate::features::action_ring::ActionRingPanel;
use crate::features::audio::{AUDIO_ICON, AudioPanel};
use crate::features::camera::controls::{CameraControlsPanel, CameraPanelPart};
use crate::features::camera::preview::{CameraPreview, PREVIEW_W};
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
use crate::state::{AppState, BindingLayer, ConfigKey, DeviceRecord, FnLockLoad, Load};
use crate::ui::battery::BatteryIndicator;
use crate::ui::components::{
    PanelCard, Toggle, divided_rows, setting_text, stacked_row, toggle_row,
};
use crate::ui::section::section_label;
use crate::ui::status::retry_line;
use crate::ui::theme::{
    self, ContentWidth, DETAIL_RAIL_W, Palette, PressableStyle as _, SCREEN_PAD,
    SelectableStyle as _, Typography as _,
};

mod backlight;
mod easy_switch;
mod overview;

/// The preview plus the card's padding and its 1 px border. The border stays
/// one pixel at every interface scale, so keep a little slack for it below 100 %.
const LIGHT_CONTROLS_W: Rems = rems(25.);
const LIGHT_CONTROLS_MIN_W: Rems = rems(22.5);
const COLUMN_MIN_W: Rems = rems(20.75);
const COLUMN_GAP: Rems = rems(1.);

/// Section navigation belongs to the workspace rail below; pairing belongs to
/// the Devices screen, so neither competes with the device name and status
/// here.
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
    let agent_live = AppState::try_read(cx).is_some_and(agent_live);
    let battery = record
        .and_then(|r| r.battery.as_ref())
        .map(BatteryIndicator::inline);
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
}

/// `active` arrives pre-resolved against this device's tab set.
pub(super) fn detail_content(
    panels: &DetailPanels<'_>,
    profile_icons: &ProfileIconCache,
    app_catalog: &gpui::Entity<AppCatalogPicker>,
    tabs: &[DetailTab],
    active: DetailTab,
    window: &Window,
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
        DetailTab::Device => device_tab(panels.disable_keys_panel, window, cx).into_any_element(),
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

/// Keeping the section names visible makes the device page scan like a settings
/// workspace rather than a toolbar full of modes, while the selected fill
/// supplies one strong location signal.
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
                // A long localized name wraps to a second line; past that, at
                // a large scale, it clips and the tip carries the whole name.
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
                .selected_on_panel(selected, pal)
                .pressable_fill(false, pal)
                .focus_visible(move |style| style.focus_ring(pal))
                .child(
                    Icon::empty()
                        .path(detail_tab_icon(tab))
                        .size_4()
                        .flex_none(),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .line_clamp(2)
                        .child(label),
                )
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
        DetailTab::Audio => AUDIO_ICON,
        DetailTab::Device => "action-icons/settings.svg",
    }
}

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

/// A `Scrollable` keys its scroll position by call site, and this one call site
/// serves every tab, so the id carries the tab: each tab gets its own position,
/// dropped while the tab is hidden, and opens at its top instead of at the
/// offset another tab was scrolled to.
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

/// Two columns where the window is wide enough, so these short controls don't
/// force a vertical scroll.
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
                    .min_w(COLUMN_MIN_W)
                    .flex_1()
                    .child(scrolling_card(pal, cx)),
            )
            .children(onboard_card(pal, cx).map(pointer_grid_card))
            // Full width, so it always starts its own row at the bottom.
            .child(div().w_full().child(PanelCard::new(
                tr!("pointer.momentum_title"),
                Icon::empty().path("action-icons/mouse.svg"),
                momentum_panel.clone().into_any_element(),
            ))),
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
    title: SharedString,
    description: SharedString,
    control: impl IntoElement,
    pal: Palette,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(setting_text(pal, title, description))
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
    // Narrow enough to keep two columns in a small window, and still leave a
    // usable slider. At 100% they need an 888 px window: the 168 px rail, this
    // tab's 20 px side insets, and 332·2 + 16. Below that the cards stack.
    div().min_w(COLUMN_MIN_W).flex_1().h_full().child(card)
}

/// `Default` is the no-device (or unreadable-state) blank.
#[derive(Default)]
struct ScrollingFacts {
    /// Independent of `inversion_supported` — a configured inversion on a link
    /// without support still renders, checked and disabled — so these are two named
    /// fields, not a sum type.
    inverted: bool,
    inversion_supported: bool,
    /// OpenLogi reverses the wheel itself as it captures it (the device's own
    /// firmware has no invert bit). Meaningless when `inversion_supported` is
    /// false.
    inversion_is_software: bool,
    resolution: Option<openlogi_core::config::ScrollResolution>,
    hires: HiresWheel,
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum HiresWheel {
    /// On the current link.
    Here,
    /// Only on another of its links.
    Elsewhere,
    #[default]
    Nowhere,
}

/// The software case has to say so: a device whose firmware has no invert bit
/// is reversed by OpenLogi's own capture layer, which is a different guarantee
/// from the device doing it itself.
fn inversion_description(supported: bool, is_software: bool) -> gpui::SharedString {
    match (supported, is_software) {
        (false, _) => tr!("pointer.scroll_inversion_unsupported"),
        (true, false) => tr!("pointer.scroll_direction_description"),
        (true, true) => tr!("pointer.scroll_direction_software_description"),
    }
}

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
    let wheel_zoom = cfg!(target_os = "macos").then(|| wheel_zoom_rows(pal, cx));
    let inversion_description = inversion_description(inversion_supported, inversion_is_software);
    let inversion_row = toggle_row(
        "invert-scroll-row",
        pal,
        tr!("pointer.invert_scroll_direction"),
        inversion_description,
        Toggle::new("invert-scroll-toggle")
            .selected(inverted)
            .disabled(!inversion_supported)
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
    let resolution_row = setting_row(
        tr!("pointer.wheel_resolution"),
        resolution_description,
        wheel_resolution_control(resolution, hires == HiresWheel::Here, cx),
        pal,
    );
    PanelCard::new(
        tr!("pointer.scrolling"),
        Icon::empty().path("action-icons/mouse.svg"),
        v_flex()
            .gap_4()
            .child(inversion_row)
            .child(resolution_row)
            .child(smooth_wheel_row(pal, smooth_wheel, hires))
            .children(wheel_zoom),
    )
}

fn wheel_zoom_rows(pal: Palette, cx: &gpui::App) -> impl IntoElement + use<> {
    let zoom = AppState::try_read(cx).map_or_else(WheelZoom::default, AppState::current_wheel_zoom);
    v_flex()
        .gap_4()
        .child(toggle_row(
            "wheel-zoom-row",
            pal,
            tr!("pointer.wheel_zoom"),
            tr!("pointer.wheel_zoom_description"),
            Toggle::new("wheel-zoom-toggle")
                .selected(zoom.enabled)
                .on_change(|enabled, _window, cx| {
                    commit_wheel_zoom(cx, |zoom| zoom.enabled = *enabled);
                }),
        ))
        .when(zoom.enabled, |rows| {
            rows.child(stacked_row(
                "wheel-zoom-modifier-row",
                pal,
                tr!("pointer.wheel_zoom_modifier"),
                tr!("pointer.wheel_zoom_modifier_description"),
                wheel_zoom_modifier_control(zoom.modifier, cx),
            ))
            .child(toggle_row(
                "wheel-zoom-invert-row",
                pal,
                tr!("pointer.wheel_zoom_invert"),
                tr!("pointer.wheel_zoom_invert_description"),
                Toggle::new("wheel-zoom-invert-toggle")
                    .selected(zoom.invert)
                    .on_change(|invert, _window, cx| {
                        commit_wheel_zoom(cx, |zoom| zoom.invert = *invert);
                    }),
            ))
        })
}

fn commit_wheel_zoom(cx: &mut gpui::App, change: impl FnOnce(&mut WheelZoom)) {
    AppState::apply(cx, |state| {
        let mut zoom = state.current_wheel_zoom();
        change(&mut zoom);
        state.commit_wheel_zoom(zoom)
    });
}

fn wheel_zoom_modifier_control(selected: ZoomModifier, cx: &gpui::App) -> impl IntoElement {
    ZoomModifier::ALL.into_iter().fold(
        ButtonGroup::new("wheel-zoom-modifier")
            .w_full()
            .outline()
            .on_click(|indices, _window, cx| {
                let Some(&modifier) = indices
                    .first()
                    .and_then(|index| ZoomModifier::ALL.get(*index))
                else {
                    return;
                };
                commit_wheel_zoom(cx, |zoom| zoom.modifier = modifier);
            }),
        |group, modifier| {
            let (id, label) = match modifier {
                ZoomModifier::Command => {
                    ("wheel-zoom-command", tr!("pointer.zoom_modifier_command"))
                }
                ZoomModifier::Control => {
                    ("wheel-zoom-control", tr!("pointer.zoom_modifier_control"))
                }
                ZoomModifier::Option => ("wheel-zoom-option", tr!("pointer.zoom_modifier_option")),
            };
            group.child(
                Button::new(id)
                    .flex_1()
                    .label(label)
                    .selected(selected == modifier)
                    .selected_segment(selected == modifier, cx),
            )
        },
    )
}

/// It follows the wheel-resolution control's reasons for being unavailable,
/// since both need `0x2121` on this link. A smooth wheel that is already on
/// stays switchable, so a setting made on another link can always be turned off
/// from here.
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

/// Untitled, as with Lighting: the rail already names the page.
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

/// Untitled: the rail already names the page "Lighting", so a card title would
/// only repeat it.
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

/// Side by side at the default window width so every control is visible without
/// scrolling.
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

/// The controls card is untitled for the same reason as [`lighting_tab`]'s.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TabColumns {
    SideBySide,
    Stacked,
}

impl TabColumns {
    fn fitting(window: &Window) -> Self {
        let rem = window.rem_size();
        let body = window.viewport_size().width
            - px(DETAIL_RAIL_W)
            - SCREEN_PAD.rems().to_pixels(rem) * 2.;
        if COLUMN_MIN_W.to_pixels(rem) * 2. + COLUMN_GAP.to_pixels(rem) <= body {
            Self::SideBySide
        } else {
            Self::Stacked
        }
    }
}

fn device_tab(
    disable_keys_panel: &gpui::Entity<DisableKeysPanel>,
    window: &Window,
    cx: &mut Context<AppView>,
) -> impl IntoElement {
    let pal = theme::palette(cx);
    let columns = TabColumns::fitting(window);
    let record = AppState::try_read(cx).and_then(AppState::current_record);
    let keyboard = record.is_some_and(|record| record.kind == DeviceKind::Keyboard);
    let host_switch_keyboard = record.is_some_and(DeviceRecord::is_host_switch_keyboard);
    let show_disable_keys = record
        .and_then(|record| record.capabilities)
        .is_some_and(|capabilities| capabilities.disable_keys);
    let settings = [
        keyboard.then(|| keyboard_card(pal, cx).into_any_element()),
        backlight::backlight_card(backlight::BacklightFacts::current(cx), pal),
        show_disable_keys.then(|| disable_keys_panel.clone().into_any_element()),
        host_switch_keyboard.then(|| {
            PanelCard::new(
                tr!("device.switch_together"),
                Icon::empty().path("action-icons/refresh-cw.svg"),
                crate::features::keyboard::host_switch::target_table(cx),
            )
            .into_any_element()
        }),
    ];
    tab_body(
        DetailTab::Device,
        ContentWidth::Large,
        v_flex()
            .w_full()
            .gap(COLUMN_GAP)
            .children(overview::overview_card(columns, cx))
            .children(easy_switch::easy_switch_card(
                easy_switch::EasySwitchFacts::current(cx),
                columns,
                cx,
            ))
            .child(dealt_columns(settings.into_iter().flatten())),
    )
}

/// Dealt in turn, so both columns stay in use whichever cards a keyboard has.
fn dealt_columns(cards: impl Iterator<Item = AnyElement>) -> gpui::Div {
    let (left, right): (Vec<_>, Vec<_>) = cards
        .enumerate()
        .partition(|(position, _)| position % 2 == 0);
    h_flex()
        .w_full()
        .items_start()
        .gap(COLUMN_GAP)
        .flex_wrap()
        .children(
            [left, right]
                .into_iter()
                .filter(|column| !column.is_empty())
                .map(|column| {
                    v_flex()
                        .flex_1()
                        .min_w(COLUMN_MIN_W)
                        .gap(COLUMN_GAP)
                        .children(column.into_iter().map(|(_, card)| card))
                }),
        )
}

#[derive(Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent facts the card renders, not a state machine"
)]
struct KeyboardFacts {
    fn_lock_supported: bool,
    fn_lock: bool,
    /// The keyboard whose Fn lock could not be read.
    fn_lock_unread: Option<ConfigKey>,
    os_layout_supported: bool,
    keep_os_layout: bool,
}

/// The Fn-lock state shown is the keyboard's own reading once it lands, so a
/// change made on the keyboard (Fn+Esc) is visible too.
fn keyboard_card(pal: Palette, cx: &App) -> impl IntoElement + use<> {
    let facts = AppState::try_read(cx).map_or_else(KeyboardFacts::default, |state| KeyboardFacts {
        fn_lock_supported: state.current_fn_lock_supported(),
        fn_lock: state.current_fn_lock_shown(),
        fn_lock_unread: matches!(state.current_fn_lock_load(), FnLockLoad::Failed(_))
            .then(|| state.current_record().map(DeviceRecord::device_key))
            .flatten(),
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
    let fn_lock_row = v_flex()
        .items_start()
        .child(div().w_full().child(fn_lock_row))
        .children(facts.fn_lock_unread.map(|key| {
            retry_line(
                "fn-lock-retry",
                tr!("device.couldnt_read_fn_lock_click_to_retry"),
                move |cx| AppState::apply(cx, |state| state.retry_fn_lock_read(&key)),
            )
        }));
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
        divided_rows(
            [
                fn_lock_row.into_any_element(),
                os_layout_row.into_any_element(),
            ],
            pal,
        ),
    )
}

#[cfg(test)]
mod tests {
    use gpui::{
        Context, IntoElement, ParentElement as _, Render, ScrollDelta, ScrollEvent, Styled as _,
        TestAppContext, Window, div, point, px, size,
    };

    use gpui::{AppContext as _, Modifiers, VisualTestContext};
    use gpui_kit::component::WindowExt;
    use openlogi_core::config::{Config, ConfigKey, MomentumScrolling, WheelZoom, ZoomModifier};
    use openlogi_core::hid::FnLockState;

    use super::overview::device_enabled_row;
    use super::{HiresWheel, smooth_wheel_caption, smooth_wheel_row, wheel_zoom_rows};
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::{KNOWN_MOUSE_KEY, direct_inventory, fn_lock};
    use crate::state::{AppState, Sources};
    use crate::ui::theme;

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

    /// At 125% the two camera columns wrap, so the last control starts below the
    /// fold and has to be scrolled into view.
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
            unique_id: "0x1123000046d0893".parse().unwrap(),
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
            let mut config = Config::default();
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
                        &ConfigKey::legacy_model(&key),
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
        scroll_tab_body_down(cx);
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
        let range = ControlRange::new(0..=255, 128, 40, None);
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

    fn scroll_tab_body_down(cx: &mut VisualTestContext) {
        for _ in 0..2 {
            let body = cx
                .debug_bounds("detail-tab-body")
                .expect("the tab body scrolls");
            // The body's center can sit past the window once the columns have wrapped.
            cx.simulate_event(ScrollEvent {
                position: point(body.left() + px(8.), px(300.)),
                delta: ScrollDelta::Pixels(point(px(0.), px(-4000.))),
                ..Default::default()
            });
            draw(cx);
        }
    }

    /// The card holds a caption long enough to wrap, as the Device tab's does.
    struct TabBodyBesideRailHost;

    impl Render for TabBodyBesideRailHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            gpui_kit::component::h_flex()
                .size_full()
                .child(div().w(px(super::DETAIL_RAIL_W)).flex_shrink_0())
                .child(super::tab_body(
                    super::DetailTab::Device,
                    super::ContentWidth::Large,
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

    struct WheelZoomRowsHost;

    impl Render for WheelZoomRowsHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(360.))
                .child(wheel_zoom_rows(theme::palette(cx), cx))
        }
    }

    /// Callers hold `LOCALE_LOCK`.
    fn wheel_zoom_rows_view(cx: &mut TestAppContext) -> &mut VisualTestContext {
        known_mouse_view(cx, Config::default(), true, |_, cx| {
            cx.new(|_| WheelZoomRowsHost).into()
        })
    }

    fn wheel_zoom(cx: &mut VisualTestContext) -> WheelZoom {
        cx.update(|_, cx| {
            AppState::try_read(cx)
                .expect("state is installed")
                .current_wheel_zoom()
        })
    }

    fn click_across(cx: &mut VisualTestContext, selector: &'static str, fraction: f32) {
        let bounds = cx.debug_bounds(selector).expect("the control renders");
        let at = point(
            bounds.left() + bounds.size.width * fraction,
            bounds.center().y,
        );
        cx.simulate_click(at, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    #[gpui::test]
    fn the_wheel_zoom_rows_set_the_switch_the_modifier_and_the_direction(cx: &mut TestAppContext) {
        // Greek carries the longest captions; they must wrap inside the card.
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("el");
        let cx = wheel_zoom_rows_view(cx);
        assert!(
            cx.debug_bounds("wheel-zoom-modifier-row").is_none(),
            "the modifier stays hidden while wheel zoom is off"
        );

        click_across(cx, "wheel-zoom-row-control", 0.5);
        assert!(wheel_zoom(cx).enabled);
        let row = cx
            .debug_bounds("wheel-zoom-modifier-row")
            .expect("the modifier shows once wheel zoom is on");
        assert!(row.size.width <= px(360.), "row {row:?} must fit its host");

        // Option is the last of the three segments.
        click_across(cx, "wheel-zoom-modifier-row-control", 5. / 6.);
        assert_eq!(wheel_zoom(cx).modifier, ZoomModifier::Option);
        click_across(cx, "wheel-zoom-invert-row-control", 0.5);
        assert!(wheel_zoom(cx).invert);

        // Off keeps the choices for the next time.
        click_across(cx, "wheel-zoom-row-control", 0.5);
        assert_eq!(
            wheel_zoom(cx),
            WheelZoom {
                enabled: false,
                modifier: ZoomModifier::Option,
                invert: true,
            }
        );
        assert!(cx.debug_bounds("wheel-zoom-invert-row").is_none());
    }

    /// At 125% in the minimum window the Pointer tab runs past the fold; the
    /// wheel-zoom rows' last control must scroll into view and still work.
    #[cfg(target_os = "macos")]
    #[gpui::test]
    fn the_wheel_zoom_rows_reach_their_last_control_in_the_minimum_window(cx: &mut TestAppContext) {
        use openlogi_core::config::UiScale;

        let _locale = LOCALE_LOCK.lock().unwrap();
        let mut config = Config::default();
        config.app_settings.ui_scale = UiScale::ExtraLarge;
        config.set_wheel_zoom(
            &ConfigKey::legacy_model(KNOWN_MOUSE_KEY),
            WheelZoom {
                enabled: true,
                ..WheelZoom::default()
            },
        );
        let (app_view, cx) = crate::app::tests::open_device_detail(
            cx,
            direct_inventory([0xa3, 0x93, 0xca, 0xe0].into()),
            config,
        );
        cx.simulate_resize(MIN_WINDOW);
        cx.update(|window, cx| {
            app_view.update(cx, |view, cx| {
                view.active_tab = super::DetailTab::Pointer;
                cx.notify();
            });
            window.draw(cx).clear(cx);
        });

        let last = "wheel-zoom-invert-row-control";
        let before = cx
            .debug_bounds(last)
            .expect("the Scrolling card shows the zoom direction");
        assert!(
            before.bottom() > MIN_WINDOW.height,
            "the control starts on screen, so scrolling proves nothing: {before:?}"
        );
        scroll_tab_body_down(cx);
        let after = cx.debug_bounds(last).expect("the control stays rendered");
        assert!(
            after.top() >= px(0.) && after.bottom() <= MIN_WINDOW.height + px(1.),
            "scrolling the Pointer tab did not reach the control: {after:?} from {before:?}"
        );
        click_across(cx, last, 0.5);
        assert!(wheel_zoom(cx).invert);
    }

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

    /// Callers hold `LOCALE_LOCK`, so no other test reflows the row between a
    /// click's mouse-down and mouse-up.
    fn smooth_wheel_row_view(
        cx: &mut TestAppContext,
        hires: HiresWheel,
        link_hires: bool,
        config: Config,
    ) -> &mut VisualTestContext {
        known_mouse_view(cx, config, link_hires, move |_, cx| {
            cx.new(|_| SmoothWheelRowHost { hires }).into()
        })
    }

    /// Installs the known mouse over `config`, its link measuring `0x2121`
    /// when `link_hires` says so, and opens the view `host` builds. Rooted,
    /// so a row's dialog or popover has somewhere to open.
    fn known_mouse_view(
        cx: &mut TestAppContext,
        config: Config,
        link_hires: bool,
        host: impl FnOnce(&mut Window, &mut Context<gpui_kit::component::Root>) -> gpui::AnyView
        + 'static,
    ) -> &mut VisualTestContext {
        cx.update(gpui_kit::init);
        cx.update(|cx| {
            let resolver = AssetResolver::new();
            let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0].into());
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
        let (_view, cx) = cx.add_window_view(move |window, cx| {
            let host = host(window, cx);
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
        let cx = smooth_wheel_row_view(cx, HiresWheel::Here, true, Config::default());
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
        let cx = smooth_wheel_row_view(cx, HiresWheel::Nowhere, true, Config::default());
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    #[gpui::test]
    fn a_switch_whose_wheel_is_on_another_link_changes_nothing(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let cx = smooth_wheel_row_view(cx, HiresWheel::Elsewhere, true, Config::default());
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    #[gpui::test]
    fn a_smooth_wheel_set_on_another_link_can_be_turned_off_here(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let mut config = Config::default();
        config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
            device.smooth_wheel = true;
        });
        let cx = smooth_wheel_row_view(cx, HiresWheel::Elsewhere, false, config);
        assert!(smooth_wheel_on(cx));
        click_switch(cx);
        assert!(!smooth_wheel_on(cx));
    }

    #[gpui::test]
    fn turning_off_the_smooth_wheel_under_the_glide_asks_first(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        let mut config = Config::default();
        config.edit_device(&ConfigKey::legacy_model(KNOWN_MOUSE_KEY), |device| {
            device.smooth_wheel = true;
        });
        config.set_device_momentum_scrolling(
            &ConfigKey::legacy_model(KNOWN_MOUSE_KEY),
            MomentumScrolling {
                enabled: true,
                ..MomentumScrolling::default()
            },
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

    struct KeyboardCard;

    impl Render for KeyboardCard {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(super::keyboard_card(theme::palette(cx), cx))
        }
    }

    #[gpui::test]
    fn an_unread_fn_lock_offers_a_retry_that_asks_the_keyboard_again(cx: &mut TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;

        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("en");
        cx.update(gpui_kit::init);
        let mut commands = fn_lock::keyboard_with_an_unread_fn_lock(cx);
        let (_, cx) = cx.add_window_view(|_, _| KeyboardCard);
        draw(cx);

        cx.update(|window, cx| window.click("fn-lock-retry", cx));
        cx.run_until_parked();

        let read = fn_lock::take_read(&mut commands).expect("the click asks the keyboard again");
        let _ = read.reply.send(Ok(FnLockState {
            fn_lock: true,
            default_fn_lock: None,
        }));
        cx.run_until_parked();
        draw(cx);
        cx.update(|window, _| assert!(window.try_find("fn-lock-retry").is_none()));
    }
}
