//! RGB device lighting controls and live hero preview.
//!
//! Renders a two-column G HUB-style workspace:
//! - Left column: on/off toggle, zone selector (`Primary` / `Logo`), effect
//!   picker, color swatches + `#RRGGBB` input, speed & brightness sliders, and
//!   one-click cross-device lighting sync when multiple RGB devices exist.
//! - Right column: the device's real `front.png` render with live zone glow
//!   overlays painted from `metadata.json` lighting zones (or a keyboard's
//!   baked `glow` geometry as fallback), plus a compact status footer.

use std::sync::Arc;

use gpui::{
    AppContext as _, Context, Entity, Focusable as _, InteractiveElement, IntoElement, ObjectFit,
    ParentElement, Render, Role, SharedString, StatefulInteractiveElement as _, Styled,
    StyledImage as _, Subscription, Toggled, Window, div, img, prelude::FluentBuilder as _, px,
    rgb,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::{
    Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonGroup, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    slider::Slider,
    v_flex,
};
use openlogi_core::color::Rgb;
use openlogi_core::config::Lighting;
use openlogi_core::device::DeviceKind;
use openlogi_core::hid::LightingEffect;

use super::zone_preview::{ZoneGlowSpec, ZonePreview, zone_backlight_canvas};
use crate::app::{glow_canvas, keyboard_glow};
use crate::state::{
    AppState, DeviceKey, LightingSyncDevice, LightingSyncStatus, LightingSyncSummary, Load,
    StateEvent,
};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::components::{PanelCard, Toggle, toggle_row};
use crate::ui::slider_row::SliderRow;
use crate::ui::theme::{self, FocusRingStyle as _, Palette, Typography as _};

const SWATCH: f32 = 28.;
const STAGE_MIN_H_WIDE: f32 = 380.;
const STAGE_MIN_H_STACKED: f32 = 240.;
/// Maximum hero render box inside the preview stage.
const HERO_MAX_W_KEYBOARD: f32 = 640.;
const HERO_MAX_H_KEYBOARD: f32 = 260.;
const HERO_MAX_W_MOUSE: f32 = 320.;
const HERO_MAX_H_MOUSE: f32 = 380.;

/// Preset colors. Deliberately small — covering common RGB accent colors.
const PALETTE: &[Rgb] = &[
    Rgb::new(0xff, 0x3b, 0x30),
    Rgb::new(0xff, 0x95, 0x00),
    Rgb::new(0xff, 0xcc, 0x00),
    Rgb::new(0x34, 0xc7, 0x59),
    Rgb::new(0x00, 0xc7, 0xbe),
    Rgb::new(0x00, 0x7a, 0xff),
    Rgb::new(0x58, 0x56, 0xd6),
    Rgb::new(0xaf, 0x52, 0xde),
    Rgb::WHITE,
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum LightingZoneSelection {
    #[default]
    Primary,
    Secondary,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum HexEdit {
    Clean,
    Editing {
        key: crate::state::DeviceKey,
        zone: LightingZoneSelection,
        baseline: Rgb,
    },
}

pub struct LightingPanel {
    brightness: CommitSlider<u8>,
    period_ms: CommitSlider<u16>,
    zone: LightingZoneSelection,
    hex_edit: HexEdit,
    hex_input: Option<Entity<InputState>>,
    hex_sub: Option<Subscription>,
    _state_obs: Subscription,
}

impl LightingPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let initial_lighting = AppState::try_read(cx).map_or_default(AppState::lighting);
        // The slider drives the device only on release, to avoid streaming a
        // frame burst to the hardware for every intermediate drag value.
        let brightness = CommitSlider::new(
            SliderRange::new(0, 100).step(5.),
            initial_lighting.brightness,
            cx,
            |_, pct, cx| {
                AppState::apply(cx, |state| {
                    let mut lighting = state.lighting();
                    lighting.enabled = true;
                    lighting.brightness = pct;
                    state.commit_lighting(lighting)
                });
            },
        );
        let period_ms = CommitSlider::new(
            SliderRange::new(1000_u16, 10_000_u16).step(500.),
            initial_lighting.period_ms.unwrap_or(3000),
            cx,
            |_, ms, cx| {
                AppState::apply(cx, |state| {
                    let mut lighting = state.lighting();
                    lighting.enabled = true;
                    lighting.period_ms = Some(ms);
                    state.commit_lighting(lighting)
                });
            },
        );
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::LightingChanged(_)
                    | StateEvent::InventoryChanged
                    | StateEvent::DeviceSelected(_)
            )
        });
        Self {
            brightness,
            period_ms,
            zone: LightingZoneSelection::Primary,
            hex_edit: HexEdit::Clean,
            hex_input: None,
            hex_sub: None,
            _state_obs: state_obs,
        }
    }

    fn ensure_hex_input(&mut self, color: Rgb, window: &mut Window, cx: &mut Context<Self>) {
        if self.hex_input.is_some() {
            return;
        }
        let input = cx.new(|cx| {
            let mut state = InputState::new(window, cx).placeholder("#RRGGBB");
            state.set_value(format!("#{:06X}", color.packed()), window, cx);
            state
        });
        let sub = cx.subscribe(&input, |this, input, event: &InputEvent, cx| match event {
            InputEvent::Change => {
                let Some(key) = AppState::try_read(cx).and_then(|s| {
                    s.current_record()
                        .map(crate::state::DeviceRecord::device_key)
                }) else {
                    return;
                };
                let zone = this.zone;
                let baseline = AppState::try_read(cx).map_or(Rgb::WHITE, |state| {
                    let lighting = state.lighting();
                    match zone {
                        LightingZoneSelection::Primary => lighting.color,
                        LightingZoneSelection::Secondary => {
                            lighting.secondary_color.unwrap_or(lighting.color)
                        }
                    }
                });
                let expected = format!("#{:06X}", baseline.packed());
                if input
                    .read(cx)
                    .value()
                    .trim()
                    .eq_ignore_ascii_case(&expected)
                {
                    this.hex_edit = HexEdit::Clean;
                } else {
                    this.hex_edit = HexEdit::Editing {
                        key,
                        zone,
                        baseline,
                    };
                }
            }
            InputEvent::PressEnter { .. } | InputEvent::Blur => {
                let draft = std::mem::replace(&mut this.hex_edit, HexEdit::Clean);
                let current_key = AppState::try_read(cx).and_then(|s| {
                    s.current_record()
                        .map(crate::state::DeviceRecord::device_key)
                });
                let raw = input.read(cx).value().to_string();
                if let Some((zone, parsed)) =
                    resolve_hex_commit(draft, current_key.as_ref(), this.zone, &raw)
                {
                    AppState::apply(cx, |state| {
                        let mut next = state.lighting();
                        next.enabled = true;
                        match zone {
                            LightingZoneSelection::Primary => next.color = parsed,
                            LightingZoneSelection::Secondary => next.secondary_color = Some(parsed),
                        }
                        state.commit_lighting(next)
                    });
                }
            }
            InputEvent::Focus => {}
        });
        self.hex_input = Some(input);
        self.hex_sub = Some(sub);
    }

    fn sync_hex_input(&self, color: Rgb, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = &self.hex_input {
            let expected = format!("#{:06X}", color.packed());
            let focused = input.read(cx).focus_handle(cx).is_focused(window);
            if !focused && input.read(cx).value().as_ref() != expected {
                input.update(cx, |state, cx| state.set_value(expected, window, cx));
            }
        }
    }
}

