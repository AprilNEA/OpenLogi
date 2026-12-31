//! Theme-aware battery visuals and readouts.
//!
//! The device gallery and the detail header use this component, and the
//! device-details card its words, so charge thresholds, status labels, and the
//! cold-start charging state stay consistent.

use gpui::{
    App, BorderStyle, Bounds, Corners, FontWeight, Hsla, IntoElement, ParentElement, PathBuilder,
    RenderOnce, Styled, Window, canvas, point, prelude::FluentBuilder as _, px, quad, rgb, size,
};
use gpui_kit::component::h_flex;
use openlogi_core::device::{BatteryAttention, BatteryInfo, BatteryLevel, BatteryStatus};

use super::theme::{self, Palette, Typography as _};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChargeReading {
    Percent(u8),
    /// The device has no state-of-charge gauge, so there is no percentage to show.
    Level(BatteryLevel),
    NoReading,
}

fn charge_reading(battery: &BatteryInfo) -> ChargeReading {
    match battery.percentage {
        Some(percentage) => ChargeReading::Percent(percentage),
        None if battery.level == BatteryLevel::Unknown => ChargeReading::NoReading,
        None => ChargeReading::Level(battery.level),
    }
}

pub(crate) fn battery_charging_no_reading(battery: &BatteryInfo) -> bool {
    battery.status.is_charging() && charge_reading(battery) == ChargeReading::NoReading
}

#[derive(IntoElement)]
pub(crate) struct BatteryIndicator {
    battery: BatteryInfo,
    presentation: Presentation,
}

#[derive(Clone, Copy)]
enum Presentation {
    Inline,
    Glance,
    Status { online: bool },
}

impl BatteryIndicator {
    pub(crate) fn inline(battery: &BatteryInfo) -> Self {
        Self {
            battery: battery.clone(),
            presentation: Presentation::Inline,
        }
    }

    pub(crate) fn glance(battery: &BatteryInfo) -> Self {
        Self {
            battery: battery.clone(),
            presentation: Presentation::Glance,
        }
    }

    pub(crate) fn status(battery: &BatteryInfo, online: bool) -> Self {
        Self {
            battery: battery.clone(),
            presentation: Presentation::Status { online },
        }
    }
}

impl RenderOnce for BatteryIndicator {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let pal = theme::palette(cx);
        match self.presentation {
            Presentation::Inline => inline_readout(&self.battery, pal).into_any_element(),
            Presentation::Glance => glance_readout(&self.battery, pal).into_any_element(),
            Presentation::Status { online } => {
                status_readout(&self.battery, online, pal).into_any_element()
            }
        }
    }
}

fn inline_readout(battery: &BatteryInfo, pal: Palette) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2()
        .text_caption()
        .child(battery_glyph(battery, pal, pal.page))
        .child(
            gpui::div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.text_primary)
                .child(ValueSlot::new(battery)),
        )
}

fn glance_readout(battery: &BatteryInfo, pal: Palette) -> impl IntoElement {
    h_flex()
        .items_center()
        .gap_2()
        .text_caption()
        .child(battery_glyph(battery, pal, pal.panel))
}

fn status_readout(battery: &BatteryInfo, online: bool, pal: Palette) -> impl IntoElement {
    h_flex()
        .w_full()
        .items_center()
        .gap_2()
        .text_caption()
        .child(battery_glyph(battery, pal, pal.panel))
        .child(
            gpui::div()
                .font_weight(FontWeight::MEDIUM)
                .text_color(pal.text_primary)
                .child(ValueSlot::new(battery)),
        )
        .when_some(context_label(battery, online), |row, label| {
            row.child(gpui::div().text_color(pal.text_muted).child(label))
        })
}

/// At least as wide as the widest percentage, so a falling charge (74% → 71%,
/// 10% → 9%) moves neither the glyph before the value nor the words after it.
/// The width is measured in the text style the slot renders in, so each
/// presentation reserves its own.
#[derive(IntoElement)]
struct ValueSlot {
    label: String,
}

impl ValueSlot {
    fn new(battery: &BatteryInfo) -> Self {
        Self {
            label: value_label(battery),
        }
    }
}

