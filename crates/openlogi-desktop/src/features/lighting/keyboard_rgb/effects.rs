//! Capability-driven firmware lighting effects, multi-zone controls, startup
//! animation, and power-saving settings.
//!
//! Hosted inside [`super::LightingPanel`] whenever
//! [`AppState::lighting_effects_capabilities`] returns `Some(_)`; other RGB
//! keyboards keep the stock solid-color controls unchanged.

use gpui::{
    App, AppContext as _, Context, Entity, Focusable as _, Hsla, InteractiveElement, IntoElement,
    ParentElement, Render, Role, SharedString, StatefulInteractiveElement as _, Styled,
    Subscription, Toggled, Window, div, prelude::FluentBuilder as _, px, rgb,
};
use gpui_kit::base::Button as BaseButton;
use gpui_kit::component::button::{Button, ButtonGroup};
use gpui_kit::component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_kit::component::input::InputEvent;
use gpui_kit::component::select::{SelectEvent, SelectItem, SelectState};
use gpui_kit::component::slider::{Slider, SliderEvent};
use gpui_kit::component::{IconName, Selectable as _, Sizable as _, Size, h_flex, v_flex};
use openlogi_core::color::Rgb;
use openlogi_core::config::Lighting;
use openlogi_core::config::lighting::{LightingEffect, Signature, WaveDirection};

use super::{PALETTE, PickerEdit, PickerReport, SWATCH, SWATCH_RING, SWATCH_RING_GAP, rgb_of};
use crate::state::lighting_effects::{
    self, EffectKind, LightingEffectsCapabilities, LightingZoneTarget, ON_DEVICE_SLOT_MAX,
    PERIOD_MAX_MS, PERIOD_MIN_MS, PERIOD_STEP_MS, RIPPLE_RATE_DEFAULT_MS, RIPPLE_RATE_MAX_MS,
    RIPPLE_RATE_MIN_MS, SIGNATURE_PRESETS, WAVE_DIRECTIONS,
};
use crate::state::{AppState, DeviceRecord, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::components::{Toggle, control_button, control_select, toggle_row};
use crate::ui::section::section_label;
use crate::ui::slider_row::SliderRow;
use crate::ui::theme::{self, FocusRingStyle as _, Palette, SelectableStyle as _, Typography as _};

/// Which color setting a [`ColorSlot`] writes to on commit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ColorTarget {
    ZoneBase,
    Signature1,
    Signature2,
    Startup1,
    Startup2,
}

/// One retained [`ColorPickerState`] paired with the shared [`PickerEdit`]
/// commit state machine.
struct ColorSlot {
    picker: Entity<ColorPickerState>,
    edit: PickerEdit,
}

impl ColorSlot {
    fn new(
        target: ColorTarget,
        window: &mut Window,
        cx: &mut Context<FirmwareEffectsPanel>,
        subscriptions: &mut Vec<Subscription>,
    ) -> Self {
        let picker = cx.new(|cx| ColorPickerState::new(window, cx));
        let (hex_input, sliders) = {
            let picker = picker.read(cx);
            (picker.hex_input().clone(), picker.sliders().clone())
        };
        let hex_focus = hex_input.read(cx).focus_handle(cx);
        subscriptions.push(
            cx.subscribe(&picker, move |this, _, event: &ColorPickerEvent, cx| {
                if let ColorPickerEvent::Change(Some(color)) = event {
                    this.color_reported(target, PickerReport::Changed(rgb_of(*color)), cx);
                }
            }),
        );
        subscriptions.push(cx.observe(&picker, move |this, picker, cx| {
            let shown = picker.read(cx).displayed_color().map(rgb_of);
            this.color_reported(target, PickerReport::Notified { shown }, cx);
        }));
        subscriptions.push(
            cx.subscribe(&hex_input, move |this, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.color_reported(target, PickerReport::Typed, cx);
                }
            }),
        );
        subscriptions.push(cx.on_blur(&hex_focus, window, move |this, _, cx| {
            let shown = this
                .slot(target)
                .picker
                .read(cx)
                .displayed_color()
                .map(rgb_of);
            this.color_reported(target, PickerReport::FieldLeft { shown }, cx);
        }));
        for slider in [
            sliders.hue(),
            sliders.saturation(),
            sliders.lightness(),
            sliders.alpha(),
        ] {
            subscriptions.push(
                cx.subscribe(slider, move |this, _, event: &SliderEvent, cx| {
                    if let SliderEvent::Release(_) = event
                        && let Some(color) = this.slot(target).picker.read(cx).value()
                    {
                        this.color_reported(target, PickerReport::Released(rgb_of(color)), cx);
                    }
                }),
            );
        }
        Self {
            picker,
            edit: PickerEdit::Closed,
        }
    }

    fn sync(&self, color: Rgb, window: &mut Window, cx: &mut App) {
        let hsla = Hsla::from(rgb(color.packed()));
        let picker = self.picker.read(cx);
        if !picker.is_open() && picker.value() != Some(hsla) {
            self.picker
                .update(cx, |picker, cx| picker.set_value(hsla, window, cx));
        }
    }
}

/// An effect choice in the effect dropdown.
#[derive(Clone, Copy)]
pub(super) struct EffectOption(pub(super) EffectKind);

impl SelectItem for EffectOption {
    type Value = EffectKind;

