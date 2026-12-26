//! The Animations tab: a slider for every speed and threshold of the
//! gesture-driven Spaces / Mission Control pan, and for how the cursor fades
//! back in after a gesture.

use gpui::{
    App, Context, InteractiveElement as _, IntoElement, ParentElement, Render, SharedString,
    Styled, Subscription, Window, div,
};
use gpui_kit::component::{
    Disableable as _, Icon, Selectable as _, button::Button, button::ButtonGroup, h_flex,
    slider::Slider, v_flex,
};
use openlogi_core::config::{CursorFade, FadeEasing, PanTuning};
use openlogi_inject::DockPan;

use crate::state::{AppState, StateEvent};
use crate::ui::commit_slider::{CommitSlider, SliderRange};
use crate::ui::components::{PanelCard, control_button};
use crate::ui::slider_row::SliderRow;
use crate::ui::theme::{self, Palette, SelectableStyle as _, Typography as _};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Follow,
    MissionFollow,
    SpaceGap,
    CommitDistance,
    FlickThreshold,
    CommitSpeed,
    SnapBackSpeed,
}

impl Field {
    /// In the order of [`PanTuning::RANGES`].
    const ALL: [Self; 7] = [
        Self::Follow,
        Self::MissionFollow,
        Self::SpaceGap,
        Self::CommitDistance,
        Self::FlickThreshold,
        Self::CommitSpeed,
        Self::SnapBackSpeed,
    ];

    fn label(self) -> SharedString {
        match self {
            Self::Follow => tr!("animations.follow"),
            Self::MissionFollow => tr!("animations.mission_follow"),
            Self::SpaceGap => tr!("animations.space_gap"),
            Self::CommitDistance => tr!("animations.commit_distance"),
            Self::FlickThreshold => tr!("animations.flick_threshold"),
            Self::CommitSpeed => tr!("animations.commit_speed"),
            Self::SnapBackSpeed => tr!("animations.snap_back_speed"),
        }
    }

    fn help(self) -> SharedString {
        match self {
            Self::Follow => tr!("animations.follow_help"),
            Self::MissionFollow => tr!("animations.mission_follow_help"),
            Self::SpaceGap => tr!("animations.space_gap_help"),
            Self::CommitDistance => tr!("animations.commit_distance_help"),
            Self::FlickThreshold => tr!("animations.flick_threshold_help"),
            Self::CommitSpeed => tr!("animations.commit_speed_help"),
            Self::SnapBackSpeed => tr!("animations.snap_back_speed_help"),
        }
    }

    const fn unit(self) -> &'static str {
        match self {
            Self::Follow | Self::MissionFollow | Self::CommitDistance => "%",
            Self::SpaceGap => " pt",
            Self::FlickThreshold => "‰",
            Self::CommitSpeed | Self::SnapBackSpeed => "",
        }
    }

    fn range(self) -> (u16, u16) {
        PanTuning::RANGES[self as usize]
    }

    fn get(self, tuning: &PanTuning) -> u16 {
        match self {
            Self::Follow => tuning.follow_percent,
            Self::MissionFollow => tuning.mission_follow_percent,
            Self::SpaceGap => tuning.space_gap,
            Self::CommitDistance => tuning.commit_distance_percent,
            Self::FlickThreshold => tuning.flick_threshold_permille,
            Self::CommitSpeed => tuning.commit_speed,
            Self::SnapBackSpeed => tuning.snap_back_speed,
        }
    }

    fn set(self, mut tuning: PanTuning, value: u16) -> PanTuning {
        match self {
            Self::Follow => tuning.follow_percent = value,
            Self::MissionFollow => tuning.mission_follow_percent = value,
            Self::SpaceGap => tuning.space_gap = value,
            Self::CommitDistance => tuning.commit_distance_percent = value,
            Self::FlickThreshold => tuning.flick_threshold_permille = value,
            Self::CommitSpeed => tuning.commit_speed = value,
            Self::SnapBackSpeed => tuning.snap_back_speed = value,
        }
        tuning
    }
}

mod fade_preview;

/// One numeric setting of the cursor fade-in; the easing is a picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FadeField {
    Duration,
    Start,
}

