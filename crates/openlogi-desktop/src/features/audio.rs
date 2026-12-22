//! The Audio tab of a headset: G HUB-style two-section workspace (`Headset`
//! and `Microphone`).
//!
//! Combines real hardware HID++ controls (`0x8300` Sidetone, `0x8310` 5-band
//! DAC equalizer saved to EEPROM, `0x8310` hardware mic noise reduction) with
//! real host OS audio-endpoint controls on Windows (Core Audio playback
//! volume/mute, microphone input gain/mute, live segmented input meter, and an
//! in-memory WASAPI record-and-playback mic test). Proprietary Windows APO DSP
//! suites (`DTS Headphone:X`, `Blue VO!CE`) are surfaced honestly as read-only
//! APO status with a shortcut to Windows Sound Settings — never faked.

use std::time::Duration;

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement, Render, SharedString, Styled, Subscription, Task, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    slider::{Slider, SliderEvent, SliderState},
    v_flex,
};
use openlogi_core::hid::{EqualizerState, SidetoneLevel};

use crate::services::host_audio::{self, HostAudioState, MicTestError, MicTestPhase, MicTester};
use crate::state::{AppState, DeviceKey, Load, SidetoneLoad, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::components::{PanelCard, Toggle, toggle_row};
use crate::ui::status::{retry_line, status_line};
use crate::ui::theme::{self, Palette, Typography as _};

/// The Audio tab's icon, from the shared action-icon set.
pub const AUDIO_ICON: &str = "action-icons/volume-2.svg";

const EQ_FADER_H: f32 = 220.;
const METER_SEGMENTS: usize = 24;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum AudioSection {
    #[default]
    Headset,
    Microphone,
}

struct EqPreset {
    id: &'static str,
    /// Fixed literal name for pro esports presets, or `None` to use a locale key.
    literal_name: Option<&'static str>,
    /// Five-band curve in dB, clamped to the device's reported range.
    gains: [i8; 5],
}

const EQ_PRESETS: &[EqPreset] = &[
    EqPreset {
        id: "flat",
        literal_name: None,
        gains: [0, 0, 0, 0, 0],
    },
    EqPreset {
        id: "sound3",
        literal_name: None,
        gains: [9, 4, 3, 11, 12],
    },
    EqPreset {
        id: "fps",
        literal_name: None,
        gains: [2, 1, 3, 5, 4],
    },
    EqPreset {
        id: "bass",
        literal_name: None,
        gains: [6, 4, 0, -1, 1],
    },
    EqPreset {
        id: "voice",
        literal_name: None,
        gains: [-3, -1, 4, 5, 2],
    },
    EqPreset {
        id: "warm",
        literal_name: None,
        gains: [4, 2, 0, -1, -2],
    },
    EqPreset {
        id: "pro_shox",
        literal_name: Some("G2 shox"),
        gains: [2, 1, 2, 4, 3],
    },
    EqPreset {
        id: "pro_profit",
        literal_name: Some("London Spitfire Profit"),
        gains: [1, 0, 3, 5, 4],
    },
    EqPreset {
        id: "pro_bjergsen",
        literal_name: Some("TSM Bjergsen"),
        gains: [3, 2, 1, 3, 2],
    },
    EqPreset {
        id: "pro_hamlinz",
        literal_name: Some("TSM Hamlinz"),
        gains: [5, 3, 0, 2, 3],
    },
];

struct RunningHostPoller {
    run_id: u64,
    key: DeviceKey,
    name: String,
    audio: Option<HostAudioState>,
    output_vol: Option<HostVolumeSlider>,
    mic_vol: Option<HostVolumeSlider>,
    _task: Task<()>,
}

/// Single state-machine owner for the background host-audio poller and its
/// device-scoped state. A worker exit only clears the poller when its `run_id`
/// still matches, so returning to the same headset always restarts polling.
enum HostAudioPollerState {
    Stopped,
    Running(Box<RunningHostPoller>),
}

impl HostAudioPollerState {
    fn running_name(&self) -> &str {
        match self {
            Self::Stopped => "",
            Self::Running(r) => r.name.as_str(),
        }
    }

    fn audio(&self) -> Option<&HostAudioState> {
        match self {
            Self::Stopped => None,
            Self::Running(r) => r.audio.as_ref(),
        }
    }

    fn audio_mut(&mut self) -> Option<&mut HostAudioState> {
        match self {
            Self::Stopped => None,
            Self::Running(r) => r.audio.as_mut(),
        }
    }

    fn output_vol(&self) -> Option<&HostVolumeSlider> {
        match self {
            Self::Stopped => None,
            Self::Running(r) => r.output_vol.as_ref(),
        }
    }

    fn mic_vol(&self) -> Option<&HostVolumeSlider> {
        match self {
            Self::Stopped => None,
            Self::Running(r) => r.mic_vol.as_ref(),
        }
    }

    fn is_running_for(&self, key: &DeviceKey, name: &str) -> bool {
        matches!(self, Self::Running(r) if r.key == *key && r.name == name)
    }

    fn clear_if_run_matches(&mut self, run_id: u64) -> bool {
        if matches!(self, Self::Running(r) if r.run_id == run_id) {
            *self = Self::Stopped;
            true
        } else {
            false
        }
    }
}

/// The Audio tab's body, kept across frames for sliders, presets, host audio
/// polling, and the in-memory WASAPI mic tester.
pub struct AudioPanel {
    section: AudioSection,
    sidetone: Option<SidetoneSlider>,
    equalizer: Option<EqualizerEditor>,
    next_poll_run: u64,
    poller: HostAudioPollerState,
    mic_tester: MicTester,
    _state_obs: Subscription,
}

impl Drop for AudioPanel {
    fn drop(&mut self) {
        self.mic_tester.stop();
    }
}

impl AudioPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state_obs = AppState::repaint_on(cx, |event| {
            matches!(
                event,
                StateEvent::SidetoneChanged(_)
                    | StateEvent::EqualizerChanged(_)
                    | StateEvent::DeviceSelected(_)
                    | StateEvent::InventoryChanged
            )
        });
        Self {
            section: AudioSection::Headset,
            sidetone: None,
            equalizer: None,
            next_poll_run: 0,
            poller: HostAudioPollerState::Stopped,
            mic_tester: MicTester::default(),
            _state_obs: state_obs,
        }
    }

    fn stop_host_audio_poller(&mut self) {
        if !matches!(self.poller, HostAudioPollerState::Stopped) {
            self.mic_tester.stop();
            self.poller = HostAudioPollerState::Stopped;
        }
    }

    fn ensure_host_audio_poller(&mut self, key: DeviceKey, name: String, cx: &mut Context<Self>) {
        if !host_audio::is_supported() || self.poller.is_running_for(&key, &name) {
            return;
        }
        self.mic_tester.stop();
        self.next_poll_run = self.next_poll_run.wrapping_add(1);
        let run_id = self.next_poll_run;
        let poll_name = name.clone();
        let task = cx.spawn(async move |this, cx| {
            run_host_audio_poll_loop(this, cx, run_id, poll_name).await;
        });
        self.poller = HostAudioPollerState::Running(Box::new(RunningHostPoller {
            run_id,
            key,
            name,
            audio: None,
            output_vol: None,
            mic_vol: None,
            _task: task,
        }));
    }

    fn sync_host_volume_sliders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let HostAudioPollerState::Running(r) = &mut self.poller else {
            return;
        };
        let name = r.name.clone();
        let out_vol = r.audio.as_ref().and_then(|a| a.output.map(|o| o.volume));
        let mic_vol = r.audio.as_ref().and_then(|a| a.mic.map(|m| m.volume));
        let mut next_out = r.output_vol.take();
        let mut next_mic = r.mic_vol.take();
        if let Some(level) = out_vol {
            HostVolumeSlider::sync_output(&mut next_out, &name, level, window, cx);
        } else {
            next_out = None;
        }
        if let Some(level) = mic_vol {
            HostVolumeSlider::sync_mic(&mut next_mic, &name, level, window, cx);
        } else {
            next_mic = None;
        }
        if let HostAudioPollerState::Running(r) = &mut self.poller {
            r.output_vol = next_out;
            r.mic_vol = next_mic;
        }
    }
}

