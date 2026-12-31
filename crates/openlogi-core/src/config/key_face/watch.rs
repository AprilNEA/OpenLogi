//! Keeping the versions of the pictures on keys current, whatever their file
//! systems do.

use std::collections::{BTreeSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::warn;

use super::PictureRevisions;

/// Reads the version of one picture. May block for as long as its share is
/// gone.
type Read = dyn Fn(PathBuf) -> PictureRevisions + Send + Sync;

/// Follows the versions of the pictures on keys, for a caller that polls once
/// a second.
///
/// A picture may sit on a mounted share that stopped answering, where looking
/// the file up blocks for as long as the share is gone. Such a lookup keeps
/// the thread it runs on, and the next poll gives the pictures behind it
/// another one. A picture is never looked up twice at once, so at most one
/// thread per picture hangs.
pub struct PictureWatch {
    read: Arc<Read>,
    known: PictureRevisions,
    /// Pictures waiting for a lookup, the longest waiting first.
    waiting: Arc<Mutex<VecDeque<PathBuf>>>,
    /// Pictures waiting or being looked up.
    pending: BTreeSet<PathBuf>,
    done: Sender<PictureRevisions>,
    results: Receiver<PictureRevisions>,
}

impl Default for PictureWatch {
    fn default() -> Self {
        Self::read_with(|path| PictureRevisions::read([path]))
    }
}

impl PictureWatch {
    fn read_with(read: impl Fn(PathBuf) -> PictureRevisions + Send + Sync + 'static) -> Self {
        let (done, results) = channel();
        Self {
            read: Arc::new(read),
            known: PictureRevisions::default(),
            waiting: Arc::default(),
            pending: BTreeSet::new(),
            done,
            results,
        }
    }

    /// The versions of `paths` read so far, and start reading them again.
    /// Touches no file itself, so it never blocks: what it starts shows in a
    /// later poll. A picture whose lookup hangs keeps the version last read.
    pub fn poll(&mut self, paths: &BTreeSet<PathBuf>) -> &PictureRevisions {
        for read in self.results.try_iter() {
            for (path, revision) in read.0 {
                self.pending.remove(&path);
                self.known.0.insert(path, revision);
            }
        }
        self.known.0.retain(|path, _| paths.contains(path));

        let mut waiting = lock(&self.waiting);
        waiting.retain(|path| {
            let wanted = paths.contains(path);
            if !wanted {
                self.pending.remove(path);
            }
            wanted
        });
        for path in paths {
            if self.pending.insert(path.clone()) {
                waiting.push_back(path.clone());
            }
        }
        let idle = waiting.is_empty();
        drop(waiting);
        if !idle {
            self.start_reader();
        }
        &self.known
    }

    /// Look up the waiting pictures on a thread of its own rather than a
    /// runtime's pool, which a lookup that hangs would keep from shutting
    /// down.
    fn start_reader(&self) {
        let (read, waiting) = (Arc::clone(&self.read), Arc::clone(&self.waiting));
        let done = self.done.clone();
        let started = std::thread::Builder::new()
            .name("openlogi-picture-watch".into())
            .spawn(move || {
                loop {
                    let Some(path) = lock(&waiting).pop_front() else {
                        break;
                    };
                    if done.send(read(path)).is_err() {
                        break;
                    }
                }
            });
        if let Err(error) = started {
            warn!(%error, "no thread to check the key pictures — trying again at the next poll");
        }
    }
}

fn lock(waiting: &Mutex<VecDeque<PathBuf>>) -> MutexGuard<'_, VecDeque<PathBuf>> {
    waiting.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::time::{Duration, Instant};

    use super::*;

    /// Poll until `reached`, or fail naming `what` never came.
    fn poll_until(
        watch: &mut PictureWatch,
        paths: &BTreeSet<PathBuf>,
        what: &str,
        reached: impl Fn(&PictureRevisions) -> bool,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !reached(watch.poll(paths)) {
            assert!(Instant::now() < deadline, "{what} within 5 s");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lookups of `share/…` hang until the sender is dropped and are reported
    /// on the receiver; the others look at the file.
    fn with_a_stalled_share() -> (Sender<()>, Receiver<PathBuf>, PictureWatch) {
        let (answer, answered) = channel::<()>();
        let (begun, hanging) = channel();
        let answered = Mutex::new(answered);
        let watch = PictureWatch::read_with(move |path| {
            if path.starts_with("share") {
                let _ = begun.send(path.clone());
                let _ = answered
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recv();
            }
            PictureRevisions::read([path])
        });
        (answer, hanging, watch)
    }

    fn local_picture() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("key.png");
        std::fs::write(&path, b"first").expect("picture written");
        (dir, path)
    }

    /// Pictures on a share that stopped answering are looked up first and
    /// never finish; a local one behind them is still read, and read again
    /// once its file is replaced.
    #[test]
    fn stalled_picture_revision_does_not_delay_other_pictures() {
        let (_answer, _hanging, mut watch) = with_a_stalled_share();
        let (_dir, local) = local_picture();
        let share = (0..6).map(|key| PathBuf::from(format!("share/{key}.png")));
        let mut paths: BTreeSet<PathBuf> = share.collect();
        watch.poll(&paths);
        // Joins the queue behind all of them.
        paths.insert(local.clone());

        poll_until(&mut watch, &paths, "the local picture is read", |read| {
            read.revision(&local).is_some()
        });
        let first = watch.poll(&paths).clone();

        std::fs::write(&local, b"replaced, and longer").expect("picture replaced");
        poll_until(&mut watch, &paths, "the replaced picture is seen", |read| {
            first.changed(read).eq([local.as_path()])
        });
    }

    /// However often it is polled, a picture that hangs is looked up once, and
    /// again after its share answered.
    #[test]
    fn a_hanging_picture_is_looked_up_once_until_it_answers() {
        let (answer, hanging, mut watch) = with_a_stalled_share();
        let (_dir, local) = local_picture();
        let logo = Path::new("share/logo.png");
        let paths = BTreeSet::from([logo.to_owned(), local.clone()]);

        poll_until(&mut watch, &paths, "the local picture is read", |read| {
            read.revision(&local).is_some()
        });
        for _ in 0..20 {
            watch.poll(&paths);
            std::thread::sleep(Duration::from_millis(2));
        }
        let wait = Duration::from_secs(5);
        assert_eq!(hanging.recv_timeout(wait).as_deref(), Ok(logo));
        assert!(hanging.try_recv().is_err(), "looked up again while hanging");

        drop(answer);
        poll_until(
            &mut watch,
            &paths,
            "the share's answer is taken in",
            |read| read.0.contains_key(logo),
        );
        assert_eq!(hanging.recv_timeout(wait).as_deref(), Ok(logo));
    }

    /// A picture no key shows any more has no version left, so it counts as
    /// changed when a key shows it again.
    #[test]
    fn a_picture_taken_off_the_keys_is_forgotten() {
        let (_dir, local) = local_picture();
        let mut watch = PictureWatch::default();
        let paths = BTreeSet::from([local.clone()]);
        poll_until(&mut watch, &paths, "the picture is read", |read| {
            read.revision(&local).is_some()
        });
        assert_eq!(*watch.poll(&BTreeSet::new()), PictureRevisions::default());
    }
}
