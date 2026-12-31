//! Switchable grid, list, and carousel layouts for the Home device gallery.

use crate::ui::theme::FocusRingStyle as _;
use gpui::{
    AnyElement, App, Context, ElementId, InteractiveElement, IntoElement, ParentElement, Pixels,
    Rems, RenderOnce, SharedString, StatefulInteractiveElement as _, Styled, Toggled, Window, div,
    prelude::FluentBuilder as _, px, rems, rgb,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, h_flex, menu::ContextMenuExt as _, scroll::ScrollableElement as _,
    tooltip::Tooltip, v_flex,
};
use openlogi_core::config::DeviceViewMode;

use super::{
    AppView, Connectivity, battery_reading, connection_summary, connection_view, device_card,
    device_menu, device_menu_button, device_photo, device_ring, device_subtitle,
};
use crate::app::widgets::agent_live;
use crate::state::{AppState, DeviceRecord};
use crate::ui::battery::{BatteryIndicator, battery_charging_no_reading, value_label};
use crate::ui::carousel::Carousel;
use crate::ui::theme::{
    self, ContentWidth, Palette, PressableStyle as _, SelectableStyle as _, Typography as _,
};
use crate::ui::toolbar::{self, ToolbarShape as _};

pub(super) fn device_view_switcher(
    current: DeviceViewMode,
    view: gpui::Entity<AppView>,
) -> impl IntoElement {
    /// Navigation between layouts, so it marks its choice as quietly as the
    /// detail rail does; the toolbar's one accent fill is Add Device.
    #[derive(IntoElement)]
    struct Switcher {
        current: DeviceViewMode,
        view: gpui::Entity<AppView>,
    }

    impl RenderOnce for Switcher {
        fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
            const MODES: [DeviceViewMode; 3] = [
                DeviceViewMode::Grid,
                DeviceViewMode::List,
                DeviceViewMode::Carousel,
            ];
            let Self { current, view } = self;
            let pal = theme::palette(cx);
            let segment = |mode: DeviceViewMode| {
                let (id, icon, tooltip) = match mode {
                    DeviceViewMode::Grid => (
                        "device-view-grid",
                        IconName::LayoutDashboard,
                        tr!("common.grid"),
                    ),
                    DeviceViewMode::List => {
                        ("device-view-list", IconName::Menu, tr!("common.list"))
                    }
                    DeviceViewMode::Carousel => (
                        "device-view-carousel",
                        IconName::GalleryVerticalEnd,
                        tr!("common.carousel"),
                    ),
                };
                let selected = current == mode;
                let view = view.clone();
                BaseButton::new(id)
                    .selected(selected)
                    .aria_toggled(if selected {
                        Toggled::True
                    } else {
                        Toggled::False
                    })
                    .accessibility_label(tooltip.clone())
                    .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(rems(2.))
                    .h_full()
                    .toolbar_shape(pal)
                    .text_color(if selected {
                        pal.text_primary
                    } else {
                        pal.text_muted
                    })
                    .selected_on_panel(selected, pal)
                    .when(!selected, |segment| segment.pressable_fill(false, pal))
                    .focus_visible(move |style| style.focus_ring(pal))
                    .child(Icon::new(icon).size_4())
                    .on_click(move |_, _, cx| {
                        if mode == current {
                            return;
                        }
                        AppState::apply(cx, |state| state.commit_device_view_mode(mode));
                        view.update(cx, |_, cx| cx.notify());
                    })
            };

            h_flex()
                .h(toolbar::ICON_BUTTON)
                .p(px(2.))
                .gap(px(2.))
                .toolbar_shape(pal)
                .border_1()
                .border_color(pal.border)
                .children(MODES.map(segment))
        }
    }

    Switcher { current, view }
}

const GALLERY_GAP: Rems = rems(1.);
const GALLERY_PAD: Rems = rems(1.5);
const GALLERY_MAX_COLUMNS: u16 = 3;
/// Devices that all fit in one row get larger cards in the middle of the page.
const SHOWCASE_CARD_MAX_W: Rems = rems(28.);
const SHOWCASE_PHOTO_H: f32 = 268.;
/// A shorter window has no room left over to center in.
const SHOWCASE_MIN_H: Rems = rems(38.);
/// Three cards plus navigation fit the default window.
const CAROUSEL_CARD_W: Rems = rems(21.25);

/// All three modes share ordering, metadata, accessibility, and active-device
/// semantics; only spatial density changes.
pub(in crate::app) fn device_gallery(window: &Window, cx: &mut Context<AppView>) -> AnyElement {
    let mode = AppState::try_read(cx).map_or(DeviceViewMode::Grid, |state| {
        state.app_settings().device_view_mode
    });
    match mode {
        DeviceViewMode::Grid => device_grid(window, cx).into_any_element(),
        DeviceViewMode::List => device_list(cx).into_any_element(),
        DeviceViewMode::Carousel => device_carousel(window, cx).into_any_element(),
    }
}

