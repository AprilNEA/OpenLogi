//! The Home (device gallery) screen: its top bar, switchable grid/list/carousel
//! layouts, and the loading/empty states shown before the agent reports an
//! inventory.

mod views;

pub(super) use views::device_gallery;
#[cfg(test)]
pub(super) use views::ordered_device_indices;

use std::sync::Arc;

use gpui::{
    Anchor, AnyElement, App, AppContext as _, Context, Div, ElementId, Hsla, InteractiveElement,
    IntoElement, ParentElement, Pixels, Rems, SharedString, StatefulInteractiveElement as _,
    Styled, Svg, Window, canvas, div, fill, point, prelude::FluentBuilder as _, px, rems, rgb, svg,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariant, ButtonVariants as _},
    dialog::DialogButtonProps,
    h_flex,
    input::InputState,
    menu::{DropdownMenu as _, PopupMenu, PopupMenuItem},
    tooltip::Tooltip,
    v_flex,
};
use openlogi_core::config::{DeviceViewMode, LightSettings};
use openlogi_core::device::{DeviceKind, DeviceModelInfo, ModelTransport};
use openlogi_core::hid::{DeviceRoute, ReceiverBrand, ReceiverProtocol};

use super::AppView;
use super::status::{loading_body, notice_body};
use super::widgets::{
    Connectivity, add_device_button, bar_action, bar_title, connection_summary, connectivity_dot,
    flow_button, kind_label, receiver_slot_label, settings_button, top_bar,
};
use crate::features::lighting::visual as light_visual;
use crate::services::assets::GlowGeometry;
use crate::state::{AppState, DeviceRecord, ObservedConnection, RecordKey, SettingsKey};
use crate::ui::battery::{BatteryIndicator, glance_hint};
use crate::ui::components::{control_input, save_cancel_footer};
use crate::ui::stage::stage_light;
use crate::ui::theme::{self, ContentWidth, Palette, Typography as _};
use crate::windows::UNIFIED_TOOLBAR;

/// What sets the device count on the title's baseline: the distance by which
/// the title's line box runs further below its text than the caption's does.
const COUNT_BASELINE_LIFT: Rems = rems(0.09375);

pub(super) fn home_header(window: &Window, cx: &mut Context<AppView>) -> impl IntoElement {
    let pal = theme::palette(cx);
    let device_count = AppState::try_read(cx).map_or(0, |state| state.devices().len());
    let current_mode = AppState::try_read(cx).map_or(DeviceViewMode::Grid, |state| {
        state.app_settings().device_view_mode
    });
    let view = cx.entity();
    let device_count_label = if device_count == 1 {
        tr!("device.device_count_singular", count => device_count)
    } else {
        tr!("device.device_count_plural", count => device_count)
    };
    top_bar(window, pal)
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .map(|this| {
                    if UNIFIED_TOOLBAR {
                        this.flex_col().items_start()
                    } else {
                        this.gap_2().items_end()
                    }
                })
                .child(bar_title(tr!("device.devices")))
                .child(
                    div()
                        // Flex has no text baselines to align: the title's box
                        // ends lower under its text, so lift the count onto it.
                        .when(!UNIFIED_TOOLBAR, |this| this.mb(COUNT_BASELINE_LIFT))
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(device_count_label),
                ),
        )
        .child(
            bar_action()
                .flex()
                .items_center()
                .gap_3()
                .child(views::device_view_switcher(current_mode, view))
                .child(flow_button())
                .child(settings_button())
                .child(add_device_button("header-add-device")),
        )
}

const GLOW_OPACITY: f32 = 0.6;

pub(crate) fn keyboard_glow(
    state: &AppState,
    record: &DeviceRecord,
) -> Option<(Arc<GlowGeometry>, Hsla)> {
    if record.kind != DeviceKind::Keyboard {
        return None;
    }
    let lighting = state.lighting_for(record).filter(|l| l.enabled)?;
    let geom = record.asset.as_ref()?.glow.clone()?;
    let (r, g, b) = lighting.color.components();
    let color = gpui::Rgba {
        r: f32::from(r) / 255.,
        g: f32::from(g) / 255.,
        b: f32::from(b) / 255.,
        a: GLOW_OPACITY,
    };
    Some((geom, color.into()))
}

