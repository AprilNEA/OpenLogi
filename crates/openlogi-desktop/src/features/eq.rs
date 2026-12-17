//! The headset's 10-band playback EQ.
//!
//! Unlike every other headset control, the EQ is config-authoritative, not
//! device-read: the device's own read for this feature never reflects what
//! was last written (see `openlogi_core::hid::eq`), so each slider always
//! shows whatever [`AppState::eq`] holds — the value this panel itself
//! wrote, or the device's flat default before the user ever touches a
//! band. There is no "reading…" state and no retry affordance: a failed
//! push only gets logged (see [`crate::services::ipc::SetEq`]), and the
//! agent re-applies the saved curve again on every reconnect regardless.
//!
//! Only gain is exposed per band, at each of the ten fixed frequencies in
//! [`EQ_BAND_FREQUENCIES_HZ`]. Reverse-engineering this feature confirmed a
//! gain change is audible and correctly directioned (a bass-boost curve
//! sounds bassier, a treble-boost curve sounds brighter); it never varied
//! an individual band's own frequency or Q, so changing those is not
//! offered here.

use gpui::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement, Render, Styled,
    Subscription, Window, div, px,
};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{IconName, h_flex, v_flex};
use openlogi_core::hid::{EQ_BAND_FREQUENCIES_HZ, EqBands, EqGainSteps};

use gpui_kit::component::slider::Slider;

use crate::state::{AppState, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::components::control_button;
use crate::ui::theme::{self, Palette, Typography as _};

mod graph;
mod presets;

use graph::{BandGains, FaderGeometry, graph};

/// A vertical fader's height. Generous on purpose: the tab's scrolling body
/// gives a card far more vertical room than a 10-band mixer strip needs at a
/// cramped height, and a taller track reads ±6 dB at a finer, easier-to-drag
/// resolution.
const FADER_HEIGHT: f32 = 340.;

/// The narrowest a band's column may get: room for its widest frequency
/// label ("2.5 kHz") and readout ("+6.00"). The ten columns share the card's
/// width equally, whatever each label's own width this frame; a card too
/// narrow to give each this much scrolls the strip sideways instead of
/// squeezing the labels into each other.
const FADER_MIN_WIDTH: f32 = 60.;

/// The dB scale's gutter, wide enough for its "+6dB" label. The frequency
/// and readout rows keep the same empty gutter so every row's band columns
/// line up.
const SCALE_WIDTH: f32 = 36.;

/// A frequency label for band `index`, formatted the way a 10-band EQ
/// conventionally shows it: whole Hz below 1 kHz, otherwise kHz with no
/// more than one decimal place.
fn band_label(index: usize) -> String {
    let hz = EQ_BAND_FREQUENCIES_HZ[index];
    if hz < 1_000 {
        format!("{hz} Hz")
    } else {
        let khz = f64::from(hz) / 1_000.0;
        if (khz.round() - khz).abs() < f64::EPSILON {
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "hz is at most 20_000, so khz.round() is always a small positive integer"
            )]
            let whole = khz.round() as u32;
            format!("{whole} kHz")
        } else {
            format!("{khz:.1} kHz")
        }
    }
}

/// What the EQ panel needs about the selected headset.
struct EqFacts {
    eq: EqBands,
    /// The user's saved curves, by name — global, not per-device.
    custom_presets: Vec<(String, EqBands)>,
}

impl EqFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no EQ control.
    ///
    /// Unlike every other headset control, this never checks reachability:
    /// the curve is config-authoritative (see the module docs), so every
    /// slider stays interactive and every edit saves whether or not the
    /// headset looks online right now — the same as `LightingPanel`'s
    /// brightness slider and swatches. Only a reachable headset is sent the
    /// edit; an offline one gets the saved curve on reconnect.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_eq_supported() {
            return None;
        }
        let custom_presets = state
            .custom_eq_presets()
            .iter()
            .map(|(name, bands)| (name.clone(), *bands))
            .collect();
        Some(Self {
            eq: state.eq(),
            custom_presets,
        })
    }
}

/// The Equalizer tab's body, kept across frames for its ten sliders.
pub struct EqPanel {
    sliders: [CommitSlider<EqGainSteps>; EQ_BAND_FREQUENCIES_HZ.len()],
    _state_obs: Subscription,
}