impl FadeField {
    /// In the order of [`CursorFade::RANGES`].
    const ALL: [Self; 2] = [Self::Duration, Self::Start];

    fn label(self) -> SharedString {
        match self {
            Self::Duration => tr!("animations.fade_duration"),
            Self::Start => tr!("animations.fade_start"),
        }
    }

    fn help(self) -> SharedString {
        match self {
            Self::Duration => tr!("animations.fade_duration_help"),
            Self::Start => tr!("animations.fade_start_help"),
        }
    }

    const fn unit(self) -> &'static str {
        match self {
            Self::Duration => " ms",
            Self::Start => "%",
        }
    }

    fn range(self) -> (u16, u16) {
        CursorFade::RANGES[self as usize]
    }

    fn get(self, fade: CursorFade) -> u16 {
        match self {
            Self::Duration => fade.duration_ms,
            Self::Start => fade.start_percent,
        }
    }

    fn set(self, mut fade: CursorFade, value: u16) -> CursorFade {
        match self {
            Self::Duration => fade.duration_ms = value,
            Self::Start => fade.start_percent = value,
        }
        fade
    }
}

pub struct AnimationsPanel {
    /// Whether this Mac can pan at all; where it cannot, the pan settings
    /// show disabled with the reason.
    pan_supported: bool,
    rows: Vec<(Field, CommitSlider<u16>)>,
    fade_rows: Vec<(FadeField, CommitSlider<u16>)>,
    _state_obs: Subscription,
}

impl AnimationsPanel {
    pub fn new(_window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tuning = current_tuning(cx);
        let rows = Field::ALL
            .into_iter()
            .map(|field| {
                let (min, max) = field.range();
                let slider = CommitSlider::new(
                    SliderRange::new(min, max),
                    field.get(&tuning),
                    cx,
                    move |_, value, cx| commit(cx, |tuning| field.set(tuning, value)),
                );
                (field, slider)
            })
            .collect();
        let fade = current_fade(cx);
        let fade_rows = FadeField::ALL
            .into_iter()
            .map(|field| {
                let (min, max) = field.range();
                let step = if field == FadeField::Duration {
                    10.
                } else {
                    1.
                };
                let slider = CommitSlider::new(
                    SliderRange::new(min, max).step(step),
                    field.get(fade),
                    cx,
                    move |_, value, cx| commit_fade(cx, |fade| field.set(fade, value)),
                );
                (field, slider)
            })
            .collect();
        Self {
            pan_supported: DockPan::supported(),
            rows,
            fade_rows,
            _state_obs: AppState::repaint_on(cx, |event| {
                matches!(event, StateEvent::SettingsChanged)
            }),
        }
    }

    fn render_row(
        (label, help, unit): (SharedString, SharedString, &str),
        slider: &CommitSlider<u16>,
        (committed, max): (u16, u16),
        selector: String,
        disabled: bool,
    ) -> SliderRow {
        SliderRow::new(
            label,
            div()
                .debug_selector(move || selector)
                .child(Slider::new(slider.slider()).horizontal().disabled(disabled)),
        )
        .value(
            format!("{}{unit}", slider.shown(committed)),
            [format!("{max}{unit}")],
        )
        .description(help)
        .disabled(disabled)
    }
}