async fn run_host_audio_poll_loop(
    this: gpui::WeakEntity<AudioPanel>,
    cx: &mut gpui::AsyncApp,
    run_id: u64,
    poll_name: String,
) {
    let mut full_ticks = 0_u8;
    let mut last_phase = MicTestPhase::Idle;
    loop {
        let query_name = poll_name.clone();
        let Ok((section, phase, is_headset)) = this.read_with(cx, |panel, cx| {
            let is_headset = AppState::try_read(cx).is_some_and(|state| {
                state.current_sidetone_supported() || state.current_equalizer_supported()
            });
            (panel.section, panel.mic_tester.phase(), is_headset)
        }) else {
            break;
        };
        if !is_headset {
            let _ = this.update(cx, |panel, _| {
                panel.poller.clear_if_run_matches(run_id);
            });
            break;
        }
        let active_test = matches!(
            phase,
            MicTestPhase::Recording { .. } | MicTestPhase::Stopping | MicTestPhase::Playing { .. }
        );
        let phase_changed = phase != last_phase;
        last_phase = phase;

        let do_full = full_ticks == 0 || (section == AudioSection::Headset && !active_test);
        let bg = cx.background_executor().clone();
        let updated = if do_full {
            let snapshot = bg
                .spawn(async move { host_audio::read_audio_state(&query_name) })
                .await;
            this.update(cx, |panel, cx| {
                if let HostAudioPollerState::Running(r) = &mut panel.poller
                    && r.run_id == run_id
                {
                    let changed = host_audio_changed(r.audio.as_ref(), snapshot.as_ref());
                    r.audio = snapshot;
                    if changed || phase_changed || active_test {
                        cx.notify();
                    }
                }
            })
        } else {
            let peak = bg
                .spawn(async move { host_audio::read_mic_peak(&query_name) })
                .await;
            this.update(cx, |panel, cx| {
                if let HostAudioPollerState::Running(r) = &mut panel.poller
                    && r.run_id == run_id
                {
                    let mut changed = phase_changed || active_test;
                    if let (Some(state), Some(p)) = (r.audio.as_mut(), peak) {
                        if (state.mic_peak - p).abs() > 0.005 {
                            changed = true;
                        }
                        state.mic_peak = p;
                    }
                    if changed {
                        cx.notify();
                    }
                }
            })
        };
        if updated.is_err() {
            break;
        }
        full_ticks = (full_ticks + 1) % 10;
        let delay = if active_test {
            Duration::from_millis(65)
        } else if section == AudioSection::Microphone {
            Duration::from_millis(140)
        } else {
            Duration::from_millis(1500)
        };
        cx.background_executor().timer(delay).await;
    }
}

fn host_audio_changed(prev: Option<&HostAudioState>, next: Option<&HostAudioState>) -> bool {
    match (prev, next) {
        (Some(a), Some(b)) => {
            a.output != b.output
                || a.mic != b.mic
                || a.surround_apo_name != b.surround_apo_name
                || a.voice_apo_name != b.voice_apo_name
                || (a.mic_peak - b.mic_peak).abs() > 0.005
        }
        (None, None) => false,
        _ => true,
    }
}

impl Render for AudioPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let sidetone_facts = SidetoneFacts::current(cx);
        let eq_facts = EqualizerFacts::current(cx);

        if (sidetone_facts.is_some() || eq_facts.is_some())
            && let Some((key, name)) = AppState::try_read(cx).and_then(|state| {
                let rec = state.current_record()?;
                Some((rec.device_key(), rec.model_name.clone()))
            })
        {
            self.ensure_host_audio_poller(key, name, cx);
        } else {
            self.stop_host_audio_poller();
        }

        if let Some(facts) = &sidetone_facts {
            SidetoneSlider::sync(&mut self.sidetone, facts, window, cx);
        } else {
            self.sidetone = None;
        }
        if let Some(facts) = &eq_facts {
            EqualizerEditor::sync(&mut self.equalizer, facts, window, cx);
        } else {
            self.equalizer = None;
        }
        self.sync_host_volume_sliders(window, cx);

        let panel = cx.entity();
        let show_mic_tab = self.poller.audio().is_some_and(|a| a.mic.is_some())
            || eq_facts.as_ref().is_some_and(
                |f| matches!(&f.load, Load::Ready(eq) if eq.mic_noise_reduction.is_some()),
            );

        if !show_mic_tab {
            self.section = AudioSection::Headset;
        }

        let switcher = show_mic_tab.then(|| section_switcher(self.section, &panel));
        let stacked = theme::detail_should_stack(window);

        let workspace: AnyElement = match self.section {
            AudioSection::Headset => self
                .render_headset_workspace(sidetone_facts, eq_facts, &panel, stacked, pal)
                .into_any_element(),
            AudioSection::Microphone => self
                .render_microphone_workspace(eq_facts, &panel, stacked, pal)
                .into_any_element(),
        };

        v_flex()
            .w_full()
            .min_w_0()
            .gap_4()
            .children(switcher)
            .child(workspace)
    }
}

