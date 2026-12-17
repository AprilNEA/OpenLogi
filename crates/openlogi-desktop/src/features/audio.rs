//! The Audio tab of a headset: its sidetone level and its inactive time.
//!
//! Sidetone plays the microphone back into the earcups, so the wearer hears
//! their own voice. The slider runs from 0 % (off) to 100 %, as HID++
//! `0x8300` documents. A release goes through [`AppState::commit_sidetone`],
//! which writes the headset; the headset keeps the level across power
//! cycles, so nothing is saved. When the headset refuses the write, the
//! slider returns to the level the headset reads back.
//!
//! Inactive time is the standalone driver's own control: how many minutes of
//! silence the headset waits before it auto-sleeps. It reads and writes the
//! same way — the driver keeps the value, and a refused write re-reads the
//! headset. A headset only shows the rows its capabilities allow.
//!
//! Mic-mute status and the firmware/hardware version identifier are
//! read-only rows: no slider, no write, no retry. Mic mute on this family is
//! a physical push-button's live position, not a software setting, so the
//! row only ever shows what the agent's mic-mute watcher last read; the
//! version is what the agent read once for this connection. Both values ride
//! the agent's inventory snapshot rather than a dedicated request, so the row
//! simply shows whatever [`DeviceRecord`] currently carries.

use gpui::{
    AnyElement, App, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    Subscription, Window, div,
};
use gpui_kit::component::{h_flex, slider::Slider, v_flex};
use openlogi_core::device::CenturionVersion;
use openlogi_core::hid::{INACTIVE_TIME_MAX_MINUTES, SidetoneLevel};

use crate::state::{AppState, DeviceKey, DeviceRecord, InactiveTimeLoad, SidetoneLoad, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{self, Palette, Typography as _};

/// The Audio tab's icon, from the shared action-icon set.
pub const AUDIO_ICON: &str = "action-icons/volume-2.svg";

/// The Audio tab's body, kept across frames for its sliders.
pub struct AudioPanel {
    sidetone: Option<SidetoneSlider>,
    inactive_time: Option<InactiveTimeSlider>,
    _state_obs: Subscription,
}

impl AudioPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::SidetoneChanged(_)
                    | StateEvent::InactiveTimeChanged(_)
                    | StateEvent::InventoryChanged
            )
        });
        Self {
            sidetone: None,
            inactive_time: None,
            _state_obs: state_obs,
        }
    }
}

impl Render for AudioPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let mut root = v_flex().gap_4().w_full();
        match SidetoneFacts::current(cx) {
            Some(facts) => {
                SidetoneSlider::sync(&mut self.sidetone, &facts, window, cx);
                root = root.child(sidetone_section(facts, self.sidetone.as_ref(), pal));
            }
            None => self.sidetone = None,
        }
        match InactiveTimeFacts::current(cx) {
            Some(facts) => {
                InactiveTimeSlider::sync(&mut self.inactive_time, &facts, window, cx);
                root = root.child(inactive_time_section(
                    facts,
                    self.inactive_time.as_ref(),
                    pal,
                ));
            }
            None => self.inactive_time = None,
        }
        if let Some(facts) = MicMuteFacts::current(cx) {
            root = root.child(mic_mute_status_section(facts, pal));
        }
        if let Some(facts) = HardwareVersionFacts::current(cx) {
            root = root.child(hardware_version_section(facts, pal));
        }
        root
    }
}

/// What the sidetone row needs about the selected headset.
struct SidetoneFacts {
    key: DeviceKey,
    load: SidetoneLoad,
    reachable: bool,
}

impl SidetoneFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no sidetone control.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_sidetone_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_sidetone_load(),
            reachable: state.current_sidetone_route().is_some(),
        })
    }

    /// The level to put the slider on, or `None` while the slider must not
    /// show: the headset is offline, or its reading has not landed.
    fn slider_level(&self) -> Option<SidetoneLevel> {
        match &self.load {
            SidetoneLoad::Ready(level) if self.reachable => Some(**level),
            _ => None,
        }
    }
}

/// The slider, kept across frames, with the headset it was built for.
struct SidetoneSlider {
    key: DeviceKey,
    slider: CommitSlider<SidetoneLevel>,
}

impl SidetoneSlider {
    /// Keep `current` in step with `facts`: drop the slider when it must not
    /// show, build one for a newly selected headset, or move the thumb when
    /// the level changed underneath it.
    fn sync<V: 'static>(
        current: &mut Option<Self>,
        facts: &SidetoneFacts,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let Some(level) = facts.slider_level() else {
            *current = None;
            return;
        };
        if let Some(existing) = current
            .as_ref()
            .filter(|existing| existing.key == facts.key)
        {
            existing.slider.sync(level, window, cx);
            return;
        }
        let slider = CommitSlider::new(
            SliderRange::new(SidetoneLevel::OFF, SidetoneLevel::MAX),
            level,
            cx,
            // `commit_sidetone` resolves the headset when the thumb is
            // released, so a device switch mid-drag writes the headset now
            // on screen.
            |_, level, cx| AppState::apply(cx, |state| state.commit_sidetone(level)),
        );
        *current = Some(Self {
            key: facts.key.clone(),
            slider,
        });
    }
}