fn resolve_hex_commit(
    draft: HexEdit,
    current_key: Option<&DeviceKey>,
    current_zone: LightingZoneSelection,
    raw: &str,
) -> Option<(LightingZoneSelection, Rgb)> {
    let HexEdit::Editing {
        key,
        zone,
        baseline,
    } = draft
    else {
        return None;
    };
    if current_key != Some(&key) || current_zone != zone {
        return None;
    }
    let trimmed = raw.trim().trim_start_matches('#');
    if trimmed.len() != 6 {
        return None;
    }
    let parsed = trimmed.parse::<Rgb>().ok()?;
    (parsed != baseline).then_some((zone, parsed))
}

struct LightingViewSnapshot {
    display_name: String,
    is_keyboard: bool,
    online: bool,
    battery_pct: Option<u8>,
    image_path: Option<std::path::PathBuf>,
    png_dims: (u32, u32),
    zone_preview: Option<Arc<ZonePreview>>,
    fallback_glow: Option<(Arc<crate::services::assets::GlowGeometry>, gpui::Hsla)>,
    has_multi_zone: bool,
    effects: Vec<LightingEffect>,
    sync_summary: LightingSyncSummary,
}

impl LightingViewSnapshot {
    fn read(cx: &gpui::App, lighting: &Lighting) -> Self {
        let Some(state) = AppState::try_read(cx) else {
            return Self {
                display_name: String::new(),
                is_keyboard: true,
                online: false,
                battery_pct: None,
                image_path: None,
                png_dims: (0, 0),
                zone_preview: None,
                fallback_glow: None,
                has_multi_zone: false,
                effects: vec![LightingEffect::Solid],
                sync_summary: LightingSyncSummary::default(),
            };
        };
        let record = state.current_record();
        let kind = record.map_or(DeviceKind::Keyboard, |r| r.kind);
        let asset = record.and_then(|r| r.asset.as_ref());
        let zone_preview = asset.and_then(ZonePreview::for_asset);
        let caps = record.and_then(|r| r.capabilities);
        let multi_from_caps = caps.is_some_and(|c| c.color_led_nv || c.rgb_power_config);
        let preview_has_both = zone_preview
            .as_ref()
            .is_some_and(|z| z.has_primary_zone() && z.has_branding_zone());
        let (has_multi_zone, effects) = match state.current_lighting_info_load() {
            Load::Ready(info) => {
                let multi = info.caps.zones.len() >= 2 || preview_has_both || multi_from_caps;
                let mut list: Vec<LightingEffect> = LightingEffect::ALL
                    .into_iter()
                    .filter(|eff| {
                        info.caps
                            .zones
                            .iter()
                            .any(|z| z.supported_effects.contains(eff))
                    })
                    .collect();
                if list.is_empty() {
                    list.push(LightingEffect::Solid);
                }
                (multi, list)
            }
            _ => (
                // Never guess Breathing/Color Cycle when the device's lighting
                // capability read is unknown or failed; offer only Solid until
                // measured support arrives.
                multi_from_caps || preview_has_both,
                vec![LightingEffect::Solid],
            ),
        };
        Self {
            display_name: record.map_or_else(String::new, |r| r.display_name.clone()),
            is_keyboard: matches!(kind, DeviceKind::Keyboard | DeviceKind::Numpad),
            online: record.is_some_and(crate::state::DeviceRecord::is_online),
            battery_pct: record
                .and_then(|r| r.battery.as_ref())
                .and_then(|b| b.percentage),
            image_path: asset.map(|a| {
                a.hero_image_path
                    .clone()
                    .unwrap_or_else(|| a.image_path.clone())
            }),
            png_dims: asset.map_or(
                (0, 0),
                crate::services::assets::ResolvedAsset::preview_dimensions,
            ),
            zone_preview,
            fallback_glow: record.and_then(|r| keyboard_glow(state, r)),
            has_multi_zone,
            effects,
            sync_summary: state.lighting_sync_summary(lighting),
        }
    }
}

