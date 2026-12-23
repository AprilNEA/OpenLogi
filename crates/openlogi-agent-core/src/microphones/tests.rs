use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use openlogi_core::microphone::{
    GainStage, Microphone, MicrophoneChange, MicrophoneControls, MicrophoneError, MilliDecibels,
};
use openlogi_device::test_support::in_time;
use tokio::sync::oneshot;

use super::{MicrophoneBackend, Microphones};
use crate::observable::ObservableState;

fn yeti(muted: bool) -> Microphone {
    Microphone {
        id: "yeti".into(),
        vendor_id: 0x046d,
        product_id: 0x0ab7,
        name: "Yeti".into(),
        registry_model_id: Some("0ab7".into()),
        controls: MicrophoneControls {
            gain: Some(GainStage {
                level: MilliDecibels::new(0),
                min: MilliDecibels::new(-12_000),
                max: MilliDecibels::new(21_000),
            }),
            muted: Some(muted),
            ..MicrophoneControls::default()
        },
    }
}

/// How long a client waits for a request before it gives up.
const CLIENT_PATIENCE: Duration = Duration::from_secs(10);

/// An audio stack with one microphone, which can fail, or take long over one
/// call.
struct FakeAudio {
    microphone: Mutex<Result<Microphone, MicrophoneError>>,
    /// Every change, in the order it reached the microphone.
    applied: Mutex<Vec<MicrophoneChange>>,
    slow_call: Mutex<Option<SlowCall>>,
    calls: Mutex<Calls>,
}

/// How many calls the audio stack serves.
#[derive(Default)]
struct Calls {
    now: usize,
    most_at_once: usize,
}

/// A call that has begun and does not finish until it is released.
struct SlowCall {
    begun: oneshot::Sender<()>,
    released: mpsc::Receiver<()>,
    /// When the call finishes without a release. A call that hangs has none.
    longest: Option<Duration>,
}

impl FakeAudio {
    /// The longest a slow call waits. A caller that rightly waits for the
    /// call cannot release it, so then this is how long it takes.
    const LONGEST_CALL: Duration = Duration::from_millis(300);

    /// Make the next call slow. Returns when it has begun, and its release.
    fn slow_down_next_call(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        self.hold_next_call(Some(Self::LONGEST_CALL))
    }

    /// Make the next call hang until its release, like an audio server that
    /// stopped answering. Returns when it has begun, and its release.
    fn hang_next_call(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        self.hold_next_call(None)
    }

    fn hold_next_call(
        &self,
        longest: Option<Duration>,
    ) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (begun, has_begun) = oneshot::channel();
        let (release, released) = mpsc::channel();
        *self.slow_call.lock().unwrap() = Some(SlowCall {
            begun,
            released,
            longest,
        });
        (has_begun, release)
    }

    fn take_time(&self) {
        {
            let mut calls = self.calls.lock().unwrap();
            calls.now += 1;
            calls.most_at_once = calls.most_at_once.max(calls.now);
        }
        let slow_call = self.slow_call.lock().unwrap().take();
        if let Some(call) = slow_call {
            call.begun.send(()).unwrap();
            let _ = match call.longest {
                Some(longest) => call.released.recv_timeout(longest).ok(),
                None => call.released.recv().ok(),
            };
        }
        self.calls.lock().unwrap().now -= 1;
    }
}

impl MicrophoneBackend for FakeAudio {
    fn microphones(&self) -> Result<Vec<Microphone>, MicrophoneError> {
        let read = self.microphone.lock().unwrap().clone();
        self.take_time();
        read.map(|microphone| vec![microphone])
    }

    fn apply(&self, _: &str, change: MicrophoneChange) -> Result<Microphone, MicrophoneError> {
        self.take_time();
        self.applied.lock().unwrap().push(change);
        let mut answer = self.microphone.lock().unwrap();
        let microphone = answer.as_mut().map_err(|error| *error)?;
        microphone.controls.apply(change)?;
        Ok(microphone.clone())
    }
}