    fn title(&self) -> SharedString {
        match self.0 {
            EffectKind::Fixed => tr!("lighting.effect_fixed"),
            EffectKind::Off => tr!("lighting.effect_off"),
            EffectKind::Breathing => tr!("lighting.effect_breathing"),
            EffectKind::Cycle => tr!("lighting.effect_cycle"),
            EffectKind::Wave => tr!("lighting.effect_wave"),
            EffectKind::Ripple => tr!("lighting.effect_ripple"),
            EffectKind::Signature => tr!("lighting.effect_signature"),
            EffectKind::OnDevice => tr!("lighting.effect_on_device"),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// A direction choice in the wave-direction dropdown.
#[derive(Clone, Copy)]
pub(super) struct WaveDirectionOption(WaveDirection);

impl SelectItem for WaveDirectionOption {
    type Value = WaveDirection;

    fn title(&self) -> SharedString {
        match self.0 {
            WaveDirection::Horizontal => tr!("lighting.direction_horizontal"),
            WaveDirection::ReverseHorizontal => tr!("lighting.direction_reverse_horizontal"),
            WaveDirection::Vertical => tr!("lighting.direction_vertical"),
            WaveDirection::ReverseVertical => tr!("lighting.direction_reverse_vertical"),
            WaveDirection::CenterOut => tr!("lighting.direction_center_out"),
            WaveDirection::CenterIn => tr!("lighting.direction_center_in"),
            WaveDirection::Outward => tr!("lighting.direction_outward"),
            WaveDirection::Inward => tr!("lighting.direction_inward"),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// A named signature preset choice.
#[derive(Clone, Copy)]
pub(super) struct SignatureOption(Signature);

impl SelectItem for SignatureOption {
    type Value = Signature;

    fn title(&self) -> SharedString {
        match self.0 {
            Signature::Pulsar => tr!("lighting.signature_pulsar"),
            Signature::RemindsMeOf => tr!("lighting.signature_reminds_me_of"),
            Signature::Neon => tr!("lighting.signature_neon"),
            Signature::Space => tr!("lighting.signature_space"),
        }
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// One zero-based on-device stored effect slot (`0..=7`).
#[derive(Clone, Copy)]
pub(super) struct SlotOption(u8);

impl SelectItem for SlotOption {
    type Value = u8;

    fn title(&self) -> SharedString {
        tr!("lighting.slot_number", number => self.0.to_string())
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// A power-saving timeout option in seconds (`0` = never).
#[derive(Clone, Copy)]
pub(super) struct DurationOption(u16);

impl SelectItem for DurationOption {
    type Value = u16;

    fn title(&self) -> SharedString {
        format_duration(self.0)
    }

    fn value(&self) -> &Self::Value {
        &self.0
    }
}

/// Format a power-saving duration in seconds for display in the active locale.
pub(super) fn format_duration(seconds: u16) -> SharedString {
    if seconds == 0 {
        tr!("lighting.power_saving_never")
    } else if seconds == 60 {
        tr!("lighting.power_saving_minutes_one")
    } else if seconds.is_multiple_of(60) {
        tr!("lighting.power_saving_minutes_other", minutes => (seconds / 60).to_string())
    } else {
        tr!("lighting.power_saving_seconds", seconds => seconds.to_string())
    }
}

/// Inputs for a compact named color picker field (Signature / Startup colors).
struct NamedColorField {
    selector: &'static str,
    label: SharedString,
    target: ColorTarget,
    color: Rgb,
}

/// Capability-driven firmware lighting panel.
pub(super) struct FirmwareEffectsPanel {
    /// Remembered zone when per-zone mode is active (`bar.is_some()`).
    preferred_zone: LightingZoneTarget,
    /// Which effect list is currently loaded in [`Self::effect_select`].
    shown_effects: Vec<EffectKind>,
    shown_idle_options: Vec<u16>,
    shown_off_options: Vec<u16>,

    pub(super) effect_select: Entity<SelectState<Vec<EffectOption>>>,
    pub(super) wave_direction_select: Entity<SelectState<Vec<WaveDirectionOption>>>,
    pub(super) signature_preset_select: Entity<SelectState<Vec<SignatureOption>>>,
    pub(super) slot_select: Entity<SelectState<Vec<SlotOption>>>,
    pub(super) idle_select: Entity<SelectState<Vec<DurationOption>>>,
    pub(super) off_select: Entity<SelectState<Vec<DurationOption>>>,

    brightness: CommitSlider<u8>,
    period_ms: CommitSlider<u16>,
    ripple_rate: CommitSlider<u8>,
    ripple_saturation: CommitSlider<u8>,

    zone_color: ColorSlot,
    sig_color1: ColorSlot,
    sig_color2: ColorSlot,
    startup_color1: ColorSlot,
    startup_color2: ColorSlot,

    _subscriptions: Vec<Subscription>,
}

impl FirmwareEffectsPanel {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial = AppState::try_read(cx).map_or_else(Lighting::default, AppState::lighting);
        let (brightness, period_ms, ripple_rate, ripple_saturation) =
            Self::build_sliders(initial.brightness, cx);

        let effect_select = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let wave_items: Vec<_> = WAVE_DIRECTIONS
            .into_iter()
            .map(WaveDirectionOption)
            .collect();
        let wave_direction_select = cx.new(|cx| SelectState::new(wave_items, None, window, cx));
        let signature_items: Vec<_> = SIGNATURE_PRESETS.into_iter().map(SignatureOption).collect();
        let signature_preset_select =
            cx.new(|cx| SelectState::new(signature_items, None, window, cx));
        let slot_items: Vec<_> = (0..=ON_DEVICE_SLOT_MAX).map(SlotOption).collect();
        let slot_select = cx.new(|cx| SelectState::new(slot_items, None, window, cx));
        let idle_select = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));
        let off_select = cx.new(|cx| SelectState::new(Vec::new(), None, window, cx));

        let mut subscriptions = vec![
            AppState::repaint_on(cx, |event| {
                matches!(
                    event,
                    StateEvent::LightingChanged(_)
                        | StateEvent::DeviceSelected(_)
                        | StateEvent::LanguageChanged
                )
            }),
            cx.subscribe(&effect_select, Self::on_effect_selected),
            cx.subscribe(&wave_direction_select, Self::on_wave_direction_selected),
            cx.subscribe(&signature_preset_select, Self::on_signature_preset_selected),
            cx.subscribe(
                &slot_select,
                |_, _, event: &SelectEvent<Vec<SlotOption>>, cx| {
                    if let SelectEvent::Confirm(Some(slot)) = event {
                        let slot = *slot;
                        AppState::apply(cx, |state| {
                            let next =
                                lighting_effects::set_on_device_slot(&state.lighting(), slot);
                            state.commit_lighting(next)
                        });
                    }
                },
            ),
            cx.subscribe(
                &idle_select,
                |_, _, event: &SelectEvent<Vec<DurationOption>>, cx| {
                    if let SelectEvent::Confirm(Some(seconds)) = event {
                        let seconds = *seconds;
                        AppState::apply(cx, |state| {
                            let next =
                                lighting_effects::set_power_saving_idle(&state.lighting(), seconds);
                            state.commit_lighting(next)
                        });
                    }
                },
            ),
            cx.subscribe(
                &off_select,
                |_, _, event: &SelectEvent<Vec<DurationOption>>, cx| {
                    if let SelectEvent::Confirm(Some(seconds)) = event {
                        let seconds = *seconds;
                        AppState::apply(cx, |state| {
                            let next =
                                lighting_effects::set_power_saving_off(&state.lighting(), seconds);
                            state.commit_lighting(next)
                        });
                    }
                },
            ),
        ];

        let zone_color = ColorSlot::new(ColorTarget::ZoneBase, window, cx, &mut subscriptions);
        let sig_color1 = ColorSlot::new(ColorTarget::Signature1, window, cx, &mut subscriptions);
        let sig_color2 = ColorSlot::new(ColorTarget::Signature2, window, cx, &mut subscriptions);
        let startup_color1 = ColorSlot::new(ColorTarget::Startup1, window, cx, &mut subscriptions);
        let startup_color2 = ColorSlot::new(ColorTarget::Startup2, window, cx, &mut subscriptions);

        Self {
            preferred_zone: lighting_effects::active_zone_target(
                &initial,
                LightingZoneTarget::Both,
            ),
            shown_effects: Vec::new(),
            shown_idle_options: Vec::new(),
            shown_off_options: Vec::new(),
            effect_select,
            wave_direction_select,
            signature_preset_select,
            slot_select,
            idle_select,
            off_select,
            brightness,
            period_ms,
            ripple_rate,
            ripple_saturation,
            zone_color,
            sig_color1,
            sig_color2,
            startup_color1,
            startup_color2,
            _subscriptions: subscriptions,
        }
    }

    fn build_sliders(
        initial_brightness: u8,
        cx: &mut Context<Self>,
    ) -> (
        CommitSlider<u8>,
        CommitSlider<u16>,
        CommitSlider<u8>,
        CommitSlider<u8>,
    ) {
        let brightness = CommitSlider::new(
            SliderRange::new(0u8, 100u8).step(5.),
            initial_brightness,
            cx,
            |_, pct, cx| {
                AppState::apply(cx, |state| {
                    let next = lighting_effects::set_brightness(&state.lighting(), pct);
                    state.commit_lighting(next)
                });
            },
        );
        let period_ms = CommitSlider::new(
            SliderRange::new(PERIOD_MIN_MS, PERIOD_MAX_MS).step(PERIOD_STEP_MS),
            lighting_effects::PERIOD_DEFAULT_MS,
            cx,
            |this: &mut Self, ms, cx| {
                let target = this.current_zone(cx);
                AppState::apply(cx, |state| {
                    let next = lighting_effects::set_period_ms(&state.lighting(), target, ms);
                    state.commit_lighting(next)
                });
            },
        );
        let ripple_rate = CommitSlider::new(
            SliderRange::new(RIPPLE_RATE_MIN_MS, RIPPLE_RATE_MAX_MS).step(1.),
            RIPPLE_RATE_DEFAULT_MS,
            cx,
            |this: &mut Self, rate, cx| {
                let target = this.current_zone(cx);
                AppState::apply(cx, |state| {
                    let next = lighting_effects::set_ripple_rate(&state.lighting(), target, rate);
                    state.commit_lighting(next)
                });
            },
        );
        let ripple_saturation = CommitSlider::new(
            SliderRange::new(0u8, 100u8).step(1.),
            100u8,
            cx,
            |this: &mut Self, pct, cx| {
                let target = this.current_zone(cx);
                AppState::apply(cx, |state| {
                    let next = lighting_effects::set_ripple_saturation_percent(
                        &state.lighting(),
                        target,
                        pct,
                    );
                    state.commit_lighting(next)
                });
            },
        );
        (brightness, period_ms, ripple_rate, ripple_saturation)
    }

    fn slot(&self, target: ColorTarget) -> &ColorSlot {
        match target {
            ColorTarget::ZoneBase => &self.zone_color,
            ColorTarget::Signature1 => &self.sig_color1,
            ColorTarget::Signature2 => &self.sig_color2,
            ColorTarget::Startup1 => &self.startup_color1,
            ColorTarget::Startup2 => &self.startup_color2,
        }
    }

    fn slot_mut(&mut self, target: ColorTarget) -> &mut ColorSlot {
        match target {
            ColorTarget::ZoneBase => &mut self.zone_color,
            ColorTarget::Signature1 => &mut self.sig_color1,
            ColorTarget::Signature2 => &mut self.sig_color2,
            ColorTarget::Startup1 => &mut self.startup_color1,
            ColorTarget::Startup2 => &mut self.startup_color2,
        }
    }

    fn current_capabilities(cx: &App) -> Option<LightingEffectsCapabilities> {
        AppState::try_read(cx).and_then(AppState::lighting_effects_capabilities)
    }

    fn current_zone(&self, cx: &App) -> LightingZoneTarget {
        let lighting = AppState::try_read(cx).map_or_else(Lighting::default, AppState::lighting);
        Self::current_capabilities(cx).map_or_else(
            || lighting_effects::active_zone_target(&lighting, self.preferred_zone),
            |caps| caps.effective_zone(&lighting, self.preferred_zone),
        )
    }

    fn select_zone(&mut self, target: LightingZoneTarget, cx: &mut Context<Self>) {
        let Some(caps) = Self::current_capabilities(cx) else {
            return;
        };
        self.preferred_zone = target;
        let current = AppState::try_read(cx).map_or_else(Lighting::default, AppState::lighting);
        let next = lighting_effects::set_zone_mode(&current, &caps, target);
        if next == current {
            cx.notify();
        } else {
            AppState::apply(cx, |state| state.commit_lighting(next));
        }
    }

    fn on_effect_selected(
        &mut self,
        _: Entity<SelectState<Vec<EffectOption>>>,
        event: &SelectEvent<Vec<EffectOption>>,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(Some(kind)) = event else {
            return;
        };
        let Some(caps) = Self::current_capabilities(cx) else {
            return;
        };
        let target = self.current_zone(cx);
        let kind = *kind;
        AppState::apply(cx, |state| {
            let current = state.lighting();
            let next = lighting_effects::select_effect(&current, &caps, target, kind);
            state.commit_lighting(next)
        });
    }

    fn on_wave_direction_selected(
        &mut self,
        _: Entity<SelectState<Vec<WaveDirectionOption>>>,
        event: &SelectEvent<Vec<WaveDirectionOption>>,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(Some(direction)) = event else {
            return;
        };
        let target = self.current_zone(cx);
        let direction = *direction;
        AppState::apply(cx, |state| {
            let next = lighting_effects::set_wave_direction(&state.lighting(), target, direction);
            state.commit_lighting(next)
        });
    }

    fn on_signature_preset_selected(
        &mut self,
        _: Entity<SelectState<Vec<SignatureOption>>>,
        event: &SelectEvent<Vec<SignatureOption>>,
        cx: &mut Context<Self>,
    ) {
        let SelectEvent::Confirm(Some(preset)) = event else {
            return;
        };
        let target = self.current_zone(cx);
        let preset = *preset;
        AppState::apply(cx, |state| {
            let next = lighting_effects::set_signature_preset(&state.lighting(), target, preset);
            state.commit_lighting(next)
        });
    }

    fn color_reported(
        &mut self,
        target: ColorTarget,
        report: PickerReport,
        cx: &mut Context<Self>,
    ) {
        let open = self.slot(target).picker.read(cx).is_open();
        let current_device = AppState::try_read(cx)
            .and_then(AppState::current_record)
            .map(DeviceRecord::record_key);
        let slot = self.slot_mut(target);
        let (edit, write) = std::mem::replace(&mut slot.edit, PickerEdit::Closed).next(
            open,
            &current_device,
            report,
        );
        slot.edit = edit;
        let Some(color) = write else {
            return;
        };
        let Some(caps) = Self::current_capabilities(cx) else {
            return;
        };
        let zone = self.current_zone(cx);
        AppState::apply(cx, |state| {
            let lighting = state.lighting();
            let next = match target {
                ColorTarget::ZoneBase => {
                    lighting_effects::set_zone_color(&lighting, &caps, zone, color)
                }
                ColorTarget::Signature1 => {
                    lighting_effects::set_signature_color1(&lighting, zone, color)
                }
                ColorTarget::Signature2 => {
                    lighting_effects::set_signature_color2(&lighting, zone, color)
                }
                ColorTarget::Startup1 => lighting_effects::set_startup_color1(&lighting, color),
                ColorTarget::Startup2 => lighting_effects::set_startup_color2(&lighting, color),
            };
            state.commit_lighting(next)
        });
    }

    fn sync_controls(
        &mut self,
        lighting: &Lighting,
        caps: LightingEffectsCapabilities,
        zone: LightingZoneTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let base_color = lighting_effects::color_for(lighting, zone);
        self.brightness.sync(lighting.brightness, window, cx);
        self.zone_color.sync(base_color, window, cx);
        if caps.startup_animation {
            let startup = lighting_effects::effective_startup(lighting);
            self.startup_color1.sync(startup.color1, window, cx);
            self.startup_color2.sync(startup.color2, window, cx);
        }
        self.sync_effect_controls(lighting, caps, zone, window, cx);
        if caps.power_saving {
            self.sync_power_saving_controls(lighting, window, cx);
        }
    }

    fn sync_effect_controls(
        &mut self,
        lighting: &Lighting,
        caps: LightingEffectsCapabilities,
        zone: LightingZoneTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let effect = lighting_effects::effect_for(lighting, zone);
        let kind = EffectKind::from_effect(effect);
        let available = caps.available_effects(zone);
        let effect_list_changed = self.shown_effects != available;
        if effect_list_changed {
            let items: Vec<_> = available.iter().copied().map(EffectOption).collect();
            self.effect_select
                .update(cx, |select, cx| select.set_items(items, window, cx));
            self.shown_effects = available;
        }
        if effect_list_changed || self.effect_select.read(cx).selected_value() != Some(&kind) {
            self.effect_select.update(cx, |select, cx| {
                select.set_selected_value(&kind, window, cx);
            });
        }

        match effect {
            LightingEffect::Breathing { period_ms } | LightingEffect::Cycle { period_ms, .. } => {
                self.period_ms.sync(
                    period_ms.get().clamp(PERIOD_MIN_MS, PERIOD_MAX_MS),
                    window,
                    cx,
                );
            }
            LightingEffect::Wave {
                period_ms,
                direction,
                ..
            } => {
                self.period_ms.sync(
                    period_ms.get().clamp(PERIOD_MIN_MS, PERIOD_MAX_MS),
                    window,
                    cx,
                );
                if self.wave_direction_select.read(cx).selected_value() != Some(&direction) {
                    self.wave_direction_select.update(cx, |select, cx| {
                        select.set_selected_value(&direction, window, cx);
                    });
                }
            }
            LightingEffect::Ripple {
                rate_ms,
                saturation,
            } => {
                let rate = rate_ms.map_or(
                    RIPPLE_RATE_DEFAULT_MS,
                    openlogi_core::config::lighting::RippleRate::into_inner,
                );
                self.ripple_rate.sync(rate, window, cx);
                self.ripple_saturation.sync(
                    lighting_effects::saturation_to_percent(saturation),
                    window,
                    cx,
                );
            }
            LightingEffect::Signature {
                preset,
                color1,
                color2,
                period_ms,
            } => {
                let (default1, default2) = preset.colors();
                self.sig_color1.sync(color1.unwrap_or(default1), window, cx);
                self.sig_color2.sync(color2.unwrap_or(default2), window, cx);
                self.period_ms.sync(
                    period_ms.get().clamp(PERIOD_MIN_MS, PERIOD_MAX_MS),
                    window,
                    cx,
                );
                if self.signature_preset_select.read(cx).selected_value() != Some(&preset) {
                    self.signature_preset_select.update(cx, |select, cx| {
                        select.set_selected_value(&preset, window, cx);
                    });
                }
            }
            LightingEffect::OnDevice(slot) => {
                let slot_num = slot.into_inner();
                if self.slot_select.read(cx).selected_value() != Some(&slot_num) {
                    self.slot_select.update(cx, |select, cx| {
                        select.set_selected_value(&slot_num, window, cx);
                    });
                }
            }
            LightingEffect::Fixed | LightingEffect::Off => {}
        }
    }

    fn sync_power_saving_controls(
        &mut self,
        lighting: &Lighting,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let power = lighting_effects::effective_power_saving(lighting);
        let idle_options = lighting_effects::power_saving_options(power.idle_seconds);
        let idle_list_changed = self.shown_idle_options != idle_options;
        if idle_list_changed {
            let items: Vec<_> = idle_options.iter().copied().map(DurationOption).collect();
            self.idle_select
                .update(cx, |select, cx| select.set_items(items, window, cx));
            self.shown_idle_options = idle_options;
        }
        if idle_list_changed
            || self.idle_select.read(cx).selected_value() != Some(&power.idle_seconds)
        {
            self.idle_select.update(cx, |select, cx| {
                select.set_selected_value(&power.idle_seconds, window, cx);
            });
        }

        let off_options = lighting_effects::power_saving_options(power.off_seconds);
        let off_list_changed = self.shown_off_options != off_options;
        if off_list_changed {
            let items: Vec<_> = off_options.iter().copied().map(DurationOption).collect();
            self.off_select
                .update(cx, |select, cx| select.set_items(items, window, cx));
            self.shown_off_options = off_options;
        }
        if off_list_changed || self.off_select.read(cx).selected_value() != Some(&power.off_seconds)
        {
            self.off_select.update(cx, |select, cx| {
                select.set_selected_value(&power.off_seconds, window, cx);
            });
        }
    }

    fn render_zone_selector(
        zone: LightingZoneTarget,
        pal: Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        v_flex()
            .gap_1p5()
            .w_full()
            .child(section_label(tr!("lighting.zone"), pal))
            .child(
                ButtonGroup::new("lighting-zone-group")
                    .w_full()
                    .outline()
                    .children(LightingZoneTarget::ALL.map(|target| {
                        let (id, label) = match target {
                            LightingZoneTarget::Both => {
                                ("lighting-zone-both", tr!("lighting.zone_both"))
                            }
                            LightingZoneTarget::Keys => {
                                ("lighting-zone-keys", tr!("lighting.zone_keys"))
                            }
                            LightingZoneTarget::Bar => {
                                ("lighting-zone-bar", tr!("lighting.zone_bar"))
                            }
                        };
                        let selected = zone == target;
                        Button::new(id)
                            .debug_selector(move || id.into())
                            .flex_1()
                            .label(label)
                            .selected(selected)
                            .selected_segment(selected, cx)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.select_zone(target, cx);
                            }))
                    })),
            )
    }

    fn render_base_color_row(
        &self,
        zone: LightingZoneTarget,
        enabled: bool,
        current_color: Rgb,
        pal: Palette,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let custom = (enabled && !PALETTE.contains(&current_color)).then_some(current_color);
        let swatches: Vec<_> = PALETTE
            .iter()
            .map(|&color| zone_swatch(color, enabled && current_color == color, zone, pal))
            .collect();
        let focus_visible = self
            .zone_color
            .picker
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
            && window.last_input_was_keyboard();
        let label = match custom {
            Some(color) => format!("{} #{:06X}", tr!("lighting.custom_color"), color.packed()),
            None => tr!("lighting.custom_color").to_string(),
        };
        let outer = SWATCH_RING + SWATCH_RING_GAP;
        let custom_control = div()
            .debug_selector(|| "lighting-custom-color".into())
            .flex()
            .items_center()
            .justify_center()
            .size(px(SWATCH + 2. * outer))
            .p(px(SWATCH_RING_GAP))
            .rounded(pal.control_radius + px(outer))
            .border(px(SWATCH_RING))
            .border_color(if custom.is_some() {
                theme::accent()
            } else {
                gpui::transparent_black()
            })
            .when(focus_visible, |frame| frame.focus_ring(pal))
            .child(
                ColorPicker::new(&self.zone_color.picker)
                    .with_size(Size::Size(px(SWATCH)))
                    .featured_colors(
                        PALETTE
                            .iter()
                            .map(|color| Hsla::from(rgb(color.packed())))
                            .collect(),
                    )
                    .accessibility_label(label)
                    .when(custom.is_none(), |picker| picker.icon(IconName::Palette)),
            );

        v_flex()
            .gap_1p5()
            .w_full()
            .child(section_label(tr!("lighting.color"), pal))
            .child(
                h_flex()
                    .gap_1()
                    .flex_wrap()
                    .children(swatches)
                    .child(custom_control),
            )
    }

    fn render_named_color_field(
        &self,
        field: NamedColorField,
        pal: Palette,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let NamedColorField {
            selector,
            label,
            target,
            color,
        } = field;
        let picker = &self.slot(target).picker;
        let focus_visible =
            picker.read(cx).focus_handle(cx).is_focused(window) && window.last_input_was_keyboard();
        let hex = format!("#{:06X}", color.packed());
        let a11y_label = format!("{label} {hex}");
        let outer = SWATCH_RING + SWATCH_RING_GAP;

        v_flex()
            .flex_1()
            .min_w(px(140.))
            .gap_1()
            .child(section_label(label, pal))
            .child(
                h_flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .debug_selector(move || selector.into())
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(SWATCH + 2. * outer))
                            .p(px(SWATCH_RING_GAP))
                            .rounded(pal.control_radius + px(outer))
                            .border(px(SWATCH_RING))
                            .border_color(gpui::transparent_black())
                            .when(focus_visible, |frame| frame.focus_ring(pal))
                            .child(
                                ColorPicker::new(picker)
                                    .with_size(Size::Size(px(SWATCH)))
                                    .featured_colors(
                                        PALETTE
                                            .iter()
                                            .map(|c| Hsla::from(rgb(c.packed())))
                                            .collect(),
                                    )
                                    .accessibility_label(a11y_label),
                            ),
                    )
                    .child(div().text_caption().text_color(pal.text_muted).child(hex)),
            )
    }

    fn render_effect_parameters(
        &self,
        lighting: &Lighting,
        caps: LightingEffectsCapabilities,
        zone: LightingZoneTarget,
        pal: Palette,
        window: &Window,
        cx: &App,
    ) -> gpui::Div {
        let effect = lighting_effects::effect_for(lighting, zone);
        let base_color = lighting_effects::color_for(lighting, zone);
        let container = v_flex().gap_3().w_full();

        match effect {
            LightingEffect::Fixed => container.child(self.render_base_color_row(
                zone,
                lighting.enabled,
                base_color,
                pal,
                window,
                cx,
            )),
            LightingEffect::Off => container.child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("lighting.effect_off_description")),
            ),
            LightingEffect::Breathing { period_ms } => container
                .child(self.render_base_color_row(
                    zone,
                    lighting.enabled,
                    base_color,
                    pal,
                    window,
                    cx,
                ))
                .child(self.render_period_slider(period_ms.get())),
            LightingEffect::Cycle {
                period_ms,
                saturated,
            } => container
                .child(self.render_period_slider(period_ms.get()))
                .child(render_vivid_toggle(zone, saturated, pal)),
            LightingEffect::Wave {
                period_ms,
                saturated,
                ..
            } => container
                .child(select_field(
                    tr!("lighting.direction"),
                    control_select(&self.wave_direction_select)
                        .accessibility_label(tr!("lighting.direction")),
                    pal,
                ))
                .child(self.render_period_slider(period_ms.get()))
                .child(render_vivid_toggle(zone, saturated, pal)),
            LightingEffect::Ripple {
                rate_ms,
                saturation,
            } => self.render_ripple_parameters(
                caps,
                lighting.enabled,
                base_color,
                zone,
                rate_ms.map_or(
                    RIPPLE_RATE_DEFAULT_MS,
                    openlogi_core::config::lighting::RippleRate::into_inner,
                ),
                saturation,
                pal,
                window,
                cx,
            ),
            LightingEffect::Signature {
                preset,
                color1,
                color2,
                period_ms,
            } => self.render_signature_parameters(
                zone,
                preset,
                color1,
                color2,
                period_ms.get(),
                pal,
                window,
                cx,
            ),
            LightingEffect::OnDevice(_) => container
                .child(select_field(
                    tr!("lighting.on_device_slot"),
                    control_select(&self.slot_select)
                        .accessibility_label(tr!("lighting.on_device_slot")),
                    pal,
                ))
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("lighting.effect_on_device_note")),
                ),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "renders the ripple parameter block directly from its effect fields"
    )]
    fn render_ripple_parameters(
        &self,
        caps: LightingEffectsCapabilities,
        enabled: bool,
        base_color: Rgb,
        zone: LightingZoneTarget,
        rate: u8,
        saturation: u8,
        pal: Palette,
        window: &Window,
        cx: &App,
    ) -> gpui::Div {
        let sat_pct = lighting_effects::saturation_to_percent(saturation);
        v_flex()
            .gap_3()
            .w_full()
            .child(self.render_base_color_row(zone, enabled, base_color, pal, window, cx))
            .child(
                SliderRow::new(
                    tr!("lighting.ripple_rate"),
                    Slider::new(self.ripple_rate.slider()).horizontal(),
                )
                .value(format!("{} ms", self.ripple_rate.shown(rate)), ["200 ms"]),
            )
            .child(
                SliderRow::new(
                    tr!("lighting.saturation"),
                    Slider::new(self.ripple_saturation.slider()).horizontal(),
                )
                .value(
                    format!("{}%", self.ripple_saturation.shown(sat_pct)),
                    ["100%"],
                ),
            )
            .when(
                caps.has_multiple_zones() && zone == LightingZoneTarget::Both,
                |this| {
                    this.child(
                        div()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(tr!("lighting.effect_ripple_bar_note")),
                    )
                },
            )
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "renders the signature parameter block directly from its effect fields"
    )]
    fn render_signature_parameters(
        &self,
        zone: LightingZoneTarget,
        preset: Signature,
        color1: Option<Rgb>,
        color2: Option<Rgb>,
        period_ms: u16,
        pal: Palette,
        window: &Window,
        cx: &App,
    ) -> gpui::Div {
        let (default1, default2) = preset.colors();
        let effective1 = color1.unwrap_or(default1);
        let effective2 = color2.unwrap_or(default2);
        let customized = effective1 != default1 || effective2 != default2;
        v_flex()
            .gap_3()
            .w_full()
            .child(select_field(
                tr!("lighting.signature_preset"),
                control_select(&self.signature_preset_select)
                    .accessibility_label(tr!("lighting.signature_preset")),
                pal,
            ))
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .child(self.render_named_color_field(
                        NamedColorField {
                            selector: "lighting-signature-color1",
                            label: tr!("lighting.primary_color"),
                            target: ColorTarget::Signature1,
                            color: effective1,
                        },
                        pal,
                        window,
                        cx,
                    ))
                    .child(self.render_named_color_field(
                        NamedColorField {
                            selector: "lighting-signature-color2",
                            label: tr!("lighting.secondary_color"),
                            target: ColorTarget::Signature2,
                            color: effective2,
                        },
                        pal,
                        window,
                        cx,
                    )),
            )
            .when(customized, |this| {
                this.child(
                    h_flex().justify_start().child(
                        control_button("lighting-signature-reset-colors")
                            .outline()
                            .label(tr!("lighting.reset_preset_colors"))
                            .on_click(move |_, _, cx| {
                                AppState::apply(cx, |state| {
                                    let next = lighting_effects::reset_signature_colors(
                                        &state.lighting(),
                                        zone,
                                    );
                                    state.commit_lighting(next)
                                });
                            }),
                    ),
                )
            })
            .child(self.render_period_slider(period_ms))
    }

    fn render_period_slider(&self, period_ms: u16) -> impl IntoElement {
        SliderRow::new(
            tr!("lighting.speed"),
            Slider::new(self.period_ms.slider()).horizontal(),
        )
        .value(
            format!("{} ms", self.period_ms.shown(period_ms)),
            ["20000 ms"],
        )
    }

    fn render_startup_section(
        &self,
        lighting: &Lighting,
        pal: Palette,
        window: &Window,
        cx: &App,
    ) -> impl IntoElement {
        let startup = lighting_effects::effective_startup(lighting);
        v_flex()
            .gap_3()
            .w_full()
            .pt_4()
            .border_t_1()
            .border_color(pal.border)
            .child(toggle_row(
                "lighting-startup-row",
                pal,
                tr!("lighting.startup_animation"),
                tr!("lighting.startup_animation_description"),
                Toggle::new("lighting-startup-toggle")
                    .selected(startup.enabled)
                    .on_change(|enabled, _window, cx| {
                        AppState::apply(cx, |state| {
                            let next =
                                lighting_effects::set_startup_enabled(&state.lighting(), *enabled);
                            state.commit_lighting(next)
                        });
                    }),
            ))
            .when(startup.enabled, |this| {
                this.child(
                    h_flex()
                        .gap_3()
                        .flex_wrap()
                        .child(self.render_named_color_field(
                            NamedColorField {
                                selector: "lighting-startup-color1",
                                label: tr!("lighting.primary_color"),
                                target: ColorTarget::Startup1,
                                color: startup.color1,
                            },
                            pal,
                            window,
                            cx,
                        ))
                        .child(self.render_named_color_field(
                            NamedColorField {
                                selector: "lighting-startup-color2",
                                label: tr!("lighting.secondary_color"),
                                target: ColorTarget::Startup2,
                                color: startup.color2,
                            },
                            pal,
                            window,
                            cx,
                        )),
                )
            })
    }

    fn render_power_saving_section(&self, lighting: &Lighting, pal: Palette) -> impl IntoElement {
        let power = lighting_effects::effective_power_saving(lighting);
        let idle_disabled = power.idle_seconds == 0;
        v_flex()
            .gap_3()
            .w_full()
            .pt_4()
            .border_t_1()
            .border_color(pal.border)
            .child(section_label(tr!("lighting.power_saving"), pal))
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .items_start()
                    .child(
                        div().flex_1().min_w(px(180.)).child(select_field(
                            tr!("lighting.power_saving_idle"),
                            control_select(&self.idle_select)
                                .accessibility_label(tr!("lighting.power_saving_idle")),
                            pal,
                        )),
                    )
                    .child(
                        div().flex_1().min_w(px(180.)).child(select_field(
                            tr!("lighting.power_saving_off"),
                            control_select(&self.off_select)
                                .disabled(idle_disabled)
                                .accessibility_label(tr!("lighting.power_saving_off")),
                            pal,
                        )),
                    ),
            )
            .when(idle_disabled, |this| {
                this.child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("lighting.power_saving_off_requires_idle")),
                )
            })
    }
}

