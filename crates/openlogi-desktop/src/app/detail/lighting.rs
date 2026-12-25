//! Device-level lighting indicators and power preferences (`0x1300` DPI LED,
//! `0x8070` non-volatile startup animation, `0x8071` inactivity timeouts).

use gpui::{Context, IntoElement, ParentElement, Styled, div};
use gpui_kit::component::{Icon, Selectable as _, button::Button, h_flex, v_flex};
use openlogi_core::hid::LightingPowerConfig;

use crate::app::AppView;
use crate::state::{AppState, Load};
use crate::ui::components::{PanelCard, Toggle, toggle_row};
use crate::ui::theme::{Palette, Typography as _};

/// Device-level lighting indicators and power preferences card.
pub(super) fn device_lighting_card(
    pal: Palette,
    cx: &mut Context<AppView>,
) -> Option<impl IntoElement> {
    let state = AppState::try_read(cx)?;
    let caps = state.current_record()?.capabilities?;
    let show_dpi_led = caps.led_control;
    let lighting_info = match state.current_lighting_info_load() {
        Load::Ready(info) => Some(info),
        _ => None,
    };
    // Gate startup effect on measured capability reads. Inactivity timeouts
    // use hardware `0x8071` timers when advertised, or agent software timers
    // on `0x8070` RGB devices (such as G502 LIGHTSPEED).
    let show_startup = lighting_info
        .as_ref()
        .is_some_and(|info| info.caps.supports_startup_effect);
    let show_timeouts = lighting_info
        .as_ref()
        .is_some_and(|info| info.caps.supports_power_timeouts)
        || (caps.lighting && !caps.rgb_power_config);
    if !(show_dpi_led || show_startup || show_timeouts) {
        return None;
    }

    let dpi_led_on = state.current_dpi_led_always_on();
    let startup_on = state.current_startup_effect();
    let power_cfg = state.current_lighting_power_config();

    let mut body = v_flex().gap_4();
    if show_dpi_led {
        body = body.child(toggle_row(
            "dpi-led-always-on-row",
            pal,
            tr!("device.dpi_led_always_on"),
            tr!("device.dpi_led_always_on_description"),
            Toggle::new("dpi-led-always-on-toggle")
                .selected(dpi_led_on)
                .on_change(|on, _window, cx| {
                    let on = *on;
                    AppState::apply(cx, |state| state.commit_dpi_led_always_on(on));
                }),
        ));
    }
    if show_startup {
        body = body.child(toggle_row(
            "startup-effect-row",
            pal,
            tr!("device.startup_effect"),
            tr!("device.startup_effect_description"),
            Toggle::new("startup-effect-toggle")
                .selected(startup_on)
                .on_change(|on, _window, cx| {
                    let on = *on;
                    AppState::apply_with_cx(cx, |state, cx| state.commit_startup_effect(on, cx));
                }),
        ));
    }
    if show_timeouts {
        body = body.child(lighting_timeouts_section(power_cfg, pal));
    }

    Some(PanelCard::new(
        tr!("device.device_lighting"),
        Icon::empty().path("action-icons/sun.svg"),
        body,
    ))
}

fn with_dim_timeout(current: LightingPowerConfig, dim_after_secs: u16) -> LightingPowerConfig {
    let off_after_secs = if dim_after_secs > 0
        && current.off_after_secs > 0
        && dim_after_secs > current.off_after_secs
    {
        dim_after_secs
    } else {
        current.off_after_secs
    };
    LightingPowerConfig {
        dim_after_secs,
        off_after_secs,
    }
}

fn with_off_timeout(current: LightingPowerConfig, off_after_secs: u16) -> LightingPowerConfig {
    let dim_after_secs = if off_after_secs > 0
        && current.dim_after_secs > 0
        && current.dim_after_secs > off_after_secs
    {
        off_after_secs
    } else {
        current.dim_after_secs
    };
    LightingPowerConfig {
        dim_after_secs,
        off_after_secs,
    }
}

fn lighting_timeouts_section(power_cfg: LightingPowerConfig, pal: Palette) -> impl IntoElement {
    const DIM_STEPS: &[(u16, u16)] = &[(60, 1), (300, 5), (600, 10), (0, 0)];
    const OFF_STEPS: &[(u16, u16)] = &[(300, 5), (600, 10), (900, 15), (1800, 30), (0, 0)];

    let dim_btns = DIM_STEPS.iter().enumerate().map(|(i, &(secs, mins))| {
        let label = if mins == 0 {
            tr!("device.never")
        } else {
            tr!("device.minutes_value", minutes => mins)
        };
        Button::new(("dim-timeout-btn", i))
            .compact()
            .outline()
            .selected(power_cfg.dim_after_secs == secs)
            .label(label)
            .on_click(move |_, _, cx| {
                let next = with_dim_timeout(power_cfg, secs);
                AppState::apply_with_cx(cx, |state, cx| {
                    state.commit_lighting_power_config(next, cx)
                });
            })
    });

    let off_btns = OFF_STEPS.iter().enumerate().map(|(i, &(secs, mins))| {
        let label = if mins == 0 {
            tr!("device.never")
        } else {
            tr!("device.minutes_value", minutes => mins)
        };
        Button::new(("off-timeout-btn", i))
            .compact()
            .outline()
            .selected(power_cfg.off_after_secs == secs)
            .label(label)
            .on_click(move |_, _, cx| {
                let next = with_off_timeout(power_cfg, secs);
                AppState::apply_with_cx(cx, |state, cx| {
                    state.commit_lighting_power_config(next, cx)
                });
            })
    });

    v_flex()
        .w_full()
        .min_w_0()
        .gap_3()
        .child(
            div()
                .text_body()
                .text_color(pal.text_muted)
                .child(tr!("device.inactivity_lighting")),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .text_caption()
                        .child(tr!("device.dim_after")),
                )
                .child(h_flex().flex_wrap().gap_1p5().children(dim_btns)),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .text_caption()
                        .child(tr!("device.turn_off_after")),
                )
                .child(h_flex().flex_wrap().gap_1p5().children(off_btns)),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timeout_helpers_keep_dim_at_or_below_off() {
        let base = LightingPowerConfig {
            dim_after_secs: 60,
            off_after_secs: 300,
        };
        assert_eq!(
            with_dim_timeout(base, 600),
            LightingPowerConfig {
                dim_after_secs: 600,
                off_after_secs: 600,
            }
        );
        assert_eq!(
            with_off_timeout(
                LightingPowerConfig {
                    dim_after_secs: 600,
                    off_after_secs: 900,
                },
                300,
            ),
            LightingPowerConfig {
                dim_after_secs: 300,
                off_after_secs: 300,
            }
        );
        assert_eq!(
            with_dim_timeout(base, 0),
            LightingPowerConfig {
                dim_after_secs: 0,
                off_after_secs: 300,
            }
        );
    }
}