/// A microphone that is connected, listed and not muted.
struct TestContext {
    audio: Arc<FakeAudio>,
    observable: Arc<ObservableState>,
    microphones: Microphones,
}

impl TestContext {
    /// Write `change` and wait for the answer.
    async fn write(&self, change: MicrophoneChange) -> Result<Microphone, MicrophoneError> {
        let write = self.microphones.apply("yeti".into(), change);
        in_time("the answer to a microphone write", write).await
    }
}

/// What `answer` is once a client has waited [`CLIENT_PATIENCE`] for it, or
/// `None` when it still waits. No real time passes.
async fn when_the_client_gives_up<T>(answer: impl Future<Output = T>) -> Option<T> {
    let mut answer = std::pin::pin!(answer);
    tokio::time::pause();
    let mut answered = futures_lite::future::poll_once(&mut answer).await;
    if answered.is_none() {
        tokio::time::advance(CLIENT_PATIENCE).await;
        answered = futures_lite::future::poll_once(&mut answer).await;
    }
    tokio::time::resume();
    answered
}

/// Wait until the slow call that reports through `begun` has begun.
async fn has_begun(begun: oneshot::Receiver<()>) {
    in_time("the start of the slow call", begun).await.unwrap();
}

fn create_test_context() -> TestContext {
    let audio = Arc::new(FakeAudio {
        microphone: Mutex::new(Ok(yeti(false))),
        applied: Mutex::default(),
        slow_call: Mutex::default(),
        calls: Mutex::default(),
    });
    let observable = Arc::new(ObservableState::new("test".into()));
    observable.set_microphones(vec![yeti(false)]);
    let microphones = Microphones::over(Arc::clone(&audio) as _, Arc::clone(&observable));
    TestContext {
        audio,
        observable,
        microphones,
    }
}

#[tokio::test]
async fn a_write_publishes_what_the_microphone_read_back() {
    let context = create_test_context();

    let written = context.write(MicrophoneChange::Muted(true)).await;

    assert_eq!(written, Ok(yeti(true)));
    assert_eq!(context.observable.snapshot().microphones, [yeti(true)]);
}

/// Two quick choices of one control: the slower first write must not land on
/// the microphone, or in the snapshot, after the second.
#[tokio::test]
async fn a_slow_write_does_not_replace_a_later_one() {
    let context = create_test_context();
    let (begun, release) = context.audio.slow_down_next_call();
    let microphones = context.microphones.clone();
    let first = tokio::spawn(async move {
        microphones
            .apply("yeti".into(), MicrophoneChange::Muted(true))
            .await
    });
    has_begun(begun).await;

    let second = context.write(MicrophoneChange::Muted(false)).await;
    let _ = release.send(());
    let first = in_time("the first write's answer", first).await.unwrap();

    assert_eq!(
        *context.audio.applied.lock().unwrap(),
        [
            MicrophoneChange::Muted(true),
            MicrophoneChange::Muted(false)
        ]
    );
    assert_eq!((first, second), (Ok(yeti(true)), Ok(yeti(false))));
    assert_eq!(context.observable.snapshot().microphones, [yeti(false)]);
}

/// The IPC server starts the requests in order and then runs them side by
/// side, so the place in the queue must be taken at the start.
#[tokio::test]
async fn waiting_writes_land_in_the_order_they_started() {
    let context = create_test_context();
    let (_begun, release) = context.audio.slow_down_next_call();
    let gains =
        [1_000, 2_000, 3_000].map(|level| MicrophoneChange::Gain(MilliDecibels::new(level)));
    let [mut first, mut second, mut third] =
        gains.map(|gain| Box::pin(context.microphones.apply("yeti".into(), gain)));
    for started in [&mut first, &mut second, &mut third] {
        assert_eq!(futures_lite::future::poll_once(started).await, None);
    }
    release.send(()).unwrap();

    let answers = async { tokio::join!(third, second, first) };
    let _ = in_time("the answers to the waiting writes", answers).await;

    assert_eq!(*context.audio.applied.lock().unwrap(), gains);
}