impl EqPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let initial = AppState::try_read(cx).map_or_else(EqBands::default, AppState::eq);
        let sliders = std::array::from_fn(|index| Self::slider_for(index, initial, cx));
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::EqChanged(_)
                    | StateEvent::InventoryChanged
                    | StateEvent::SettingsChanged
            )
        });
        Self {
            sliders,
            _state_obs: state_obs,
        }
    }

    /// Build band `index`'s slider, resting on `eq`'s gain for that band. A
    /// release commits the whole curve with just that band replaced, so a
    /// concurrent edit to another band (there is none today — the panel is
    /// the only writer — but a future preset button would be one) is never
    /// clobbered by a stale snapshot.
    fn slider_for(index: usize, eq: EqBands, cx: &mut Context<Self>) -> CommitSlider<EqGainSteps> {
        CommitSlider::new(
            SliderRange::new(EqGainSteps::MIN, EqGainSteps::MAX),
            eq.band(index),
            cx,
            move |_, gain, cx| {
                AppState::apply(cx, |state| {
                    state.commit_eq(state.eq().with_band(index, gain))
                });
            },
        )
    }
}

impl Render for EqPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let Some(facts) = EqFacts::current(cx) else {
            return v_flex().into_any_element();
        };
        // A device switch re-seats every slider to the new device's value
        // the same way a single slider does elsewhere (e.g. `LightingPanel`):
        // `sync` already reseats whenever the committed value differs from
        // what the thumb shows and no drag is in progress, so a switch needs
        // no special handling here.
        for (index, slider) in self.sliders.iter().enumerate() {
            slider.sync(facts.eq.band(index), window, cx);
        }
        // What each thumb shows, a dragged one included, so the readouts and
        // the curve follow a drag before it commits.
        let gains: BandGains =
            std::array::from_fn(|index| self.sliders[index].shown(facts.eq.band(index)).db());
        v_flex()
            .debug_selector(|| "eq-panel".into())
            .gap_3()
            .w_full()
            .child(
                // A block, not a row: as a row's only item the line keeps
                // its full width and pushes the card out of a narrow window
                // instead of wrapping.
                div()
                    .debug_selector(|| "eq-description".into())
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("eq.description")),
            )
            .child(presets::section(facts.eq, &facts.custom_presets, &pal))
            .child(self.fader_area(gains, pal))
            .child(
                // A plain `v_flex` child stretches to the column's full width
                // by default; wrapping in a row shrinks it back to the
                // button's own content size instead.
                h_flex()
                    .gap_2()
                    .child(presets::save_button(facts.eq))
                    .child(
                        control_button("eq-reset")
                            .outline()
                            .icon(IconName::Undo)
                            .label(tr!("eq.reset_to_flat"))
                            .on_click(|_, _, cx| {
                                AppState::apply(cx, |state| state.commit_eq(EqBands::default()));
                            }),
                    ),
            )
            .into_any_element()
    }
}

impl EqPanel {
    /// The faders in three rows that share one column grid: the frequencies,
    /// the tracks over the painted [`graph`] beside the dB scale, and the
    /// live readouts. The rows' gap keeps a thumb at either limit, which
    /// overhangs its track's end by half its size, clear of the labels.
    ///
    /// The strip never gets narrower than ten [`FADER_MIN_WIDTH`] columns
    /// beside the scale; in a narrower card it scrolls sideways, so every
    /// band stays reachable at the main window's minimum size.
    fn fader_area(&self, gains: BandGains, pal: Palette) -> impl IntoElement {
        let labels = band_row((0..EQ_BAND_FREQUENCIES_HZ.len()).map(|index| {
            div()
                .text_caption()
                .text_color(pal.text_primary)
                .child(band_label(index))
        }));
        let readouts = band_row(gains.iter().map(|db| {
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(format!("{db:+.2}"))
        }));
        let tracks = div()
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(FADER_HEIGHT))
            .child(div().absolute().inset_0().child(graph(gains, pal)))
            .child(
                h_flex().size_full().children(
                    self.sliders
                        .iter()
                        .enumerate()
                        .map(|(index, slider)| fader_column(index, slider, pal)),
                ),
            );
        div()
            .id("eq-fader-strip")
            .w_full()
            .overflow_x_scrollbar()
            .child(
                v_flex()
                    .gap_3()
                    .w_full()
                    .min_w(px(STRIP_MIN_WIDTH))
                    // Room for the sideways scrollbar, which draws over the
                    // strip's bottom edge, so it never covers the readouts.
                    .pb_4()
                    .child(beside_scale(div(), labels))
                    .child(beside_scale(eq_scale_axis(pal), tracks))
                    .child(beside_scale(div(), readouts)),
            )
    }
}