impl Render for AnimationsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let tuning = current_tuning(cx);
        let fade = current_fade(cx);
        for (field, slider) in &self.rows {
            slider.sync(field.get(&tuning), window, cx);
        }
        for (field, slider) in &self.fade_rows {
            slider.sync(field.get(fade), window, cx);
        }
        let disabled = !self.pan_supported;
        let rows = self
            .rows
            .iter()
            .enumerate()
            .map(|(index, (field, slider))| {
                let text = (field.label(), field.help(), field.unit());
                let values = (field.get(&tuning), field.range().1);
                let selector = format!("animations-pan-{index}");
                Self::render_row(text, slider, values, selector, disabled)
            })
            .collect::<Vec<_>>();
        let fade_rows = self
            .fade_rows
            .iter()
            .enumerate()
            .map(|(index, (field, slider))| {
                let text = (field.label(), field.help(), field.unit());
                let values = (field.get(fade), field.range().1);
                let selector = format!("animations-fade-{index}");
                Self::render_row(text, slider, values, selector, false)
            })
            .collect::<Vec<_>>();
        v_flex()
            .gap_4()
            .w_full()
            .child(
                h_flex().justify_end().child(
                    control_button("animations-reset-all")
                        .debug_selector(|| "animations-reset-all".into())
                        .outline()
                        .label(tr!("animations.reset_all"))
                        .disabled(tuning == PanTuning::default() && fade == CursorFade::default())
                        .on_click(cx.listener(|_, _, _, cx| {
                            commit(cx, |_| PanTuning::default());
                            commit_fade(cx, |_| CursorFade::default());
                        })),
                ),
            )
            .child(PanelCard::new(
                tr!("animations.animations"),
                Icon::empty().path("action-icons/panel-slide.svg"),
                v_flex()
                    .gap_5()
                    .children(disabled.then(|| pan_unsupported_note(pal)))
                    .children(rows),
            ))
            .child(PanelCard::new(
                tr!("animations.cursor_fade"),
                Icon::empty().path("action-icons/mouse-pointer-click.svg"),
                v_flex()
                    .gap_5()
                    .child(fade_preview::fade_preview(fade, pal))
                    .children(fade_rows)
                    .child(easing_row(fade, cx)),
            ))
    }
}

/// Why the pan settings are disabled on a Mac that cannot pan.
fn pan_unsupported_note(pal: Palette) -> impl IntoElement {
    div()
        .debug_selector(|| "animations-pan-unsupported".into())
        .text_caption()
        .text_color(pal.text_muted)
        .child(tr!("animations.pan_needs_macos_27"))
}

/// The easing picker: the CSS timing functions, by name.
fn easing_row(fade: CursorFade, cx: &App) -> SliderRow {
    SliderRow::new(
        tr!("animations.fade_easing"),
        div()
            .debug_selector(|| "animations-fade-easing".into())
            .child(
                ButtonGroup::new("fade-easing")
                    .outline()
                    .children(
                        FadeEasing::ALL
                            .into_iter()
                            .enumerate()
                            .map(|(index, easing)| {
                                Button::new(("fade-easing", index))
                                    .label(easing_label(easing))
                                    .selected(fade.easing == easing)
                                    .selected_segment(fade.easing == easing, cx)
                            }),
                    )
                    .on_click(|clicks, _, cx| {
                        if let Some(&easing) =
                            clicks.first().and_then(|ix| FadeEasing::ALL.get(*ix))
                        {
                            commit_fade(cx, |fade| CursorFade { easing, ..fade });
                        }
                    }),
            ),
    )
    .description(tr!("animations.fade_easing_help"))
}

fn easing_label(easing: FadeEasing) -> SharedString {
    match easing {
        FadeEasing::Linear => tr!("animations.easing_linear"),
        FadeEasing::Ease => tr!("animations.easing_ease"),
        FadeEasing::EaseIn => tr!("animations.easing_ease_in"),
        FadeEasing::EaseOut => tr!("animations.easing_ease_out"),
        FadeEasing::EaseInOut => tr!("animations.easing_ease_in_out"),
    }
}

fn current_fade(cx: &App) -> CursorFade {
    AppState::try_read(cx).map_or_else(CursorFade::default, AppState::cursor_fade)
}

/// Apply `change` to the fade in force now, not the one a control was built with.
fn commit_fade(cx: &mut App, change: impl FnOnce(CursorFade) -> CursorFade) {
    AppState::apply(cx, |state| {
        state.commit_cursor_fade(change(state.cursor_fade()))
    });
}

fn current_tuning(cx: &App) -> PanTuning {
    AppState::try_read(cx).map_or_else(PanTuning::default, AppState::pan_tuning)
}

/// Apply `change` to the tuning in force now, not the one a control was built with.
fn commit(cx: &mut App, change: impl FnOnce(PanTuning) -> PanTuning) {
    AppState::apply(cx, |state| {
        state.commit_pan_tuning(change(state.pan_tuning()))
    });
}

#[cfg(test)]
mod tests {
    use gpui::{AppContext as _, Modifiers, MouseButton, TestAppContext, VisualTestContext, point};
    use openlogi_core::config::{Config, CursorFade, PanTuning};
    use openlogi_inject::DockPan;
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::AnimationsPanel;
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::services::ipc::Command;
    use crate::state::{AppState, Sources};