/// Preserves AppState's deterministic route order within the connected and
/// offline groups.
pub(in crate::app) fn ordered_device_indices(records: &[DeviceRecord]) -> Vec<usize> {
    let mut indices: Vec<_> = (0..records.len()).collect();
    indices.sort_by_key(|index| !records[*index].is_online());
    indices
}

fn grid_columns(width: Pixels, rem: Pixels) -> u16 {
    let card = theme::GALLERY_CARD_MIN_W.to_pixels(rem);
    let gap = GALLERY_GAP.to_pixels(rem);
    (2..=GALLERY_MAX_COLUMNS)
        .rev()
        .find(|&n| card * f32::from(n) + gap * f32::from(n - 1) <= width)
        .unwrap_or(1)
}

/// Equal-width columns for every row, so a short last row lines up under the
/// rows above instead of stretching its cards. The column count follows the
/// window, which the gallery spans.
fn device_grid(window: &Window, cx: &mut Context<AppView>) -> impl IntoElement {
    let view = cx.entity();
    let pal = theme::palette(cx);
    let rem = window.rem_size();
    let columns = grid_columns(
        window.viewport_size().width - GALLERY_PAD.to_pixels(rem) * 2.,
        rem,
    );
    let devices = AppState::try_read(cx).map_or(0, |state| state.devices().len());
    let showcase = u16::try_from(devices)
        .ok()
        .filter(|&count| (1..=columns).contains(&count))
        .filter(|_| columns > 1 && window.viewport_size().height >= SHOWCASE_MIN_H.to_pixels(rem));
    let columns = showcase.unwrap_or(columns);
    let (card_max, photo_h) = if showcase.is_some() {
        (SHOWCASE_CARD_MAX_W, SHOWCASE_PHOTO_H)
    } else {
        (theme::GALLERY_CARD_MAX_W, theme::GALLERY_PHOTO_H)
    };
    let max_w = rems(f32::from(columns) * card_max.0 + f32::from(columns - 1) * GALLERY_GAP.0);
    let cards = AppState::try_read(cx).map_or_else(Vec::new, |state| {
        let active_idx = state.selected_device_index().unwrap_or(0);
        ordered_device_indices(state.devices())
            .into_iter()
            .enumerate()
            .map(|(position, idx)| {
                device_card_element(state, idx, active_idx, px(photo_h), view.clone(), pal)
                    .debug_selector(move || format!("home-grid-card-{position}"))
                    .context_menu(device_menu(&state.devices()[idx]))
            })
            .collect()
    });

    v_flex()
        .flex_1()
        .w_full()
        .min_h_0()
        .items_center()
        .overflow_y_scrollbar()
        .p(GALLERY_PAD)
        // A little above the middle, where a lone row looks centred.
        .when(showcase.is_some(), |grid| grid.justify_center().pb_16())
        .child(
            div()
                .grid()
                .grid_cols(columns)
                .w_full()
                .max_w(max_w)
                .gap(GALLERY_GAP)
                .children(cards),
        )
}

fn device_list(cx: &mut Context<AppView>) -> impl IntoElement {
    let view = cx.entity();
    let pal = theme::palette(cx);
    let rows = AppState::try_read(cx).map_or_else(Vec::new, |state| {
        let active_idx = state.selected_device_index().unwrap_or(0);
        ordered_device_indices(state.devices())
            .into_iter()
            .map(|idx| {
                device_list_row(state, idx, active_idx, view.clone(), pal)
                    .context_menu(device_menu(&state.devices()[idx]))
            })
            .collect()
    });

    v_flex()
        .flex_1()
        .w_full()
        .min_h_0()
        .items_center()
        .overflow_y_scrollbar()
        .p_4()
        .child(
            v_flex()
                .w_full()
                .max_w(ContentWidth::ExtraLarge.rems())
                .gap_2()
                .children(rows),
        )
}

fn device_carousel(window: &Window, cx: &mut Context<AppView>) -> impl IntoElement {
    let view = cx.entity();
    let (order, selected) = AppState::try_read(cx).map_or_else(
        || (Vec::new(), 0),
        |state| {
            let active_idx = state.selected_device_index().unwrap_or(0);
            let order = ordered_device_indices(state.devices());
            let selected = order.iter().position(|idx| *idx == active_idx).unwrap_or(0);
            (order, selected)
        },
    );
    let render_order = order.clone();
    let select_order = order.clone();

    let centered = window.viewport_size().height >= SHOWCASE_MIN_H.to_pixels(window.rem_size());

    v_flex()
        .flex_1()
        .w_full()
        .min_h_0()
        .pt_2()
        .when(centered, |page| page.justify_center().pb_16())
        .child(
            Carousel::new("device-carousel", CAROUSEL_CARD_W)
                .len(order.len())
                .selected(selected)
                .gap(GALLERY_GAP)
                .render_item(move |position, _, _, cx| {
                    let pal = theme::palette(cx);
                    let Some(state) = AppState::try_read(cx) else {
                        return div().into_any_element();
                    };
                    let Some(&idx) = render_order.get(position) else {
                        return div().into_any_element();
                    };
                    let active_idx = state.selected_device_index().unwrap_or(0);
                    device_card_element(
                        state,
                        idx,
                        active_idx,
                        px(theme::GALLERY_PHOTO_H),
                        view.clone(),
                        pal,
                    )
                    .context_menu(device_menu(&state.devices()[idx]))
                    .into_any_element()
                })
                .on_select(cx.listener(move |_, position: &usize, _, cx| {
                    let Some(&idx) = select_order.get(*position) else {
                        return;
                    };
                    AppState::apply(cx, |state| state.select_device(idx));
                    AppState::load_current_device_reads(cx);
                })),
        )
}