impl LightingPanel {
    fn render_controls(
        &self,
        snapshot: &LightingViewSnapshot,
        lighting: &Lighting,
        active_color: Rgb,
        panel: &Entity<Self>,
        pal: Palette,
    ) -> impl IntoElement + use<> {
        let zone_row = snapshot.has_multi_zone.then(|| {
            zone_selector_section(self.zone, lighting.secondary_color.is_some(), panel, pal)
        });
        let effect_row = (snapshot.effects.len() > 1)
            .then(|| effect_selector_section(&snapshot.effects, lighting.effect, pal));
        let color_row = (lighting.effect != LightingEffect::ColorCycle).then(|| {
            color_picker_section(
                active_color,
                self.zone,
                lighting,
                self.hex_input.as_ref(),
                pal,
            )
        });
        let show_speed = lighting.effect != LightingEffect::Solid;
        let (toggle_title, toggle_desc) = if snapshot.is_keyboard {
            (
                tr!("device.light_the_keys"),
                tr!("lighting.keyboard_lighting_description"),
            )
        } else {
            (
                tr!("device.light_the_device"),
                tr!("lighting.device_lighting_description"),
            )
        };

        v_flex()
            .gap_4()
            .w_full()
            .child(toggle_row(
                "light-row",
                pal,
                toggle_title,
                toggle_desc,
                Toggle::new("light-toggle")
                    .selected(lighting.enabled)
                    .on_change(|enabled, _window, cx| {
                        AppState::apply(cx, |state| {
                            let mut next = state.lighting();
                            next.enabled = *enabled;
                            state.commit_lighting(next)
                        });
                    }),
            ))
            .children(zone_row)
            .children(effect_row)
            .children(color_row)
            .when(show_speed, |col| {
                col.child(
                    SliderRow::new(
                        tr!("lighting.speed"),
                        Slider::new(self.period_ms.slider()).horizontal(),
                    )
                    .value(
                        format!(
                            "{:.1} s",
                            f32::from(self.period_ms.shown(lighting.period_ms.unwrap_or(3000)))
                                / 1000.0
                        ),
                        ["10.0 s"],
                    ),
                )
            })
            .child(
                SliderRow::new(
                    tr!("camera.brightness"),
                    Slider::new(self.brightness.slider()).horizontal(),
                )
                .value(
                    format!("{}%", self.brightness.shown(lighting.brightness)),
                    ["100%"],
                ),
            )
    }
}