/// Tinted quads — no pre-rendered PNG and no per-colour texture, so the runtime
/// footprint is just the depot's small segment list (#272).
pub(crate) fn glow_canvas(geom: Arc<GlowGeometry>, color: Hsla) -> impl IntoElement {
    canvas(
        move |_, _, _| (geom, color),
        move |bounds, (geom, color), window, _| {
            // Shares the exact helper with `ScaledImage::fill_stage` so the inter-key holes
            // and the keyboard image register at any card width up to GALLERY_CARD_MAX_W.
            let fit = crate::services::assets::contain_fit_bounds(bounds, geom.aspect);
            let rw = f32::from(fit.size.width);
            let rh = f32::from(fit.size.height);
            if rw <= 0. || rh <= 0. {
                return;
            }
            let ox = f32::from(fit.origin.x);
            let oy = f32::from(fit.origin.y);
            for s in &geom.segments {
                let quad = gpui::Bounds {
                    origin: point(px(ox + s.x * rw), px(oy + s.y * rh)),
                    size: gpui::size(px((s.w * rw).max(1.)), px((s.h * rh).max(1.))),
                };
                window.paint_quad(fill(quad, color));
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

const DEVICE_CARD_GROUP: &str = "device-card";

/// Returns an unstyled semantic button so the gallery can add its activation
/// handler without giving up keyboard behavior. This card paints only the
/// disabled ring itself; the gallery adds the selected, hover and focus looks.
fn device_card(
    record: &DeviceRecord,
    connectivity: Connectivity,
    saved_transport: Option<ObservedConnection>,
    enabled: bool,
    photo: Div,
    photo_h: Pixels,
    pal: Palette,
) -> BaseButton {
    BaseButton::new((ElementId::from("device-card"), record.record_key()))
        .w_full()
        .flex()
        .flex_col()
        .items_stretch()
        .gap_3()
        .p_4()
        .relative()
        .overflow_hidden()
        .group(DEVICE_CARD_GROUP)
        .rounded(pal.tile_radius)
        .border_1()
        .border_color(device_ring(enabled, pal))
        .bg(pal.panel)
        .child(card_stage(connectivity, photo_h, pal))
        .child(
            div()
                .relative()
                .w_full()
                .h(photo_h)
                .child(photo)
                // Outside the dimmed render, so an offline card's status
                // stays legible.
                .child(div().absolute().top_0().left_0().child(transport_glance(
                    record,
                    connectivity,
                    pal,
                    saved_transport,
                )))
                .when_some(record.battery.as_ref(), |image, battery| {
                    image.child(div().absolute().top_0().right_0().child(battery_glance(
                        battery,
                        record,
                        connectivity,
                    )))
                }),
        )
        .child(
            v_flex().w_full().gap_2().child(
                h_flex()
                    .w_full()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div()
                                    .truncate()
                                    .text_card_title()
                                    .child(record.display_name.clone()),
                            )
                            .child(device_subtitle(record, pal)),
                    )
                    .when(record.persistent, |row| {
                        row.child(device_menu_button(record, pal))
                    }),
            ),
        )
}

/// Colored by the transport itself so the card corner and the list row read
/// alike. An `svg` paints nothing without its own text color; it does not
/// inherit one from its parent.
pub(super) fn transport_icon(
    record: &DeviceRecord,
    saved_transport: Option<ObservedConnection>,
    pal: Palette,
) -> Svg {
    let glyph = if matches!(record.kind, DeviceKind::Camera) {
        ConnectionGlyph::Cable
    } else {
        connection_glyph(
            record.route.as_ref(),
            record.receiver_brand,
            record.model_info.as_ref(),
            saved_transport,
        )
    };
    let color: Hsla = match glyph {
        ConnectionGlyph::Bluetooth => rgb(theme::ACCENT_BLUE).into(),
        ConnectionGlyph::Bolt | ConnectionGlyph::Unifying | ConnectionGlyph::Dongle => {
            rgb(theme::STATUS_CONNECTED).into()
        }
        ConnectionGlyph::Cable | ConnectionGlyph::Unknown => pal.text_muted,
    };
    svg().path(glyph.path()).flex_none().text_color(color)
}

/// The dimmed render already marks an offline card. While the window
/// reconnects, the reconnecting dot leads the glyph, so a card the agent can no
/// longer confirm does not pass for a live one.
fn transport_glance(
    record: &DeviceRecord,
    connectivity: Connectivity,
    pal: Palette,
    saved_transport: Option<ObservedConnection>,
) -> impl IntoElement {
    let hint: SharedString =
        format!("{} · {}", connectivity.label(), connection_summary(record)).into();
    h_flex()
        .id((ElementId::from("transport-glance"), record.record_key()))
        .flex_none()
        .items_center()
        .gap_1()
        .when(connectivity == Connectivity::Reconnecting, |glance| {
            glance.child(connectivity_dot(connectivity, pal))
        })
        .child(transport_icon(record, saved_transport, pal).size_4())
        .when_some(receiver_slot_label(record), |glance, slot| {
            glance.child(div().text_caption().text_color(pal.text_muted).child(slot))
        })
        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
}

/// The hover tip carries the words the corner has no room for.
fn battery_glance(
    battery: &openlogi_core::device::BatteryInfo,
    record: &DeviceRecord,
    connectivity: Connectivity,
) -> impl IntoElement {
    let hint: SharedString = glance_hint(battery, connectivity == Connectivity::Connected).into();
    div()
        .id((ElementId::from("battery-glance"), record.record_key()))
        .flex_none()
        .child(battery_reading(
            BatteryIndicator::glance(battery),
            connectivity,
        ))
        .tooltip(move |window, cx| Tooltip::new(hint.clone()).build(window, cx))
}

/// While the window reconnects, the last reading stays there to read but
/// dimmed: the agent no longer confirms it.
fn battery_reading(reading: BatteryIndicator, connectivity: Connectivity) -> Div {
    div()
        .when(connectivity == Connectivity::Reconnecting, |dimmed| {
            dimmed.opacity(0.5)
        })
        .child(reading)
}

/// Lights up under the pointer. An offline device stands in dimmer light.
fn card_stage(connectivity: Connectivity, photo_h: Pixels, pal: Palette) -> impl IntoElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .w_full()
        .h(photo_h + px(32.))
        .overflow_hidden()
        .opacity(if connectivity == Connectivity::Offline {
            0.3
        } else {
            0.65
        })
        .group_hover(DEVICE_CARD_GROUP, |style| style.opacity(1.))
        .child(stage_light(pal))
}

fn device_ring(enabled: bool, pal: Palette) -> Hsla {
    if enabled {
        pal.border
    } else {
        rgb(theme::STATUS_DISABLED).into()
    }
}

/// What the device is, and its model when a custom name hides that.
pub(super) fn device_subtitle(record: &DeviceRecord, pal: Palette) -> impl IntoElement {
    let kind = kind_label(record.kind);
    div()
        .truncate()
        .text_caption()
        .text_color(pal.text_muted)
        .child(match record.custom_name() {
            Some(_) => format!("{} · {kind}", record.model_name),
            None => kind,
        })
}

pub(super) fn device_menu(
    record: &DeviceRecord,
) -> impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static {
    let record_key = record.record_identity();
    let rename = rename_action(record);
    let display_name = record.display_name.clone();
    // A live device would simply re-register on the next inventory snapshot,
    // so deletion is only offered once it is offline.
    let deletable = record.persistent && !record.is_online();
    let has_stale_pairings = !record.stale_pairings.is_empty();
    move |menu, _window, _cx| {
        let menu = menu.item(
            PopupMenuItem::new(tr!("common.rename_dialog"))
                .icon(Icon::empty().path("action-icons/pencil.svg"))
                .on_click({
                    let rename = rename.clone();
                    move |_, window, cx| rename(window, cx)
                }),
        );
        let menu = if has_stale_pairings {
            menu.item(
                PopupMenuItem::new(tr!("device.remove_old_pairings_dialog"))
                    .icon(IconName::Delete)
                    .on_click({
                        let record_key = record_key.clone();
                        let display_name = display_name.clone();
                        move |_, window, cx| {
                            open_stale_pairings_confirmation(
                                window,
                                cx,
                                record_key.clone(),
                                display_name.clone(),
                            );
                        }
                    }),
            )
        } else {
            menu
        };
        if !deletable {
            return menu;
        }
        menu.item(PopupMenuItem::separator()).item(
            PopupMenuItem::new(tr!("device.delete_device_dialog"))
                .icon(IconName::Delete)
                .on_click({
                    let record_key = record_key.clone();
                    let display_name = display_name.clone();
                    move |_, window, cx| {
                        open_delete_confirmation(
                            window,
                            cx,
                            record_key.clone(),
                            display_name.clone(),
                        );
                    }
                }),
        )
    }
}

pub(super) fn device_menu_button(record: &DeviceRecord, pal: Palette) -> impl IntoElement {
    let label = tr!("device.more_actions_for", name => record.display_name.clone());
    Button::new((ElementId::from("device-menu"), record.record_key()))
        .ghost()
        .small()
        .text_color(pal.text_muted)
        .icon(IconName::Ellipsis)
        .accessibility_label(label.clone())
        .tooltip(label)
        .dropdown_menu_with_anchor(Anchor::TopRight, device_menu(record))
}

fn open_delete_confirmation(
    window: &mut Window,
    cx: &mut App,
    record_key: RecordKey,
    name: String,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        alert
            .title(tr!("device.delete_named_device_confirmation", name => name.clone()))
            .description(tr!("device.delete_device_description"))
            .button_props(
                DialogButtonProps::default()
                    .ok_text(tr!("device.delete_device"))
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text(tr!("common.cancel"))
                    .show_cancel(true),
            )
            .on_ok({
                let record_key = record_key.clone();
                move |_event, _window, cx| {
                    AppState::apply(cx, |state| state.forget_device(&record_key));
                    true
                }
            })
    });
}