fn section_switcher(section: AudioSection, panel: &Entity<AudioPanel>) -> impl IntoElement {
    let p_headset = panel.clone();
    let p_mic = panel.clone();
    let is_headset = section == AudioSection::Headset;
    h_flex()
        .w_full()
        .min_w_0()
        .flex_wrap()
        .gap_1p5()
        .child(
            Button::new("audio-section-headset")
                .compact()
                .outline()
                .selected(is_headset)
                .label(tr!("audio.section_headset"))
                .on_click(move |_, _, cx| {
                    p_headset.update(cx, |this, cx| {
                        this.section = AudioSection::Headset;
                        cx.notify();
                    });
                }),
        )
        .child(
            Button::new("audio-section-microphone")
                .compact()
                .outline()
                .selected(!is_headset)
                .label(tr!("audio.section_microphone"))
                .on_click(move |_, _, cx| {
                    p_mic.update(cx, |this, cx| {
                        this.section = AudioSection::Microphone;
                        cx.notify();
                    });
                }),
        )
}

impl AudioPanel {
    fn render_headset_workspace(
        &self,
        sidetone_facts: Option<SidetoneFacts>,
        eq_facts: Option<EqualizerFacts>,
        panel: &Entity<Self>,
        stacked: bool,
        pal: Palette,
    ) -> impl IntoElement {
        let mut left = v_flex().w_full().min_w_0().gap_4();
        let host_name = self.poller.running_name();

        if let Some(audio) = self.poller.audio() {
            if let (Some(out), Some(slider)) = (audio.output, self.poller.output_vol()) {
                left = left.child(output_volume_row(
                    "audio-output-mute",
                    out,
                    slider,
                    host_name,
                    panel,
                    pal,
                ));
            }
            if let (Some(mic), Some(slider)) = (audio.mic, self.poller.mic_vol()) {
                left = left.child(mic_volume_row(
                    "audio-headset-mic-mute",
                    tr!("audio.mic_gain"),
                    mic,
                    slider,
                    host_name,
                    panel,
                    pal,
                ));
            }
        }

        if let Some(facts) = sidetone_facts {
            left = left.child(sidetone_section(facts, self.sidetone.as_ref(), pal));
        }

        if let Some(ed) = self.equalizer.as_ref() {
            left = left.child(presets_section(ed, panel, pal));
        }

        let right_eq = eq_facts
            .map(|facts| equalizer_stage_card(facts, self.equalizer.as_ref(), panel, stacked, pal));

        let surround_card = surround_status_card(
            self.poller
                .audio()
                .and_then(|a| a.surround_apo_name.as_deref()),
            pal,
        );

        let left_card =
            PanelCard::new(tr!("audio.acoustics"), Icon::empty().path(AUDIO_ICON), left).fill();
        let right_col = v_flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .gap_4()
            .children(right_eq)
            .child(surround_card);

        if stacked {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_4()
                .child(div().w_full().min_w_0().child(left_card))
                .child(right_col)
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap_4()
                .child(
                    div()
                        .w(theme::DETAIL_CONTROLS_W)
                        .flex_none()
                        .child(left_card),
                )
                .child(right_col)
                .into_any_element()
        }
    }

    fn render_microphone_workspace(
        &self,
        eq_facts: Option<EqualizerFacts>,
        panel: &Entity<Self>,
        stacked: bool,
        pal: Palette,
    ) -> impl IntoElement {
        let mut left = v_flex().w_full().min_w_0().gap_4();
        let host_name = self.poller.running_name();

        if let Some(audio) = self.poller.audio() {
            if let (Some(mic), Some(slider)) = (audio.mic, self.poller.mic_vol()) {
                left = left.child(mic_volume_row(
                    "audio-mic-tab-mute",
                    tr!("audio.mic_input_level"),
                    mic,
                    slider,
                    host_name,
                    panel,
                    pal,
                ));
            }
            let peak = audio.mic_peak.max(self.mic_tester.live_peak());
            left = left.child(mic_level_meter(peak, pal));
        }

        if let Some(facts) = eq_facts
            && let Load::Ready(eq) = facts.load
            && let Some(enabled) = eq.mic_noise_reduction
        {
            left = left.child(
                div()
                    .w_full()
                    .min_w_0()
                    .pt_3()
                    .border_t_1()
                    .border_color(pal.border)
                    .child(toggle_row(
                        "mic-noise-reduction-row",
                        pal,
                        tr!("audio.mic_noise_reduction_toggle"),
                        tr!("audio.mic_noise_reduction_description"),
                        Toggle::new("mic-noise-reduction-toggle")
                            .selected(enabled)
                            .disabled(!facts.online)
                            .on_change(|next, _, cx| {
                                let val = *next;
                                AppState::apply_with_cx(cx, |state, cx| {
                                    state.commit_mic_noise_reduction(val, cx)
                                });
                            }),
                    )),
            );
        }

        let mic_test_card = mic_test_card(
            &self.mic_tester,
            host_name,
            self.poller.audio().is_some_and(|a| a.mic.is_some()),
            panel,
            pal,
        );
        let voice_card = blue_voice_status_card(
            self.poller
                .audio()
                .and_then(|a| a.voice_apo_name.as_deref()),
            pal,
        );

        let left_card = PanelCard::new(
            tr!("audio.mic_noise_reduction"),
            Icon::new(IconName::Settings2),
            left,
        )
        .fill();
        let right_col = v_flex()
            .flex_1()
            .w_full()
            .min_w_0()
            .gap_4()
            .child(mic_test_card)
            .child(voice_card);

        if stacked {
            v_flex()
                .w_full()
                .min_w_0()
                .gap_4()
                .child(div().w_full().min_w_0().child(left_card))
                .child(right_col)
                .into_any_element()
        } else {
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap_4()
                .child(
                    div()
                        .w(theme::DETAIL_CONTROLS_W)
                        .flex_none()
                        .child(left_card),
                )
                .child(right_col)
                .into_any_element()
        }
    }
}

