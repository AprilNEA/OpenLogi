//! A microphone can leave and return while a request to it is unanswered.
//! What an earlier connection answers says nothing about the present one, so
//! only the present connection's reading counts.

use super::*;
use crate::state::AgentLink;

/// A microphone on screen, and what was sent to it.
struct TestContext {
    key: ConfigKey,
    commands: tokio::sync::mpsc::UnboundedReceiver<Command>,
}

/// A microphone with a gain of 50, read and shown.
fn create_test_context(cx: &mut gpui::TestAppContext) -> TestContext {
    let mut context = create_unread_test_context(cx);
    let read = context.gain_read();
    answer_read(cx, read, 50);
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(50))));
    context
}

/// The same microphone while its first read is unanswered.
fn create_unread_test_context(cx: &mut gpui::TestAppContext) -> TestContext {
    let (state, commands) = mic_state(true, false);
    let key = state.current_record().expect("microphone").device_key();
    install(state, cx);
    TestContext { key, commands }
}

impl TestContext {
    /// Change the gain to `level` and return the unanswered write.
    fn choose_gain(&mut self, cx: &mut gpui::TestAppContext, level: u8) -> WriteId {
        let choice = gain(level);
        commit_in(cx, &mut self.commands, |state| {
            state.commit_mic_gain(choice)
        })
    }

    fn answer_write(
        &self,
        cx: &mut gpui::TestAppContext,
        write: WriteId,
        answer: Result<MicGain, WriteError>,
    ) -> StateEvents {
        let events = cx.update(|cx| {
            AppState::update(cx, |state, _| {
                state.apply_mic_gain_written(&self.key, write, answer)
            })
        });
        cx.run_until_parked();
        events
    }

    /// Refuse `write` and return the gain on the next frame, which comes
    /// before the reading that the refusal asks for has started.
    fn refuse_write(&self, cx: &mut gpui::TestAppContext, write: WriteId) -> MicGainLoad {
        cx.update(|cx| {
            AppState::update(cx, |state, _| {
                let refusal = Err(WriteError::AgentUnavailable);
                let _ = state.apply_mic_gain_written(&self.key, write, refusal);
                state.current_mic_gain_load()
            })
        })
    }

    /// The gain reads sent since the last look, unanswered.
    fn gain_reads(&mut self) -> Vec<ReadMicGain> {
        drain(&mut self.commands)
            .into_iter()
            .filter_map(|command| match command {
                Command::ReadMicGain(read) => Some(read),
                _ => None,
            })
            .collect()
    }

    /// The one gain read sent since the last look, unanswered.
    fn gain_read(&mut self) -> ReadMicGain {
        let mut reads = self.gain_reads();
        assert_eq!(reads.len(), 1, "the microphone is asked for its gain once");
        reads.remove(0)
    }
}

fn answer_read(cx: &mut gpui::TestAppContext, read: ReadMicGain, level: u8) {
    let _ = read.reply.send(Ok(gain(level)));
    cx.run_until_parked();
}

fn shown_gain(cx: &gpui::TestAppContext) -> MicGainLoad {
    current_loads(cx).0
}

fn see(cx: &mut gpui::TestAppContext, inventory: DeviceInventory) {
    cx.update(|cx| {
        let _ = AppState::update(cx, |state, _| {
            state.refresh_inventories(&[inventory], &[], &AssetResolver::new(), &[])
        });
        AppState::load_current_device_reads(cx);
    });
    cx.run_until_parked();
}

/// Unplug the microphone and plug it in again where it was.
fn replug(cx: &mut gpui::TestAppContext) {
    see(cx, offline_microphone());
    see(cx, mic_inventory(true, false));
}

fn offline_microphone() -> DeviceInventory {
    let mut offline = mic_inventory(true, false);
    offline.paired[0].online = false;
    offline
}

/// Connect the same microphone another way: its key stays, its route does
/// not.
fn reroute(cx: &mut gpui::TestAppContext) {
    let mut elsewhere = mic_inventory(true, false);
    elsewhere.receiver.product_id += 1;
    see(cx, elsewhere);
}

fn reread(cx: &mut gpui::TestAppContext) {
    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.refresh_current_microphone()));
    cx.run_until_parked();
}

