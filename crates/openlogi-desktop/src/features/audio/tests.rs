//! The Audio tab over a Yeti X, drawn in a window and driven by pointer and
//! keyboard: what each control sends the agent, and that the open tab follows
//! the microphone's own knobs.

use gpui::{
    AppContext as _, Bounds, Entity, KeyDownEvent, KeyUpEvent, Keystroke, Modifiers, MouseButton,
    Pixels, TestAppContext, VisualTestContext, div, point, px, size,
};
use openlogi_core::config::Config;
use openlogi_core::hid::WriteError;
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

impl TestContext<'_> {
    fn bounds(&mut self, selector: &'static str) -> Bounds<Pixels> {
        self.cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
    }

    /// The microphone writes the app sent since the last call.
    fn writes(&mut self) -> Vec<Command> {
        let mut writes = self.sent();
        writes.retain(|command| {
            matches!(
                command,
                Command::SetMicGain(_)
                    | Command::SetMicMute(_)
                    | Command::SetHeadphoneVolume(_)
                    | Command::SetMicPattern(_)
            )
        });
        writes
    }

    /// Press the slider in the row `control` a `share` of the way along its
    /// track, and let go.
    fn slide(&mut self, control: &'static str, share: f32) {
        let track = self.bounds(control);
        let at = point(track.left() + track.size.width * share, track.center().y);
        self.cx
            .simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        self.draw();
        self.cx
            .simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        self.draw();
    }

    /// Refuse the reads the app has queued, and return how many there were.
    fn refuse_reads(&mut self) -> usize {
        const REFUSAL: WriteError = WriteError::AgentUnavailable;
        let mut refused = 0;
        for command in self.sent() {
            match command {
                Command::ReadMicGain(read) => drop(read.reply.send(Err(REFUSAL))),
                Command::ReadMicMute(read) => drop(read.reply.send(Err(REFUSAL))),
                Command::ReadHeadphoneVolume(read) => drop(read.reply.send(Err(REFUSAL))),
                Command::ReadMicPattern(read) => drop(read.reply.send(Err(REFUSAL))),
                _ => continue,
            }
            refused += 1;
        }
        self.draw();
        refused
    }

    fn press(&mut self, key: &'static str) {
        let keystroke = Keystroke::parse(key).unwrap();
        self.cx.simulate_event(KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        });
        self.cx.simulate_event(KeyUpEvent { keystroke });
        self.draw();
    }

    fn click(&mut self, control: &'static str) {
        let at = self.bounds(control).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.draw();
    }
}

#[gpui::test]
fn each_slider_writes_its_own_level_when_released(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);

    page.slide("mic-gain-control", 0.25);
    let writes = page.writes();
    let [Command::SetMicGain(write)] = writes.as_slice() else {
        panic!("one release sends one gain write");
    };
    assert!(write.gain.percent().abs_diff(25) <= 1, "{:?}", write.gain);

    page.slide("headphone-volume-control", 0.5);
    let writes = page.writes();
    let [Command::SetHeadphoneVolume(write)] = writes.as_slice() else {
        panic!("one release sends one volume write");
    };
    assert!(
        write.volume.percent().abs_diff(50) <= 1,
        "{:?}",
        write.volume
    );
}

#[gpui::test]
fn the_switch_mutes_and_unmutes(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);

    page.click("mic-mute-control");
    page.click("mic-mute-control");

    let mutes: Vec<bool> = page
        .writes()
        .into_iter()
        .filter_map(|command| match command {
            Command::SetMicMute(write) => Some(write.mute),
            _ => None,
        })
        .collect();
    assert_eq!(mutes, [true, false]);
}

/// The segments are buttons of their own, so each is reached with Tab and
/// picked with Enter or Space, after the mute switch above them.
#[gpui::test]
fn the_switch_and_every_pattern_work_from_the_keyboard(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);

    for key in ["space", "enter", "space", "enter", "space"] {
        page.cx.update(Window::focus_next);
        page.press(key);
    }

    let writes = page.writes();
    let Some((Command::SetMicMute(mute), patterns)) = writes.split_first() else {
        panic!("the first stop is the mute switch");
    };
    assert!(mute.mute);
    let patterns: Vec<MicPattern> = patterns
        .iter()
        .map(|command| match command {
            Command::SetMicPattern(write) => write.pattern,
            _ => panic!("only patterns follow the switch"),
        })
        .collect();
    assert_eq!(patterns, MicPattern::ALL);
}

/// A microphone that does not answer gets a retry line in place of the
/// control, and a click on it asks again.
#[gpui::test]
fn a_failed_read_is_retried_with_a_click(cx: &mut TestAppContext) {
    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut page = create_test_context(cx);
    page.wait_one_period();
    while page.refuse_reads() > 0 {}
    assert_eq!(page.shown_gain(), None);

    page.click("mic-gain-control");

    assert_eq!(
        page.answer_reads(Knobs { gain: 40, ..KNOBS }),
        1,
        "only the clicked setting is read"
    );
    assert_eq!(page.shown_gain(), Some(40));
}