/// A client can hang up, or stop waiting, while its write is under way. The
/// audio stack still finishes that write, so a later one waits for it.
#[tokio::test]
async fn an_abandoned_write_still_lands_before_a_later_one() {
    let context = create_test_context();
    let (begun, release) = context.audio.slow_down_next_call();
    let microphones = context.microphones.clone();
    let abandoned = tokio::spawn(async move {
        microphones
            .apply("yeti".into(), MicrophoneChange::Muted(true))
            .await
    });
    has_begun(begun).await;
    abandoned.abort();

    let later = context.write(MicrophoneChange::Muted(false)).await;
    let _ = release.send(());

    assert_eq!(
        *context.audio.applied.lock().unwrap(),
        [
            MicrophoneChange::Muted(true),
            MicrophoneChange::Muted(false)
        ]
    );
    assert_eq!(later, Ok(yeti(false)));
    assert_eq!(context.observable.snapshot().microphones, [yeti(false)]);
}

/// A poll that read the microphones before a write must not publish that
/// older reading over the write's result.
#[tokio::test]
async fn a_poll_does_not_publish_a_reading_older_than_a_write() {
    let context = create_test_context();
    let (begun, release) = context.audio.slow_down_next_call();
    let microphones = context.microphones.clone();
    let poll = tokio::spawn(async move { microphones.refresh().await });
    has_begun(begun).await;

    let written = context.write(MicrophoneChange::Muted(true)).await;
    let _ = release.send(());
    in_time("the poll's end", poll).await.unwrap().unwrap();

    assert_eq!(written, Ok(yeti(true)));
    assert_eq!(context.observable.snapshot().microphones, [yeti(true)]);
}

#[tokio::test]
async fn a_failed_read_keeps_the_last_list() {
    let context = create_test_context();
    *context.audio.microphone.lock().unwrap() = Err(MicrophoneError::Rejected(-1));

    let failed = in_time("the poll's end", context.microphones.refresh()).await;

    assert_eq!(failed, Err(MicrophoneError::Rejected(-1)));
    assert_eq!(context.observable.snapshot().microphones, [yeti(false)]);
}

/// The host's audio call cannot be interrupted, so nothing but its own end
/// frees the microphones. Every caller must still get an answer.
#[tokio::test]
async fn an_audio_stack_that_never_answers_fails_every_caller_in_time() {
    let context = create_test_context();
    let (_begun, _release) = context.audio.hang_next_call();
    let mute = MicrophoneChange::Muted(true);

    let hung = when_the_client_gives_up(context.microphones.apply("yeti".into(), mute)).await;
    let queued = when_the_client_gives_up(context.microphones.apply("yeti".into(), mute)).await;
    let poll = when_the_client_gives_up(context.microphones.refresh()).await;

    assert_eq!(hung, Some(Err(MicrophoneError::NotAnswering)));
    assert_eq!(queued, Some(Err(MicrophoneError::NotAnswering)));
    assert_eq!(poll, Some(Err(MicrophoneError::NotAnswering)));
    assert_eq!(context.observable.snapshot().microphones, [yeti(false)]);
}