fn effect_selector_section(
    effects: &[LightingEffect],
    current: LightingEffect,
    pal: Palette,
) -> impl IntoElement + use<> {
    let buttons: Vec<_> = effects
        .iter()
        .enumerate()
        .map(|(i, &effect)| {
            Button::new(("lighting-effect-btn", i))
                .compact()
                .outline()
                .selected(current == effect)
                .label(effect_label(effect))
                .on_click(move |_event, _window, cx| {
                    AppState::apply(cx, |state| {
                        let mut next = state.lighting();
                        next.enabled = true;
                        next.effect = effect;
                        state.commit_lighting(next)
                    });
                })
        })
        .collect();
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("lighting.effect")),
        )
        .child(h_flex().w_full().flex_wrap().gap_1p5().children(buttons))
}

fn color_picker_section(
    active_color: Rgb,
    zone: LightingZoneSelection,
    lighting: &Lighting,
    hex_input: Option<&Entity<InputState>>,
    pal: Palette,
) -> impl IntoElement + use<> {
    let swatches: Vec<_> = PALETTE
        .iter()
        .map(|&color| swatch(color, active_color, zone, lighting, pal))
        .collect();
    v_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("lighting.custom_hex")),
                )
                .when_some(hex_input, |row, input| {
                    row.child(
                        div()
                            .w(px(108.))
                            .flex_shrink_0()
                            .child(Input::new(input).small()),
                    )
                }),
        )
        .child(h_flex().w_full().gap_2().flex_wrap().children(swatches))
}

fn zone_selector_section(
    zone: LightingZoneSelection,
    has_secondary: bool,
    panel: &Entity<LightingPanel>,
    pal: Palette,
) -> impl IntoElement {
    let p_primary = panel.clone();
    let p_secondary = panel.clone();
    let is_primary = zone == LightingZoneSelection::Primary;
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("lighting.zone")),
                )
                .when(!is_primary && has_secondary, |row| {
                    row.child(
                        Button::new("lighting-sync-zones")
                            .small()
                            .ghost()
                            .label(tr!("lighting.sync_zones"))
                            .on_click(|_, _, cx| {
                                AppState::apply(cx, |state| {
                                    let mut next = state.lighting();
                                    next.secondary_color = None;
                                    state.commit_lighting(next)
                                });
                            }),
                    )
                }),
        )
        .child(
            ButtonGroup::new("lighting-zone-group")
                .w_full()
                .outline()
                .compact()
                .child(
                    Button::new("lighting-zone-primary")
                        .flex_1()
                        .min_w_0()
                        .compact()
                        .selected(is_primary)
                        .label(tr!("lighting.primary_zone"))
                        .on_click(move |_, _, cx| {
                            p_primary.update(cx, |this, cx| {
                                this.zone = LightingZoneSelection::Primary;
                                cx.notify();
                            });
                        }),
                )
                .child(
                    Button::new("lighting-zone-secondary")
                        .flex_1()
                        .min_w_0()
                        .compact()
                        .selected(!is_primary)
                        .label(tr!("lighting.secondary_zone"))
                        .on_click(move |_, _, cx| {
                            p_secondary.update(cx, |this, cx| {
                                this.zone = LightingZoneSelection::Secondary;
                                cx.notify();
                            });
                        }),
                ),
        )
}