#[gpui::test]
fn an_answer_from_before_a_new_route_does_not_replace_its_reading(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    let write = context.choose_gain(cx, 70);
    reroute(cx);
    let fresh = context.gain_read();
    answer_read(cx, fresh, 30);

    let events = context.answer_write(cx, write, Ok(gain(70)));

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(30))));
    assert!(events.is_empty(), "nothing changed");
}

#[gpui::test]
fn an_answer_from_before_a_replug_does_not_replace_its_reading(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    let write = context.choose_gain(cx, 70);
    replug(cx);
    assert_eq!(
        shown_gain(cx),
        Load::Loading,
        "nothing from the earlier connection is known to hold"
    );
    let fresh = context.gain_read();
    answer_read(cx, fresh, 30);

    let events = context.answer_write(cx, write, Ok(gain(70)));

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(30))));
    assert!(events.is_empty(), "nothing changed");
}

#[gpui::test]
fn a_refusal_from_before_a_new_route_reads_nothing(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    let write = context.choose_gain(cx, 70);
    reroute(cx);
    let fresh = context.gain_read();
    answer_read(cx, fresh, 30);

    let events = context.answer_write(cx, write, Err(WriteError::AgentUnavailable));

    assert!(events.is_empty(), "nothing changed");
    assert!(context.gain_reads().is_empty());
}

#[gpui::test]
fn an_answer_that_comes_while_offline_waits_for_the_microphones_return(
    cx: &mut gpui::TestAppContext,
) {
    let mut context = create_test_context(cx);
    for answer in [Err(WriteError::AgentUnavailable), Ok(gain(70))] {
        let write = context.choose_gain(cx, 70);
        see(cx, offline_microphone());

        let events = context.answer_write(cx, write, answer);

        assert!(context.gain_reads().is_empty(), "nothing can answer yet");
        assert!(events.is_empty(), "nothing changed");
        see(cx, mic_inventory(true, false));
        assert_eq!(shown_gain(cx), Load::Loading);
        let fresh = context.gain_read();
        answer_read(cx, fresh, 30);
        assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(30))));
        assert!(context.gain_reads().is_empty(), "one read is enough");
    }
}

/// Only an offline microphone is left unread: one that is merely not on
/// screen can still answer.
#[gpui::test]
fn a_refusal_reads_an_online_microphone_that_is_not_selected(cx: &mut gpui::TestAppContext) {
    let (state, commands) = yeti_x_beside_a_mouse();
    let key = state.current_record().expect("microphone").device_key();
    install(state, cx);
    let mut context = TestContext { key, commands };
    assert_eq!(answer_every_read(drain(&mut context.commands), KNOBS), 5);
    cx.run_until_parked();
    let write = context.choose_gain(cx, 70);
    let _ = cx.update(|cx| AppState::update(cx, |state, _| select(state, false)));

    let _ = context.answer_write(cx, write, Err(WriteError::AgentUnavailable));

    let again = context.gain_read();
    answer_read(cx, again, 55);
    let _ = cx.update(|cx| AppState::update(cx, |state, _| select(state, true)));
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(55))));
}

#[gpui::test]
fn a_change_announced_while_offline_waits_for_the_microphones_return(
    cx: &mut gpui::TestAppContext,
) {
    let mut context = create_test_context(cx);
    see(cx, offline_microphone());

    let mut changed = offline_microphone();
    changed.paired[0].settings_revision = 1;
    see(cx, changed);

    assert!(context.gain_reads().is_empty());
}

/// A choice made on the present connection is not mistaken for one made on
/// the connection before it.
#[gpui::test]
fn a_choice_after_a_replug_takes_only_its_own_answer(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    let earlier = context.choose_gain(cx, 70);
    replug(cx);
    let present = context.choose_gain(cx, 40);

    let _ = context.answer_write(cx, earlier, Ok(gain(70)));
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(40))));
    let _ = context.answer_write(cx, present, Ok(gain(41)));

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(41))));
}