/// Only the receiver's old pairings go; the device, its card, and its settings
/// stay.
fn open_stale_pairings_confirmation(
    window: &mut Window,
    cx: &mut App,
    record_key: RecordKey,
    name: String,
) {
    window.open_alert_dialog(cx, move |alert, _, _| {
        alert
            .title(tr!("device.remove_old_pairings_confirmation", name => name.clone()))
            .description(tr!("device.remove_old_pairings_description", name => name.clone()))
            .button_props(
                DialogButtonProps::default()
                    .ok_text(tr!("device.remove_old_pairings"))
                    .ok_variant(ButtonVariant::Danger)
                    .cancel_text(tr!("common.cancel"))
                    .show_cancel(true),
            )
            .on_ok({
                let record_key = record_key.clone();
                move |_event, _window, cx| {
                    AppState::apply(cx, |state| state.remove_stale_pairings(&record_key));
                    true
                }
            })
    });
}

pub(super) fn rename_action(
    record: &DeviceRecord,
) -> impl Fn(&mut Window, &mut App) + Clone + use<> {
    let record_key = record.record_identity();
    let settings_key = record.settings_key();
    let custom_name = record.custom_name().unwrap_or_default().to_owned();
    let model_name = record.model_name.clone();
    move |window, cx| {
        let Some(settings_key) = &settings_key else {
            return;
        };
        open_rename_dialog(
            window,
            cx,
            record_key.clone(),
            settings_key.clone(),
            custom_name.clone(),
            model_name.clone(),
        );
    }
}

