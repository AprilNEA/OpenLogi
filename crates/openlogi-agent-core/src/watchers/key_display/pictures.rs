//! The pictures on key faces, read off the display manager's thread.
//!
//! A picture may sit on a mounted share that stopped answering, where even
//! looking the file up blocks for as long as the share is gone. So each one is
//! read on a thread of its own, and a key whose picture is not there yet shows
//! the rest of its face until it is.

use std::collections::HashSet;
use std::collections::hash_map::{Entry, HashMap};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;
use tokio::time::Instant;
use tracing::warn;

use super::KeyDisplaySpec;
use super::render::{KeyFace, KeyPicture, PictureLayer, StyledFace, read_picture};

/// How long the panel waits for pictures it has not read yet. A local file is
/// there well within it, so its key is not first drawn without the picture.
const PATIENCE: Duration = Duration::from_millis(500);

/// The most pictures read at once: decoding one may take 128 MiB. While that
/// many hang, further pictures wait and their keys show the rest of the face.
const MAX_READS: usize = 4;

/// The most pictures kept, at about 55 KiB each. Beyond it, only those the
/// panels want now stay.
const MAX_PICTURES: usize = 128;

/// A picture at the size of one key.
type Wanted = (KeyPicture, u16);

/// Reads a picture; `None` when it cannot be read or decoded.
type Read = dyn Fn(&Path, u16) -> Option<PictureLayer> + Send + Sync;

/// How far the read of a picture is.
enum PictureState {
    Reading,
    /// Could not be read or decoded.
    Unavailable,
    Ready(Arc<PictureLayer>),
}

/// Every picture whose read was started; the others are unread.
#[derive(Default)]
struct PictureStates(HashMap<Wanted, PictureState>);

impl PictureStates {
    /// An unread picture is being read from now on. `false` for one that is
    /// already read or being read.
    fn start(&mut self, picture: Wanted) -> bool {
        match self.0.entry(picture) {
            Entry::Vacant(unread) => {
                unread.insert(PictureState::Reading);
                true
            }
            Entry::Occupied(_) => false,
        }
    }

    /// The read of `picture` ended with `layer`. `false`, changing nothing,
    /// for a picture that is not being read.
    fn finish(&mut self, picture: &Wanted, layer: Option<PictureLayer>) -> bool {
        match self.0.get_mut(picture) {
            Some(state @ PictureState::Reading) => {
                *state = layer.map_or(PictureState::Unavailable, |layer| {
                    PictureState::Ready(Arc::new(layer))
                });
                true
            }
            Some(PictureState::Unavailable | PictureState::Ready(_)) | None => false,
        }
    }

    fn is_unread(&self, picture: &Wanted) -> bool {
        !self.0.contains_key(picture)
    }

    fn is_reading(&self, picture: &Wanted) -> bool {
        matches!(self.0.get(picture), Some(PictureState::Reading))
    }

    /// How many pictures are being read.
    fn reading(&self) -> usize {
        let states = self.0.values();
        states
            .filter(|state| matches!(state, PictureState::Reading))
            .count()
    }

    fn ready(&self, picture: &Wanted) -> Option<&Arc<PictureLayer>> {
        match self.0.get(picture)? {
            PictureState::Ready(layer) => Some(layer),
            PictureState::Reading | PictureState::Unavailable => None,
        }
    }

    /// An unreadable picture no key wants any more is read again when one
    /// does: the share it is on may have come back. A read under way is not
    /// started twice, so it stays.
    fn forget_unwanted(&mut self, wanted: &HashSet<Wanted>) {
        let full = self.0.len() - self.reading() > MAX_PICTURES;
        self.0.retain(|picture, state| match state {
            PictureState::Reading => true,
            PictureState::Unavailable => wanted.contains(picture),
            PictureState::Ready(_) => !full || wanted.contains(picture),
        });
    }
}

pub(super) struct Pictures {
    read: Arc<Read>,
    states: PictureStates,
    done: mpsc::UnboundedSender<(Wanted, Option<PictureLayer>)>,
    results: mpsc::UnboundedReceiver<(Wanted, Option<PictureLayer>)>,
}

impl Default for Pictures {
    fn default() -> Self {
        Self::read_with(read_picture)
    }
}

