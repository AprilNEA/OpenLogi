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
use openlogi_core::config::KeyImageSource;
use openlogi_hid::{DeviceRoute, HidppOperation, KeyDisplay, KeyImageJpeg, write_key_image_on};
use tokio::sync::{oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use super::retry::{RetryBackoff, wait_for_deadline};
use super::shutdown::{ManagerCompletion, WatcherHandle};
use crate::hardware::DeviceAccess;

pub mod render;

pub use render::KeyFace;
use render::{ImageCache, RenderError, render_tile};

/// What one keypad's LCD keys should show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyDisplaySpec {
    /// The keypad.
    pub route: DeviceRoute,
    /// Where its keys sit on its panel.
    pub display: KeyDisplay,
    /// The panel generation: it moves whenever the keypad's volatile
    /// settings re-apply — it came online or reconnected, or the system woke
    /// — and a moved generation means the panel must be assumed to have lost
    /// what was painted on it.
    pub generation: u64,
    /// Configuration revision used to invalidate rendered and loaded images.
    pub config_revision: u64,
    /// Every key's face.
    pub faces: BTreeMap<GridKey, KeyFace>,
}

/// Read-only, coalescing view of the published key-display specs.
pub type SharedKeyDisplaySpecs = watch::Receiver<Arc<Vec<KeyDisplaySpec>>>;

/// One key to paint, on the panel `spec` describes.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Paint<'a> {
    spec: &'a KeyDisplaySpec,
    key: GridKey,
    face: KeyFace,
}

#[derive(Debug)]
struct PaintedFace {
    face: KeyFace,
    config_revision: u64,
}

/// What the watcher believes is on one panel.
#[derive(Debug)]
struct PaintedPanel {
    route: DeviceRoute,
    generation: u64,
    faces: BTreeMap<GridKey, PaintedFace>,
}

/// The keys of `spec` not known, from `panels`, to be showing their face.
fn unpainted<'a>(
    panels: &[PaintedPanel],
    spec: &'a KeyDisplaySpec,
) -> impl Iterator<Item = Paint<'a>> {
    let painted = panels.iter().find(|panel| panel.route == spec.route);
    spec.faces
        .iter()
        .filter(move |(key, face)| {
            painted
                .and_then(|panel| panel.faces.get(*key))
                .is_none_or(|current| {
                    current.face != **face
                        || (matches!(face, KeyFace::Custom { .. })
                            && current.config_revision != spec.config_revision)
                })
        })
        .map(move |(key, face)| Paint {
            spec,
            key: *key,
            face: face.clone(),
        })
}

/// A keypad whose image writes keep failing, and when to try it again.
#[derive(Debug)]
struct FailingPanel {
    route: DeviceRoute,
    /// Resume after the last failure so a rejected tile cannot block later keys.
    failed_key: GridKey,
    /// The generation the failures happened in: a moved one clears them.
    generation: u64,
    backoff: RetryBackoff,
    retry_at: Instant,
}

impl FailingPanel {
    fn is_retry_of(&self, paint: &Paint) -> bool {
        self.route == paint.spec.route
            && self.generation == paint.spec.generation
            && self.failed_key == paint.key
    }

    fn reschedule(&mut self, now: Instant) {
        self.retry_at = now + self.backoff.next_delay();
    }
}

/// What the watcher believes is on every panel it has painted, and which
/// panels are refusing writes — the sans-I/O half of the watcher. Only
/// [`Self::record`] adds a painted face, and only for a write the device
/// acknowledged; [`Self::failed`] forgets the face of a key whose write
/// failed, since a lost acknowledgement may hide a write the device took.
#[derive(Debug, Default)]
struct Painted {
    panels: Vec<PaintedPanel>,
    failing: Vec<FailingPanel>,
}

