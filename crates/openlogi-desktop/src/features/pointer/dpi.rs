//! Device DPI controls, and the report-rate row below them (see
//! [`super::report_rate`]). A mouse that scales its pointer with HID++
//! `0x2205` instead of adjustable DPI gets the pointer-speed row in place of
//! the DPI controls (see [`super::pointer_speed`]).
//!
//! The slider range comes from the selected device's HID++ DPI capability
//! (`0x2201` AdjustableDpi or `0x2202` ExtendedAdjustableDpi, whichever it
//! reports). Capability discovery runs in the background and the UI only
//! exposes exact device-supported values once the list is known.

use gpui::{
    AnyElement, AppContext as _, Context, Entity, IntoElement, ParentElement, Render, Styled,
    Subscription, Window, div, px,
};
use gpui_kit::component::{
    Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState},
    slider::{Slider, SliderState},
    v_flex,
};
use openlogi_core::hid::{Dpi, DpiCapabilities};
use tracing::debug;

use super::pointer_speed::{PointerSpeedFacts, PointerSpeedSlider, pointer_speed_section};
use super::report_rate::{ReportRateFacts, report_rate_section};
use crate::state::{AppState, DeviceKey, DpiLoad, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::components::{PresetChip, control_input};
use crate::ui::slider_row::SliderRow;
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{self, Palette, Typography as _};

pub struct DpiPanel {
    /// Rebuilt whenever the selected device or its reported range changes,
    /// because a slider's range is fixed when it is built.
    slider: Option<DpiSlider>,
    /// The pointer-speed slider of a mouse without adjustable DPI.
    pointer_speed: Option<PointerSpeedSlider>,
    /// The exact-DPI field and whether it shows in place of the DPI value.
    exact: ExactDpi,
    _state_obs: Subscription,
}

/// The exact-DPI field's lifecycle. The field needs a window, so it is built
/// on the first render; only [`ExactDpi::set_editing`] opens or closes it.
enum ExactDpi {
    Unbuilt,
    Closed(ExactDpiInput),
    Editing(ExactDpiInput),
}

impl ExactDpi {
    /// The field's input, built now if this is the first render.
    fn input(&mut self, build: impl FnOnce() -> ExactDpiInput) -> Entity<InputState> {
        if matches!(self, Self::Unbuilt) {
            *self = Self::Closed(build());
        }
        match self {
            Self::Closed(field) | Self::Editing(field) => field.input.clone(),
            Self::Unbuilt => unreachable!("built above"),
        }
    }

    fn is_editing(&self) -> bool {
        matches!(self, Self::Editing(_))
    }

    /// Open or close the field. Refused (`false`) before the field is built,
    /// and when it is already in the requested state.
    fn set_editing(&mut self, editing: bool) -> bool {
        let next = match (std::mem::replace(self, Self::Unbuilt), editing) {
            (Self::Closed(field), true) => Self::Editing(field),
            (Self::Editing(field), false) => Self::Closed(field),
            (unchanged, _) => {
                *self = unchanged;
                return false;
            }
        };
        *self = next;
        true
    }
}

/// A field to type an exact DPI, opened by clicking the DPI value. Enter
/// writes the nearest value the device supports; Enter or leaving the field
/// closes it.
struct ExactDpiInput {
    input: Entity<InputState>,
    _events: Subscription,
}

impl ExactDpiInput {
    fn new(window: &mut Window, cx: &mut Context<DpiPanel>) -> Self {
        let input = cx.new(|cx| InputState::new(window, cx));
        let events = cx.subscribe_in(&input, window, |panel, input, event: &InputEvent, _, cx| {
            let commit = match event {
                InputEvent::PressEnter { .. } => true,
                InputEvent::Blur => false,
                _ => return,
            };
            if panel.exact.set_editing(false) {
                cx.notify();
            }
            if !commit {
                return;
            }
            let Ok(value) = input.read(cx).value().trim().parse::<u16>() else {
                return;
            };
            // Snap to a supported value, so the write cannot be refused
            // for a value between the device's steps.
            let Some(dpi) = AppState::try_read(cx)
                .and_then(|s| Some(s.active_dpi_capabilities()?.nearest(Dpi::new(value))))
            else {
                return;
            };
            AppState::apply(cx, |state| state.commit_dpi(dpi));
        });
        Self {
            input,
            _events: events,
        }
    }
}

/// The slider together with what it was built for.
struct DpiSlider {
    key: DeviceKey,
    shape: SliderShape,
    slider: CommitSlider<Dpi>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SliderShape {
    min: Dpi,
    max: Dpi,
    step: Dpi,
}

struct DpiPanelSnapshot {
    /// The active device, or `None` when nothing is selected.
    device_key: Option<DeviceKey>,
    dpi: Dpi,
    presets: Vec<Dpi>,
    status: DpiLoad,
    /// Whether the active device currently has a usable route. An offline
    /// device sits in `Unknown` forever (discovery can't start without a
    /// route), so the UI must say "offline" rather than "reading…".
    reachable: bool,
}

impl DpiPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        // Repaint when the active device changes, DPI discovery completes,
        // or the report-rate read lands. The slider entity is rebuilt in
        // `render` whenever the selected device or reported range changes,
        // because SliderState's range is builder-only.
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::DpiChanged(_)
                    | StateEvent::ReportRateChanged(_)
                    | StateEvent::PointerSpeedChanged(_)
            )
        });

        Self {
            slider: None,
            pointer_speed: None,
            exact: ExactDpi::Unbuilt,
            _state_obs: state_obs,
        }
    }

    fn ensure_slider(
        &mut self,
        key: &DeviceKey,
        capabilities: &DpiCapabilities,
        dpi: Dpi,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shape = SliderShape {
            min: capabilities.min(),
            max: capabilities.max(),
            step: capabilities.step_hint(),
        };
        if let Some(current) = self
            .slider
            .as_ref()
            .filter(|current| current.key == *key && current.shape == shape)
        {
            // Only re-seat the thumb when `dpi` resolves to a *different
            // supported value* than the thumb currently rests on. Comparing in
            // the device's supported space (not raw slider units) keeps a drag
            // that lands between supported stops — possible because the slider
            // step is uniform but the supported set may not be — from yanking
            // the thumb back every frame.
            current.slider.sync_snapped(
                capabilities.nearest(dpi),
                |thumb| capabilities.nearest(thumb),
                window,
                cx,
            );
            return;
        }

        let slider = CommitSlider::previewing(
            SliderRange::new(shape.min, shape.max).step(shape.step.into()),
            capabilities.nearest(dpi),
            cx,
            // Dragging drives the in-process state so the numeric label tracks
            // the thumb. The HID write happens once on release to keep us from
            // spamming the device with intermediate values.
            |_, dpi, cx| {
                let dpi =
                    AppState::try_read(cx).map_or(dpi, |state| state.normalize_active_dpi(dpi));
                debug!(%dpi, "slider change → AppState.dpi");
                AppState::apply(cx, |state| state.set_dpi_preview(dpi));
            },
            |_, dpi, cx| {
                let dpi =
                    AppState::try_read(cx).map_or(dpi, |state| state.normalize_active_dpi(dpi));
                // `commit_dpi` resolves the target at fire-time, so
                // gallery-driven device switches route the write to the
                // now-current device, not whichever was active when this
                // slider was built.
                AppState::apply(cx, |state| state.commit_dpi(dpi));
            },
        );
        self.slider = Some(DpiSlider {
            key: key.clone(),
            shape,
            slider,
        });
    }
}

