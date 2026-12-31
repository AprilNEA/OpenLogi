//! Keypad LCD keys: keep each key's image in step with its binding.
//!
//! The orchestrator publishes one [`KeyDisplaySpec`] per online keypad whose
//! keys are displays — what every key should show, derived from the same
//! effective bindings the keyboard capture session dispatches. This watcher
//! owns the device side: it remembers what it last painted on each panel,
//! renders and writes only the keys that differ, and repaints a whole panel
//! when the spec's panel generation moves (a reconnect — observed or only
//! announced — or a system wake, after which the device shows its own
//! default again).
//!
//! The images are volatile panel state with nothing to restore: a stop
//! simply abandons any write in flight.
//!
//! A keypad whose write fails is left alone until its own retry deadline,
//! which doubles with each further failure up to a cap (`RetryBackoff`): a
//! node that refuses the image report outright (one that does not declare it)
//! fails the same way every time, so neither the timer nor a respec — an app
//! switch, a rebind — may hammer it. A reconnect or a wake (a moved
//! generation) clears its failure and retries at once.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use openlogi_core::binding::GridKey;
use openlogi_hid::{
    DeviceRoute, HidppOperation, KeyDisplay, KeyImageJpeg, KeyImageWrites, write_key_image_on,
};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use super::retry::{RetryBackoff, wait_for_deadline};
use super::shutdown::{ManagerCompletion, WatcherHandle};
use crate::hardware::DeviceAccess;

mod pictures;
pub mod render;

use pictures::Pictures;
pub use render::{KeyFace, KeyPicture, StyledFace};
use render::{PictureLayer, RenderError, render_tile};

/// What one keypad's LCD keys should show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyDisplaySpec {
    /// The keypad.
    pub route: DeviceRoute,
    /// Where its keys sit on its panel.
    pub display: KeyDisplay,
    /// Moves whenever the keypad's volatile settings re-apply — it came online
    /// or reconnected, or the system woke — and a moved generation means the
    /// panel must be assumed to have lost what was painted on it.
    pub generation: u64,
    /// Every key's face.
    pub faces: BTreeMap<GridKey, KeyFace>,
}

/// Read-only, coalescing view of the published key-display specs.
pub type SharedKeyDisplaySpecs = watch::Receiver<Arc<Vec<KeyDisplaySpec>>>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Paint<'a> {
    spec: &'a KeyDisplaySpec,
    key: GridKey,
    face: KeyFace,
}

#[derive(Debug)]
struct PaintedPanel {
    route: DeviceRoute,
    generation: u64,
    faces: BTreeMap<GridKey, KeyFace>,
}

fn unpainted<'a>(
    panels: &[PaintedPanel],
    spec: &'a KeyDisplaySpec,
) -> impl Iterator<Item = Paint<'a>> {
    let painted = panels
        .iter()
        .find(|panel| panel.route == spec.route)
        .map(|panel| &panel.faces);
    spec.faces
        .iter()
        .filter(move |(key, face)| painted.and_then(|faces| faces.get(key)) != Some(face))
        .map(move |(key, face)| Paint {
            spec,
            key: *key,
            face: face.clone(),
        })
}

#[derive(Debug)]
struct FailingPanel {
    route: DeviceRoute,
    /// The generation the failures happened in: a moved one clears them.
    generation: u64,
    backoff: RetryBackoff,
    retry_at: Instant,
}

/// Only [`Self::record`] adds a painted face, and only for a write the device
/// acknowledged; [`Self::failed`] forgets the face of a key whose write failed,
/// since a lost acknowledgement may hide a write the device took.
#[derive(Debug, Default)]
struct Painted {
    panels: Vec<PaintedPanel>,
    failing: Vec<FailingPanel>,
}