impl Render for LightingPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let lighting = AppState::try_read(cx).map_or_default(AppState::lighting);
        let snapshot = LightingViewSnapshot::read(cx, &lighting);

        if !snapshot.has_multi_zone {
            self.zone = LightingZoneSelection::Primary;
        }
        let active_color = match self.zone {
            LightingZoneSelection::Primary => lighting.color,
            LightingZoneSelection::Secondary => lighting.secondary_color.unwrap_or(lighting.color),
        };
        let panel = cx.entity();

        // Pull sliders and hex input to match active device state without
        // disturbing an in-progress drag or text edit.
        self.brightness.sync(lighting.brightness, window, cx);
        self.period_ms
            .sync(lighting.period_ms.unwrap_or(3000), window, cx);
        self.ensure_hex_input(active_color, window, cx);
        self.sync_hex_input(active_color, window, cx);

        let controls_body = self.render_controls(&snapshot, &lighting, active_color, &panel, pal);
        let glow_spec = ZoneGlowSpec::from_lighting(&lighting);
        let sync_card = (snapshot.sync_summary.compatible.len() > 1
            || !snapshot.sync_summary.incompatible.is_empty())
        .then(|| lighting_sync_card(&snapshot.sync_summary, &lighting, pal));
        let rem = window.rem_size();
        let available_w = theme::detail_body_width(window);
        let stacked = theme::detail_should_stack(window);
        let controls_w = f32::from(theme::DETAIL_CONTROLS_W.to_pixels(rem));
        let gap = theme::detail_column_gap(window);
        let stage_w = if stacked {
            available_w
        } else {
            (available_w - controls_w - gap).max(280.0)
        };
        let hero_stage =
            device_preview_stage(snapshot, &lighting, glow_spec, stage_w, stacked, pal);
        let controls_card = PanelCard::new(
            SharedString::default(),
            Icon::new(IconName::Palette),
            controls_body,
        )
        .fill();

        let top_layout: gpui::AnyElement = if stacked {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_4()
                .child(div().w_full().min_w_0().child(controls_card))
                .child(hero_stage)
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .items_stretch()
                .gap_4()
                .child(
                    div()
                        .w(theme::DETAIL_CONTROLS_W)
                        .flex_none()
                        .child(controls_card),
                )
                .child(hero_stage)
                .into_any_element()
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap_4()
            .child(top_layout)
            .children(sync_card)
    }
}

fn lighting_sync_card(
    summary: &LightingSyncSummary,
    source_lighting: &Lighting,
    pal: Palette,
) -> impl IntoElement + use<> {
    let unsynced_count = summary
        .compatible
        .iter()
        .filter(|d| d.status.can_sync())
        .count();
    let show_sync_all = summary.compatible.len() >= 2 && unsynced_count > 0;
    let all_lighting = source_lighting.clone();

    let header = h_flex()
        .w_full()
        .min_w_0()
        .justify_between()
        .items_center()
        .flex_wrap()
        .gap_3()
        .child(
            v_flex()
                .flex_1()
                .min_w(px(180.))
                .gap_0p5()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("lighting.sync_section_title")),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("lighting.sync_all_description")),
                ),
        )
        .when(show_sync_all, |row| {
            row.child(
                div().flex_shrink_0().child(
                    Button::new("lighting-sync-all")
                        .compact()
                        .outline()
                        .icon(Icon::new(IconName::Palette))
                        .label(tr!("lighting.sync_all_devices"))
                        .on_click(move |_, _, cx| {
                            let cfg = all_lighting.clone();
                            AppState::apply(cx, |state| state.commit_lighting_to_all(&cfg));
                        }),
                ),
            )
        });

    let tiles = summary
        .compatible
        .iter()
        .enumerate()
        .map(|(idx, device)| lighting_sync_tile(idx, device, source_lighting, pal));

    let incompatible_line = (!summary.incompatible.is_empty()).then(|| {
        let names = summary.incompatible.join(", ");
        div()
            .w_full()
            .min_w_0()
            .text_caption()
            .text_color(pal.text_muted)
            .pt_2()
            .border_t_1()
            .border_color(pal.border)
            .child(tr!("lighting.sync_incompatible", devices => names))
    });

    v_flex()
        .w_full()
        .min_w_0()
        .gap_3()
        .rounded(pal.card_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .p_4()
        .child(header)
        .when(!summary.compatible.is_empty(), |col| {
            col.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .flex_wrap()
                    .gap_3()
                    .children(tiles),
            )
        })
        .children(incompatible_line)
}

