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

/// An audio stack with one microphone, which can stop answering or take long
/// over one call.
struct FakeAudio {
    microphone: Mutex<Result<Microphone, MicrophoneError>>,
    /// Every change, in the order it reached the microphone.
    applied: Mutex<Vec<MicrophoneChange>>,
    slow_call: Mutex<Option<SlowCall>>,
}

/// A call that has begun and does not finish until it is released.
struct SlowCall {
    begun: oneshot::Sender<()>,
    released: mpsc::Receiver<()>,
}

impl FakeAudio {
    /// The longest a slow call waits. A caller that rightly waits for the
    /// call cannot release it, so then this is how long it takes.
    const LONGEST_CALL: Duration = Duration::from_millis(300);

    /// Make the next call slow. Returns when it has begun, and its release.
    fn slow_down_next_call(&self) -> (oneshot::Receiver<()>, mpsc::Sender<()>) {
        let (begun, has_begun) = oneshot::channel();
        let (release, released) = mpsc::channel();
        *self.slow_call.lock().unwrap() = Some(SlowCall { begun, released });
        (has_begun, release)
    }

    fn take_time(&self) {
        let slow_call = self.slow_call.lock().unwrap().take();
        if let Some(SlowCall { begun, released }) = slow_call {
            begun.send(()).unwrap();
            let _ = released.recv_timeout(Self::LONGEST_CALL);
        }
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

/// Wait until the slow call that reports through `begun` has begun.
async fn has_begun(begun: oneshot::Receiver<()>) {
    in_time("the start of the slow call", begun).await.unwrap();
}

fn create_test_context() -> TestContext {
    let audio = Arc::new(FakeAudio {
        microphone: Mutex::new(Ok(yeti(false))),
        applied: Mutex::default(),
        slow_call: Mutex::default(),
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
