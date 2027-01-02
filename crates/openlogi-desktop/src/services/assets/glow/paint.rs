//! Prepared detail-view glow: soft edge bleed and sharp legends, built off the
//! UI thread and reused until the drawn size or colour changes.

use std::sync::{Arc, LazyLock, Mutex};

use gpui::{App, RenderImage};

use super::{GlowGeometry, GlowSpan, SoftKey, cover, lock};

/// Several views can draw one keyboard at different sizes in the same frame.
const MAX_READY: usize = 3;
const MAX_READY_BYTES: u64 = 48 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct PreparedGlow {
    key: SoftKey,
    pub(crate) image: Option<Arc<RenderImage>>,
    pub(crate) spans: Arc<[GlowSpan]>,
}

impl PreparedGlow {
    fn image_bytes(&self) -> u64 {
        self.image
            .as_ref()
            .and_then(|image| image.as_bytes(0))
            .map_or(0, |bytes| bytes.len() as u64)
    }

    fn bytes(&self) -> u64 {
        self.image_bytes()
            .saturating_add(super::cache::bytes::<GlowSpan>(self.spans.len()))
    }

    pub(crate) fn dimensions(&self) -> (f32, f32) {
        (
            f32::from_bits(self.key.width),
            f32::from_bits(self.key.height),
        )
    }