impl Render for FirmwareEffectsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let caps = Self::current_capabilities(cx).unwrap_or(LightingEffectsCapabilities::G512_X_75);
        let lighting = AppState::try_read(cx).map_or_else(Lighting::default, AppState::lighting);
        let zone = caps.effective_zone(&lighting, self.preferred_zone);
        self.preferred_zone = zone;
        self.sync_controls(&lighting, caps, zone, window, cx);

        v_flex()
            .debug_selector(|| "lighting-effects-panel".into())
            .gap_4()
            .w_full()
            .child(
                v_flex()
                    .gap_3()
                    .w_full()
                    .child(toggle_row(
                        "light-row",
                        pal,
                        tr!("device.light_the_keys"),
                        tr!("lighting.keyboard_lighting_description"),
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
                    .child(
                        SliderRow::new(
                            tr!("camera.brightness"),
                            Slider::new(self.brightness.slider()).horizontal(),
                        )
                        .value(
                            format!("{}%", self.brightness.shown(lighting.brightness)),
                            ["100%"],
                        ),
                    ),
            )
            .child(
                v_flex()
                    .gap_3()
                    .w_full()
                    .pt_4()
                    .border_t_1()
                    .border_color(pal.border)
                    .when(caps.has_multiple_zones(), |this| {
                        this.child(Self::render_zone_selector(zone, pal, cx))
                    })
                    .child(select_field(
                        tr!("lighting.effect"),
                        control_select(&self.effect_select)
                            .accessibility_label(tr!("lighting.effect")),
                        pal,
                    ))
                    .child(self.render_effect_parameters(&lighting, caps, zone, pal, window, cx)),
            )
            .when(caps.startup_animation, |this| {
                this.child(self.render_startup_section(&lighting, pal, window, cx))
            })
            .when(caps.power_saving, |this| {
                this.child(self.render_power_saving_section(&lighting, pal))
            })
    }
}