impl RenderOnce for ValueSlot {
    fn render(self, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let widest = gpui::SharedString::from(percent_label(100));
        let style = window.text_style();
        let run = style.to_run(widest.len());
        let width = window
            .text_system()
            .shape_line(
                widest,
                style.font_size.to_pixels(window.rem_size()),
                &[run],
                None,
            )
            .width
            // A text element lays out at its shaped width rounded up.
            .ceil();
        h_flex()
            .flex_none()
            .min_w(width)
            .justify_end()
            .child(self.label)
    }
}

fn percent_label(percentage: u8) -> String {
    format!("{percentage}%")
}

pub(crate) fn value_label(battery: &BatteryInfo) -> String {
    match charge_reading(battery) {
        ChargeReading::Percent(percentage) => percent_label(percentage),
        ChargeReading::Level(level) => level
            .label_key()
            .map_or_else(|| "—".to_owned(), |key| tr!(key).to_string()),
        ChargeReading::NoReading => {
            if battery.status.is_charging() {
                tr!("device.charging").to_string()
            } else {
                "—".to_owned()
            }
        }
    }
}

/// `None` when it would only repeat [`value_label`]: a level-only "Full" device
/// that reports a full status.
fn secondary_label(battery: &BatteryInfo) -> Option<gpui::SharedString> {
    let label = battery
        .status
        .label_key()
        .map(|key| tr!(key))
        .or_else(|| battery.needs_attention().then(|| tr!("device.low_battery")));
    label.filter(|label| label.as_ref() != value_label(battery))
}

pub(crate) fn glance_hint(battery: &BatteryInfo, online: bool) -> String {
    match context_label(battery, online) {
        Some(context) => format!("{} · {context}", value_label(battery)),
        None => value_label(battery),
    }
}