impl Pictures {
    pub(super) fn read_with(
        read: impl Fn(&Path, u16) -> Option<PictureLayer> + Send + Sync + 'static,
    ) -> Self {
        let (done, results) = mpsc::unbounded_channel();
        Self {
            read: Arc::new(read),
            states: PictureStates::default(),
            done,
            results,
        }
    }

    /// `specs` with the faces that can be drawn now: one whose picture is
    /// unreadable or still being read comes without it. Waits at most
    /// [`PATIENCE`], and only for reads it started itself, so a picture that
    /// hangs delays the panel once.
    pub(super) async fn drawable(&mut self, specs: &[KeyDisplaySpec]) -> Vec<KeyDisplaySpec> {
        let wanted: HashSet<Wanted> = specs
            .iter()
            .flat_map(|spec| {
                let size = spec.display.key_size;
                let pictures = spec.faces.values().filter_map(KeyFace::picture);
                pictures.map(move |picture| (picture.clone(), size))
            })
            .collect();
        self.states.forget_unwanted(&wanted);

        let deadline = Instant::now() + PATIENCE;
        let mut awaited = self.start_reads(&wanted);
        while awaited
            .iter()
            .any(|picture| self.states.is_reading(picture))
        {
            if tokio::time::timeout_at(deadline, self.arrived())
                .await
                .is_err()
            {
                break;
            }
            awaited.extend(self.start_reads(&wanted));
        }

        specs
            .iter()
            .map(|spec| {
                let mut spec = spec.clone();
                for face in spec.faces.values_mut() {
                    if face.picture().is_some() && self.layer(face, spec.display.key_size).is_none()
                    {
                        *face = face.without_picture();
                    }
                }
                spec
            })
            .collect()
    }

    /// Ends when a picture being read is finished, readable or not.
    pub(super) async fn arrived(&mut self) {
        // Never `None`: `self` holds a sender.
        if let Some((wanted, layer)) = self.results.recv().await {
            self.states.finish(&wanted, layer);
        }
    }

    /// The picture `face` is drawn over, once it has been read.
    pub(super) fn layer(&self, face: &KeyFace, size: u16) -> Option<Arc<PictureLayer>> {
        let picture = face.picture()?;
        self.states.ready(&(picture.clone(), size)).cloned()
    }

    /// Start reading the `wanted` pictures nobody has read yet, up to
    /// [`MAX_READS`] at once, and return those started.
    fn start_reads(&mut self, wanted: &HashSet<Wanted>) -> HashSet<Wanted> {
        let room = MAX_READS.saturating_sub(self.states.reading());
        let started: HashSet<Wanted> = wanted
            .iter()
            .filter(|picture| self.states.is_unread(picture))
            .take(room)
            .cloned()
            .collect();
        for picture in &started {
            self.start_read(picture.clone());
        }
        started
    }

    /// A thread of its own rather than the runtime's blocking pool: dropping
    /// a runtime waits for its blocking tasks, so a hanging read would keep
    /// the watcher from stopping.
    fn start_read(&mut self, picture: Wanted) {
        if !self.states.start(picture.clone()) {
            return;
        }
        let (read, done) = (Arc::clone(&self.read), self.done.clone());
        let unread = picture.clone();
        let started = std::thread::Builder::new()
            .name("openlogi-key-picture".into())
            .spawn(move || {
                let layer = read(picture.0.path(), picture.1);
                // The watcher may have stopped meanwhile.
                let _ = done.send((picture, layer));
            });
        if let Err(error) = started {
            warn!(%error, "no thread to read a key picture — drawn without it");
            let _ = self.done.send((unread, None));
        }
    }
}

impl KeyFace {
    fn picture(&self) -> Option<&KeyPicture> {
        match self {
            Self::Blank | Self::Icon(_) => None,
            Self::Styled(face) => face.image.as_ref(),
        }
    }

    fn without_picture(&self) -> Self {
        match self {
            Self::Blank | Self::Icon(_) => self.clone(),
            Self::Styled(face) => Self::Styled(Arc::new(StyledFace {
                image: None,
                ..StyledFace::clone(face)
            })),
        }
    }
}

#[cfg(test)]
pub(super) mod tests;