fn select_field(label: SharedString, select: impl IntoElement, pal: Palette) -> impl IntoElement {
    v_flex()
        .w_full()
        .gap_1()
        .child(section_label(label, pal))
        .child(div().w_full().h(px(theme::CONTROL_H)).child(select))
}

fn render_vivid_toggle(
    zone: LightingZoneTarget,
    saturated: bool,
    pal: Palette,
) -> impl IntoElement {
    toggle_row(
        "lighting-vivid-row",
        pal,
        tr!("lighting.vivid_colors"),
        tr!("lighting.vivid_colors_description"),
        Toggle::new("lighting-vivid-toggle")
            .selected(saturated)
            .on_change(move |vivid, _window, cx| {
                AppState::apply(cx, |state| {
                    let next = lighting_effects::set_saturated(&state.lighting(), zone, *vivid);
                    state.commit_lighting(next)
                });
            }),
    )
}

fn zone_swatch(
    color: Rgb,
    selected: bool,
    zone: LightingZoneTarget,
    pal: Palette,
) -> impl IntoElement {
    let outer = SWATCH_RING + SWATCH_RING_GAP;
    BaseButton::new(("lighting-zone-swatch", color.packed()))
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
        .size(px(SWATCH + 2. * outer))
        .p(px(SWATCH_RING_GAP))
        .rounded(pal.control_radius + px(outer))
        .border(px(SWATCH_RING))
        .border_color(if selected {
            theme::accent()
        } else {
            gpui::transparent_black()
        })
        .hover(move |style| {
            style.border_color(if selected {
                theme::accent()
            } else {
                pal.text_muted
            })
        })
        .cursor_pointer()
        .focus_visible(move |style| style.focus_ring(pal))
        .child(
            div()
                .size_full()
                .rounded(pal.control_radius)
                .border_1()
                .border_color(pal.border)
                .bg(rgb(color.packed())),
        )
        .on_click(move |_event, _window, cx| {
            AppState::apply(cx, |state| {
                let Some(caps) = state.lighting_effects_capabilities() else {
                    return crate::state::StateEvents::default();
                };
                let next = lighting_effects::set_zone_color(&state.lighting(), &caps, zone, color);
                state.commit_lighting(next)
            });
        })
}