impl Painted {
    /// Forgets a panel that left `specs` (it may come back showing anything)
    /// and one whose generation moved (it may have reset), so both are
    /// repainted in full.
    ///
    /// Leaves out every key of a failing panel whose retry deadline is after
    /// `now`, and forgets the failures of a panel that left `specs` or whose
    /// generation moved: either is a new device as far as retries go.
    ///
    /// A failing panel always has its failed key left to paint — every spec
    /// covers every grid key, and [`Self::failed`] forgot that key's face —
    /// so a lapsed retry deadline is always followed by a write that moves
    /// or clears it, never by a busy loop.
    fn plan<'a>(&mut self, specs: &'a [KeyDisplaySpec], now: Instant) -> Vec<Paint<'a>> {
        self.panels.retain(|panel| {
            specs
                .iter()
                .any(|spec| spec.route == panel.route && spec.generation == panel.generation)
        });
        self.failing.retain(|failing| {
            specs
                .iter()
                .any(|spec| spec.route == failing.route && spec.generation == failing.generation)
        });
        let panels = &self.panels;
        specs
            .iter()
            .filter(|spec| {
                !self
                    .failing
                    .iter()
                    .any(|failing| failing.route == spec.route && failing.retry_at > now)
            })
            .flat_map(|spec| unpainted(panels, spec))
            .collect()
    }

    fn record(&mut self, paint: &Paint) {
        let spec = paint.spec;
        self.failing.retain(|failing| failing.route != spec.route);
        match self
            .panels
            .iter_mut()
            .find(|panel| panel.route == spec.route)
        {
            Some(panel) if panel.generation == spec.generation => {
                panel.faces.insert(paint.key, paint.face.clone());
            }
            // A newer generation was planned meanwhile: this paint predates a
            // reset, so it proves nothing about the panel now.
            Some(_) => {}
            None => self.panels.push(PaintedPanel {
                route: spec.route.clone(),
                generation: spec.generation,
                faces: BTreeMap::from([(paint.key, paint.face.clone())]),
            }),
        }
    }

    /// `true` when the panel was not already failing, so the failure is news
    /// worth a `warn`.
    ///
    /// Forgets the face recorded for `paint`'s key: a write whose
    /// acknowledgement was lost may still have landed, so the key may show
    /// `paint`'s face, its old one, or neither — and returning to the old
    /// binding must still repaint it.
    fn failed(&mut self, paint: &Paint, now: Instant) -> bool {
        let spec = paint.spec;
        if let Some(panel) = self
            .panels
            .iter_mut()
            .find(|panel| panel.route == spec.route)
        {
            panel.faces.remove(&paint.key);
        }
        if let Some(failing) = self
            .failing
            .iter_mut()
            .find(|failing| failing.route == spec.route)
        {
            failing.retry_at = now + failing.backoff.next_delay();
            return false;
        }
        let mut backoff = RetryBackoff::new();
        let retry_at = now + backoff.next_delay();
        self.failing.push(FailingPanel {
            route: spec.route.clone(),
            generation: spec.generation,
            backoff,
            retry_at,
        });
        true
    }

    fn next_retry(&self) -> Option<Instant> {
        self.failing.iter().map(|failing| failing.retry_at).min()
    }
}

/// A cache, so the same icon on two keys, or again after a rebind, is encoded
/// once.
#[derive(Default)]
struct Tiles {
    rendered: HashMap<(KeyFace, u16), Arc<KeyImageJpeg>>,
}

/// The most tiles [`Tiles`] keeps. A live key's face carries its changing
/// value, so a clock or a counter would otherwise add a tile per value for as
/// long as the agent runs; full, the cache starts over and keeps only what
/// is painted from then on. Far above what a few keypads' pages show at once.
const MAX_TILES: usize = 512;

impl Tiles {
    /// `picture` is what `face` is drawn over, if it names a picture.
    fn get(
        &mut self,
        face: &KeyFace,
        size: u16,
        picture: Option<&PictureLayer>,
    ) -> Result<Arc<KeyImageJpeg>, RenderError> {
        let key = (face.clone(), size);
        if let Some(tile) = self.rendered.get(&key) {
            return Ok(Arc::clone(tile));
        }
        let tile = Arc::new(render_tile(face, size, picture)?);
        if self.rendered.len() >= MAX_TILES {
            self.rendered.clear();
        }
        self.rendered.insert(key, Arc::clone(&tile));
        Ok(tile)
    }