fn output_volume_row(
    mute_id: &'static str,
    endpoint: host_audio::EndpointVolume,
    slider: &HostVolumeSlider,
    device_name: &str,
    panel: &Entity<AudioPanel>,
    pal: Palette,
) -> impl IntoElement {
    let p = panel.clone();
    let name = device_name.to_string();
    let next_muted = !endpoint.muted;
    volume_slider_row(
        mute_id,
        tr!("audio.system_volume"),
        slider.shown(endpoint.volume),
        endpoint.muted,
        Slider::new(slider.slider.slider()).horizontal(),
        move |cx| {
            let target = name.clone();
            let err_panel = p.clone();
            cx.spawn(async move |cx| {
                let bg = cx.background_executor().clone();
                let res = bg
                    .spawn(async move {
                        let write = host_audio::set_output_muted(&target, next_muted);
                        let refreshed = if write.is_err() {
                            host_audio::read_audio_state(&target)
                        } else {
                            None
                        };
                        (write, refreshed)
                    })
                    .await;
                if let (Err(err), refreshed) = res {
                    tracing::warn!(error = %err, "failed to toggle host output mute");
                    err_panel.update(cx, |this, cx| {
                        if let HostAudioPollerState::Running(r) = &mut this.poller {
                            r.audio = refreshed;
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
            p.update(cx, |this, cx| {
                if let Some(out) = this.poller.audio_mut().and_then(|a| a.output.as_mut()) {
                    out.muted = next_muted;
                }
                cx.notify();
            });
        },
        pal,
    )
}

fn mic_volume_row(
    mute_id: &'static str,
    label: SharedString,
    endpoint: host_audio::EndpointVolume,
    slider: &HostVolumeSlider,
    device_name: &str,
    panel: &Entity<AudioPanel>,
    pal: Palette,
) -> impl IntoElement {
    let p = panel.clone();
    let name = device_name.to_string();
    let next_muted = !endpoint.muted;
    volume_slider_row(
        mute_id,
        label,
        slider.shown(endpoint.volume),
        endpoint.muted,
        Slider::new(slider.slider.slider()).horizontal(),
        move |cx| {
            let target = name.clone();
            let err_panel = p.clone();
            cx.spawn(async move |cx| {
                let bg = cx.background_executor().clone();
                let res = bg
                    .spawn(async move {
                        let write = host_audio::set_mic_muted(&target, next_muted);
                        let refreshed = if write.is_err() {
                            host_audio::read_audio_state(&target)
                        } else {
                            None
                        };
                        (write, refreshed)
                    })
                    .await;
                if let (Err(err), refreshed) = res {
                    tracing::warn!(error = %err, "failed to toggle host mic mute");
                    err_panel.update(cx, |this, cx| {
                        if let HostAudioPollerState::Running(r) = &mut this.poller {
                            r.audio = refreshed;
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
            p.update(cx, |this, cx| {
                if let Some(mic) = this.poller.audio_mut().and_then(|a| a.mic.as_mut()) {
                    mic.muted = next_muted;
                }
                cx.notify();
            });
        },
        pal,
    )
}

struct HostVolumeSlider {
    device_name: String,
    slider: CommitSlider<u8>,
}

impl HostVolumeSlider {
    fn sync_output(
        current: &mut Option<Self>,
        device_name: &str,
        level: u8,
        window: &mut Window,
        cx: &mut Context<AudioPanel>,
    ) {
        if let Some(existing) = current.as_ref().filter(|e| e.device_name == device_name) {
            existing.slider.sync(level, window, cx);
            return;
        }
        let target = device_name.to_string();
        let slider = CommitSlider::new(
            SliderRange::new(0_u8, 100_u8).step(1.0),
            level,
            cx,
            move |panel, pct, cx| {
                let name = target.clone();
                cx.background_executor()
                    .spawn(async move {
                        if let Err(err) = host_audio::set_output_volume(&name, pct) {
                            tracing::warn!(error = %err, "failed to set host output volume");
                        }
                    })
                    .detach();
                if let Some(out) = panel.poller.audio_mut().and_then(|a| a.output.as_mut()) {
                    out.volume = pct;
                }
                cx.notify();
            },
        );
        *current = Some(Self {
            device_name: device_name.to_string(),
            slider,
        });
    }

    fn sync_mic(
        current: &mut Option<Self>,
        device_name: &str,
        level: u8,
        window: &mut Window,
        cx: &mut Context<AudioPanel>,
    ) {
        if let Some(existing) = current.as_ref().filter(|e| e.device_name == device_name) {
            existing.slider.sync(level, window, cx);
            return;
        }
        let target = device_name.to_string();
        let slider = CommitSlider::new(
            SliderRange::new(0_u8, 100_u8).step(1.0),
            level,
            cx,
            move |panel, pct, cx| {
                let name = target.clone();
                cx.background_executor()
                    .spawn(async move {
                        if let Err(err) = host_audio::set_mic_volume(&name, pct) {
                            tracing::warn!(error = %err, "failed to set host mic volume");
                        }
                    })
                    .detach();
                if let Some(mic) = panel.poller.audio_mut().and_then(|a| a.mic.as_mut()) {
                    mic.volume = pct;
                }
                cx.notify();
            },
        );
        *current = Some(Self {
            device_name: device_name.to_string(),
            slider,
        });
    }

    fn shown(&self, committed: u8) -> u8 {
        self.slider.shown(committed)
    }
}

fn volume_slider_row(
    mute_id: &'static str,
    label: SharedString,
    value: u8,
    muted: bool,
    slider: impl IntoElement,
    on_toggle_mute: impl Fn(&mut App) + 'static,
    pal: Palette,
) -> impl IntoElement {
    let pct_label = if muted {
        tr!("audio.muted")
    } else {
        tr!("audio.sidetone_percent", percent => value)
    };
    v_flex()
        .w_full()
        .min_w_0()
        .gap_1p5()
        .debug_selector(|| "audio-volume-row".into())
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_x_2()
                .gap_y_1()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .flex_wrap()
                        .items_center()
                        .gap_1p5()
                        .child(
                            div()
                                .min_w_0()
                                .text_body()
                                .text_color(pal.text_primary)
                                .child(label),
                        )
                        .child(
                            div().flex_shrink_0().child(
                                Button::new(mute_id)
                                    .small()
                                    .ghost()
                                    .selected(muted)
                                    .label(if muted {
                                        tr!("audio.unmute")
                                    } else {
                                        tr!("audio.mute")
                                    })
                                    .on_click(move |_, _, cx| on_toggle_mute(cx)),
                            ),
                        ),
                )
                .child(
                    div()
                        .debug_selector(|| "audio-volume-value".into())
                        .flex_shrink_0()
                        .text_body()
                        .text_color(if muted {
                            pal.text_muted
                        } else {
                            pal.text_primary
                        })
                        .child(pct_label),
                ),
        )
        .child(slider)
}

fn mic_level_meter(peak: f32, pal: Palette) -> impl IntoElement {
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "peak is clamped to 0.0..=1.0 and scaled to a small segment count"
    )]
    let lit = ((peak.clamp(0.0, 1.0).sqrt()) * (METER_SEGMENTS as f32)).round() as usize;
    let segments = (0..METER_SEGMENTS).map(|i| {
        div().flex_1().h(px(12.)).rounded(px(2.)).bg(if i < lit {
            theme::accent()
        } else {
            pal.border
        })
    });
    v_flex()
        .w_full()
        .gap_1()
        .child(h_flex().w_full().gap_1().children(segments))
        .child(
            h_flex()
                .justify_between()
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child("-80 dB"),
                )
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child("0 dB"),
                ),
        )
}

fn mic_error_label(err: &MicTestError) -> SharedString {
    match err {
        MicTestError::UnsupportedPlatform => tr!("audio.mic_error_unsupported"),
        MicTestError::EndpointMissing => tr!("audio.mic_error_endpoint_missing"),
        MicTestError::EndpointAmbiguous => tr!("audio.mic_error_endpoint_ambiguous"),
        MicTestError::AudioSystemFailed(detail) => {
            tr!("audio.mic_error_audio_failed", detail => detail.as_str())
        }
    }
}

fn mic_test_card(
    tester: &MicTester,
    device_name: &str,
    has_mic: bool,
    panel: &Entity<AudioPanel>,
    pal: Palette,
) -> impl IntoElement {
    let snap = tester.snapshot();
    let error = snap.last_error.as_ref().map(mic_error_label);
    let (is_recording, is_stopping, is_playing, timer_ms) = match snap.phase {
        MicTestPhase::Idle => (false, false, false, 0),
        MicTestPhase::Recording { elapsed_ms } => (true, false, false, elapsed_ms),
        MicTestPhase::Stopping => (false, true, false, 0),
        MicTestPhase::Ready { total_ms } => (false, false, false, total_ms),
        MicTestPhase::Playing { elapsed_ms, .. } => (false, false, true, elapsed_ms),
    };
    let has_clip = snap.has_clip;

    let rec_tester = tester.clone();
    let rec_name = device_name.to_string();
    let rec_panel = panel.clone();

    let play_tester = tester.clone();
    let play_name = device_name.to_string();
    let play_panel = panel.clone();

    let body = v_flex()
        .w_full()
        .gap_3()
        .child(
            h_flex()
                .items_center()
                .gap_2()
                .flex_wrap()
                .child(
                    Button::new("mic-test-record-btn")
                        .compact()
                        .primary()
                        .disabled(!has_mic || is_playing || is_stopping)
                        .label(if is_recording {
                            tr!("audio.mic_test_stop")
                        } else {
                            tr!("audio.mic_test_record")
                        })
                        .on_click(move |_, _, cx| {
                            if is_recording {
                                rec_tester.stop();
                            } else {
                                rec_tester.start_recording(rec_name.clone());
                            }
                            rec_panel.update(cx, |_, cx| cx.notify());
                        }),
                )
                .child(
                    Button::new("mic-test-play-btn")
                        .compact()
                        .outline()
                        .disabled(!has_clip || is_recording || is_stopping)
                        .label(if is_playing {
                            tr!("audio.mic_test_stop")
                        } else {
                            tr!("audio.mic_test_play")
                        })
                        .on_click(move |_, _, cx| {
                            if is_playing {
                                play_tester.stop();
                            } else {
                                play_tester.start_playback(play_name.clone());
                            }
                            play_panel.update(cx, |_, cx| cx.notify());
                        }),
                )
                .child(
                    div()
                        .pl_2()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(format_timer_ms(timer_ms)),
                ),
        )
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.mic_test_description")),
        )
        .when_some(error, |col, msg| {
            col.child(div().text_caption().text_color(pal.text_muted).child(msg))
        });

    PanelCard::new(
        tr!("audio.mic_test_title"),
        Icon::new(IconName::Settings2),
        body,
    )
    .fill()
}

fn surround_status_card(apo_name: Option<&str>, pal: Palette) -> impl IntoElement {
    let status = apo_name.map_or_else(
        || tr!("audio.apo_not_detected"),
        |name| tr!("audio.apo_detected", name => name),
    );
    PanelCard::new(
        tr!("audio.surround_title"),
        Icon::empty().path(AUDIO_ICON),
        v_flex()
            .w_full()
            .gap_2p5()
            .child(div().text_body().text_color(pal.text_primary).child(status))
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("audio.surround_note")),
            )
            .when(host_audio::is_supported(), |col| {
                col.child(
                    h_flex().w_full().flex_wrap().pt_1().child(
                        Button::new("audio-open-sound-settings-surround")
                            .compact()
                            .outline()
                            .label(tr!("audio.open_sound_settings"))
                            .on_click(|_, _, _| host_audio::open_sound_settings()),
                    ),
                )
            }),
    )
    .fill()
}

fn blue_voice_status_card(apo_name: Option<&str>, pal: Palette) -> impl IntoElement {
    let status = apo_name.map_or_else(
        || tr!("audio.apo_not_detected"),
        |name| tr!("audio.apo_detected", name => name),
    );
    PanelCard::new(
        tr!("audio.blue_voice_title"),
        Icon::new(IconName::Settings2),
        v_flex()
            .w_full()
            .gap_2p5()
            .child(div().text_body().text_color(pal.text_primary).child(status))
            .child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(tr!("audio.blue_voice_note")),
            )
            .when(host_audio::is_supported(), |col| {
                col.child(
                    h_flex().w_full().flex_wrap().pt_1().child(
                        Button::new("audio-open-sound-settings-voice")
                            .compact()
                            .outline()
                            .label(tr!("audio.open_sound_settings"))
                            .on_click(|_, _, _| host_audio::open_sound_settings()),
                    ),
                )
            }),
    )
    .fill()
}

/// What the sidetone row needs about the selected headset.
struct SidetoneFacts {
    key: DeviceKey,
    load: SidetoneLoad,
    reachable: bool,
}

impl SidetoneFacts {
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

    fn slider_level(&self) -> Option<SidetoneLevel> {
        match &self.load {
            SidetoneLoad::Ready(level) if self.reachable => Some(**level),
            _ => None,
        }
    }
}

/// The sidetone slider, kept across frames, with the headset it was built for.
struct SidetoneSlider {
    key: DeviceKey,
    slider: CommitSlider<SidetoneLevel>,
}

impl SidetoneSlider {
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
            |_, level, cx| AppState::apply(cx, |state| state.commit_sidetone(level)),
        );
        *current = Some(Self {
            key: facts.key.clone(),
            slider,
        });
    }
}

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
        .gap_1p5()
        .w_full()
        .min_w_0()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_between()
                .items_baseline()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(tr!("audio.sidetone")),
                )
                .children(shown.map(|level| {
                    div()
                        .flex_shrink_0()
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

struct EqualizerFacts {
    key: DeviceKey,
    load: Load<EqualizerState>,
    online: bool,
}

impl EqualizerFacts {
    fn current(cx: &App) -> Option<Self> {
        let state = AppState::try_read(cx)?;
        if !state.current_equalizer_supported() {
            return None;
        }
        let record = state.current_record()?;
        Some(Self {
            key: record.device_key(),
            load: state.current_equalizer_load(),
            online: record.is_online(),
        })
    }
}

struct EqualizerEditor {
    key: DeviceKey,
    freq_hz: Vec<u16>,
    range: SliderRange<i8>,
    sliders: Vec<Entity<SliderState>>,
    draft_gains: Vec<i8>,
    saved_gains: Vec<i8>,
    preset_filter: Entity<InputState>,
    filter_text: String,
    _subs: Vec<Subscription>,
}

impl EqualizerEditor {
    fn sync(
        current: &mut Option<Self>,
        facts: &EqualizerFacts,
        window: &mut Window,
        cx: &mut Context<AudioPanel>,
    ) {
        let Load::Ready(eq) = &facts.load else {
            if !facts.online {
                *current = None;
            }
            return;
        };
        if !facts.online {
            *current = None;
            return;
        }
        let range = SliderRange::new(eq.db_min, eq.db_max).step(1.0);
        let needs_rebuild = current.as_ref().is_none_or(|ed| {
            ed.key != facts.key
                || ed.freq_hz.len() != eq.bands.len()
                || ed.range.bounds() != range.bounds()
        });
        if !needs_rebuild {
            if let Some(ed) = current.as_mut() {
                let incoming = eq.gains();
                if ed.saved_gains != incoming {
                    ed.saved_gains = incoming;
                }
            }
            return;
        }

        let freq_hz: Vec<u16> = eq.bands.iter().map(|b| b.freq_hz).collect();
        let saved_gains = eq.gains();
        let draft_gains = saved_gains.clone();
        let mut sliders = Vec::with_capacity(eq.bands.len());
        let mut subs = Vec::with_capacity(eq.bands.len() + 1);
        for (idx, band) in eq.bands.iter().enumerate() {
            let clamped = range.clamp(band.gain_db);
            let slider = cx.new(|_| range.state(clamped));
            let sub = cx.subscribe(&slider, move |this, _, event: &SliderEvent, cx| {
                if let SliderEvent::Change(val) = event
                    && let Some(editor) = this.equalizer.as_mut()
                    && let Some(slot) = editor.draft_gains.get_mut(idx)
                {
                    let rounded = range.value_at(val.start());
                    if *slot != rounded {
                        *slot = rounded;
                        cx.notify();
                    }
                }
            });
            sliders.push(slider);
            subs.push(sub);
        }

        let preset_filter = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr!("audio.eq_filter_presets").to_string())
        });
        let filter_sub = cx.subscribe(&preset_filter, |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change)
                && let Some(editor) = this.equalizer.as_mut()
            {
                editor.filter_text = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        subs.push(filter_sub);

        *current = Some(Self {
            key: facts.key.clone(),
            freq_hz,
            range,
            sliders,
            draft_gains,
            saved_gains,
            preset_filter,
            filter_text: String::new(),
            _subs: subs,
        });
    }

    fn apply_draft_gains(
        &mut self,
        gains: &[i8],
        window: &mut Window,
        cx: &mut Context<AudioPanel>,
    ) {
        for (idx, slider) in self.sliders.iter().enumerate() {
            let value = self.range.clamp(gains.get(idx).copied().unwrap_or(0));
            if let Some(slot) = self.draft_gains.get_mut(idx) {
                *slot = value;
            }
            slider.update(cx, |state, cx| {
                state.set_value(f32::from(value), window, cx);
            });
        }
    }

    fn is_dirty(&self) -> bool {
        self.draft_gains != self.saved_gains
    }

    fn matches_preset(&self, gains: [i8; 5]) -> bool {
        !self.draft_gains.is_empty()
            && self.draft_gains.iter().enumerate().all(|(idx, &g)| {
                let target = self.range.clamp(gains.get(idx).copied().unwrap_or(0));
                g == target
            })
    }

    fn active_preset_title(&self) -> SharedString {
        EQ_PRESETS
            .iter()
            .find(|preset| self.matches_preset(preset.gains))
            .map_or_else(|| tr!("audio.eq_custom"), preset_label)
    }
}

fn presets_section(
    ed: &EqualizerEditor,
    panel: &Entity<AudioPanel>,
    pal: Palette,
) -> impl IntoElement {
    let query = ed.filter_text.trim().to_ascii_lowercase();
    let preset_buttons: Vec<_> = EQ_PRESETS
        .iter()
        .enumerate()
        .filter(|(_, preset)| {
            query.is_empty() || preset_label(preset).to_ascii_lowercase().contains(&query)
        })
        .map(|(i, preset)| {
            let selected = ed.matches_preset(preset.gains);
            let panel = panel.clone();
            let gains = preset.gains;
            Button::new(("eq-preset-btn", i))
                .w_full()
                .compact()
                .selected(selected)
                .label(preset_label(preset))
                .on_click(move |_, window, cx| {
                    panel.update(cx, |this, cx| {
                        if let Some(editor) = this.equalizer.as_mut() {
                            editor.apply_draft_gains(&gains, window, cx);
                            cx.notify();
                        }
                    });
                })
        })
        .collect();

    v_flex()
        .w_full()
        .gap_2()
        .pt_3()
        .border_t_1()
        .border_color(pal.border)
        .child(
            div()
                .text_caption()
                .text_color(pal.text_muted)
                .child(tr!("audio.eq_presets")),
        )
        .child(Input::new(&ed.preset_filter).small())
        .child(v_flex().w_full().gap_1().children(preset_buttons))
}

fn equalizer_stage_card(
    facts: EqualizerFacts,
    editor: Option<&EqualizerEditor>,
    panel: &Entity<AudioPanel>,
    stacked: bool,
    pal: Palette,
) -> AnyElement {
    let EqualizerFacts { key, load, online } = facts;

    let body: AnyElement = match (load, editor) {
        _ if !online => status_line(tr!("audio.eq_offline"), pal).into_any_element(),
        (Load::Ready(_), Some(ed)) => {
            equalizer_fader_stage(ed, panel, stacked, pal).into_any_element()
        }
        (Load::Ready(_), None) | (Load::Unknown | Load::Loading, _) => {
            status_line(tr!("audio.eq_reading"), pal).into_any_element()
        }
        (Load::Failed(_), _) => {
            retry_line("equalizer-retry", tr!("audio.eq_read_failed"), move |cx| {
                let key = key.clone();
                AppState::update(cx, |state, cx| state.retry_equalizer_read(&key, cx));
            })
            .into_any_element()
        }
        (Load::Unsupported(msg), _) => status_line(msg, pal).into_any_element(),
    };

    PanelCard::new(tr!("audio.eq_title"), Icon::new(IconName::Settings2), body)
        .fill()
        .into_any_element()
}

fn eq_scale_column(header: &'static str, db_min: i8, db_max: i8, pal: Palette) -> impl IntoElement {
    v_flex()
        .items_center()
        .justify_between()
        .gap_2()
        .child(
            div()
                .h(px(20.))
                .text_caption()
                .text_color(pal.text_muted)
                .child(header),
        )
        .child(
            v_flex()
                .h(px(EQ_FADER_H))
                .justify_between()
                .items_center()
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(format!("+{db_max} dB")),
                )
                .child(div().text_caption().text_color(pal.text_muted).child("0"))
                .child(
                    div()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(format!("{db_min} dB")),
                ),
        )
        .child(div().h(px(20.)))
}