pub(super) fn open_rename_dialog(
    window: &mut Window,
    cx: &mut App,
    record_key: RecordKey,
    settings_key: SettingsKey,
    custom_name: String,
    model_name: String,
) {
    let input = cx.new(|cx| {
        let mut input = InputState::new(window, cx).placeholder(model_name);
        input.set_value(custom_name, window, cx);
        input
    });
    window.open_dialog(cx, move |dialog, window, cx| {
        input.update(cx, |input, cx| input.focus(window, cx));
        dialog
            .w(px(420.))
            .title(tr!("device.rename_device"))
            .child(
                v_flex().gap_2().child(control_input(&input)).child(
                    div()
                        .text_caption()
                        .text_color(theme::palette(cx).text_muted)
                        .child(tr!("device.leave_blank_to_use_the_model_name")),
                ),
            )
            .footer(save_cancel_footer())
            .on_ok({
                let input = input.clone();
                let record_key = record_key.clone();
                let settings_key = settings_key.clone();
                move |_, _, cx| {
                    let custom_name = input.read(cx).value().to_string();
                    AppState::apply(cx, |state| {
                        state.commit_device_custom_name(&record_key, &settings_key, &custom_name)
                    });
                    true
                }
            })
    });
}

fn connection_view(
    record: &DeviceRecord,
    connectivity: Connectivity,
    pal: Palette,
    saved_transport: Option<ObservedConnection>,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .items_center()
        .text_caption()
        .text_color(pal.text_muted)
        .child(connectivity_dot(connectivity, pal))
        .child(connectivity.label())
        .child("·")
        .child(transport_icon(record, saved_transport, pal).size_3())
        .child(div().min_w_0().truncate().child(connection_summary(record)))
}