impl Painted {
    /// The keys `specs` wants that are not known to be showing their face.
    ///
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
    /// so the next attempt moves or clears the deadline even if rendering fails.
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
        let mut pending = Vec::new();
        for spec in specs {
            let retry = self.failing.iter().find(|panel| panel.route == spec.route);
            if retry.is_some_and(|panel| panel.retry_at > now) {
                continue;
            }
            let start = pending.len();
            pending.extend(unpainted(&self.panels, spec));
            if let Some(panel) = retry {
                let keys = &mut pending[start..];
                let after = keys.partition_point(|paint| paint.key <= panel.failed_key);
                keys.rotate_left(after);
            }
        }
        pending
    }

    /// Only an acknowledgement for the last failed key ends the backoff.
    fn record(&mut self, paint: &Paint) {
        let spec = paint.spec;
        self.failing.retain(|failing| !failing.is_retry_of(paint));
        match self
            .panels
            .iter_mut()
            .find(|panel| panel.route == spec.route)
        {
            Some(panel) if panel.generation == spec.generation => {
                let stale = panel
                    .faces
                    .get(&paint.key)
                    .is_some_and(|current| current.config_revision > spec.config_revision);
                if !stale {
                    panel.faces.insert(
                        paint.key,
                        PaintedFace {
                            face: paint.face.clone(),
                            config_revision: spec.config_revision,
                        },
                    );
                }
            }
            // A newer generation was planned meanwhile: this paint predates a
            // reset, so it proves nothing about the panel now.
            Some(_) => {}
            None => self.panels.push(PaintedPanel {
                route: spec.route.clone(),
                generation: spec.generation,
                faces: BTreeMap::from([(
                    paint.key,
                    PaintedFace {
                        face: paint.face.clone(),
                        config_revision: spec.config_revision,
                    },
                )]),
            }),
        }
    }

    /// Note at `now` that `paint`'s write failed, and push its panel's retry
    /// deadline out by its backoff. `true` when the panel was not already
    /// failing, so the failure is news worth a `warn`.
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
            let stale = panel
                .faces
                .get(&paint.key)
                .is_some_and(|current| current.config_revision > spec.config_revision);
            if !stale {
                panel.faces.remove(&paint.key);
            }
        }
        if let Some(failing) = self
            .failing
            .iter_mut()
            .find(|failing| failing.route == spec.route)
        {
            failing.failed_key = paint.key;
            failing.reschedule(now);
            return false;
        }
        let mut backoff = RetryBackoff::new();
        let retry_at = now + backoff.next_delay();
        self.failing.push(FailingPanel {
            route: spec.route.clone(),
            failed_key: paint.key,
            generation: spec.generation,
            backoff,
            retry_at,
        });
        true
    }

    /// If even the blank fallback failed on a due retry, defer the panel
    /// rather than waking immediately. Rendering alone never starts a retry.
    fn missing_tile(&mut self, paint: &Paint, now: Instant) -> bool {
        let Some(failing) = self
            .failing
            .iter_mut()
            .find(|panel| panel.is_retry_of(paint))
        else {
            return false;
        };
        failing.reschedule(now);
        true
    }

    /// The earliest retry deadline of a failing panel, or `None` when none
    /// is failing.
    fn next_retry(&self) -> Option<Instant> {
        self.failing.iter().map(|failing| failing.retry_at).min()
    }
}

/// Rendered tiles and custom images, invalidated together on config reload.
#[derive(Default)]
struct Tiles {
    rendered: HashMap<(KeyFace, u16), Arc<KeyImageJpeg>>,
    custom: ImageCache,
    config_revision: Option<u64>,
}

impl Tiles {
    async fn get(
        &mut self,
        face: KeyFace,
        size: u16,
        config_revision: u64,
    ) -> Result<Arc<KeyImageJpeg>, RenderError> {
        if self.config_revision != Some(config_revision) {
            self.rendered.clear();
            self.custom.clear();
            self.config_revision = Some(config_revision);
        }
        if let Some(tile) = self.rendered.get(&(face.clone(), size)) {
            return Ok(Arc::clone(tile));
        }
        if let KeyFace::Custom { path, fallback } = &face {
            let source = KeyImageSource::Custom(path.clone());
            let mut cache = std::mem::take(&mut self.custom);
            let (tile, returned) = tokio::task::spawn_blocking(move || {
                let tile = cache.load(&source, size);
                (tile, cache)
            })
            .await
            .map_err(|error| RenderError::Load(error.to_string()))?;
            self.custom = returned;
            let tile = match tile {
                Some(image) => Arc::new(image),
                None => Arc::new(render_tile(&KeyFace::Icon(*fallback), size)?),
            };
            self.rendered.insert((face, size), Arc::clone(&tile));
            return Ok(tile);
        }
        let tile = Arc::new(render_tile(&face, size)?);
        self.rendered.insert((face, size), Arc::clone(&tile));
        Ok(tile)
    }