fn eq_band_column(
    freq: u16,
    slider: &Entity<SliderState>,
    gain: i8,
    pal: Palette,
) -> impl IntoElement {
    let gain_text = if gain == 0 {
        "0".to_string()
    } else {
        format!("{gain:+}")
    };
    v_flex()
        .flex_1()
        .min_w_0()
        .items_center()
        .gap_2()
        .child(
            div()
                .h(px(20.))
                .text_caption()
                .text_color(pal.text_muted)
                .child(format_freq_compact(freq)),
        )
        .child(
            div()
                .h(px(EQ_FADER_H))
                .flex()
                .items_center()
                .justify_center()
                .child(Slider::new(slider).vertical()),
        )
        .child(
            div()
                .h(px(20.))
                .text_body()
                .text_color(if gain == 0 {
                    pal.text_muted
                } else {
                    pal.text_primary
                })
                .child(gain_text),
        )
}

fn equalizer_fader_stage(
    ed: &EqualizerEditor,
    panel: &Entity<AudioPanel>,
    stacked: bool,
    pal: Palette,
) -> impl IntoElement {
    let band_cols = ed.freq_hz.iter().enumerate().filter_map(|(idx, &freq)| {
        let slider = ed.sliders.get(idx)?;
        let gain = ed.draft_gains.get(idx).copied().unwrap_or(0);
        Some(eq_band_column(freq, slider, gain, pal))
    });

    let reset_panel = panel.clone();
    let save_gains = ed.draft_gains.clone();
    let dirty = ed.is_dirty();

    v_flex()
        .w_full()
        .min_w_0()
        .gap_4()
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .items_baseline()
                .flex_wrap()
                .gap_2()
                .child(
                    div()
                        .min_w_0()
                        .text_body()
                        .text_color(pal.text_primary)
                        .child(ed.active_preset_title()),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_caption()
                        .text_color(pal.text_muted)
                        .child(tr!("audio.eq_saved_on_dac")),
                ),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_stretch()
                .justify_between()
                .when(stacked, gpui::Styled::gap_1p5)
                .when(!stacked, gpui::Styled::gap_3)
                .py_3()
                .child(eq_scale_column(
                    if stacked { "Hz" } else { "" },
                    ed.range.bounds().0,
                    ed.range.bounds().1,
                    pal,
                ))
                .children(band_cols)
                .when(!stacked, |row| {
                    row.child(eq_scale_column(
                        "Hz",
                        ed.range.bounds().0,
                        ed.range.bounds().1,
                        pal,
                    ))
                }),
        )
        .child(
            h_flex()
                .w_full()
                .min_w_0()
                .flex_wrap()
                .justify_end()
                .gap_2()
                .pt_3()
                .border_t_1()
                .border_color(pal.border)
                .child(
                    Button::new("eq-reset-btn")
                        .compact()
                        .outline()
                        .label(tr!("audio.eq_reset"))
                        .on_click(move |_, window, cx| {
                            reset_panel.update(cx, |this, cx| {
                                if let Some(editor) = this.equalizer.as_mut() {
                                    let zeros = vec![0_i8; editor.freq_hz.len()];
                                    editor.apply_draft_gains(&zeros, window, cx);
                                    cx.notify();
                                }
                            });
                        }),
                )
                .child(
                    Button::new("eq-save-btn")
                        .compact()
                        .primary()
                        .disabled(!dirty)
                        .label(tr!("audio.eq_save"))
                        .on_click(move |_, _, cx| {
                            let gains = save_gains.clone();
                            AppState::apply_with_cx(cx, |state, cx| {
                                state.commit_equalizer_gains(gains, cx)
                            });
                        }),
                ),
        )
}