fn context_label(battery: &BatteryInfo, online: bool) -> Option<String> {
    match (!online, secondary_label(battery)) {
        (true, Some(status)) => Some(format!("{} · {status}", tr!("device.last_known_battery"))),
        (true, None) => Some(tr!("device.last_known_battery").to_string()),
        (false, Some(status)) => Some(status.to_string()),
        (false, None) => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BatteryTone {
    Normal,
    Charging,
    Full,
    Low,
    Critical,
    Error,
}

fn battery_tone(battery: &BatteryInfo) -> BatteryTone {
    if battery.status.is_charging() {
        return BatteryTone::Charging;
    }
    match battery.status {
        BatteryStatus::Error => BatteryTone::Error,
        BatteryStatus::Full => BatteryTone::Full,
        _ => match battery.attention() {
            Some(BatteryAttention::Critical) => BatteryTone::Critical,
            Some(BatteryAttention::Low) => BatteryTone::Low,
            None => BatteryTone::Normal,
        },
    }
}

fn tone_color(tone: BatteryTone, pal: Palette) -> Hsla {
    match tone {
        BatteryTone::Charging | BatteryTone::Full => rgb(theme::STATUS_CONNECTED).into(),
        BatteryTone::Low => rgb(theme::STATUS_CONNECTING).into(),
        BatteryTone::Critical | BatteryTone::Error => rgb(theme::STATUS_DISABLED).into(),
        BatteryTone::Normal => pal.text_primary,
    }
}

/// The glyph's box, in pixels.
const GLYPH_W: f32 = 27.;
const GLYPH_H: f32 = 14.;

#[derive(Clone, Copy)]
enum GlyphMark {
    None,
    Charging,
    Error,
}

#[derive(Clone, Copy)]
struct GlyphPaint {
    percentage: Option<u8>,
    track: Hsla,
    fill: Hsla,
    outline: Hsla,
    mark: GlyphMark,
    mark_color: Hsla,
    mark_contrast: Hsla,
}

fn battery_glyph(battery: &BatteryInfo, pal: Palette, background: Hsla) -> impl IntoElement {
    let tone = battery_tone(battery);
    let color = tone_color(tone, pal);
    let mark = if battery.status.is_charging() {
        GlyphMark::Charging
    } else if battery.status == BatteryStatus::Error {
        GlyphMark::Error
    } else {
        GlyphMark::None
    };
    let paint = GlyphPaint {
        percentage: glyph_fill(charge_reading(battery)),
        track: pal.muted,
        fill: color,
        outline: pal.text_muted.opacity(0.78),
        mark,
        mark_color: color,
        mark_contrast: background,
    };
    canvas(
        move |_, _, _| paint,
        move |bounds, paint, window, _| paint_battery(bounds, paint, window),
    )
    .flex_none()
    .w(px(GLYPH_W))
    .h(px(GLYPH_H))
}

fn paint_battery(bounds: Bounds<gpui::Pixels>, paint: GlyphPaint, window: &mut Window) {
    let width = f32::from(bounds.size.width);
    let height = f32::from(bounds.size.height);
    let cap_width = 2.;
    let body_height = height - 2.;
    let body_width = width - cap_width;
    let body_x = f32::from(bounds.origin.x);
    let body_y = f32::from(bounds.origin.y) + 1.;
    let body = Bounds {
        origin: point(px(body_x), px(body_y)),
        size: size(px(body_width), px(body_height)),
    };
    let terminal_height = body_height * 0.38;
    let terminal = Bounds {
        origin: point(
            px(body_x + body_width - 0.5),
            px(body_y + (body_height - terminal_height) / 2.),
        ),
        size: size(px(cap_width), px(terminal_height)),
    };
    window.paint_quad(quad(
        terminal,
        px(cap_width / 2.),
        paint.outline,
        px(0.),
        paint.outline,
        BorderStyle::default(),
    ));

    let radius = px(3.);
    window.paint_quad(quad(
        body,
        radius,
        paint.track,
        px(1.),
        paint.outline,
        BorderStyle::default(),
    ));

    if let Some(percentage) = paint.percentage.filter(|percentage| *percentage > 0) {
        let inset = 2.;
        let inner_width = body_width - inset * 2.;
        let inner_height = body_height - inset * 2.;
        let fill_width = (inner_width * f32::from(percentage.min(100)) / 100.).max(1.);
        let fill_bounds = Bounds {
            origin: point(px(body_x + inset), px(body_y + inset)),
            size: size(px(fill_width), px(inner_height)),
        };
        let fill_radius: f32 = 1.5;
        let left_radius = px(fill_radius.min(fill_width / 2.));
        let right_radius = px(if percentage >= 96 { fill_radius } else { 0.5 });
        window.paint_quad(quad(
            fill_bounds,
            Corners {
                top_left: left_radius,
                top_right: right_radius,
                bottom_right: right_radius,
                bottom_left: left_radius,
            },
            paint.fill,
            px(0.),
            paint.fill,
            BorderStyle::default(),
        ));
    }

    match paint.mark {
        GlyphMark::None => {}
        GlyphMark::Charging => {
            paint_charging_mark(body, mark_color(paint), window);
        }
        GlyphMark::Error => {
            paint_error_mark(body, mark_color(paint), window);
        }
    }
}

fn mark_color(paint: GlyphPaint) -> Hsla {
    if paint.percentage.is_some_and(|percentage| percentage >= 55) {
        paint.mark_contrast
    } else {
        paint.mark_color
    }
}

fn paint_charging_mark(body: Bounds<gpui::Pixels>, color: Hsla, window: &mut Window) {
    let center_x = f32::from(body.origin.x) + f32::from(body.size.width) / 2.;
    let center_y = f32::from(body.origin.y) + f32::from(body.size.height) / 2.;
    let mark_height = f32::from(body.size.height) * 0.76;
    let mark_width = mark_height * 0.54;
    let mut path = PathBuilder::fill();
    path.add_polygon(
        &[
            point(
                px(center_x + mark_width * 0.12),
                px(center_y - mark_height / 2.),
            ),
            point(
                px(center_x - mark_width * 0.42),
                px(center_y + mark_height * 0.05),
            ),
            point(
                px(center_x - mark_width * 0.06),
                px(center_y + mark_height * 0.05),
            ),
            point(
                px(center_x - mark_width * 0.18),
                px(center_y + mark_height / 2.),
            ),
            point(
                px(center_x + mark_width * 0.45),
                px(center_y - mark_height * 0.12),
            ),
            point(
                px(center_x + mark_width * 0.08),
                px(center_y - mark_height * 0.12),
            ),
        ],
        true,
    );
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn paint_error_mark(body: Bounds<gpui::Pixels>, color: Hsla, window: &mut Window) {
    let center_x = f32::from(body.origin.x) + f32::from(body.size.width) / 2.;
    let center_y = f32::from(body.origin.y) + f32::from(body.size.height) / 2.;
    let height = f32::from(body.size.height);
    let stroke = (height * 0.13).max(1.);
    let line_height = height * 0.34;
    window.paint_quad(quad(
        Bounds {
            origin: point(px(center_x - stroke / 2.), px(center_y - height * 0.32)),
            size: size(px(stroke), px(line_height)),
        },
        px(stroke / 2.),
        color,
        px(0.),
        color,
        BorderStyle::default(),
    ));
    window.paint_quad(quad(
        Bounds {
            origin: point(px(center_x - stroke / 2.), px(center_y + height * 0.2)),
            size: size(px(stroke), px(stroke)),
        },
        px(stroke / 2.),
        color,
        px(0.),
        color,
        BorderStyle::default(),
    ));
}

/// A level-only device fills to a fixed point inside its level's band, so the
/// glyph still reads at a glance.
const fn glyph_fill(reading: ChargeReading) -> Option<u8> {
    match reading {
        ChargeReading::Percent(percentage) => Some(percentage),
        ChargeReading::Level(BatteryLevel::Critical) => Some(10),
        ChargeReading::Level(BatteryLevel::Low) => Some(25),
        ChargeReading::Level(BatteryLevel::Good) => Some(70),
        ChargeReading::Level(BatteryLevel::Full) => Some(100),
        ChargeReading::Level(BatteryLevel::Unknown) | ChargeReading::NoReading => None,
    }
}

#[cfg(test)]
mod tests {
    use gpui::InteractiveElement as _;

    use super::*;

    #[test]
    fn charge_labels_preserve_the_reported_percentage() {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        for (status, expected) in [
            (BatteryStatus::Charging, Some(tr!("device.charging"))),
            (BatteryStatus::Full, Some(tr!("device.full"))),
            (BatteryStatus::Discharging, None),
            (BatteryStatus::Unknown, None),
        ] {
            let battery = BatteryInfo {
                percentage: Some(91),
                level: BatteryLevel::Unknown,
                status,
            };
            assert_eq!(value_label(&battery), "91%");
            assert_eq!(secondary_label(&battery), expected);
            assert_eq!(
                glance_hint(&battery, true),
                expected.map_or_else(|| "91%".to_owned(), |label| format!("91% · {label}"))
            );
        }
    }

    #[test]
    fn charge_labels_follow_the_selected_locale() {
        let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
        let previous = rust_i18n::locale().to_string();
        let mut battery = BatteryInfo {
            percentage: Some(91),
            level: BatteryLevel::Unknown,
            status: BatteryStatus::Charging,
        };
        for (locale, charging, full) in [("en", "Charging", "Full"), ("de", "Wird geladen", "Voll")]
        {
            rust_i18n::set_locale(locale);
            for (status, label) in [
                (BatteryStatus::Charging, charging),
                (BatteryStatus::Full, full),
            ] {
                battery.status = status;
                assert_eq!(secondary_label(&battery).as_deref(), Some(label));
                assert_eq!(glance_hint(&battery, true), format!("91% · {label}"));
                assert_eq!(value_label(&battery), "91%");
            }
        }
        rust_i18n::set_locale(&previous);
    }

    /// Title-bar readouts at a one-, two- and three-digit charge, each in a
    /// box as wide as its content.
    struct InlineReadouts;

    impl gpui::Render for InlineReadouts {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            gpui_kit::component::v_flex()
                .items_start()
                .children([9, 74, 100].map(|percentage| {
                    gpui::div()
                        .debug_selector(move || format!("inline-{percentage}"))
                        .child(BatteryIndicator::inline(&BatteryInfo {
                            percentage: Some(percentage),
                            level: BatteryLevel::Good,
                            status: BatteryStatus::Discharging,
                        }))
                }))
        }
    }

    /// A falling charge must not resize the title-bar readout, or the glyph
    /// beside it jumps whenever the digit count changes.
    #[gpui::test]
    fn the_inline_readout_keeps_its_width_as_the_charge_falls(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|_, _| InlineReadouts);
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let width = |cx: &mut gpui::VisualTestContext, selector| {
            cx.debug_bounds(selector)
                .expect("the readout renders")
                .size
                .width
        };
        let full = width(cx, "inline-100");
        assert_eq!(width(cx, "inline-74"), full);
        assert_eq!(width(cx, "inline-9"), full);
    }

    #[test]
    fn tone_respects_status_priority_and_discharge_thresholds() {
        let cases = [
            (
                5,
                BatteryLevel::Critical,
                BatteryStatus::Charging,
                BatteryTone::Charging,
            ),
            (
                80,
                BatteryLevel::Good,
                BatteryStatus::Error,
                BatteryTone::Error,
            ),
            (
                5,
                BatteryLevel::Critical,
                BatteryStatus::Full,
                BatteryTone::Full,
            ),
            (
                8,
                BatteryLevel::Critical,
                BatteryStatus::Discharging,
                BatteryTone::Critical,
            ),
            (
                20,
                BatteryLevel::Low,
                BatteryStatus::Discharging,
                BatteryTone::Low,
            ),
            (
                21,
                BatteryLevel::Low,
                BatteryStatus::Discharging,
                BatteryTone::Normal,
            ),
        ];
        for (percentage, level, status, expected) in cases {
            let battery = BatteryInfo {
                percentage: Some(percentage),
                level,
                status,
            };
            assert_eq!(battery_tone(&battery), expected);
        }
    }

    fn level_only(level: BatteryLevel, status: BatteryStatus) -> BatteryInfo {
        BatteryInfo {
            percentage: None,
            level,
            status,
        }
    }

    #[test]
    fn a_reading_without_a_percentage_falls_back_to_the_level() {
        let cases = [
            (
                Some(0),
                BatteryLevel::Good,
                BatteryStatus::Charging,
                ChargeReading::Percent(0),
            ),
            (
                Some(0),
                BatteryLevel::Critical,
                BatteryStatus::Discharging,
                ChargeReading::Percent(0),
            ),
            (
                Some(64),
                BatteryLevel::Good,
                BatteryStatus::Discharging,
                ChargeReading::Percent(64),
            ),
            (
                None,
                BatteryLevel::Good,
                BatteryStatus::Discharging,
                ChargeReading::Level(BatteryLevel::Good),
            ),
            (
                None,
                BatteryLevel::Low,
                BatteryStatus::Charging,
                ChargeReading::Level(BatteryLevel::Low),
            ),
            (
                None,
                BatteryLevel::Unknown,
                BatteryStatus::Charging,
                ChargeReading::NoReading,
            ),
            (
                None,
                BatteryLevel::Unknown,
                BatteryStatus::Unknown,
                ChargeReading::NoReading,
            ),
        ];
        for (percentage, level, status, expected) in cases {
            let battery = BatteryInfo {
                percentage,
                level,
                status,
            };
            assert_eq!(charge_reading(&battery), expected, "{battery:?}");
        }
    }

    #[test]
    fn a_level_only_battery_is_toned_by_its_level() {
        assert_eq!(
            battery_tone(&level_only(BatteryLevel::Critical, BatteryStatus::Charging)),
            BatteryTone::Charging
        );
        assert_eq!(
            battery_tone(&level_only(
                BatteryLevel::Critical,
                BatteryStatus::Discharging
            )),
            BatteryTone::Critical
        );
        assert_eq!(
            battery_tone(&level_only(BatteryLevel::Low, BatteryStatus::Discharging)),
            BatteryTone::Low
        );
        assert_eq!(
            battery_tone(&level_only(BatteryLevel::Good, BatteryStatus::Discharging)),
            BatteryTone::Normal
        );
    }

    #[test]
    fn a_level_only_glyph_fills_inside_its_level_band() {
        assert_eq!(glyph_fill(ChargeReading::Percent(42)), Some(42));
        assert_eq!(
            glyph_fill(ChargeReading::Level(BatteryLevel::Critical)),
            Some(10)
        );
        assert_eq!(
            glyph_fill(ChargeReading::Level(BatteryLevel::Low)),
            Some(25)
        );
        assert_eq!(
            glyph_fill(ChargeReading::Level(BatteryLevel::Good)),
            Some(70)
        );
        assert_eq!(
            glyph_fill(ChargeReading::Level(BatteryLevel::Full)),
            Some(100)
        );
        assert_eq!(glyph_fill(ChargeReading::NoReading), None);
    }
}
