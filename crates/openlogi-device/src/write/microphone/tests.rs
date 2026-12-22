//! How long one microphone operation may take.
//!
//! The channel reads on its own thread, so an idle runtime would move the
//! paused clock on before a reply arrives. These tests therefore never idle:
//! they poll the operation themselves and move the clock by hand.

use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;
use std::time::{Duration, Instant};

use tokio::sync::mpsc::UnboundedSender;

use super::*;
use crate::channel::scripted::{ScriptedRawHidChannel, scripted_channel};
use crate::replay::ReplayChannelHandle;

/// The feature index of `0x8370`.
const SETTINGS: u8 = 8;
/// The ping, the feature lookup and the gain read, in order.
const STEPS: [Duration; 3] = [PING_BUDGET, LOOKUP_BUDGET, REQUEST_BUDGET];
const MOMENT: Duration = Duration::from_millis(1);

#[tokio::test(start_paused = true)]
async fn a_microphone_that_answers_each_step_late_still_reports_its_gain() {
    let microphone = gain_microphone().await;
    let mut operation = std::pin::pin!(get_mic_gain_on(&microphone.shared));

    for (step, budget) in STEPS.into_iter().enumerate() {
        let request = microphone.request(step, operation.as_mut()).await;
        tokio::time::advance(budget.saturating_sub(MOMENT)).await;
        microphone.answer(&request);
    }

    assert_eq!(
        finish(operation.as_mut()).await,
        Ok(MicGain::try_new(62).unwrap())
    );
}

#[tokio::test(start_paused = true)]
async fn a_silent_step_ends_the_operation_once_its_own_budget_is_spent() {
    for silent in 0..STEPS.len() {
        let microphone = gain_microphone().await;
        let mut operation = std::pin::pin!(get_mic_gain_on(&microphone.shared));
        for step in 0..silent {
            let request = microphone.request(step, operation.as_mut()).await;
            microphone.answer(&request);
        }
        microphone.request(silent, operation.as_mut()).await;

        tokio::time::advance(STEPS[silent] + MOMENT).await;

        assert_eq!(
            poll_once(operation.as_mut()).await,
            Poll::Ready(Err(WriteError::RequestTimedOut {
                operation: HidppOperation::ReadMicGain,
            })),
            "step {silent} was left unanswered for {:?}",
            STEPS[silent]
        );
        assert_eq!(
            microphone.handle.written_reports().len(),
            silent + 1,
            "nothing follows an unanswered step"
        );
    }
}

/// A microphone at 62 % gain that answers when the test says so.
struct GainMicrophone {
    shared: SharedChannel,
    handle: ReplayChannelHandle,
    replies: UnboundedSender<Vec<u8>>,
}

async fn gain_microphone() -> GainMicrophone {
    let (raw, handle) = ScriptedRawHidChannel::with_dynamic_responder(|_| None);
    let replies = raw.incoming_sender();
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0x0ad1,
    };
    GainMicrophone {
        shared: SharedChannel::new(scripted_channel(raw).await, route),
        handle,
        replies,
    }
}

impl GainMicrophone {
    /// The request that opens `step`, once `operation` has sent it.
    async fn request<T: std::fmt::Debug>(
        &self,
        step: usize,
        mut operation: Pin<&mut impl Future<Output = T>>,
    ) -> Vec<u8> {
        let patience = Instant::now() + Duration::from_secs(5);
        while Instant::now() < patience {
            if let Poll::Ready(early) = poll_once(operation.as_mut()).await {
                panic!("ended before step {step}: {early:?}");
            }
            if let Some(request) = self.handle.written_reports().get(step) {
                return request.clone();
            }
            std::thread::sleep(MOMENT);
        }
        panic!("step {step} was never sent");
    }

    fn answer(&self, request: &[u8]) {
        let payload: &[u8] = match (request[2], request[3] >> 4) {
            (0, 1) => &[4],
            (0, 0) => &[SETTINGS],
            (SETTINGS, 2) => &[0, 1, 2, 62],
            _ => panic!("unexpected request {request:02x?}"),
        };
        let mut response = vec![0; 20];
        response[0] = 0x11;
        response[1..4].copy_from_slice(&request[1..4]);
        response[4..4 + payload.len()].copy_from_slice(payload);
        self.replies.send(response).expect("the channel is open");
    }
}

/// The result of `operation`, whose last reply is on its way.
async fn finish<T>(mut operation: Pin<&mut impl Future<Output = T>>) -> T {
    let patience = Instant::now() + Duration::from_secs(5);
    while Instant::now() < patience {
        if let Poll::Ready(result) = poll_once(operation.as_mut()).await {
            return result;
        }
        std::thread::sleep(MOMENT);
    }
    panic!("the operation never ended");
}

async fn poll_once<T>(mut operation: Pin<&mut impl Future<Output = T>>) -> Poll<T> {
    poll_fn(|cx| Poll::Ready(operation.as_mut().poll(cx))).await
}
