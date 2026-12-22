//! The Audio tab over a Yeti X, drawn in a window and driven by pointer and
//! keyboard: what each control sends the agent, and that the open tab follows
//! the microphone's own knobs.

use gpui::prelude::FluentBuilder as _;
use gpui::{AppContext as _, Entity, TestAppContext, VisualTestContext, px, size};
use openlogi_core::config::Config;
use tokio::sync::mpsc::UnboundedReceiver;

use super::*;
use crate::services::i18n::LOCALE_LOCK;
use crate::services::ipc::{
    Command, ReadHeadphoneVolume, ReadMicGain, ReadMicMute, ReadMicPattern,
};
use crate::state::tests::{microphone::yeti_x_state, pointer_speed::install};

/// The window's page, which shows the Audio tab or another one.
struct Page {
    panel: Entity<AudioPanel>,
    on_audio_tab: bool,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .p_4()
            .when(self.on_audio_tab, |page| page.child(self.panel.clone()))
    }
}

/// What the microphone's own controls are set to.
#[derive(Clone, Copy)]
struct Knobs {
    gain: u8,
    muted: bool,
    volume: u8,
    pattern: MicPattern,
}

const KNOBS: Knobs = Knobs {
    gain: 62,
    muted: false,
    volume: 94,
    pattern: MicPattern::Bidirectional,
};

struct TestContext<'a> {
    page: Entity<Page>,
    commands: UnboundedReceiver<Command>,
    cx: &'a mut VisualTestContext,
}

/// The Audio tab of a Yeti X set to [`KNOBS`], in the active window. Callers
/// hold [`LOCALE_LOCK`].
fn create_test_context(cx: &mut TestAppContext) -> TestContext<'_> {
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    let (state, commands) = yeti_x_state(Config::ephemeral());
    install(state, cx);
    let (page, cx) = cx.add_window_view(|_, cx| Page {
        panel: cx.new(AudioPanel::new),
        on_audio_tab: true,
    });
    cx.simulate_resize(size(px(500.), px(900.)));
    cx.update(|window, _| window.activate_window());
    let mut context = TestContext { page, commands, cx };
    context.answer_reads(KNOBS);
    context
}

impl TestContext<'_> {
    fn draw(&mut self) {
        self.cx.run_until_parked();
        self.cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    /// Everything the app sent the agent since the last call.
    fn sent(&mut self) -> Vec<Command> {
        self.cx.run_until_parked();
        std::iter::from_fn(|| self.commands.try_recv().ok()).collect()
    }

    /// Answer the reads the app has queued with `knobs`, and return how many
    /// there were.
    fn answer_reads(&mut self, knobs: Knobs) -> usize {
        let mut answered = 0;
        for command in self.sent() {
            match command {
                Command::ReadMicGain(ReadMicGain { reply, .. }) => {
                    let _ = reply.send(Ok(MicGain::clamped(knobs.gain)));
                }
                Command::ReadMicMute(ReadMicMute { reply, .. }) => {
                    let _ = reply.send(Ok(knobs.muted));
                }
                Command::ReadHeadphoneVolume(ReadHeadphoneVolume { reply, .. }) => {
                    let _ = reply.send(Ok(HeadphoneVolume::clamped(knobs.volume)));
                }
                Command::ReadMicPattern(ReadMicPattern { reply, .. }) => {
                    let _ = reply.send(Ok(knobs.pattern));
                }
                _ => continue,
            }
            answered += 1;
        }
        self.draw();
        answered
    }

    fn wait_one_period(&mut self) {
        self.cx.executor().advance_clock(FOLLOW_PERIOD);
        self.cx.run_until_parked();
    }

    fn shown_gain(&self) -> Option<u8> {
        self.cx.read(|cx| {
            let facts = ReadFacts::mic_gain(cx)?;
            facts.value().map(MicGain::percent)
        })
    }
}

/// How many settings a Yeti X page reads.
const SETTINGS: usize = 4;

#[gpui::test]
fn the_open_tab_follows_the_microphones_own_knobs(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);
    assert_eq!(page.shown_gain(), Some(62));

    page.wait_one_period();
    assert_eq!(
        page.answer_reads(Knobs { gain: 30, ..KNOBS }),
        SETTINGS,
        "one read per setting"
    );
    assert_eq!(page.shown_gain(), Some(30));

    page.wait_one_period();
    assert_eq!(page.answer_reads(KNOBS), SETTINGS, "it keeps following");
    assert_eq!(page.shown_gain(), Some(62));
}

/// Nobody sees the values then, so the microphone is left alone.
#[gpui::test]
fn nothing_is_read_behind_another_tab_or_an_inactive_window(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);

    let view = page.page.clone();
    let show = |on_audio_tab: bool, page: &mut TestContext<'_>| {
        view.update(page.cx, |view, cx| {
            view.on_audio_tab = on_audio_tab;
            cx.notify();
        });
        page.draw();
        page.draw();
    };
    show(false, &mut page);
    page.wait_one_period();
    page.wait_one_period();
    assert_eq!(page.answer_reads(KNOBS), 0, "another tab is open");

    show(true, &mut page);
    page.wait_one_period();
    assert_eq!(page.answer_reads(KNOBS), SETTINGS, "the tab is back");

    page.cx.deactivate_window();
    page.wait_one_period();
    assert_eq!(
        page.answer_reads(KNOBS),
        0,
        "the window is in the background"
    );
}
