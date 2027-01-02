//! Keeping the versions of the pictures on keys current, whatever their file
//! systems do.

use std::collections::BTreeSet;
use std::collections::btree_map::{BTreeMap, Entry};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::warn;

use super::{FileRevision, PictureRevisions};

/// The version a lookup found, `None` for a file that cannot be read.
type Version = Option<FileRevision>;

/// Reads the version of one picture. May block for as long as its share is
/// gone.
type Read = dyn Fn(&Path) -> Version + Send + Sync;

/// How far the lookup of one picture is. `last` is the version the lookup
/// before it found, which stays the picture's version until this one ends;
/// `None` before the first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LookupState {
    /// Waits for a thread; the lowest `turn` is looked up first.
    Queued { turn: u64, last: Option<Version> },
    /// A thread is looking it up, for as long as its share is gone.
    Reading { last: Option<Version> },
    /// Looked up, and not queued again yet.
    Known(Version),
}

impl LookupState {
    fn version(self) -> Option<Version> {
        match self {
            Self::Queued { last, .. } | Self::Reading { last } => last,
            Self::Known(version) => Some(version),
        }
    }
}

/// The lookup of every picture on the keys, and of those taken off them
/// while they were being read.
#[derive(Debug, Default)]
struct Lookups {
    states: BTreeMap<PathBuf, LookupState>,
    next_turn: u64,
}

impl Lookups {
    /// Look `path` up again once those queued before it had their turn.
    /// `false`, changing nothing, for one that is queued or being read.
    fn queue(&mut self, path: &Path) -> bool {
        let turn = self.next_turn;
        match self.states.entry(path.to_owned()) {
            Entry::Vacant(new) => {
                new.insert(LookupState::Queued { turn, last: None });
            }
            Entry::Occupied(mut known) => {
                let LookupState::Known(version) = *known.get() else {
                    return false;
                };
                known.insert(LookupState::Queued {
                    turn,
                    last: Some(version),
                });
            }
        }
        self.next_turn += 1;
        true
    }

    /// The picture queued longest, which is being read from now on.
    fn start_next(&mut self) -> Option<PathBuf> {
        let (_, path, state, last) = self
            .states
            .iter_mut()
            .filter_map(|(path, state)| match *state {
                LookupState::Queued { turn, last } => Some((turn, path, state, last)),
                LookupState::Reading { .. } | LookupState::Known(_) => None,
            })
            .min_by_key(|(turn, ..)| *turn)?;
        *state = LookupState::Reading { last };
        Some(path.clone())
    }

    /// The lookup of `path` found `version`. `false`, changing nothing, for a
    /// picture that is not being read.
    fn finish(&mut self, path: &Path, version: Version) -> bool {
        match self.states.get_mut(path) {
            Some(state @ LookupState::Reading { .. }) => {
                *state = LookupState::Known(version);
                true
            }
            Some(LookupState::Queued { .. } | LookupState::Known(_)) | None => false,
        }
    }

    /// Forget the versions of the pictures not in `paths`. A read under way
    /// cannot be called off, so it stays, and is not started twice.
    fn keep_only(&mut self, paths: &BTreeSet<PathBuf>) {
        self.states.retain(|path, state| {
            if paths.contains(path) {
                return true;
            }
            if let LookupState::Reading { last } = state {
                *last = None;
                return true;
            }
            false
        });
    }

    fn is_queued(&self) -> bool {
        let mut states = self.states.values();
        states.any(|state| matches!(state, LookupState::Queued { .. }))
    }

    fn versions(&self) -> PictureRevisions {
        let states = self.states.iter();
        PictureRevisions(
            states
                .filter_map(|(path, state)| Some((path.clone(), state.version()?)))
                .collect(),
        )
    }
}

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
    /// Shared with the threads looking pictures up, which end once it is gone.
    lookups: Arc<Mutex<Lookups>>,
}

impl Default for PictureWatch {
    fn default() -> Self {
        Self::read_with(|path| PictureRevisions::read([path.to_owned()]).revision(path))
    }
}

impl PictureWatch {
    fn read_with(read: impl Fn(&Path) -> Version + Send + Sync + 'static) -> Self {
        Self {
            read: Arc::new(read),
            lookups: Arc::default(),
        }
    }

