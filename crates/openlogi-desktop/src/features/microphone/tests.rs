//! The Audio tab over a Blue Yeti, drawn in a window and driven by the
//! pointer: what each control sends the agent, and what it shows meanwhile.

use gpui::{TestAppContext, VisualTestContext, px, size};
use openlogi_core::config::Config;
use openlogi_core::microphone::MilliDecibels;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::services::i18n::LOCALE_LOCK;
use crate::services::ipc::{Command, SetMicrophone};
use crate::state::tests::host_microphone::{BLUE_YETI_ID, blue_yeti_state};
use crate::state::tests::install;
use crate::ui::commit_slider::SliderUnit as _;
use crate::ui::test_pointer::{click, draw, slide};

struct TestContext<'a> {
    commands: UnboundedReceiver<Command>,
    cx: &'a mut VisualTestContext,
}

/// The Audio tab of a Blue Yeti with every control. Callers hold
/// [`LOCALE_LOCK`].
fn create_test_context(cx: &mut TestAppContext) -> TestContext<'_> {
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    let (state, commands) = blue_yeti_state(Config::default());
    install(state, cx);
    let (_, cx) = cx.add_window_view(|_, cx| MicrophonePanel::new(cx));
    cx.simulate_resize(size(px(500.), px(900.)));
    draw(cx);
    TestContext { commands, cx }
}

impl TestContext<'_> {
    /// The microphone writes the app sent since the last call.
    fn writes(&mut self) -> Vec<SetMicrophone> {
        self.cx.run_until_parked();
        std::iter::from_fn(|| self.commands.try_recv().ok())
            .filter_map(|command| match command {
                Command::SetMicrophone(write) => Some(write),
                _ => None,
            })
            .collect()
    }

    fn changes(&mut self) -> Vec<MicrophoneChange> {
        self.writes()
            .into_iter()
            .map(|write| {
                assert_eq!(write.id, BLUE_YETI_ID);
                write.change
            })
            .collect()
    }

    fn answer(&mut self, write: &SetMicrophone, error: Option<MicrophoneError>) {
        self.cx.update(|_, cx| {
            AppState::apply(cx, |state| {
                state.apply_microphone_written(&write.id, write.write, error.map(Err))
            });
        });
        draw(self.cx);
    }

    fn shown_controls(&self) -> openlogi_core::microphone::MicrophoneControls {
        self.cx.read(|cx| {
            let state = AppState::try_read(cx).expect("app state");
            let record = state.current_record().expect("microphone record");
            state.microphone_for(record).expect("microphone").controls
        })
    }
}

/// The half-way point of each track is the middle of the range that control
/// reported, which differs between the three.
#[gpui::test]
fn each_slider_writes_its_own_level_when_released(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);

    for control in [
        "mic-gain-control",
        "headphone-volume-control",
        "monitoring-level-control",
    ] {
        slide(page.cx, control, 0.5);
    }

    let changes = page.changes();
    let [
        MicrophoneChange::Gain(gain),
        MicrophoneChange::HeadphoneVolume(volume),
        MicrophoneChange::MonitoringLevel(monitoring),
    ] = changes.as_slice()
    else {
        panic!("one release sends one write of its own level: {changes:?}");
    };
    for (level, middle) in [(gain, 4_500), (volume, -31_500), (monitoring, -40_000)] {
        assert!(
            level.get().abs_diff(middle) <= 500,
            "{level:?} is not within one step of {middle}"
        );
    }
}

#[gpui::test]
fn each_switch_writes_its_own_control(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);

    for control in [
        "mic-mute-control",
        "headphones-mute-control",
        "monitoring-control",
        "monitoring-control",
    ] {
        click(page.cx, control);
    }

    assert_eq!(
        page.changes(),
        [
            MicrophoneChange::Muted(true),
            MicrophoneChange::HeadphonesMuted(true),
            MicrophoneChange::Monitoring(true),
            MicrophoneChange::Monitoring(false),
        ],
        "a second click undoes the first before the microphone has answered"
    );
}

#[gpui::test]
fn a_refused_level_goes_back_to_the_reading_and_says_so(cx: &mut TestAppContext) {
    const NOTE: &str = "microphone-write-failed";
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);
    let reading = page.shown_controls();

    slide(page.cx, "mic-gain-control", 0.9);
    assert_ne!(page.shown_controls(), reading, "the choice shows at once");
    assert!(page.cx.debug_bounds(NOTE).is_none());

    let writes = page.writes();
    let [write] = writes.as_slice() else {
        panic!("one release sends one write");
    };
    page.answer(write, Some(MicrophoneError::Rejected(-1)));

    assert_eq!(page.shown_controls(), reading);
    assert!(page.cx.debug_bounds(NOTE).is_some());
}

#[test]
fn levels_print_with_sign_and_one_decimal() {
    assert_eq!(format_decibels(MilliDecibels::new(12_000)), "+12.0 dB");
    assert_eq!(format_decibels(MilliDecibels::new(-17_625)), "-17.6 dB");
    assert_eq!(format_decibels(MilliDecibels::new(0)), "+0.0 dB");
}

#[test]
fn a_slider_position_round_trips_through_millidecibels() {
    let level = MilliDecibels::new(-6_500);

    assert_eq!(MilliDecibels::from_slider(level.to_slider()), level);
    assert_eq!(
        MilliDecibels::from_slider(f32::NAN),
        MilliDecibels::default()
    );
}