    pub(crate) fn matches(&self, width: f32, height: f32) -> bool {
        self.key.width == width.to_bits() && self.key.height == height.to_bits()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct PaintJob {
    key: SoftKey,
    serial: u64,
}

#[derive(Debug, Default, Clone, Copy)]
enum NextPaint {
    #[default]
    Nothing,
    Latest(SoftKey),
}

/// Least recently used first.
#[derive(Debug, Default)]
struct ReadyGlows(Vec<Arc<PreparedGlow>>);

impl ReadyGlows {
    fn get(&mut self, key: SoftKey) -> Option<Arc<PreparedGlow>> {
        let index = self.0.iter().position(|entry| entry.key == key)?;
        let hit = self.0.remove(index);
        self.0.push(Arc::clone(&hit));
        Some(hit)
    }

    fn fallback(&self, key: SoftKey) -> Option<Arc<PreparedGlow>> {
        self.0
            .iter()
            .rev()
            .find(|entry| entry.key.color == key.color && entry.key.opacity == key.opacity)
            .cloned()
    }

    fn contains(&self, key: SoftKey) -> bool {
        self.0.iter().any(|entry| entry.key == key)
    }

    fn insert(&mut self, prepared: PreparedGlow) {
        self.0.push(Arc::new(prepared));
        while self.0.len() > 1
            && (self.0.len() > MAX_READY
                || self.0.iter().map(|entry| entry.image_bytes()).sum::<u64>() > MAX_READY_BYTES)
        {
            let old = self.0.remove(0);
            retire([old]);
        }
    }
}

/// One worker per render. Retired renders hold no cached glow and never publish
/// the work they were still doing.
#[derive(Debug)]
enum PaintState {
    Idle {
        ready: ReadyGlows,
    },
    Building {
        ready: ReadyGlows,
        running: PaintJob,
        next: NextPaint,
    },
    RetiredBuilding {
        running: PaintJob,
    },
    Retired,
}

#[derive(Debug, Default)]
pub(super) struct PaintCache {
    state: PaintState,
    last_serial: u64,
    #[cfg(test)]
    builds: usize,
}

impl Default for PaintState {
    fn default() -> Self {
        Self::Idle {
            ready: ReadyGlows::default(),
        }
    }
}

enum PaintEvent {
    Request(SoftKey),
    Completed {
        job: PaintJob,
        prepared: PreparedGlow,
    },
    Retire,
}

#[derive(Debug)]
enum PaintEffect {
    Display(Option<Arc<PreparedGlow>>),
    Start {
        fallback: Option<Arc<PreparedGlow>>,
        job: PaintJob,
    },
    Published(Option<PaintJob>),
    Discarded,
    Retired,
}

/// Textures no cache holds any more, released from the sprite atlas on the UI
/// thread.
static RETIRED: LazyLock<Mutex<Vec<Arc<RenderImage>>>> = LazyLock::new(Mutex::default);

fn retire(entries: impl IntoIterator<Item = Arc<PreparedGlow>>) {
    let mut retired = lock(&RETIRED);
    for entry in entries {
        if let Some(image) = &entry.image {
            retired.push(Arc::clone(image));
        }
    }
}

/// Releases retired glow textures from every window's sprite atlas.
pub(crate) fn release_retired_glow(cx: &mut App) {
    let retired = std::mem::take(&mut *lock(&RETIRED));
    for image in retired {
        cx.drop_image(image, None);
    }
}

fn has_retired() -> bool {
    !lock(&RETIRED).is_empty()
}

/// Releases textures after the current window update, including that window.
pub(super) fn release_retired_later(cx: &mut App) {
    if has_retired() {
        cx.defer(release_retired_glow);
    }
}

impl PaintCache {
    pub(super) fn bytes(&self) -> u64 {
        match &self.state {
            PaintState::Idle { ready } | PaintState::Building { ready, .. } => ready
                .0
                .iter()
                .map(|entry| entry.bytes())
                .fold(0, u64::saturating_add),
            PaintState::Retired | PaintState::RetiredBuilding { .. } => 0,
        }
    }

    pub(super) fn can_evict(&self) -> bool {
        !matches!(
            self.state,
            PaintState::Building { .. } | PaintState::RetiredBuilding { .. }
        )
    }

    fn start(&mut self, key: SoftKey) -> PaintJob {
        self.last_serial += 1;
        PaintJob {
            key,
            serial: self.last_serial,
        }
    }

    fn handle_request(&mut self, state: PaintState, key: SoftKey) -> (PaintState, PaintEffect) {
        match state {
            PaintState::Idle { mut ready } => {
                if let Some(hit) = ready.get(key) {
                    (PaintState::Idle { ready }, PaintEffect::Display(Some(hit)))
                } else {
                    let fallback = ready.fallback(key);
                    let job = self.start(key);
                    (
                        PaintState::Building {
                            ready,
                            running: job,
                            next: NextPaint::Nothing,
                        },
                        PaintEffect::Start { fallback, job },
                    )
                }
            }
            PaintState::Building {
                mut ready,
                running,
                next,
            } => {
                if let Some(hit) = ready.get(key) {
                    (
                        PaintState::Building {
                            ready,
                            running,
                            next,
                        },
                        PaintEffect::Display(Some(hit)),
                    )
                } else {
                    let fallback = ready.fallback(key);
                    // Another view may still want the pending size; keep it
                    // when the running size is asked for again.
                    let next = if running.key == key {
                        next
                    } else {
                        NextPaint::Latest(key)
                    };
                    (
                        PaintState::Building {
                            ready,
                            running,
                            next,
                        },
                        PaintEffect::Display(fallback),
                    )
                }
            }
            state @ (PaintState::Retired | PaintState::RetiredBuilding { .. }) => {
                (state, PaintEffect::Display(None))
            }
        }
    }

    /// The only place the paint lifecycle changes.
    fn transition(&mut self, event: PaintEvent) -> PaintEffect {
        let state = std::mem::take(&mut self.state);
        let (state, effect) = match (state, event) {
            (
                state @ (PaintState::Retired | PaintState::RetiredBuilding { .. }),
                PaintEvent::Request(_),
            ) => (state, PaintEffect::Display(None)),
            (state, PaintEvent::Request(key)) => self.handle_request(state, key),
            (
                PaintState::Building {
                    mut ready,
                    running,
                    next,
                },
                PaintEvent::Completed { job, prepared },
            ) if running == job && prepared.key == running.key => {
                ready.insert(prepared);
                match next {
                    NextPaint::Latest(key) if !ready.contains(key) => {
                        let next_job = self.start(key);
                        (
                            PaintState::Building {
                                ready,
                                running: next_job,
                                next: NextPaint::Nothing,
                            },
                            PaintEffect::Published(Some(next_job)),
                        )
                    }
                    NextPaint::Latest(_) | NextPaint::Nothing => {
                        (PaintState::Idle { ready }, PaintEffect::Published(None))
                    }
                }
            }
            (PaintState::RetiredBuilding { running }, PaintEvent::Completed { job, .. })
                if running == job =>
            {
                (PaintState::Retired, PaintEffect::Discarded)
            }
            (state, PaintEvent::Completed { .. }) => (state, PaintEffect::Discarded),
            (PaintState::Idle { ready }, PaintEvent::Retire) => {
                retire(ready.0);
                (PaintState::Retired, PaintEffect::Retired)
            }
            (PaintState::Building { ready, running, .. }, PaintEvent::Retire) => {
                retire(ready.0);
                (
                    PaintState::RetiredBuilding { running },
                    PaintEffect::Retired,
                )
            }
            (
                state @ (PaintState::Retired | PaintState::RetiredBuilding { .. }),
                PaintEvent::Retire,
            ) => (state, PaintEffect::Retired),
        };
        self.state = state;
        effect
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        match &self.state {
            PaintState::Idle { ready } | PaintState::Building { ready, .. } => ready.0.is_empty(),
            PaintState::Retired | PaintState::RetiredBuilding { .. } => true,
        }
    }

    pub(super) fn invalidate(&mut self) {
        let _ = self.transition(PaintEvent::Retire);
    }
}

impl GlowGeometry {
    fn build_prepared(&self, key: SoftKey) -> PreparedGlow {
        let width = f32::from_bits(key.width);
        let height = f32::from_bits(key.height);
        let image = self.soft_image(width, height, key.color, f32::from_bits(key.opacity));
        let spans = if image.is_some() {
            self.legend_spans(width, height).into()
        } else {
            cover(&self.segments, width, height).into()
        };
        PreparedGlow { key, image, spans }
    }

    /// The glow to paint now. Never builds on the calling thread: a miss starts
    /// background work and repaints when that work is ready.
    pub(crate) fn request_paint(
        self: &Arc<Self>,
        width: f32,
        height: f32,
        color: [u8; 3],
        opacity: f32,
        cx: &mut App,
    ) -> Option<Arc<PreparedGlow>> {
        if !width.is_finite()
            || !height.is_finite()
            || width < 1.0
            || height < 1.0
            || !opacity.is_finite()
        {
            return None;
        }
        let key = SoftKey {
            width: width.to_bits(),
            height: height.to_bits(),
            color,
            opacity: opacity.to_bits(),
        };
        let (shown, start) = match lock(&self.paint).transition(PaintEvent::Request(key)) {
            PaintEffect::Display(shown) => (shown, None),
            PaintEffect::Start { fallback, job } => (fallback, Some(job)),
            PaintEffect::Published(_) | PaintEffect::Discarded | PaintEffect::Retired => {
                unreachable!("a paint request only displays a glow or starts a worker")
            }
        };
        self.sync_cache(true);
        if let Some(job) = start {
            let geometry = Arc::clone(self);
            cx.spawn(async move |cx| {
                let mut next = Some(job);
                while let Some(job) = next {
                    let worker = Arc::clone(&geometry);
                    let prepared = cx
                        .background_executor()
                        .spawn(async move { worker.build_prepared(job.key) })
                        .await;
                    let completion = {
                        let mut cache = lock(&geometry.paint);
                        #[cfg(test)]
                        {
                            cache.builds += 1;
                        }
                        cache.transition(PaintEvent::Completed { job, prepared })
                    };
                    geometry.sync_cache(false);
                    let published = if let PaintEffect::Published(following) = completion {
                        next = following;
                        true
                    } else {
                        next = None;
                        false
                    };
                    cx.update(|cx| {
                        release_retired_glow(cx);
                        if published {
                            cx.refresh_windows();
                        }
                    });
                }
                let owner = geometry.owner.get().map(|owner| owner.0);
                drop(geometry);
                if let Some(owner) = owner {
                    lock(owner).trim(None);
                    cx.update(release_retired_glow);
                }
            })
            .detach();
        }
        shown
    }
}

#[cfg(test)]
impl super::GlowGeometry {
    pub(super) fn test_start_paint(&self, width: f32, height: f32) {
        let key = Self::test_key(width, height);
        assert!(matches!(
            lock(&self.paint).transition(PaintEvent::Request(key)),
            PaintEffect::Start { .. }
        ));
    }

    pub(super) fn test_finish_paint(&self, width: f32, height: f32) {
        let running = match &lock(&self.paint).state {
            PaintState::Building { running, .. } => *running,
            _ => panic!("no paint build is running"),
        };
        let prepared = self.build_prepared(Self::test_key(width, height));
        assert!(matches!(
            lock(&self.paint).transition(PaintEvent::Completed {
                job: running,
                prepared
            }),
            PaintEffect::Published(_)
        ));
    }

    fn test_key(width: f32, height: f32) -> SoftKey {
        SoftKey {
            width: width.to_bits(),
            height: height.to_bits(),
            color: [255, 32, 32],
            opacity: 0.84_f32.to_bits(),
        }
    }

    pub(super) fn test_paint_retired(&self) -> bool {
        matches!(lock(&self.paint).state, PaintState::Retired)
    }

    pub(super) fn test_image_bytes(&self) -> u64 {
        match &lock(&self.paint).state {
            PaintState::Idle { ready } | PaintState::Building { ready, .. } => {
                ready.0.iter().map(|entry| entry.image_bytes()).sum()
            }
            PaintState::Retired | PaintState::RetiredBuilding { .. } => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::assets::glow::GlowSeg;

    fn geometry() -> Arc<GlowGeometry> {
        let mut geometry = GlowGeometry::new(
            2.,
            vec![GlowSeg {
                x: 0.2,
                y: 0.2,
                w: 0.2,
                h: 0.2,
            }],
        );
        geometry.legend_w = 10;
        geometry.legend_h = 5;
        geometry.legend = vec![false; 50];
        geometry.legend[12] = true;
        geometry.legend[13] = true;
        Arc::new(geometry)
    }

    fn request(
        cx: &mut gpui::TestAppContext,
        geometry: &Arc<GlowGeometry>,
        width: f32,
        height: f32,
        color: [u8; 3],
    ) -> Option<Arc<PreparedGlow>> {
        cx.update(|cx| geometry.request_paint(width, height, color, 0.84, cx))
    }

    #[gpui::test]
    fn glow_paint_stays_nonblocking(cx: &mut gpui::TestAppContext) {
        let geometry = geometry();
        let red = [255, 32, 32];
        assert!(request(cx, &geometry, 600., 300., red).is_none());
        assert!(request(cx, &geometry, 600., 300., red).is_none());
        assert_eq!(lock(&geometry.paint).builds, 0);
        assert!(lock(&geometry.paint).is_empty());

        cx.run_until_parked();
        let first = request(cx, &geometry, 600., 300., red).expect("background result");
        assert_eq!(lock(&geometry.paint).builds, 1);
        for _ in 0..3 {
            let again = request(cx, &geometry, 600., 300., red).expect("cached result");
            assert!(Arc::ptr_eq(&first, &again));
        }
        cx.run_until_parked();
        assert_eq!(
            lock(&geometry.paint).builds,
            1,
            "repaints reuse both layers"
        );

        // The sharp legends are exactly the ones the span builder produces.
        assert_eq!(&*first.spans, &*geometry.legend_spans(600., 300.));
        assert!(!first.spans.is_empty());
        let expected = geometry
            .soft_image(600., 300., red, 0.84)
            .expect("soft image");
        assert_eq!(
            first.image.as_ref().and_then(|image| image.as_bytes(0)),
            expected.as_bytes(0)
        );

        // A live resize keeps the last ready glow and coalesces to the newest size.
        for width in [610., 620., 630., 1200.] {
            let shown = request(cx, &geometry, width, 300., red).expect("last ready glow");
            assert!(Arc::ptr_eq(&first, &shown));
        }
        cx.run_until_parked();
        assert_eq!(lock(&geometry.paint).builds, 3);
        let resized = request(cx, &geometry, 1200., 300., red).expect("resized glow");
        assert!(resized.matches(1200., 300.));

        // Two views at different scales reuse their own results.
        let original = request(cx, &geometry, 600., 300., red).expect("first view");
        assert!(original.matches(600., 300.));
        let second = request(cx, &geometry, 1200., 600., red).expect("previous glow");
        assert!(!second.matches(1200., 600.));
        cx.run_until_parked();
        let second = request(cx, &geometry, 1200., 600., red).expect("2x glow");
        assert!(second.matches(1200., 600.));
        assert!(Arc::ptr_eq(
            &original,
            &request(cx, &geometry, 600., 300., red).expect("1x glow")
        ));
    }

    #[gpui::test]
    fn glow_paint_handles_colours_limits_and_invalidation(cx: &mut gpui::TestAppContext) {
        let geometry = geometry();
        let red = [255, 32, 32];
        let blue = [32, 32, 255];
        for (width, height) in [
            (0., 300.),
            (600., 0.),
            (-1., 300.),
            (f32::NAN, 300.),
            (600., f32::INFINITY),
        ] {
            assert!(request(cx, &geometry, width, height, red).is_none());
        }
        assert!(matches!(
            lock(&geometry.paint).state,
            PaintState::Idle { .. }
        ));

        assert!(request(cx, &geometry, 600., 300., red).is_none());
        cx.run_until_parked();
        assert!(
            request(cx, &geometry, 600., 300., blue).is_none(),
            "the previous colour is not painted"
        );
        cx.run_until_parked();
        let changed = request(cx, &geometry, 600., 300., blue).expect("new colour");
        assert_eq!(changed.key.color, blue);
        let expected = geometry
            .soft_image(600., 300., blue, 0.84)
            .expect("blue image");
        assert_eq!(
            changed.image.as_ref().and_then(|image| image.as_bytes(0)),
            expected.as_bytes(0)
        );

        // Beyond the soft image's limit the plain spans are prepared in background.
        let shown = request(cx, &geometry, 4097., 100., blue).expect("previous glow");
        assert!(shown.image.is_some());
        cx.run_until_parked();
        let large = request(cx, &geometry, 4097., 100., blue).expect("large fallback");
        assert!(large.image.is_none());
        assert_eq!(&*large.spans, &*cover(&geometry.segments, 4097., 100.));

        for step in 0..5_u8 {
            request(cx, &geometry, 700. + f32::from(step), 320., blue);
            cx.run_until_parked();
        }
        assert!(matches!(&lock(&geometry.paint).state,
            PaintState::Idle { ready } | PaintState::Building { ready, .. } if ready.0.len() <= MAX_READY));

        // A render replaced while its glow is being built publishes nothing.
        let mut slots = super::super::GlowSlots::default();
        let path = std::path::Path::new("front.png");
        let old = geometry;
        slots.slots.insert(
            path.to_path_buf(),
            super::super::GlowSlot::Ready {
                geometry: Arc::clone(&old),
                used: 0,
                delivered: true,
            },
        );
        request(cx, &old, 800., 400., red);
        request(cx, &old, 900., 450., red);
        slots.clear();
        cx.run_until_parked();
        assert!(lock(&old.paint).is_empty());
        assert!(matches!(lock(&old.paint).state, PaintState::Retired));
        assert!(request(cx, &old, 800., 400., red).is_none());
        assert!(matches!(lock(&old.paint).state, PaintState::Retired));
    }
    fn test_key(width: f32) -> SoftKey {
        SoftKey {
            width: width.to_bits(),
            height: 300_f32.to_bits(),
            color: [255, 32, 32],
            opacity: 0.84_f32.to_bits(),
        }
    }

    fn started(effect: PaintEffect) -> PaintJob {
        match effect {
            PaintEffect::Start { job, .. } => job,
            other => panic!("expected a new worker, got {other:?}"),
        }
    }

    #[test]
    fn glow_paint_transitions_reject_stale_completions_and_retired_requests() {
        let geometry = geometry();
        let mut cache = PaintCache::default();
        let a = test_key(600.);
        let b = test_key(620.);
        let c = test_key(640.);
        let complete = |job| PaintEvent::Completed {
            job,
            prepared: geometry.build_prepared(job.key),
        };

        let idle_job = PaintJob { key: a, serial: 0 };
        assert!(matches!(
            cache.transition(complete(idle_job)),
            PaintEffect::Discarded
        ));
        assert!(matches!(&cache.state, PaintState::Idle { ready } if ready.0.is_empty()));

        let first = started(cache.transition(PaintEvent::Request(a)));
        // No worker starts twice, and only the newest resize waits.
        assert!(matches!(
            cache.transition(PaintEvent::Request(b)),
            PaintEffect::Display(None)
        ));
        assert!(matches!(
            cache.transition(PaintEvent::Request(c)),
            PaintEffect::Display(None)
        ));
        let second = match cache.transition(complete(first)) {
            PaintEffect::Published(Some(job)) => job,
            other => panic!("expected the newest resize, got {other:?}"),
        };
        assert_eq!(second.key, c);

        // A duplicate completion neither publishes again nor stops its successor.
        assert!(matches!(
            cache.transition(complete(first)),
            PaintEffect::Discarded
        ));
        assert!(matches!(cache.state, PaintState::Building { running, .. } if running == second));

        // A result for another size cannot complete the running job.
        assert!(matches!(
            cache.transition(PaintEvent::Completed {
                job: second,
                prepared: geometry.build_prepared(b),
            }),
            PaintEffect::Discarded
        ));

        assert!(matches!(
            cache.transition(complete(second)),
            PaintEffect::Published(None)
        ));
        assert!(matches!(
            cache.transition(complete(second)),
            PaintEffect::Discarded
        ));
        assert!(matches!(&cache.state, PaintState::Idle { ready } if ready.0.len() == 2));

        let third = started(cache.transition(PaintEvent::Request(b)));
        assert!(matches!(
            cache.transition(PaintEvent::Request(a)),
            PaintEffect::Display(Some(_))
        ));
        cache.transition(PaintEvent::Request(test_key(660.)));
        assert!(matches!(
            cache.transition(PaintEvent::Retire),
            PaintEffect::Retired
        ));
        assert!(matches!(cache.state, PaintState::RetiredBuilding { running } if running == third));
        cache.transition(PaintEvent::Retire);
        assert!(matches!(
            cache.transition(PaintEvent::Request(a)),
            PaintEffect::Display(None)
        ));
        assert!(matches!(
            cache.transition(complete(third)),
            PaintEffect::Discarded
        ));
        assert!(matches!(cache.state, PaintState::Retired));
        assert!(matches!(
            cache.transition(complete(third)),
            PaintEffect::Discarded
        ));
        assert!(matches!(
            cache.transition(PaintEvent::Request(c)),
            PaintEffect::Display(None)
        ));
        assert!(matches!(cache.state, PaintState::Retired));

        let mut idle = PaintCache::default();
        idle.transition(PaintEvent::Retire);
        assert!(matches!(
            idle.transition(PaintEvent::Request(a)),
            PaintEffect::Display(None)
        ));
        assert!(matches!(idle.state, PaintState::Retired));
    }
}