/// What the inactive-time row needs about the selected headset.
struct InactiveTimeFacts {
    key: DeviceKey,
    load: InactiveTimeLoad,
    reachable: bool,
}

impl InactiveTimeFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no inactive-time control.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_inactive_time_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_inactive_time_load(),
            reachable: state.current_inactive_time_route().is_some(),
        })
    }

    /// The minutes to put the slider on, or `None` while the slider must not
    /// show: the headset is offline, or its reading has not landed.
    fn slider_minutes(&self) -> Option<u8> {
        match &self.load {
            InactiveTimeLoad::Ready(minutes) if self.reachable => Some(**minutes),
            _ => None,
        }
    }
}

/// The slider, kept across frames, with the headset it was built for.
struct InactiveTimeSlider {
    key: DeviceKey,
    slider: CommitSlider<u8>,
}

impl InactiveTimeSlider {
    /// Keep `current` in step with `facts`: drop the slider when it must not
    /// show, build one for a newly selected headset, or move the thumb when
    /// the minutes changed underneath it.
    fn sync<V: 'static>(
        current: &mut Option<Self>,
        facts: &InactiveTimeFacts,
        window: &mut Window,
        cx: &mut Context<V>,
    ) {
        let Some(minutes) = facts.slider_minutes() else {
            *current = None;
            return;
        };
        if let Some(existing) = current
            .as_ref()
            .filter(|existing| existing.key == facts.key)
        {
            existing.slider.sync(minutes, window, cx);
            return;
        }
        let slider = CommitSlider::new(
            SliderRange::new(0, INACTIVE_TIME_MAX_MINUTES),
            minutes,
            cx,
            // `commit_inactive_time` resolves the headset when the thumb is
            // released, so a device switch mid-drag writes the headset now
            // on screen.
            |_, minutes, cx| AppState::apply(cx, |state| state.commit_inactive_time(minutes)),
        );
        *current = Some(Self {
            key: facts.key.clone(),
            slider,
        });
    }
}

/// The row: a header with the level as a percent, the slider or a status
/// line, and what the setting does.
fn sidetone_section(
    facts: SidetoneFacts,
    slider: Option<&SidetoneSlider>,
    pal: Palette,
) -> AnyElement {
    let shown = facts
        .slider_level()
        .map(|level| slider.map_or(level, |slider| slider.slider.shown(level)));
    let SidetoneFacts {
        key,
        load,
        reachable,
    } = facts;
    let body: AnyElement = match (load, slider) {
        _ if !reachable => {
            status_line(tr!("audio.device_offline_sidetone_is_unavailable"), pal).into_any_element()
        }
        (SidetoneLoad::Ready(_), Some(slider)) => Slider::new(slider.slider.slider())
            .horizontal()
            .into_any_element(),
        (SidetoneLoad::Ready(_), None) | (SidetoneLoad::Unknown | SidetoneLoad::Loading, _) => {
            status_line(tr!("audio.reading_sidetone"), pal).into_any_element()
        }
        (SidetoneLoad::Failed(_), _) => retry_line(
            "sidetone-retry",
            tr!("audio.couldnt_read_sidetone_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_sidetone_read(&key)),
        )
        .into_any_element(),
        (SidetoneLoad::Unsupported(_), _) => {
            status_line(tr!("audio.sidetone_unsupported"), pal).into_any_element()
        }
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.sidetone")),
                )
                .children(shown.map(|level| {
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("audio.sidetone_percent", percent => level.percent()))
                })),
        )
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.sidetone_description")),
        )
        .into_any_element()
}

/// The row: a header with the minutes, the slider or a status line, and what
/// the setting does.
fn inactive_time_section(
    facts: InactiveTimeFacts,
    slider: Option<&InactiveTimeSlider>,
    pal: Palette,
) -> AnyElement {
    let shown = facts
        .slider_minutes()
        .map(|minutes| slider.map_or(minutes, |slider| slider.slider.shown(minutes)));
    let InactiveTimeFacts {
        key,
        load,
        reachable,
    } = facts;
    let body: AnyElement = match (load, slider) {
        _ if !reachable => status_line(
            tr!("audio.device_offline_inactive_time_is_unavailable"),
            pal,
        )
        .into_any_element(),
        (InactiveTimeLoad::Ready(_), Some(slider)) => Slider::new(slider.slider.slider())
            .horizontal()
            .into_any_element(),
        (InactiveTimeLoad::Ready(_), None)
        | (InactiveTimeLoad::Unknown | InactiveTimeLoad::Loading, _) => {
            status_line(tr!("audio.reading_inactive_time"), pal).into_any_element()
        }
        (InactiveTimeLoad::Failed(_), _) => retry_line(
            "inactive-time-retry",
            tr!("audio.couldnt_read_inactive_time_click_to_retry"),
            move |cx| AppState::apply(cx, |state| state.retry_inactive_time_read(&key)),
        )
        .into_any_element(),
        (InactiveTimeLoad::Unsupported(_), _) => {
            status_line(tr!("audio.inactive_time_unsupported"), pal).into_any_element()
        }
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.inactive_time")),
                )
                .children(shown.map(|minutes| {
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(inactive_time_label(minutes))
                })),
        )
        .child(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.inactive_time_description")),
        )
        .into_any_element()
}

