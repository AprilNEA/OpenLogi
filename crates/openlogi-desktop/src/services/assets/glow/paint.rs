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
    pub(crate) width: f32,
    pub(crate) height: f32,
    pub(crate) image: Option<Arc<RenderImage>>,
    pub(crate) spans: Arc<[GlowSpan]>,
}

impl PreparedGlow {
    fn bytes(&self) -> u64 {
        self.image
            .as_ref()
            .and_then(|image| image.as_bytes(0))
            .map_or(0, |bytes| bytes.len() as u64)
    }

    pub(crate) fn matches(&self, width: f32, height: f32) -> bool {
        self.width.to_bits() == width.to_bits() && self.height.to_bits() == height.to_bits()
    }
}

#[derive(Debug, Default)]
pub(super) struct PaintCache {
    /// Least recently used first.
    ready: Vec<Arc<PreparedGlow>>,
    /// One worker per render; it takes the newest pending request next.
    active: bool,
    running: Option<SoftKey>,
    pending: Option<SoftKey>,
    invalidated: bool,
    #[cfg(test)]
    builds: usize,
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

impl PaintCache {
    /// The cached result, else the last ready one of the same colour, and the
    /// key a new worker must start with.
    fn request(&mut self, key: SoftKey) -> (Option<Arc<PreparedGlow>>, bool) {
        if self.invalidated {
            return (None, false);
        }
        if let Some(index) = self.ready.iter().position(|entry| entry.key == key) {
            let hit = self.ready.remove(index);
            self.ready.push(Arc::clone(&hit));
            return (Some(hit), false);
        }
        let fallback = self
            .ready
            .iter()
            .rev()
            .find(|entry| entry.key.color == key.color && entry.key.opacity == key.opacity)
            .cloned();
        if self.active {
            self.pending = if self.running == Some(key) {
                // Another view may still want the pending size; keep it.
                self.pending
            } else {
                Some(key)
            };
            (fallback, false)
        } else {
            self.active = true;
            self.running = Some(key);
            (fallback, true)
        }
    }

    /// Publishes a result; returns the next key for the same worker.
    fn finish(&mut self, prepared: PreparedGlow) -> Option<SoftKey> {
        self.active = false;
        self.running = None;
        if self.invalidated {
            self.pending = None;
            return None;
        }
        self.ready.push(Arc::new(prepared));
        while self.ready.len() > 1
            && (self.ready.len() > MAX_READY
                || self.ready.iter().map(|entry| entry.bytes()).sum::<u64>() > MAX_READY_BYTES)
        {
            let old = self.ready.remove(0);
            retire([old]);
        }
        let next = self.pending.take()?;
        if self.ready.iter().any(|entry| entry.key == next) {
            return None;
        }
        self.active = true;
        self.running = Some(next);
        Some(next)
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.ready.is_empty()
    }

    pub(super) fn invalidate(&mut self) {
        self.invalidated = true;
        self.pending = None;
        retire(self.ready.drain(..));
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
        PreparedGlow {
            key,
            width,
            height,
            image,
            spans,
        }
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
        let (shown, start) = lock(&self.paint).request(key);
        if start {
            let geometry = Arc::clone(self);
            cx.spawn(async move |cx| {
                let mut next = Some(key);
                while let Some(key) = next {
                    let worker = Arc::clone(&geometry);
                    let prepared = cx
                        .background_executor()
                        .spawn(async move { worker.build_prepared(key) })
                        .await;
                    let current = {
                        let mut cache = lock(&geometry.paint);
                        #[cfg(test)]
                        {
                            cache.builds += 1;
                        }
                        next = cache.finish(prepared);
                        !cache.invalidated
                    };
                    cx.update(|cx| {
                        release_retired_glow(cx);
                        if current {
                            cx.refresh_windows();
                        }
                    });
                }
            })
            .detach();
        }
        shown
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
        assert!(lock(&geometry.paint).ready.is_empty());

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
        assert!(!lock(&geometry.paint).active);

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
        assert!(lock(&geometry.paint).ready.len() <= MAX_READY);

        // A render replaced while its glow is being built publishes nothing.
        let mut slots = super::super::GlowSlots::default();
        let path = std::path::Path::new("front.png");
        let old = geometry;
        slots.slots.insert(
            path.to_path_buf(),
            super::super::GlowSlot::Ready {
                geometry: Arc::clone(&old),
            },
        );
        request(cx, &old, 800., 400., red);
        request(cx, &old, 900., 450., red);
        slots.clear();
        cx.run_until_parked();
        assert!(lock(&old.paint).ready.is_empty());
        assert!(!lock(&old.paint).active);
        assert!(request(cx, &old, 800., 400., red).is_none());
        assert!(!lock(&old.paint).active);
    }
}
