//! The Device tab's lead card: a photo of the selected device beside what it
//! is and the switch that hands it to OpenLogi.

use gpui::{
    AnyElement, App, Div, InteractiveElement as _, IntoElement, ParentElement as _, Rems,
    SharedString, Styled as _, div, linear_color_stop, linear_gradient,
    prelude::FluentBuilder as _, px, rems,
};
use gpui_kit::component::{Selectable as _, h_flex};
use openlogi_core::device::{A50_VOLUME_MAX, CHAT_MIX_GAME_END, DeviceKind, HeadsetBluetooth};

use super::TabColumns;
use crate::app::home::{device_photo, rename_action};
use crate::app::widgets::{connection_summary, kind_label};
use crate::state::{AppState, DeviceRecord, StateEvents};
use crate::ui::battery::glance_hint;
use crate::ui::components::{Toggle, control_button, divided_rows, toggle_row};
use crate::ui::section::settings_group;
use crate::ui::theme::{self, Palette, Typography as _};

const PHOTO_W: Rems = rems(21.25);

pub(super) fn overview_card(columns: TabColumns, cx: &App) -> Option<AnyElement> {
    let pal = theme::palette(cx);
    let state = AppState::try_read(cx)?;
    let record = state.current_record()?;
    // One pixel inside the card's corner: the photo's backdrop sits within the
    // card's border, and an overflow clip is square.
    let corner = (pal.card_radius - px(1.)).max(px(0.));
    let photo = div()
        .debug_selector(|| "device-photo".into())
        .relative()
        .flex_none()
        .bg(linear_gradient(
            180.,
            linear_color_stop(pal.panel, 0.),
            linear_color_stop(pal.page, 1.),
        ))
        .border_color(pal.border)
        .child(
            div()
                .absolute()
                .inset_4()
                .child(device_photo(state, record, pal)),
        );
    let facts = div()
        .debug_selector(|| "device-facts".into())
        .p(theme::CARD_PAD.rems())
        .child(divided_rows(
            identity_rows(record, pal).chain([device_enabled_row(
                state.device_enabled(&record.config_key),
                pal,
            )
            .into_any_element()]),
            pal,
        ));
    let card = settings_group(pal);
    Some(
        match columns {
            TabColumns::SideBySide => card
                .flex_row()
                .child(
                    photo
                        .w(PHOTO_W)
                        .min_h(px(theme::GALLERY_PHOTO_H))
                        .rounded_l(corner)
                        .border_r_1(),
                )
                .child(facts.flex_1().min_w_0()),
            TabColumns::Stacked => card
                .child(
                    photo
                        .w_full()
                        .h(px(theme::GALLERY_PHOTO_H))
                        .rounded_t(corner)
                        .border_b_1(),
                )
                .child(facts.w_full()),
        }
        .into_any_element(),
    )
}

/// Ends with the identifier a support question asks for: the serial, or the
/// configuration key for a device that reports none.
fn identity_rows(record: &DeviceRecord, pal: Palette) -> impl Iterator<Item = AnyElement> + use<> {
    // Cameras are plain UVC over the cable — no HID++ route, and their slot is
    // a synthetic 0 that would only mislead next to real receiver slots.
    let connection = if matches!(record.kind, DeviceKind::Camera) {
        tr!("device.usb").to_string()
    } else {
        connection_summary(record)
    };
    let model = record
        .custom_name()
        .map(|_| (kind_label(record.kind).into(), record.model_name.clone()));
    let online = record.is_online();
    let battery = record
        .battery
        .as_ref()
        .map(|battery| (tr!("device.battery"), glance_hint(battery, online)));
    let chat_mix = record.chat_mix.filter(|_| online).map(|step| {
        (
            tr!("device.chat_mix"),
            tr!("device.chat_mix_balance", step => step.to_string(), maximum => CHAT_MIX_GAME_END.to_string()).to_string(),
        )
    });
    let volume = record.headset_volume.filter(|_| online).map(|step| {
        (
            tr!("device.headset_volume"),
            format!("{step}/{A50_VOLUME_MAX}"),
        )
    });
    let bluetooth = record.headset_bluetooth.filter(|_| online).map(|status| {
        let label = match status {
            HeadsetBluetooth::Unknown => tr!("device.connection_unknown"),
            HeadsetBluetooth::Disconnected => tr!("device.disconnected"),
            HeadsetBluetooth::Connected => tr!("device.connected"),
        };
        (tr!("device.bluetooth"), label.to_string())
    });
    let identifier = record.serial_number.clone().map_or_else(
        || (tr!("device.device_key"), elided_key(&record.config_key)),
        |serial| (tr!("device.serial"), serial),
    );
    let facts = [
        model,
        Some((tr!("device.connection"), connection)),
        battery,
        chat_mix,
        volume,
        bluetooth,
        Some(identifier),
    ];
    std::iter::once(name_row(record, pal).into_any_element()).chain(
        facts
            .into_iter()
            .flatten()
            .map(move |(label, value)| detail_row(label, value, pal).into_any_element()),
    )
}