impl Render for DpiPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let main = if let Some(facts) = PointerSpeedFacts::current(cx) {
            self.slider = None;
            PointerSpeedSlider::sync(&mut self.pointer_speed, &facts, window, cx);
            pointer_speed_section(facts, self.pointer_speed.as_ref(), pal)
        } else {
            self.pointer_speed = None;
            self.dpi_section(window, cx)
        };
        v_flex()
            .gap_3()
            .w_full()
            .child(main)
            .children(report_rate_section(ReportRateFacts::current(cx), pal))
    }
}

impl DpiPanel {
    /// The DPI value, slider, range and presets.
    fn dpi_section(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let snapshot = dpi_panel_snapshot(cx);
        let pal = theme::palette(cx);
        let exact_input = self.exact.input(|| ExactDpiInput::new(window, cx));
        let ready = matches!(snapshot.status, DpiLoad::Ready(_));
        if !ready {
            self.exact.set_editing(false);
        }
        let panel = cx.entity();
        let current_dpi = snapshot.dpi;

        if let (DpiLoad::Ready(info), Some(key)) = (&snapshot.status, &snapshot.device_key) {
            self.ensure_slider(key, &info.capabilities, snapshot.dpi, window, cx);
        } else {
            self.slider = None;
        }

        // Highlight at most one chip: when several presets snap to the same
        // supported value as the current DPI, only the first is "active".
        let mut already_highlighted = false;
        let preset_chips: Vec<_> = snapshot
            .presets
            .iter()
            .enumerate()
            .map(|(idx, value)| {
                let normalized = AppState::try_read(cx)
                    .map_or(*value, |state| state.normalize_active_dpi(*value));
                let active = !already_highlighted && normalized == snapshot.dpi;
                already_highlighted |= active;
                preset_chip(idx, *value, active, &snapshot.presets)
            })
            .collect();

        let range_label = dpi_range_label(&snapshot.status, snapshot.reachable);
        let slider = slider_element(
            &snapshot.status,
            self.slider.as_ref().map(|current| current.slider.slider()),
            snapshot.reachable,
            snapshot.device_key.clone(),
            pal,
        );
        // The column holds the device's highest DPI; until the range is read,
        // the value shown is all there is to measure.
        let widest = match &snapshot.status {
            DpiLoad::Ready(info) => info.capabilities.max(),
            _ => snapshot.dpi,
        };

        v_flex()
            .gap_3()
            .w_full()
            .child({
                let row = SliderRow::new(tr!("pointer.dpi"), slider)
                    .value(snapshot.dpi.to_string(), [widest.to_string()])
                    .hint(range_label);
                if self.exact.is_editing() {
                    row.value_editor(div().w(px(96.)).child(control_input(&exact_input)))
                } else if ready {
                    let input = exact_input.clone();
                    row.value_entry(
                        "dpi-exact",
                        tr!("pointer.dpi_exact_placeholder"),
                        move |_, window, cx| {
                            panel.update(cx, |panel, cx| {
                                if panel.exact.set_editing(true) {
                                    cx.notify();
                                }
                            });
                            input.update(cx, |input, cx| {
                                input.set_value(current_dpi.to_string(), window, cx);
                                input.focus(window, cx);
                            });
                        },
                    )
                } else {
                    row
                }
            })
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(tr!("common.presets")),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .children(preset_chips)
                            .child(add_preset_chip()),
                    ),
            )
            .into_any_element()
    }
}