    /// The tile for `face`, or a blank one when its icon cannot be rendered.
    /// Custom-image failures have already fallen back to the action icon.
    async fn get_or_blank(
        &mut self,
        face: &KeyFace,
        size: u16,
        config_revision: u64,
    ) -> Option<Arc<KeyImageJpeg>> {
        match self.get(face.clone(), size, config_revision).await {
            Ok(tile) => Some(tile),
            Err(error) => {
                warn!(%error, ?face, "key image could not be rendered — showing it blank");
                self.get(KeyFace::Blank, size, config_revision)
                    .await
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
        manage(specs, access, shutdown)
    })
}

async fn manage(
    mut specs: SharedKeyDisplaySpecs,
    access: DeviceAccess,
    mut shutdown: oneshot::Receiver<()>,
) -> ManagerCompletion {
    let mut painted = Painted::default();
    let mut tiles = Tiles::default();
    loop {
        let wanted = Arc::clone(&specs.borrow_and_update());
        let pending = painted.plan(&wanted, Instant::now());
        tokio::select! {
            () = paint_all(&pending, &mut painted, &mut tiles, &access, &specs) => {}
            _ = &mut shutdown => return ManagerCompletion::Graceful,
        }
        let retry = painted.next_retry();
        tokio::select! {
            changed = specs.changed() => {
                if changed.is_err() {
                    return ManagerCompletion::Unexpected;
                }
            }
            () = wait_for_deadline(retry) => {}
            _ = &mut shutdown => return ManagerCompletion::Graceful,
        }
    }
}

/// Paint every key in `pending`, recording each acknowledged one and each
/// keypad whose write failed.
///
/// The first failed write on a keypad skips that keypad's remaining keys: a
/// device that did not answer one tile will not answer the next, and each
/// would wait out its own acknowledgement timeout.
async fn paint_all(
    pending: &[Paint<'_>],
    painted: &mut Painted,
    tiles: &mut Tiles,
    access: &DeviceAccess,
    specs: &SharedKeyDisplaySpecs,
) {
    let mut failed: Vec<&DeviceRoute> = Vec::new();
    for paint in pending {
        if specs.has_changed().unwrap_or(true) {
            return;
        }
        let route = &paint.spec.route;
        if failed.contains(&route) {
            continue;
        }
        let Some(tile) = tiles
            .get_or_blank(
                &paint.face,
                paint.spec.display.key_size,
                paint.spec.config_revision,
            )
            .await
        else {
            if painted.missing_tile(paint, Instant::now()) {
                failed.push(route);
            }
            continue;
        };
        let (display, key) = (paint.spec.display, paint.key);
        let result = access
            .op(route)
            .run(HidppOperation::WriteKeyImage, |channel| async move {
                // Rendering and waiting for the transport can outlive this
                // profile. Once started, finish the entire tile and its ACK.
                if specs.has_changed().unwrap_or(true) {
                    return Ok(false);
                }
                write_key_image_on(&channel, display, key, &tile).await?;
                Ok(true)
            })
            .await;
        match result {
            Ok(true) => painted.record(paint),
            Ok(false) => return,
            Err(error) => {
                if painted.failed(paint, Instant::now()) {
                    warn!(%error, %route, key = ?paint.key, "key image write failed — retrying");
                } else {
                    debug!(%error, %route, key = ?paint.key, "key image write failed again — retrying");
                }
                failed.push(route);
            }
        }
    }
}

#[cfg(test)]
mod tests;