/// An offline microphone keeps its place in the list, but nothing answers on
/// its route. Its return reads every setting, so none is asked for before.
#[gpui::test]
fn an_offline_microphone_is_read_only_when_it_is_back(cx: &mut gpui::TestAppContext) {
    let (state, mut commands) = yeti_x_state(Config::default());
    install(state, cx);
    assert_eq!(answer_every_read(drain(&mut commands), KNOBS), 5);
    cx.run_until_parked();
    assert_eq!(every_load(cx), ready(KNOBS));
    let mut offline = yeti_x_inventory();
    offline.paired[0].online = false;
    see(cx, offline);
    assert_eq!(answer_every_read(drain(&mut commands), KNOBS), 0);

    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.follow_current_microphone()));
    cx.run_until_parked();
    let followed = answer_every_read(drain(&mut commands), KNOBS);
    cx.run_until_parked();
    reread(cx);
    let refreshed = answer_every_read(drain(&mut commands), KNOBS);
    cx.run_until_parked();
    assert_eq!((followed, refreshed), (0, 0), "reads sent while offline");

    see(cx, yeti_x_inventory());
    let turned = Knobs { gain: 20, ..KNOBS };
    assert_eq!(answer_every_read(drain(&mut commands), turned), 5);
    cx.run_until_parked();
    assert_eq!(answer_every_read(drain(&mut commands), turned), 0);
    assert_eq!(every_load(cx), ready(turned));
}

/// A new agent counts a microphone's changes from zero again, so an equal
/// count does not say that nothing changed while no agent looked.
#[gpui::test]
fn a_new_agent_is_asked_for_every_setting_again(cx: &mut gpui::TestAppContext) {
    let (state, mut commands) = yeti_x_state(Config::default());
    install(state, cx);
    assert_eq!(answer_every_read(drain(&mut commands), KNOBS), 5);
    cx.run_until_parked();

    let mut snapshot = openlogi_ipc::testing::snapshot();
    snapshot.status.inventory = InventoryHealth::Ready;
    snapshot.inventory = vec![yeti_x_inventory()];
    cx.update(|cx| {
        AppState::apply(cx, |state| {
            let _ = state.set_agent_link(AgentLink::Unreachable { retrying: true });
            state
                .apply_agent_snapshot(&snapshot, &AssetResolver::new(), &[])
                .events
        });
        AppState::load_current_device_reads(cx);
    });
    cx.run_until_parked();

    let turned = Knobs { gain: 20, ..KNOBS };
    assert_eq!(answer_every_read(drain(&mut commands), turned), 5);
    cx.run_until_parked();
    assert_eq!(every_load(cx), ready(turned));
}

#[gpui::test]
fn a_reading_begun_before_a_replug_is_dropped(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    reread(cx);
    let earlier = context.gain_read();

    replug(cx);
    let fresh = context.gain_read();
    answer_read(cx, fresh, 30);
    answer_read(cx, earlier, 60);

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(30))));
}

#[gpui::test]
fn a_reading_begun_before_a_choice_does_not_replace_its_answer(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    reread(cx);
    let earlier = context.gain_read();
    let write = context.choose_gain(cx, 70);
    let _ = context.answer_write(cx, write, Ok(gain(70)));

    answer_read(cx, earlier, 50);

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(70))));
}

/// The agent announces a change while a choice is unanswered. A reading
/// taken now can be from before the choice, so none is taken. The choice's
/// answer can be from before the change, so the microphone is read after it.
#[gpui::test]
fn an_announced_change_waits_for_the_unanswered_choice(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    let write = context.choose_gain(cx, 70);

    let mut changed = mic_inventory(true, false);
    changed.paired[0].settings_revision = 1;
    see(cx, changed);
    assert!(context.gain_reads().is_empty());
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(70))));

    let _ = context.answer_write(cx, write, Ok(gain(70)));
    let after = context.gain_read();
    answer_read(cx, after, 20);

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(20))));
}

/// The microphone never confirmed a refused choice. The last value it
/// reported stands in while it is read again.
#[gpui::test]
fn a_refused_choice_gives_way_to_the_microphones_last_value(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    let write = context.choose_gain(cx, 70);

    let _ = context.answer_write(cx, write, Err(WriteError::AgentUnavailable));

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(50))));
    let again = context.gain_read();
    answer_read(cx, again, 55);
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(55))));
}