/// The gap between the scale's gutter and the band columns, matching
/// `gap_3`.
const SCALE_GAP: f32 = 12.;

/// The narrowest the fader strip lays out at: the scale's gutter and ten
/// [`FADER_MIN_WIDTH`] columns.
#[expect(clippy::cast_precision_loss, reason = "ten bands is exact in an f32")]
const STRIP_MIN_WIDTH: f32 =
    SCALE_WIDTH + SCALE_GAP + FADER_MIN_WIDTH * EQ_BAND_FREQUENCIES_HZ.len() as f32;

/// One row of the fader grid: `scale` in the scale's fixed-width gutter,
/// then `bands` filling the rest, so every row's columns line up.
fn beside_scale(scale: impl IntoElement, bands: impl IntoElement) -> impl IntoElement {
    h_flex()
        .w_full()
        .gap(px(SCALE_GAP))
        .child(div().w(px(SCALE_WIDTH)).flex_shrink_0().child(scale))
        .child(bands)
}

/// One cell per band, the ten sharing the row's width equally — the layout
/// [`FaderGeometry`] assumes.
fn band_row(cells: impl Iterator<Item = gpui::Div>) -> impl IntoElement {
    h_flex()
        .flex_1()
        .min_w_0()
        .children(cells.map(|cell| band_cell().justify_center().child(cell)))
}

/// One band's share of a row: an equal tenth of it.
fn band_cell() -> gpui::Div {
    h_flex().flex_1().min_w_0()
}

/// One band's vertical fader. Its own track and fill are transparent: the
/// [`graph`] under it paints them, filled from 0 dB rather than from the
/// bottom, so only the thumb draws here. Always interactive — see
/// [`EqFacts::current`].
fn fader_column(
    index: usize,
    slider: &CommitSlider<EqGainSteps>,
    pal: Palette,
) -> impl IntoElement {
    // `Slider` sizes its main axis by `flex_1` (flex-basis 0), so a height
    // set on the slider itself is ignored: give a wrapper the explicit size
    // and let `flex_1` fill that instead. The wrapper must itself be a
    // *column* flex container — `flex_1`'s basis-0 growth only replaces the
    // vertical slider's hardcoded height along the parent's main axis, so a
    // plain `div` (block layout, no flex participation) leaves the slider at
    // that hardcoded height with the rest of this box empty below it.
    band_cell()
        .flex_col()
        .h_full()
        .items_center()
        .debug_selector(move || format!("eq-band-{index}"))
        .child(
            Slider::new(slider.slider())
                .vertical()
                .bg(gpui::transparent_black())
                .text_color(pal.text_primary),
        )
}

/// The shared dB scale beside the tracks: the device's maximum boost at the
/// top, flat in the middle and the maximum cut at the bottom, each label
/// centred on the gridline [`graph`] draws for it.
fn eq_scale_axis(pal: Palette) -> impl IntoElement {
    let ticks = [EqGainSteps::MAX.db(), 0.0, EqGainSteps::MIN.db()];
    div()
        .relative()
        .w_full()
        .h(px(FADER_HEIGHT))
        .children(ticks.map(|db| {
            let text = if db == 0.0 {
                "0".to_string()
            } else {
                format!("{db:+.0}dB")
            };
            // A zero-height row centres its taller child on its own top
            // edge, so the label's middle lands on the gridline.
            h_flex()
                .absolute()
                .right_0()
                .top(px(FADER_HEIGHT * FaderGeometry::gain_share(db)))
                .h(px(0.))
                .items_center()
                .child(div().text_caption().text_color(pal.text_muted).child(text))
        }))
}

#[cfg(test)]
mod tests;