fn sync_status_display(status: LightingSyncStatus, pal: Palette) -> (SharedString, gpui::Hsla) {
    match status {
        LightingSyncStatus::Current => (tr!("lighting.sync_status_current"), theme::accent()),
        LightingSyncStatus::Synced => (tr!("lighting.sync_status_synced"), theme::accent()),
        LightingSyncStatus::NotSynced => (tr!("lighting.sync_status_not_synced"), pal.text_muted),
        LightingSyncStatus::EffectFallback => {
            (tr!("lighting.sync_status_effect_fallback"), pal.text_muted)
        }
        LightingSyncStatus::Offline => (tr!("lighting.sync_status_offline"), pal.text_muted),
    }
}

fn lighting_sync_tile(
    idx: usize,
    device: &LightingSyncDevice,
    source_lighting: &Lighting,
    pal: Palette,
) -> impl IntoElement {
    let is_keyboard = matches!(device.kind, DeviceKind::Keyboard | DeviceKind::Numpad);
    let (max_w, max_h) = if is_keyboard { (92., 40.) } else { (44., 40.) };
    let thumb_box_w = if is_keyboard { 96. } else { 48. };
    let thumb = match device.asset.as_ref() {
        Some(asset) => {
            let path = asset
                .hero_image_path
                .clone()
                .unwrap_or_else(|| asset.image_path.clone());
            let (rw, rh) = fit_dimensions(asset.png_width, asset.png_height, max_w, max_h);
            let preview = ZonePreview::for_asset(asset);
            let spec = ZoneGlowSpec::from_lighting(&device.lighting);
            div()
                .relative()
                .w(px(rw))
                .h(px(rh))
                .opacity(if device.online { 1.0 } else { 0.45 })
                .when_some(preview, |c, p| c.child(zone_backlight_canvas(p, spec)))
                .child(img(path).size_full().object_fit(ObjectFit::Contain))
                .into_any_element()
        }
        None => Icon::new(IconName::Palette)
            .size(px(22.))
            .text_color(pal.text_muted)
            .into_any_element(),
    };

    let (status_label, status_color) = sync_status_display(device.status, pal);

    let can_sync = device.status.can_sync();
    let target_key = device.config_key.clone();
    let target_lighting = source_lighting.clone();

    h_flex()
        .flex_1()
        .min_w(px(210.))
        .max_w_full()
        .flex_wrap()
        .items_center()
        .gap_3()
        .px_3()
        .py_2p5()
        .rounded(pal.control_radius)
        .border_1()
        .border_color(if device.status.is_highlighted() {
            theme::accent()
        } else {
            pal.border
        })
        .bg(pal.page)
        .child(
            div()
                .w(px(thumb_box_w))
                .h(px(44.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .child(thumb),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w(px(90.))
                .gap_0p5()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .truncate()
                        .child(device.display_name.clone()),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(status_color)
                        .child(status_label),
                ),
        )
        .when(can_sync, |row| {
            row.child(
                div().flex_shrink_0().child(
                    Button::new(("lighting-sync-one", idx))
                        .compact()
                        .outline()
                        .label(tr!("lighting.sync_device_action"))
                        .on_click(move |_, _, cx| {
                            let key = target_key.clone();
                            let cfg = target_lighting.clone();
                            AppState::apply(cx, |state| {
                                state.commit_lighting_to_device(&key, &cfg)
                            });
                        }),
                ),
            )
        })
}

fn device_preview_visual(
    snapshot: &LightingViewSnapshot,
    lighting: &Lighting,
    glow_spec: ZoneGlowSpec,
    stage_w: f32,
    pal: Palette,
) -> gpui::AnyElement {
    let (base_max_w, max_h) = if snapshot.is_keyboard {
        (HERO_MAX_W_KEYBOARD, HERO_MAX_H_KEYBOARD)
    } else {
        (HERO_MAX_W_MOUSE, HERO_MAX_H_MOUSE)
    };
    let max_w = (stage_w - 40.0).clamp(160.0, base_max_w);
    let (render_w, render_h) =
        fit_dimensions(snapshot.png_dims.0, snapshot.png_dims.1, max_w, max_h);
    let Some(path) = snapshot.image_path.clone() else {
        return div()
            .flex()
            .items_center()
            .justify_center()
            .size(px(140.))
            .rounded(pal.card_radius)
            .border_1()
            .border_color(pal.border)
            .child(
                Icon::new(IconName::Palette)
                    .size(px(36.))
                    .text_color(pal.text_muted),
            )
            .into_any_element();
    };
    let has_zone_preview = snapshot.zone_preview.is_some();
    div()
        .relative()
        .w(px(render_w))
        .h(px(render_h))
        .opacity(if snapshot.online { 1.0 } else { 0.55 })
        // Paint the dynamic backlit color stencil BEHIND the PNG so only
        // the real engraved key legends, G logo, and DPI bars light up.
        .when_some(snapshot.zone_preview.clone(), |container, preview| {
            container.child(zone_backlight_canvas(preview, glow_spec))
        })
        .child(img(path).size_full().object_fit(ObjectFit::Contain))
        .when(!has_zone_preview, |container| {
            container.when_some(
                snapshot.fallback_glow.clone().filter(|_| lighting.enabled),
                |container, (geom, color)| container.child(glow_canvas(geom, color)),
            )
        })
        .into_any_element()
}

fn stage_footer(lighting: &Lighting, pal: Palette) -> impl IntoElement + use<> {
    let status_text = if lighting.enabled {
        effect_label(lighting.effect)
    } else {
        tr!("lighting.lighting_off")
    };
    let primary_hex = format!("#{:06X}", lighting.color.packed());
    let secondary_chip = lighting.secondary_color.map(|c| {
        h_flex()
            .items_center()
            .gap_1p5()
            .min_w_0()
            .child(color_dot(c, pal))
            .child(
                div()
                    .min_w_0()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(format!(
                        "{} #{:06X}",
                        tr!("lighting.secondary_zone"),
                        c.packed()
                    )),
            )
    });
    h_flex()
        .w_full()
        .min_w_0()
        .justify_between()
        .items_center()
        .flex_wrap()
        .gap_3()
        .pt_3()
        .border_t_1()
        .border_color(pal.border)
        .child(div().min_w_0().text_caption().child(status_text))
        .child(
            h_flex()
                .min_w_0()
                .items_center()
                .gap_3()
                .flex_wrap()
                .child(
                    h_flex()
                        .items_center()
                        .gap_1p5()
                        .child(color_dot(lighting.color, pal))
                        .child(
                            div()
                                .text_caption()
                                .text_color(pal.text_muted)
                                .child(primary_hex),
                        ),
                )
                .children(secondary_chip),
        )
}

fn device_preview_stage(
    snapshot: LightingViewSnapshot,
    lighting: &Lighting,
    glow_spec: ZoneGlowSpec,
    stage_w: f32,
    stacked: bool,
    pal: Palette,
) -> impl IntoElement {
    let hero_visual = device_preview_visual(&snapshot, lighting, glow_spec, stage_w, pal);
    let min_h = if stacked {
        STAGE_MIN_H_STACKED
    } else {
        STAGE_MIN_H_WIDE
    };

    v_flex()
        .flex_1()
        .w_full()
        .min_w_0()
        .min_h(px(min_h))
        .rounded(pal.card_radius)
        .border_1()
        .border_color(pal.border)
        .bg(pal.panel)
        .p_5()
        .justify_between()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .truncate()
                        .child(snapshot.display_name),
                )
                .when_some(snapshot.battery_pct, |row, pct| {
                    row.child(
                        div()
                            .flex_shrink_0()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(format!("{pct}%")),
                    )
                }),
        )
        .child(
            div()
                .flex_1()
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .justify_center()
                .py_4()
                .child(hero_visual),
        )
        .child(stage_footer(lighting, pal))
}