    /// A blank tile stands in when `face` cannot be rendered, so the key never
    /// keeps showing the glyph of an action it is no longer bound to. `None`
    /// only when not even a blank tile renders.
    ///
    /// A render failure is a defect in the artwork, not the device: rendering
    /// again cannot fix it, so the blank stands in for `face` until the
    /// binding changes.
    fn get_or_blank(
        &mut self,
        face: &KeyFace,
        size: u16,
        picture: Option<&PictureLayer>,
    ) -> Option<Arc<KeyImageJpeg>> {
        match self.get(face, size, picture) {
            Ok(tile) => Some(tile),
            Err(error) => {
                warn!(%error, ?face, "key image could not be rendered — showing it blank");
                self.get(&KeyFace::Blank, size, None)
                    .inspect_err(|error| warn!(%error, "blank key image could not be rendered"))
                    .ok()
            }
        }
    }
}

/// Spawn the key-display manager thread.
#[must_use]
pub fn spawn(specs: &SharedKeyDisplaySpecs, access: DeviceAccess) -> WatcherHandle {
    let specs = specs.clone();
    WatcherHandle::spawn("openlogi-key-display-watcher", move |shutdown| {
        manage(specs, access, Pictures::default(), shutdown)
    })
}

async fn manage(
    mut specs: SharedKeyDisplaySpecs,
    access: DeviceAccess,
    mut pictures: Pictures,
    mut shutdown: oneshot::Receiver<()>,
) -> ManagerCompletion {
    let mut painted = Painted::default();
    let mut tiles = Tiles::default();
    let writes = KeyImageWrites::default();
    let completion = loop {
        let wanted = Arc::clone(&specs.borrow_and_update());
        // A picture still being read leaves its key drawn without it; once it
        // arrives, that key's face differs from the painted one.
        let wanted = tokio::select! {
            drawable = pictures.drawable(&wanted) => drawable,
            _ = &mut shutdown => break ManagerCompletion::Graceful,
        };
        let pending = painted.plan(&wanted, Instant::now());
        tokio::select! {
            () = paint_all(&pending, &mut painted, (&mut tiles, &pictures), &access, &writes, || {
                specs.has_changed().unwrap_or(true)
            }) => {}
            _ = &mut shutdown => break ManagerCompletion::Graceful,
        }
        let retry = painted.next_retry();
        tokio::select! {
            changed = specs.changed() => {
                if changed.is_err() {
                    break ManagerCompletion::Unexpected;
                }
            }
            () = wait_for_deadline(retry) => {}
            () = pictures.arrived() => {}
            _ = &mut shutdown => break ManagerCompletion::Graceful,
        }
    };
    // An image that stopped being awaited still holds the channel's request
    // pause until its native write has ended and the keypad acknowledged it or
    // let the time for that pass, on a task of this worker's runtime. The runtime is dropped once this
    // returns, which would cancel that task and release the pause early —
    // letting teardown's HID++ requests reach a keypad still taking the
    // image. Every image ends first.
    writes.settled().await;
    completion
}

/// The first failed write on a keypad skips that keypad's remaining keys: a
/// device that did not answer one tile will not answer the next, and each
/// would wait out its own acknowledgement timeout.
///
/// Ends after the current key once `outdated` says newer faces are wanted: a
/// keypad draws every image it is sent, so the rest would only hold those up.
async fn paint_all(
    pending: &[Paint<'_>],
    painted: &mut Painted,
    (tiles, pictures): (&mut Tiles, &Pictures),
    access: &DeviceAccess,
    writes: &KeyImageWrites,
    outdated: impl Fn() -> bool,
) {
    let mut failed: Vec<&DeviceRoute> = Vec::new();
    for paint in pending {
        let route = &paint.spec.route;
        if failed.contains(&route) {
            continue;
        }
        let size = paint.spec.display.key_size;
        let picture = pictures.layer(&paint.face, size);
        let Some(tile) = tiles.get_or_blank(&paint.face, size, picture.as_deref()) else {
            continue;
        };
        let (display, key) = (paint.spec.display, paint.key);
        let result = access
            .op(route)
            .run(HidppOperation::WriteKeyImage, |channel| async move {
                write_key_image_on(&channel, display, key, &tile, writes).await
            })
            .await;
        match result {
            Ok(()) => painted.record(paint),
            Err(error) => {
                if painted.failed(paint, Instant::now()) {
                    warn!(%error, %route, key = ?paint.key, "key image write failed — retrying");
                } else {
                    debug!(%error, %route, key = ?paint.key, "key image write failed again — retrying");
                }
                failed.push(route);
            }
        }
        if outdated() {
            return;
        }
    }
}

#[cfg(test)]
mod tests;
