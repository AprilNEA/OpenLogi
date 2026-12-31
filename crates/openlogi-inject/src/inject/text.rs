//! One text worker keeps complete actions ordered and leaves input callbacks free.

use std::io;
use std::sync::LazyLock;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

struct Request {
    text: String,
    done: Sender<()>,
}

struct Worker(Sender<Request>);

impl Worker {
    fn spawn(mut type_text: impl FnMut(&str) + Send + 'static) -> io::Result<Self> {
        let (send, pending) = mpsc::channel::<Request>();
        std::thread::Builder::new()
            .name("openlogi-text".into())
            .spawn(move || {
                for request in pending {
                    if !request.text.is_empty() {
                        type_text(&request.text);
                    }
                    // Direct actions discard completion; workflows wait for it.
                    let _ = request.done.send(());
                }
            })?;
        Ok(Self(send))
    }

    fn submit(&self, text: &str) -> Option<Receiver<()>> {
        let (done, finished) = mpsc::channel();
        self.0
            .send(Request {
                text: text.to_owned(),
                done,
            })
            .map_err(|error| tracing::warn!(%error, "text worker stopped"))
            .ok()?;
        Some(finished)
    }
}

static WORKER: LazyLock<Option<Worker>> = LazyLock::new(|| {
    Worker::spawn(super::platform::type_text)
        .map_err(|error| tracing::warn!(%error, "could not start text worker"))
        .ok()
});

pub(super) fn dispatch(text: &str) {
    if let Some(worker) = WORKER.as_ref() {
        worker.submit(text);
    }
}

pub(super) fn run(text: &str) {
    if let Some(done) = WORKER.as_ref().and_then(|worker| worker.submit(text))
        && let Err(error) = done.recv()
    {
        tracing::warn!(%error, "text worker stopped before completing workflow step");
    }
}

pub(super) fn flush(timeout: Duration) -> bool {
    WORKER
        .as_ref()
        .and_then(|worker| worker.submit(""))
        .is_some_and(|done| done.recv_timeout(timeout).is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_text_neither_blocks_the_caller_nor_interleaves_the_next_text() {
        let (entered, started) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let (report, observed) = mpsc::channel();
        let worker = Worker::spawn(move |text| {
            if text == "first" {
                entered.send(()).unwrap();
                resume.recv().unwrap();
            }
            report.send(text.to_owned()).unwrap();
        })
        .unwrap();
        let first = worker.submit("first").unwrap();
        started.recv().unwrap();
        let second = worker.submit("second").unwrap();
        release.send(()).unwrap();
        first.recv().unwrap();
        second.recv().unwrap();
        assert_eq!(
            observed.into_iter().take(2).collect::<Vec<_>>(),
            ["first", "second"]
        );
    }
}