fn name_row(record: &DeviceRecord, pal: Palette) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap_3()
        .child(
            detail_row(tr!("device.name"), record.display_name.clone(), pal)
                .flex_1()
                .min_w_0(),
        )
        .when(record.persistent, |row| {
            let rename = rename_action(record);
            row.child(
                div()
                    .debug_selector(|| "device-rename".into())
                    .flex_none()
                    .child(
                        control_button("device-rename")
                            .label(tr!("common.rename_dialog"))
                            .on_click(move |_, window, cx| rename(window, cx)),
                    ),
            )
        })
}

/// The label takes the same colour as a setting's title so the tab's rows read
/// as one column. It keeps its full width in every language (#1856).
fn detail_row(label: SharedString, value: String, pal: Palette) -> Div {
    let row = h_flex();
    #[cfg(test)]
    let row = row.debug_selector(|| format!("{label}={value}"));
    row.w_full()
        .items_start()
        .gap_4()
        .text_body()
        .child(div().flex_none().text_color(pal.text_primary).child(label))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_right()
                .text_color(pal.text_muted)
                .child(value),
        )
}

pub(super) fn device_enabled_row(device_enabled: bool, pal: Palette) -> impl IntoElement {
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
                        .and_then(DeviceRecord::settings_key)
                        .map_or_else(StateEvents::none, |key| {
                            state.commit_device_enabled(&key, enabled)
                        })
                });
            }),
    )
}

/// A camera's config key embeds the OS device path, which would wrap the
/// details card. The full key stays in the config file for copying.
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
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div, px, size,
    };

    use super::{detail_row, device_enabled_row, elided_key};
    use crate::services::i18n::LOCALE_LOCK;
    use crate::ui::theme;

    struct HeadsetDetails(crate::state::Link);

    impl Render for HeadsetDetails {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            use openlogi_core::device::{DeviceKind, HeadsetBluetooth};

            let mut headset = super::super::super::tests::record(DeviceKind::Headset, None);
            headset.presence = crate::state::Presence::Listed(self.0);
            headset.chat_mix = Some(6);
            headset.headset_volume = Some(13);
            headset.headset_bluetooth = Some(HeadsetBluetooth::Connected);
            div()
                .w(px(300.))
                .children(super::identity_rows(&headset, theme::palette(cx)))
        }
    }

    #[gpui::test]
    fn headset_balance_uses_selected_locale(cx: &mut TestAppContext) {
        use crate::state::Link;
        let _locale = LOCALE_LOCK.lock().unwrap();
        let previous = rust_i18n::locale().to_string();
        rust_i18n::set_locale("en");
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|_, _| HeadsetDetails(Link::Online));
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        for fact in [
            "ChatMix=Voice  ·  6/12  ·  Game",
            "Headset volume=13/21",
            "Bluetooth=Connected",
        ] {
            assert!(cx.debug_bounds(fact).is_some(), "{fact}");
        }

        rust_i18n::set_locale("de");
        for link in [Link::Online, Link::Offline] {
            cx.update(|window, cx| {
                view.update(cx, |view, cx| {
                    view.0 = link;
                    cx.notify();
                });
                window.draw(cx).clear(cx);
            });
            for fact in [
                "ChatMix=Sprache  ·  6/12  ·  Spiel",
                "Headset-Lautstärke=13/21",
                "Bluetooth=Verbunden",
            ] {
                assert_eq!(
                    cx.debug_bounds(fact).is_some(),
                    link == Link::Online,
                    "{fact}"
                );
            }
        }
        rust_i18n::set_locale(&previous);
    }

    /// A short and a long fact at the narrowest card's inner width.
    struct DetailRowsHost;

    impl Render for DetailRowsHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let pal = theme::palette(cx);
            let row = |selector: &'static str, value: &str| {
                div()
                    .debug_selector(move || selector.into())
                    .child(detail_row("Geräteschlüssel".into(), value.to_owned(), pal))
            };
            div()
                .w(px(300.))
                .child(row("short-fact", "unit:4f4c4401"))
                .child(row("long-fact", &elided_key(&"camera:0x1123".repeat(8))))
        }
    }

    #[gpui::test]
    fn a_long_device_key_wraps_beside_its_label(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_view, cx) = cx.add_window_view(|_, _| DetailRowsHost);
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let mut height = |selector| {
            cx.debug_bounds(selector)
                .expect("the fact renders")
                .size
                .height
        };
        assert!(
            height("long-fact") >= height("short-fact") * 2.,
            "a key too long for its card must wrap, not run out of the card"
        );
    }

    /// A card-like width, so a long caption has to wrap.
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