fn color_dot(color: Rgb, pal: Palette) -> impl IntoElement {
    div()
        .size(px(10.))
        .rounded_full()
        .border_1()
        .border_color(pal.border)
        .bg(rgb(color.packed()))
}

fn fit_dimensions(png_w: u32, png_h: u32, max_w: f32, max_h: f32) -> (f32, f32) {
    if png_w == 0 || png_h == 0 {
        return (max_w, max_h * 0.6);
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "depot image dimensions are a few thousand pixels at most"
    )]
    let (w, h) = (png_w as f32, png_h as f32);
    let scale = (max_w / w).min(max_h / h);
    (w * scale, h * scale)
}

fn effect_label(effect: LightingEffect) -> SharedString {
    match effect {
        LightingEffect::Solid => tr!("lighting.effect_solid"),
        LightingEffect::Breathing => tr!("lighting.effect_breathing"),
        LightingEffect::ColorCycle => tr!("lighting.effect_color_cycle"),
        LightingEffect::ColorWave => tr!("lighting.effect_color_wave"),
        LightingEffect::Ripple => tr!("lighting.effect_ripple"),
    }
}

/// One color swatch. Clicking it turns lighting on and sets the active zone's
/// color.
fn swatch(
    color: Rgb,
    active_color: Rgb,
    zone: LightingZoneSelection,
    current: &Lighting,
    pal: Palette,
) -> impl IntoElement {
    let selected = current.enabled && active_color == color;
    BaseButton::new(("light-swatch", color.packed()))
        .role(Role::RadioButton)
        .selected(selected)
        .accessibility_label(format!(
            "{} #{:06X}",
            tr!("device.lighting"),
            color.packed()
        ))
        .aria_toggled(if selected {
            Toggled::True
        } else {
            Toggled::False
        })
        .aria_selected(selected)
        .size(px(SWATCH))
        .rounded(pal.control_radius)
        .border_2()
        .border_color(if selected {
            theme::accent()
        } else {
            pal.border
        })
        .bg(rgb(color.packed()))
        .cursor_pointer()
        .focus_visible(move |style| style.focus_ring(pal))
        .on_click(move |_event, _window, cx| {
            AppState::apply(cx, |state| {
                let mut next = state.lighting();
                next.enabled = true;
                match zone {
                    LightingZoneSelection::Primary => next.color = color,
                    LightingZoneSelection::Secondary => next.secondary_color = Some(color),
                }
                state.commit_lighting(next)
            });
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_draft_rejects_untouched_blur_and_device_or_zone_switch() {
        let a = DeviceKey::from("unit:a");
        let b = DeviceKey::from("unit:b");
        let blue = Rgb::new(0x00, 0x80, 0xff);
        let red = Rgb::new(0xff, 0x00, 0x00);

        // Untouched Blur (Clean state) must never commit or enable lighting.
        assert_eq!(
            resolve_hex_commit(
                HexEdit::Clean,
                Some(&a),
                LightingZoneSelection::Primary,
                "#FF0000"
            ),
            None
        );

        let draft = HexEdit::Editing {
            key: a.clone(),
            zone: LightingZoneSelection::Primary,
            baseline: blue,
        };
        // Switching to device B before Blur must reject A's draft.
        assert_eq!(
            resolve_hex_commit(
                draft.clone(),
                Some(&b),
                LightingZoneSelection::Primary,
                "#FF0000"
            ),
            None
        );
        // Switching zone before Blur must reject Primary's draft.
        assert_eq!(
            resolve_hex_commit(
                draft.clone(),
                Some(&a),
                LightingZoneSelection::Secondary,
                "#FF0000"
            ),
            None
        );
        // Unchanged color relative to baseline must not commit.
        assert_eq!(
            resolve_hex_commit(
                draft.clone(),
                Some(&a),
                LightingZoneSelection::Primary,
                "#0080FF"
            ),
            None
        );
        // Matching device + zone + changed color commits cleanly.
        assert_eq!(
            resolve_hex_commit(draft, Some(&a), LightingZoneSelection::Primary, "#FF0000"),
            Some((LightingZoneSelection::Primary, red))
        );
    }
}