fn preset_label(preset: &EqPreset) -> SharedString {
    if let Some(name) = preset.literal_name {
        return SharedString::from(name);
    }
    match preset.id {
        "flat" => tr!("audio.eq_preset_flat"),
        "sound3" => tr!("audio.eq_preset_sound3"),
        "fps" => tr!("audio.eq_preset_fps"),
        "bass" => tr!("audio.eq_preset_bass_boost"),
        "voice" => tr!("audio.eq_preset_voice"),
        "warm" => tr!("audio.eq_preset_warm"),
        other => SharedString::from(other),
    }
}

fn format_freq_compact(freq_hz: u16) -> String {
    if freq_hz >= 1000 && freq_hz.is_multiple_of(1000) {
        format!("{}k", freq_hz / 1000)
    } else if freq_hz >= 1000 {
        format!("{:.1}k", f32::from(freq_hz) / 1000.0)
    } else {
        freq_hz.to_string()
    }
}

fn format_timer_ms(ms: u32) -> String {
    let total_secs = ms / 1000;
    let mins = total_secs / 60;
    let secs = total_secs % 60;
    format!("{mins:02}:{secs:02}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::i18n::LOCALE_LOCK;
    use gpui::{TestAppContext, size};

    struct NarrowFrenchAudioHost;

    impl Render for NarrowFrenchAudioHost {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let pal = theme::palette(cx);
            div()
                .w(px(300.))
                .debug_selector(|| "audio-host".into())
                .child(PanelCard::new(
                    tr!("audio.surround_title"),
                    Icon::empty().path(AUDIO_ICON),
                    volume_slider_row(
                        "test-mute",
                        tr!("audio.mic_input_level"),
                        100,
                        false,
                        div().h(px(12.)).w_full(),
                        |_| {},
                        pal,
                    ),
                ))
        }
    }

    #[gpui::test]
    fn long_french_audio_card_and_volume_row_stay_inside_narrow_host(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("fr");
        cx.update(gpui_kit::init);
        let (_view, cx) = cx.add_window_view(|_, _| NarrowFrenchAudioHost);
        cx.simulate_resize(size(px(720.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let host = cx.debug_bounds("audio-host").expect("audio host renders");
        let row = cx
            .debug_bounds("audio-volume-row")
            .expect("volume row renders");
        let value = cx
            .debug_bounds("audio-volume-value")
            .expect("volume value renders");
        assert!(
            row.right() <= host.right() && value.right() <= host.right(),
            "volume row {row:?} / value {value:?} overflowed host {host:?}"
        );
    }

    #[test]
    fn non_english_missing_endpoint_error_is_translated() {
        let _locale = LOCALE_LOCK.lock().unwrap();
        rust_i18n::set_locale("fr");
        let label = mic_error_label(&MicTestError::EndpointMissing);
        assert!(
            !label.contains("No matching headset"),
            "expected translated French error, got {label:?}"
        );
        assert!(label.contains("Aucun microphone"), "got {label:?}");
    }

    #[test]
    fn equalizer_range_clamps_out_of_bounds_presets_to_reported_limits() {
        let range = SliderRange::new(-6_i8, 6_i8).step(1.0);
        assert_eq!(range.clamp(12), 6);
        assert_eq!(range.clamp(-12), -6);
        assert_eq!(range.value_at(9.4), 6);
        assert_eq!(range.value_at(-9.4), -6);
    }

    #[gpui::test]
    fn poller_exit_ignores_stale_run_and_clears_matching_run(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (view, cx) = cx.add_window_view(|_, cx| {
            let task = cx.spawn(async move |_, _| {});
            AudioPanel {
                section: AudioSection::Headset,
                sidetone: None,
                equalizer: None,
                next_poll_run: 2,
                poller: HostAudioPollerState::Running(Box::new(RunningHostPoller {
                    run_id: 2,
                    key: DeviceKey::from("unit:pro-x"),
                    name: "PRO X".to_string(),
                    audio: None,
                    output_vol: None,
                    mic_vol: None,
                    _task: task,
                })),
                mic_tester: MicTester::default(),
                _state_obs: cx.observe_new::<AudioPanel>(|_, _, _| {}),
            }
        });
        view.update(cx, |panel, cx| {
            // `add_window_view` ran `render` once with no headset selected,
            // stopping the initial poller; start a fresh synthetic run and
            // verify stale run exits cannot clear it.
            assert!(matches!(panel.poller, HostAudioPollerState::Stopped));
            panel.poller = HostAudioPollerState::Running(Box::new(RunningHostPoller {
                run_id: 2,
                key: DeviceKey::from("unit:pro-x"),
                name: "PRO X".to_string(),
                audio: None,
                output_vol: None,
                mic_vol: None,
                _task: cx.spawn(async move |_, _| {}),
            }));
            assert!(!panel.poller.clear_if_run_matches(1));
            assert!(matches!(
                panel.poller,
                HostAudioPollerState::Running(ref r) if r.run_id == 2
            ));
            assert!(panel.poller.clear_if_run_matches(2));
            assert!(matches!(panel.poller, HostAudioPollerState::Stopped));
        });
        cx.simulate_resize(size(px(1100.), px(700.)));
        cx.update(|window, _| {
            // At 100% scale (rem = 16px), available = 1100 - 168 - 40 = 892 >= 760 px -> two columns.
            theme::apply_scale(window, openlogi_core::config::UiScale::Normal);
            assert!(
                !theme::detail_should_stack(window),
                "expected side-by-side at 100% scale inside 1100 px window"
            );
            // At 125% UI scale (UiScale::ExtraLarge, rem = 20px), the 47.5 rem
            // breakpoint is 950 px, so available = 882 < 950 px -> stacked.
            theme::apply_scale(window, openlogi_core::config::UiScale::ExtraLarge);
            assert!(
                theme::detail_should_stack(window),
                "expected stacking at 125% scale inside 1100 px window"
            );
        });
    }
}