pub(super) fn device_photo(state: &AppState, record: &DeviceRecord, pal: Palette) -> Div {
    let light_enabled =
        record.kind == DeviceKind::Light && state.light_enabled_for(&record.device_key());
    let light_settings = state.light_for(&record.device_key());
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        // A light's glow reaches past its frame.
        .when(record.kind != DeviceKind::Light, Styled::overflow_hidden)
        // The green hardware LED is baked into several product renders.
        // Dimming the complete render is the only truthful treatment available
        // for an offline device without generating a second asset that edits
        // the manufacturer's artwork.
        .opacity(if record.is_online() { 1. } else { 0.38 })
        .when_some(keyboard_glow(state, record), |this, (geom, color)| {
            this.child(glow_canvas(geom, color))
        })
        .child(device_image(record, light_enabled, light_settings, pal))
}

/// Sized with `max_*` rather than `size_full` so the image is bounded by the
/// container but keeps its intrinsic aspect: `size_full` makes gpui's `img`
/// fall back to the raw pixel dimensions when the box can't fully constrain it,
/// which (with an `overflow_hidden` parent) cropped the device into a zoomed
/// close-up. `object_fit` defaults to `Contain`, so the whole device shows.
fn device_image(
    record: &DeviceRecord,
    light_enabled: bool,
    light_settings: LightSettings,
    pal: Palette,
) -> AnyElement {
    if record.kind == DeviceKind::Light {
        return light_visual::gallery(
            record.asset.as_ref(),
            light_visual::LightView {
                online: record.is_online(),
                enabled: light_enabled,
            },
            light_settings,
            pal,
        )
        .into_any_element();
    }
    if let Some(path) = record
        .asset
        .as_ref()
        .and_then(|a| a.hero_image_path.clone())
    {
        return crate::services::assets::ScaledImage::fill_stage(path).into_any_element();
    }
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .child(kind_glyph(record.kind).size_12().text_color(pal.text_muted))
        .into_any_element()
}

/// Stands in for a device without a picture, so it still reads as what it is.
fn kind_glyph(kind: DeviceKind) -> Icon {
    let path = match kind {
        DeviceKind::Mouse | DeviceKind::Trackball => "action-icons/mouse.svg",
        kind if kind.is_keyboard_family() => "action-icons/keyboard.svg",
        DeviceKind::Headset => "action-icons/volume-2.svg",
        DeviceKind::Camera => "action-icons/camera.svg",
        _ => return Icon::new(IconName::Cpu),
    };
    Icon::empty().path(path)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ConnectionGlyph {
    Bluetooth,
    Bolt,
    Unifying,
    /// A receiver with no logo of its own: Nano and Lightspeed.
    Dongle,
    Cable,
    Unknown,
}

impl ConnectionGlyph {
    pub(super) const fn path(self) -> &'static str {
        match self {
            Self::Bluetooth => "action-icons/bluetooth.svg",
            Self::Bolt => "action-icons/bolt.svg",
            Self::Unifying => "action-icons/unifying.svg",
            Self::Dongle | Self::Cable => "action-icons/usb.svg",
            Self::Unknown => "action-icons/circle-dot.svg",
        }
    }
}

