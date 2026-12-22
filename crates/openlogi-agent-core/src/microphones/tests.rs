use std::sync::{Arc, Mutex};

use openlogi_core::microphone::{
    Microphone, MicrophoneChange, MicrophoneControls, MicrophoneError,
};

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
            muted: Some(muted),
            ..MicrophoneControls::default()
        },
    }
}

/// An audio stack with one microphone, which can stop answering.
struct FakeAudio {
    microphone: Mutex<Result<Microphone, MicrophoneError>>,
}

impl MicrophoneBackend for FakeAudio {
    fn microphones(&self) -> Result<Vec<Microphone>, MicrophoneError> {
        self.microphone
            .lock()
            .unwrap()
            .clone()
            .map(|microphone| vec![microphone])
    }

    fn apply(&self, _: &str, change: MicrophoneChange) -> Result<Microphone, MicrophoneError> {
        let mut answer = self.microphone.lock().unwrap();
        let microphone = answer.as_mut().map_err(|error| *error)?;
        microphone.controls.apply(change)?;
        Ok(microphone.clone())
    }
}

struct TestContext {
    audio: Arc<FakeAudio>,
    observable: Arc<ObservableState>,
    microphones: Microphones,
}

fn create_test_context() -> TestContext {
    let audio = Arc::new(FakeAudio {
        microphone: Mutex::new(Ok(yeti(false))),
    });
    let observable = Arc::new(ObservableState::new("test".into()));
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
    context.microphones.refresh().unwrap();

    let written = context
        .microphones
        .apply("yeti".into(), MicrophoneChange::Muted(true))
        .await;

    assert_eq!(written, Ok(yeti(true)));
    assert_eq!(context.observable.snapshot().microphones, [yeti(true)]);
}

#[test]
fn a_failed_read_keeps_the_last_list() {
    let context = create_test_context();
    context.microphones.refresh().unwrap();
    *context.audio.microphone.lock().unwrap() = Err(MicrophoneError::Rejected(-1));

    let failed = context.microphones.refresh();

    assert_eq!(failed, Err(MicrophoneError::Rejected(-1)));
    assert_eq!(context.observable.snapshot().microphones, [yeti(false)]);
}