/// The hung write can still reach the microphone, so the next one waits for
/// it. A write that failed while it waited must not come after them.
#[tokio::test]
async fn writes_land_again_once_a_hung_write_ends() {
    let context = create_test_context();
    let (_begun, release) = context.audio.hang_next_call();
    let hung = MicrophoneChange::Muted(true);
    let expired = MicrophoneChange::Gain(MilliDecibels::new(1_000));
    let later = MicrophoneChange::Muted(false);
    for change in [hung, expired] {
        let write = context.microphones.apply("yeti".into(), change);
        let failed = when_the_client_gives_up(write).await;
        assert_eq!(failed, Some(Err(MicrophoneError::NotAnswering)));
    }

    release.send(()).unwrap();
    let written = context.write(later).await;

    assert_eq!(written, Ok(yeti(false)));
    assert_eq!(*context.audio.applied.lock().unwrap(), [hung, later]);
    assert_eq!(context.audio.calls.lock().unwrap().most_at_once, 1);
    assert_eq!(context.observable.snapshot().microphones, [yeti(false)]);
}

/// What a hung poll read can be long out of date when the poll ends.
#[tokio::test]
async fn a_poll_that_ends_too_late_publishes_nothing() {
    let context = create_test_context();
    *context.audio.microphone.lock().unwrap() = Ok(yeti(true));
    let (begun, release) = context.audio.hang_next_call();
    let mut poll = Box::pin(context.microphones.refresh());
    assert_eq!(futures_lite::future::poll_once(&mut poll).await, None);
    has_begun(begun).await;
    let failed = when_the_client_gives_up(poll).await;
    assert_eq!(failed, Some(Err(MicrophoneError::NotAnswering)));
    *context.audio.microphone.lock().unwrap() = Err(MicrophoneError::Rejected(-1));

    release.send(()).unwrap();
    // This one gets its turn when the late poll has ended.
    let next = in_time("the next poll's end", context.microphones.refresh()).await;

    assert_eq!(next, Err(MicrophoneError::Rejected(-1)));
    assert_eq!(context.observable.snapshot().microphones, [yeti(false)]);
}

/// The wait for the turn and the call itself both count against the client.
#[tokio::test]
async fn a_write_that_waits_and_then_hangs_fails_in_time() {
    const WAITED: Duration = Duration::from_secs(3);
    let context = create_test_context();
    let (begun, release) = context.audio.hang_next_call();
    let first = MicrophoneChange::Muted(true);
    let second = MicrophoneChange::Muted(false);
    let mut first = Box::pin(context.microphones.apply("yeti".into(), first));
    let mut second = Box::pin(context.microphones.apply("yeti".into(), second));
    assert_eq!(futures_lite::future::poll_once(&mut first).await, None);
    has_begun(begun).await;
    let (begun, _release) = context.audio.hang_next_call();
    assert_eq!(futures_lite::future::poll_once(&mut second).await, None);

    tokio::time::pause();
    tokio::time::advance(WAITED).await;
    tokio::time::resume();
    release.send(()).unwrap();
    let first = in_time("the first write's answer", first).await;
    tokio::select! {
        answer = &mut second => panic!("the second write answered {answer:?} at once"),
        () = has_begun(begun) => {}
    }
    tokio::time::pause();
    tokio::time::advance(CLIENT_PATIENCE.checked_sub(WAITED).unwrap()).await;
    let second = futures_lite::future::poll_once(&mut second).await;

    assert_eq!(first, Ok(yeti(true)));
    assert_eq!(second, Some(Err(MicrophoneError::NotAnswering)));
}

/// The agent must be able to exit while the audio stack hangs.
#[test]
fn a_hung_call_does_not_keep_the_runtime_from_shutting_down() {
    let context = create_test_context();
    let (begun, _release) = context.audio.hang_next_call();
    let microphones = context.microphones.clone();
    let (report, stopped) = mpsc::channel();

    openlogi_core::worker::spawn("test-runtime", move |runtime| {
        runtime.block_on(async {
            tokio::select! {
                read = microphones.refresh() => panic!("the poll answered {read:?}"),
                () = has_begun(begun) => {}
            }
        });
        drop(runtime);
        report.send(()).unwrap();
    })
    .unwrap();

    stopped
        .recv_timeout(CLIENT_PATIENCE)
        .expect("the runtime did not shut down while the audio stack hung");
}