    /// The versions of `paths` read so far, and start reading them again.
    /// Touches no file itself, so it never blocks: what it starts shows in a
    /// later poll. A picture whose lookup hangs keeps the version last read.
    pub fn poll(&mut self, paths: &BTreeSet<PathBuf>) -> PictureRevisions {
        let mut lookups = lock(&self.lookups);
        lookups.keep_only(paths);
        let versions = lookups.versions();
        for path in paths {
            lookups.queue(path);
        }
        let queued = lookups.is_queued();
        drop(lookups);
        if queued {
            self.start_reader();
        }
        versions
    }

    /// Look up the queued pictures on a thread of its own rather than a
    /// runtime's pool, which a lookup that hangs would keep from shutting
    /// down.
    fn start_reader(&self) {
        let (read, lookups) = (Arc::clone(&self.read), Arc::downgrade(&self.lookups));
        let started = std::thread::Builder::new()
            .name("openlogi-picture-watch".into())
            .spawn(move || {
                while let Some(path) = lookups
                    .upgrade()
                    .and_then(|lookups| lock(&lookups).start_next())
                {
                    // Holds no lock and no watch while it may hang.
                    let version = read(&path);
                    let Some(lookups) = lookups.upgrade() else {
                        break;
                    };
                    lock(&lookups).finish(&path, version);
                }
            });
        if let Err(error) = started {
            warn!(%error, "no thread to check the key pictures — trying again at the next poll");
        }
    }
}

fn lock(lookups: &Mutex<Lookups>) -> MutexGuard<'_, Lookups> {
    lookups.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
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
        while !reached(&watch.poll(paths)) {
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
                let _ = begun.send(path.to_owned());
                let _ = answered
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .recv();
            }
            PictureRevisions::read([path.to_owned()]).revision(path)
        });
        (answer, hanging, watch)
    }

    /// Only the steps one lookup takes are possible: a picture is not queued
    /// twice, nor while it is read, no read ends that did not start, and the
    /// version last found stays until the next one is.
    #[test]
    fn picture_lookups_refuse_steps_out_of_order() {
        let version = |len| {
            Some(FileRevision {
                modified: None,
                len,
            })
        };
        let (logo, other) = (Path::new("logo.png"), Path::new("other.png"));
        let known = |lookups: &Lookups| lookups.versions().revision(logo);
        let mut lookups = Lookups::default();

        assert!(!lookups.finish(logo, version(1)), "never queued");
        assert_eq!(lookups.start_next(), None);

        assert!(lookups.queue(logo));
        assert!(!lookups.queue(logo), "already queued");
        assert!(!lookups.finish(logo, version(1)), "queued, not being read");
        assert!(lookups.queue(other));

        assert_eq!(lookups.start_next().as_deref(), Some(logo), "queued first");
        assert!(!lookups.queue(logo), "being read");
        assert_eq!(lookups.start_next().as_deref(), Some(other));
        assert_eq!(lookups.start_next(), None, "both are being read");
        assert_eq!(known(&lookups), None);

        assert!(lookups.finish(logo, version(1)));
        assert!(!lookups.finish(logo, version(2)), "that read ended");
        assert_eq!(known(&lookups), version(1));

        assert!(lookups.queue(logo));
        assert_eq!(known(&lookups), version(1), "kept while queued");
        assert_eq!(lookups.start_next().as_deref(), Some(logo));
        assert_eq!(known(&lookups), version(1), "kept while read");
        assert!(lookups.finish(logo, version(2)));
        assert_eq!(known(&lookups), version(2));
    }

    /// Taken off the keys while it is read, a picture has no version left, and
    /// back on them it waits for that same read.
    #[test]
    fn a_picture_taken_off_the_keys_while_read_is_not_read_twice() {
        let logo = Path::new("logo.png");
        let mut lookups = Lookups::default();
        assert!(lookups.queue(logo));
        assert_eq!(lookups.start_next().as_deref(), Some(logo));
        assert!(lookups.finish(logo, None));
        assert!(lookups.queue(logo));
        assert_eq!(lookups.start_next().as_deref(), Some(logo));
        assert_ne!(lookups.versions(), PictureRevisions::default());

        lookups.keep_only(&BTreeSet::new());
        assert_eq!(lookups.versions(), PictureRevisions::default());
        assert!(!lookups.queue(logo), "still being read");
        assert!(lookups.finish(logo, None));
        assert!(lookups.queue(logo));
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
        let first = watch.poll(&paths);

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
        assert_eq!(watch.poll(&BTreeSet::new()), PictureRevisions::default());
    }
}