/// The next frame comes before the new reading, so it can not show a choice
/// that the microphone never took.
#[gpui::test]
fn a_refusal_shows_what_the_microphone_reported_during_the_choices(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    reread(cx);
    let reading = context.gain_read();
    context.choose_gain(cx, 70);
    answer_read(cx, reading, 55);
    let newest = context.choose_gain(cx, 80);

    let next_frame = context.refuse_write(cx, newest);

    assert_eq!(next_frame, Load::Ready(Arc::new(gain(55))));
}

/// A read that gave up says nothing about the choice, whose own answer is
/// still to come.
#[gpui::test]
fn a_failed_reading_does_not_hide_an_unanswered_choice(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    reread(cx);
    let reading = context.gain_read();
    let write = context.choose_gain(cx, 70);

    let _ = reading.reply.send(Err(WriteError::AgentUnavailable));
    cx.run_until_parked();
    refuse_gain_reads(cx, &mut context.commands);
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(70))));
    let _ = context.answer_write(cx, write, Ok(gain(69)));

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(69))));
}

/// The failed reading does not take back what the microphone reported before
/// it, so that value stands in for the refused choice.
#[gpui::test]
fn a_refusal_after_a_failed_reading_shows_the_last_value(cx: &mut gpui::TestAppContext) {
    let mut context = create_test_context(cx);
    reread(cx);
    let reading = context.gain_read();
    let write = context.choose_gain(cx, 70);
    let _ = reading.reply.send(Err(WriteError::AgentUnavailable));
    cx.run_until_parked();
    refuse_gain_reads(cx, &mut context.commands);

    let next_frame = context.refuse_write(cx, write);

    assert_eq!(next_frame, Load::Ready(Arc::new(gain(50))));
    cx.run_until_parked();
    let again = context.gain_read();
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(50))));
    answer_read(cx, again, 55);
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(55))));
}

/// The microphone never reported a gain, so there is none to show for the
/// refused choice.
#[gpui::test]
fn a_refusal_with_no_reading_shows_that_the_reading_failed(cx: &mut gpui::TestAppContext) {
    let mut context = create_unread_test_context(cx);
    cx.run_until_parked();
    let first = context.gain_read();
    let write = context.choose_gain(cx, 70);
    let _ = first.reply.send(Err(WriteError::AgentUnavailable));
    cx.run_until_parked();
    refuse_gain_reads(cx, &mut context.commands);

    let next_frame = context.refuse_write(cx, write);

    assert_eq!(next_frame, Load::Failed(WriteError::AgentUnavailable));
}

/// The click on the retry line reads again. A choice made while that read
/// is unanswered still wins over it.
#[gpui::test]
fn a_retried_reading_does_not_replace_a_newer_choice(cx: &mut gpui::TestAppContext) {
    let mut context = create_unread_test_context(cx);
    refuse_gain_reads(cx, &mut context.commands);
    assert!(matches!(shown_gain(cx), Load::Failed(_)));
    let _ =
        cx.update(|cx| AppState::update(cx, |state, _| state.retry_mic_gain_read(&context.key)));
    assert_eq!(shown_gain(cx), Load::Loading);
    cx.run_until_parked();
    let retried = context.gain_read();

    let write = context.choose_gain(cx, 70);
    answer_read(cx, retried, 50);
    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(70))));
    let _ = context.answer_write(cx, write, Ok(gain(69)));

    assert_eq!(shown_gain(cx), Load::Ready(Arc::new(gain(69))));
}

/// With the client thread gone, nothing was asked of the microphone. A switch
/// that says "muted" would then hide a microphone that still listens.
#[gpui::test]
fn a_choice_that_was_never_sent_is_not_shown(cx: &mut gpui::TestAppContext) {
    let (state, mut receiver) = mic_state(true, true);
    install(state, cx);
    let _ = answer_reads(&mut receiver, (gain(50), false));
    cx.run_until_parked();
    drop(receiver);

    let _ = cx.update(|cx| AppState::update(cx, |state, _| state.commit_mic_mute(true)));

    assert_eq!(current_loads(cx).1, Load::Ready(Arc::new(false)));
    cx.run_until_parked();
    assert_ne!(current_loads(cx).1, Load::Ready(Arc::new(true)));
}