fn dpi_panel_snapshot(cx: &mut Context<DpiPanel>) -> DpiPanelSnapshot {
    AppState::try_read(cx)
        .and_then(|s| {
            let record = s.current_record()?;
            let device_key = record.device_key();
            // A device without adjustable DPI is never read, so its load
            // stays `Unknown`, which would show "reading…" for good.
            let status = if s.current_dpi_supported() {
                s.dpi_load_for(&device_key)
            } else {
                DpiLoad::Unsupported(tr!("pointer.adjustable_dpi_unsupported").to_string())
            };
            Some(DpiPanelSnapshot {
                status,
                device_key: Some(device_key),
                dpi: s.dpi(),
                presets: s.dpi_presets(),
                reachable: record.route.is_some(),
            })
        })
        .unwrap_or_else(|| DpiPanelSnapshot {
            device_key: None,
            dpi: crate::state::DEFAULT_DPI,
            presets: Vec::new(),
            status: DpiLoad::Unsupported(tr!("device.no_active_device").to_string()),
            reachable: false,
        })
}

fn dpi_range_label(status: &DpiLoad, reachable: bool) -> AnyElement {
    match status {
        DpiLoad::Ready(info) => h_flex()
            .gap_1()
            .child(format!(
                "{}–{}",
                info.capabilities.min(),
                info.capabilities.max()
            ))
            .child(Icon::empty().path("action-icons/dot.svg").size_3())
            .child(tr!("pointer.dpi_step", step => info.capabilities.step_hint()))
            .into_any_element(),
        DpiLoad::Unknown | DpiLoad::Loading if !reachable => {
            tr!("pointer.dpi_range_device_offline").into_any_element()
        }
        DpiLoad::Unknown | DpiLoad::Loading => {
            tr!("pointer.loading_device_dpi_range").into_any_element()
        }
        DpiLoad::Failed(message) => {
            tr!("pointer.dpi_read_failed", message => message).into_any_element()
        }
        DpiLoad::Unsupported(message) => {
            tr!("pointer.dpi_range_unavailable", message => message).into_any_element()
        }
    }
}