/// A `Direct` route carries the vendor/product id of the HID node this session
/// actually enumerated, which — for a multi-transport device — pinpoints the
/// transport that's live *right now* via
/// [`DeviceModelInfo::transport_for_product_id`], rather than guessing from the
/// static, unordered transport flags (which mislabeled a USB-connected
/// multi-transport device as Bluetooth — issue #1218). Offline cards retain the
/// last observed mode, or an unambiguous recorded link after restart; radio
/// support alone does not select Bluetooth.
pub(super) fn connection_glyph(
    route: Option<&DeviceRoute>,
    receiver_brand: Option<ReceiverBrand>,
    model: Option<&DeviceModelInfo>,
    saved_transport: Option<ObservedConnection>,
) -> ConnectionGlyph {
    let direct_transport = match route {
        Some(DeviceRoute::Direct { product_id, .. }) => {
            model.and_then(|m| m.transport_for_product_id(*product_id))
        }
        None => match saved_transport {
            Some(ObservedConnection::Direct(transport)) => Some(transport),
            Some(ObservedConnection::Receiver(_)) | None => None,
        },
        Some(
            DeviceRoute::Bolt { .. } | DeviceRoute::Unifying { .. } | DeviceRoute::RawHid { .. },
        ) => None,
    };
    if let Some(transport) = direct_transport {
        return match transport {
            ModelTransport::Equad | ModelTransport::Usb => ConnectionGlyph::Cable,
            ModelTransport::Bluetooth | ModelTransport::Btle => ConnectionGlyph::Bluetooth,
        };
    }

    match (route, saved_transport) {
        (Some(DeviceRoute::Bolt { .. }), _)
        | (None, Some(ObservedConnection::Receiver(ReceiverProtocol::Bolt))) => {
            ConnectionGlyph::Bolt
        }
        // Nano and Lightspeed receivers speak the Unifying protocol but are
        // not Unifying receivers.
        (Some(DeviceRoute::Unifying { .. }), _) => match receiver_brand {
            Some(ReceiverBrand::Nano | ReceiverBrand::Lightspeed) => ConnectionGlyph::Dongle,
            Some(ReceiverBrand::Bolt | ReceiverBrand::Unifying) | None => ConnectionGlyph::Unifying,
        },
        (None, Some(ObservedConnection::Receiver(ReceiverProtocol::Unifying))) => {
            ConnectionGlyph::Unifying
        }
        // An offline model's radio capabilities do not identify a connection.
        // Preserve the wired-only fallback; ambiguous offline links stay neutral.
        (Some(DeviceRoute::Direct { .. }) | None, _) => match model.map(|m| m.transports) {
            Some(t) if (t.usb || t.equad) && !t.bluetooth && !t.btle => ConnectionGlyph::Cable,
            // A 0x0003 v0 snapshot reports no transport bits at all. An
            // online direct device that cannot report one is an old wired
            // product (the G302), so show the cable instead of assuming
            // Bluetooth; a radio-capable table keeps that fallback below.
            Some(t) if !t.usb && !t.equad && !t.bluetooth && !t.btle && route.is_some() => {
                ConnectionGlyph::Cable
            }
            _ if route.is_some() => ConnectionGlyph::Bluetooth,
            _ => ConnectionGlyph::Unknown,
        },
        (Some(DeviceRoute::RawHid { .. }), _) => ConnectionGlyph::Cable,
    }
}

/// The device set is *unknown* here, not empty, so this keeps the quiet loading
/// frame rather than flashing the add-device empty state (icon, headline, CTA)
/// at a user whose devices are about to appear.
pub(super) fn device_scanning_state(cx: &App) -> Div {
    loading_body(tr!("agent.scanning_for_devices"), cx)
        .flex_1()
        .w_full()
        .min_h_0()
}

/// Scanning never completed and won't just by waiting, so showing a spinner (or
/// claiming "no devices") would both be wrong. The agent keeps retrying and a
/// recovery flows back in as a regular snapshot.
pub(super) fn scanning_unavailable_state(cx: &App) -> Div {
    notice_body(
        tr!("agent.device_scanning_is_unavailable"),
        tr!("agent.device_scan_failure_description"),
        cx,
    )
    .flex_1()
    .w_full()
    .min_h_0()
}

pub(super) fn device_empty_state(cx: &App) -> Div {
    let pal = theme::palette(cx);
    v_flex()
        .flex_1()
        .w_full()
        .min_h_0()
        .items_center()
        .justify_center()
        .gap_4()
        .p_8()
        .relative()
        .overflow_hidden()
        .child(stage_light(pal))
        .child(
            Icon::new(IconName::Search)
                .size_8()
                .text_color(pal.text_muted),
        )
        .child(div().text_title().child(tr!("device.no_devices_connected")))
        .child(
            div()
                .max_w(ContentWidth::Narrow.rems())
                .text_body()
                .text_center()
                .child(tr!("device.device_connection_help")),
        )
        .child(add_device_button("empty-add-device"))
        .child(
            div()
                .mt_1()
                .max_w(ContentWidth::Narrow.rems())
                .text_caption()
                .text_center()
                .text_color(pal.text_muted)
                .child(tr!("device.quit_logi_options_hid_access")),
        )
}