/// The header's reading of `minutes`: `0` never sleeps, so it reads as such
/// rather than as "0 min".
fn inactive_time_label(minutes: u8) -> SharedString {
    if minutes == 0 {
        tr!("audio.inactive_time_never")
    } else {
        tr!("audio.inactive_time_minutes", minutes => minutes)
    }
}

/// Whether `record`'s capabilities say its driver reads a mic-mute status.
fn has_mic_mute_status(record: &DeviceRecord) -> bool {
    record
        .headset_capabilities
        .is_some_and(|capabilities| capabilities.mic_mute_status)
}

/// Whether `record`'s capabilities say its driver reads a hardware version.
fn has_hardware_version(record: &DeviceRecord) -> bool {
    record
        .headset_capabilities
        .is_some_and(|capabilities| capabilities.hardware_version)
}

/// What the mic-mute status row needs about the selected headset. Read-only:
/// this family's mic mute is a physical push-button, not a software setting,
/// so there is no slider and no write to retry — the row just shows whatever
/// the agent's mic-mute watcher last read. The watcher reports only
/// successful reads, so a missing reading means its first poll has not
/// landed yet, not that one failed.
#[derive(Clone, Copy)]
struct MicMuteFacts {
    status: Option<bool>,
    reachable: bool,
}

impl MicMuteFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no mic-mute status to read.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        let record = state.current_record()?;
        if !has_mic_mute_status(record) {
            return None;
        }
        Some(Self {
            status: record.mic_mute_status,
            reachable: record.addressable_route().is_some(),
        })
    }
}

/// The row: a header with the live switch position, and what the row shows.
/// No body when the position is known — there is no control to show, only a
/// status line when it is offline or not read yet.
fn mic_mute_status_section(facts: MicMuteFacts, pal: Palette) -> AnyElement {
    let MicMuteFacts { status, reachable } = facts;
    let shown = reachable.then_some(status).flatten();
    let body: Option<AnyElement> = if !reachable {
        Some(
            status_line(
                tr!("audio.device_offline_mic_mute_status_is_unavailable"),
                pal,
            )
            .into_any_element(),
        )
    } else if shown.is_none() {
        Some(status_line(tr!("audio.reading_mic_mute_status"), pal).into_any_element())
    } else {
        None
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.mic_mute_status")),
                )
                .children(shown.map(|muted| {
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(if muted {
                            tr!("audio.mic_muted")
                        } else {
                            tr!("audio.mic_unmuted")
                        })
                })),
        )
        .children(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.mic_mute_status_description")),
        )
        .into_any_element()
}

/// What the firmware/hardware version row needs about the selected headset.
/// Read-only info; no slider, no write.
struct HardwareVersionFacts {
    version: Option<CenturionVersion>,
    reachable: bool,
}

impl HardwareVersionFacts {
    /// The selected headset's facts, or `None` when nothing is selected or
    /// the device has no version identifier to read.
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        let record = state.current_record()?;
        if !has_hardware_version(record) {
            return None;
        }
        Some(Self {
            version: record.hardware_version.clone(),
            reachable: record.addressable_route().is_some(),
        })
    }
}

/// The row: a header with the version identifier, and what the row shows.
/// No body when the identifier is known — only a status line when it is
/// offline or the last read failed.
fn hardware_version_section(facts: HardwareVersionFacts, pal: Palette) -> AnyElement {
    let HardwareVersionFacts { version, reachable } = facts;
    let shown = reachable.then_some(version).flatten();
    let body: Option<AnyElement> = if !reachable {
        Some(
            status_line(
                tr!("audio.device_offline_hardware_version_is_unavailable"),
                pal,
            )
            .into_any_element(),
        )
    } else if shown.is_none() {
        Some(status_line(tr!("audio.hardware_version_unavailable"), pal).into_any_element())
    } else {
        None
    };
    v_flex()
        .gap_3()
        .w_full()
        .child(
            h_flex()
                .justify_between()
                .items_baseline()
                .child(
                    div()
                        .text_body()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.hardware_version")),
                )
                .children(shown.as_ref().map(|version| {
                    div()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("audio.hardware_version_value", value => version.to_string()))
                })),
        )
        .children(body)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.hardware_version_description")),
        )
        .into_any_element()
}