    /// The panel as a window root. Callers hold `LOCALE_LOCK`: the panel
    /// renders localized text, and a parallel locale change between a press
    /// and its release re-lays it out under the pointer.
    fn open_panel(
        tuning: PanTuning,
        fade: CursorFade,
        cx: &mut TestAppContext,
    ) -> (&mut VisualTestContext, UnboundedReceiver<Command>) {
        cx.update(gpui_kit::component::init);
        let (commands, receiver) = tokio::sync::mpsc::unbounded_channel();
        cx.update(|cx| {
            let mut config = Config::ephemeral();
            config.app_settings.pan = tuning;
            config.app_settings.cursor_fade = fade;
            let resolver = AssetResolver::new();
            let state = cx.new(|_| AppState::new(Sources::in_memory(config, &resolver, commands)));
            AppState::set_global(state, cx);
        });
        let (_panel, cx) = cx.add_window_view(AnimationsPanel::new);
        redraw(cx);
        (cx, receiver)
    }

    fn committed(cx: &VisualTestContext) -> (PanTuning, CursorFade) {
        cx.read(|cx| AppState::try_read(cx).map(|state| (state.pan_tuning(), state.cursor_fade())))
            .expect("the shared state is installed")
    }

    fn redraw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// A drag of the fade-in time reaches the state, and so the agent, once:
    /// when the pointer lets go.
    #[gpui::test]
    fn a_slider_drag_commits_once_on_release(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (cx, mut receiver) = open_panel(PanTuning::default(), CursorFade::default(), cx);
        let track = cx
            .debug_bounds("animations-fade-0")
            .expect("the fade-in time slider renders");
        let y = track.center().y;
        let from = point(track.right() - track.size.width * 0.02, y);
        let to = point(track.left() + track.size.width * 0.2, y);

        cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::none());
        // A first step starts the drag; the thumb follows from the next one.
        cx.simulate_mouse_move(
            point(from.x - track.size.width * 0.02, y),
            MouseButton::Left,
            Modifiers::none(),
        );
        redraw(cx);
        cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::none());
        redraw(cx);
        assert_eq!(
            committed(cx).1,
            CursorFade::default(),
            "nothing commits mid-drag"
        );
        assert!(receiver.try_recv().is_err(), "nothing is sent mid-drag");

        cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::none());
        redraw(cx);
        let duration = committed(cx).1.duration_ms;
        assert!(
            (100..=300).contains(&duration),
            "the release commits where it let go: {duration} ms"
        );
        assert!(matches!(receiver.try_recv(), Ok(Command::ReloadConfig(_))));
        assert!(receiver.try_recv().is_err(), "one release, one reload");
    }

    #[gpui::test]
    fn reset_all_restores_the_defaults(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let tuned = PanTuning {
            commit_speed: 40,
            space_gap: 100,
            ..PanTuning::default()
        };
        let faded = CursorFade {
            duration_ms: 300,
            ..CursorFade::default()
        };
        let (cx, _receiver) = open_panel(tuned, faded, cx);
        let bounds = cx
            .debug_bounds("animations-reset-all")
            .expect("reset is on screen");
        cx.simulate_click(bounds.center(), Modifiers::default());
        redraw(cx);
        assert_eq!(committed(cx), (PanTuning::default(), CursorFade::default()));
    }

    /// On a Mac that cannot pan, the pan settings say why they do nothing,
    /// and a click on one changes nothing.
    #[gpui::test]
    fn pan_settings_are_off_with_a_reason_where_the_mac_cannot_pan(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK.lock().unwrap();
        let (cx, mut receiver) = open_panel(PanTuning::default(), CursorFade::default(), cx);
        let unsupported = !DockPan::supported();
        assert_eq!(
            cx.debug_bounds("animations-pan-unsupported").is_some(),
            unsupported
        );
        if unsupported {
            let track = cx
                .debug_bounds("animations-pan-0")
                .expect("the follow slider renders");
            cx.simulate_click(track.center(), Modifiers::default());
            redraw(cx);
            assert_eq!(committed(cx).0, PanTuning::default());
            assert!(
                receiver.try_recv().is_err(),
                "a disabled slider sends nothing"
            );
        }
    }
}