fn slider_element(
    status: &DpiLoad,
    slider_state: Option<&Entity<SliderState>>,
    reachable: bool,
    key: Option<DeviceKey>,
    pal: Palette,
) -> AnyElement {
    match (status, slider_state) {
        // A device with one supported DPI has nothing to drag — show the value.
        (DpiLoad::Ready(info), _) if info.capabilities.min() == info.capabilities.max() => {
            status_line(
                tr!("pointer.fixed_dpi_value", dpi => info.capabilities.min()),
                pal,
            )
            .into_any_element()
        }
        (DpiLoad::Ready(_), Some(slider_state)) => {
            Slider::new(slider_state).horizontal().into_any_element()
        }
        (DpiLoad::Ready(_), None) => {
            status_line(tr!("pointer.preparing_dpi_slider"), pal).into_any_element()
        }
        (DpiLoad::Unknown | DpiLoad::Loading, _) if !reachable => {
            status_line(tr!("pointer.device_offline_dpi_is_unavailable"), pal).into_any_element()
        }
        (DpiLoad::Unknown | DpiLoad::Loading, _) => {
            status_line(tr!("pointer.reading_supported_dpi_values"), pal).into_any_element()
        }
        // Clickable: reselecting is a no-op for a single-device gallery, so the
        // retry must work in place.
        (DpiLoad::Failed(_), _) => retry_line(
            "dpi-retry",
            tr!("pointer.couldnt_read_dpi_click_to_retry"),
            move |cx| {
                if let Some(key) = &key {
                    AppState::apply(cx, |state| state.retry_dpi_read(key));
                }
            },
        )
        .into_any_element(),
        (DpiLoad::Unsupported(_), _) => {
            status_line(tr!("pointer.adjustable_dpi_unsupported"), pal).into_any_element()
        }
    }
}

const CHIP_H: f32 = 28.;

/// One DPI preset rendered as a chip. Clicking the chip writes that DPI to
/// the device and updates `AppState.dpi`; the small × removes the preset.
fn preset_chip(idx: usize, value: Dpi, active: bool, presets: &[Dpi]) -> impl IntoElement {
    let presets_for_remove: Vec<Dpi> = presets.to_vec();
    let remove_label = tr!("common.remove_named_item", name => format!("{value} DPI"));
    PresetChip::new(("dpi-preset-chip", idx))
        .selected(active)
        .child(
            Button::new(("dpi-preset-apply", idx))
                .compact()
                .ghost()
                .h_full()
                .flex()
                .items_center()
                .label(format!("{value}"))
                .selected(active)
                .on_click(move |_event, _window, cx| {
                    // Only apply once the supported DPI list is known, so the
                    // click writes a snapped, device-valid value — and can't be
                    // clobbered by a discovery result that lands afterwards.
                    let Some(dpi) = AppState::try_read(cx)
                        .and_then(|s| Some(s.active_dpi_capabilities()?.nearest(value)))
                    else {
                        return;
                    };
                    AppState::apply(cx, |state| state.commit_dpi(dpi));
                }),
        )
        .child(
            Button::new(("dpi-preset-remove", idx))
                .small()
                .ghost()
                .icon(IconName::Close)
                .accessibility_label(remove_label.clone())
                .tooltip(remove_label)
                .on_click(move |_event, _window, cx| {
                    let mut next = presets_for_remove.clone();
                    if idx < next.len() {
                        next.remove(idx);
                    }
                    AppState::apply(cx, |state| state.commit_dpi_presets(next));
                }),
        )
}

/// "+" chip that snapshots `AppState.dpi` as a new preset.
fn add_preset_chip() -> impl IntoElement {
    Button::new("dpi-preset-add")
        .compact()
        .outline()
        .h(px(CHIP_H))
        .icon(IconName::Plus)
        .label(tr!("common.add"))
        .on_click(|_event, _window, cx| {
            // Append the current DPI to the active device's preset list.
            // Duplicates are allowed — the user might want the same value
            // appearing at multiple cycle positions for muscle-memory reasons.
            AppState::apply(cx, |state| {
                let mut presets = state.dpi_presets();
                presets.push(state.dpi());
                state.commit_dpi_presets(presets)
            });
        })
}