fn device_card_element(
    state: &AppState,
    idx: usize,
    active_idx: usize,
    photo_h: Pixels,
    view: gpui::Entity<AppView>,
    pal: Palette,
) -> BaseButton {
    let record = &state.devices()[idx];
    let active = idx == active_idx;
    let connectivity = Connectivity::new(record.is_online(), agent_live(state));
    let enabled = state.device_enabled(&record.config_key);

    let card = device_card(
        record,
        connectivity,
        state.offline_connection(record),
        enabled,
        device_photo(state, record, pal),
        photo_h,
        pal,
    );
    device_entry_interaction(card, record, connectivity, active, enabled, view, pal)
}

/// Shared by a gallery card and a list row, so the two layouts open and
/// announce a device the same way.
fn device_entry_interaction(
    entry: BaseButton,
    record: &DeviceRecord,
    connectivity: Connectivity,
    active: bool,
    enabled: bool,
    view: gpui::Entity<AppView>,
    pal: Palette,
) -> BaseButton {
    let record_key = record.record_key();
    entry
        // The disabled ring outranks the selection mark: a disabled active
        // device keeps reading as disabled.
        .when(active && enabled, |entry| entry.selected_border(true, pal))
        .accessibility_label(record.display_name.clone())
        .aria_description(device_accessibility_description(record, connectivity))
        .aria_selected(active)
        .cursor_pointer()
        .hover(move |entry| entry.border_color(rgb(theme::ACCENT_BLUE)).shadow_md())
        .active(gpui::Styled::shadow_2xs)
        .focus_visible(move |entry| entry.focus_ring(pal))
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| {
                this.open_device(record_key.clone(), cx);
            });
        })
}

fn device_list_row(
    state: &AppState,
    idx: usize,
    active_idx: usize,
    view: gpui::Entity<AppView>,
    pal: Palette,
) -> BaseButton {
    const PHOTO_H: f32 = 68.;
    let record = &state.devices()[idx];
    let active = idx == active_idx;
    let connectivity = Connectivity::new(record.is_online(), agent_live(state));
    let enabled = state.device_enabled(&record.config_key);

    let row = BaseButton::new((ElementId::from("device-list-row"), record.record_key()))
        .w_full()
        .min_h(px(96.))
        .flex()
        .items_center()
        .gap_3()
        .px_4()
        .py_2()
        .rounded(pal.tile_radius)
        .border_1()
        .border_color(device_ring(enabled, pal))
        .bg(pal.panel)
        .child(
            div()
                .relative()
                .w(px(120.))
                .h(px(PHOTO_H))
                .flex_none()
                .child(device_photo(state, record, pal)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_1()
                .child(
                    div()
                        .truncate()
                        .text_card_title()
                        .child(record.display_name.clone()),
                )
                .child(device_subtitle(record, pal))
                .child(connection_view(
                    record,
                    connectivity,
                    pal,
                    state.offline_connection(record),
                )),
        )
        .child(
            v_flex()
                .min_w(rems(8.25))
                .flex_none()
                .items_end()
                .gap_2()
                .when_some(record.battery.as_ref(), |this, battery| {
                    this.child(battery_reading(
                        BatteryIndicator::status(battery, record.is_online()),
                        connectivity,
                    ))
                })
                .when(record.persistent, |this| {
                    this.child(device_menu_button(record, pal))
                }),
        );
    device_entry_interaction(row, record, connectivity, active, enabled, view, pal)
}

fn device_accessibility_description(
    record: &DeviceRecord,
    connectivity: Connectivity,
) -> SharedString {
    let status = connectivity.label();
    let identity = if record.display_name == record.model_name {
        super::kind_label(record.kind)
    } else {
        format!("{}. {}", record.model_name, super::kind_label(record.kind))
    };
    let metadata = format!("{status}. {identity}. {}.", connection_summary(record));
    if let Some(battery) = record.battery.as_ref() {
        let battery = if battery_charging_no_reading(battery) {
            tr!("device.charging").to_string()
        } else if connectivity == Connectivity::Connected {
            format!("{} {}", tr!("device.battery"), value_label(battery))
        } else {
            format!(
                "{} {}",
                tr!("device.last_known_battery"),
                value_label(battery)
            )
        };
        format!("{metadata} {battery}.").into()
    } else {
        metadata.into()
    }
}
