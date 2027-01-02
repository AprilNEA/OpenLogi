//! Shared memory budget for every measured render and its prepared glows.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{GlowCache, GlowGeometry, GlowSlot, GlowSlots, lock, paint};

/// Large enough for one maximum-size high-DPI glow and several ordinary views.
pub(super) const MAX_GLOW_CACHE_BYTES: u64 = 96 * 1024 * 1024;

pub(super) fn bytes<T>(count: usize) -> u64 {
    (count as u64).saturating_mul(std::mem::size_of::<T>() as u64)
}

/// A back-reference for trimming the cache when this render's prepared glow grows.
pub(super) struct Owner(pub(super) &'static GlowCache);

impl std::fmt::Debug for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Owner")
    }
}

impl Default for GlowSlots {
    fn default() -> Self {
        Self {
            slots: std::collections::HashMap::default(),
            next_ticket: 0,
            clock: 0,
            budget: MAX_GLOW_CACHE_BYTES,
            owner: None,
        }
    }
}

impl GlowGeometry {
    pub(super) fn bytes(&self) -> u64 {
        let coverage = lock(&self.coverage)
            .as_ref()
            .map_or(0, |coverage| bytes::<super::GlowSpan>(coverage.spans.len()));
        [
            bytes::<Self>(1),
            bytes::<super::GlowSeg>(self.segments.capacity()),
            bytes::<bool>(self.legend.capacity()),
            coverage,
            lock(&self.paint).bytes(),
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }

    fn trimmable(&self) -> bool {
        // Callers check the reference count under the owning cache's lock.
        lock(&self.paint).can_evict()
    }

    /// Updates recency after a paint request and enforces the shared budget.
    pub(super) fn sync_cache(self: &Arc<Self>, touch: bool) {
        if let Some(owner) = self.owner.get() {
            let mut slots = lock(owner.0);
            if touch {
                slots.clock += 1;
                let clock = slots.clock;
                for slot in slots.slots.values_mut() {
                    if let GlowSlot::Ready { geometry, used, .. } = slot
                        && Arc::ptr_eq(geometry, self)
                    {
                        *used = clock;
                        break;
                    }
                }
            }
            slots.trim(None);
        }
    }
}

impl GlowSlots {
    pub(super) fn total_bytes(&self) -> u64 {
        self.slots
            .values()
            .map(|slot| match slot {
                GlowSlot::Ready { geometry, .. } => geometry.bytes(),
                GlowSlot::Building { .. } | GlowSlot::Unlit | GlowSlot::Retryable => 0,
            })
            .fold(0, u64::saturating_add)
    }

    /// Evicts the least recently used renders that no view or worker holds.
    /// Live renders may temporarily exceed the budget; they become eligible
    /// once their views release them.
    pub(super) fn trim(&mut self, preserve: Option<&Path>) {
        let mut total = self.total_bytes();
        if total <= self.budget {
            return;
        }
        let mut candidates: Vec<(bool, u64, PathBuf)> = self
            .slots
            .iter()
            .filter_map(|(path, slot)| match slot {
                GlowSlot::Ready {
                    geometry,
                    used,
                    delivered,
                } if preserve != Some(path.as_path())
                    && Arc::strong_count(geometry) == 1
                    && geometry.trimmable() =>
                {
                    Some((!*delivered, *used, path.clone()))
                }
                _ => None,
            })
            .collect();
        // Delivered renders go first, so a fresh measurement reaches its view.
        candidates.sort_unstable();
        for (_, _, path) in candidates {
            if total <= self.budget {
                break;
            }
            if let Some(GlowSlot::Ready { geometry, .. }) = self.slots.remove(&path) {
                total = total.saturating_sub(geometry.bytes());
                lock(&geometry.paint).invalidate();
            }
        }
    }
}

/// Keeps a render's geometry out of eviction for as long as a window draws it.
pub(crate) struct GlowView {
    geometry: Option<Arc<GlowGeometry>>,
}

impl GlowView {
    fn new(geometry: Option<&Arc<GlowGeometry>>) -> Self {
        Self {
            geometry: geometry.cloned(),
        }
    }
}

impl Drop for GlowView {
    fn drop(&mut self) {
        let Some(geometry) = self.geometry.take() else {
            return;
        };
        let Some(owner) = geometry.owner.get().map(|owner| owner.0) else {
            return;
        };
        drop(geometry);
        lock(owner).trim(None);
    }
}

/// Retains the geometry in the window's element state across consecutive frames.
pub(crate) fn retain_glow_for_view(
    window: &mut gpui::Window,
    cx: &mut gpui::App,
    image_path: &Path,
    geometry: Option<&Arc<GlowGeometry>>,
) {
    let id = gpui::ElementId::NamedChild(
        Arc::new(gpui::ElementId::Path(Arc::from(image_path))),
        "keyboard-glow".into(),
    );
    let previous = window.with_global_id(id, |id, window| {
        window.with_element_state(id, |state: Option<GlowView>, _| {
            if let Some(state) = state {
                let same = match (&state.geometry, geometry) {
                    (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                    (None, None) => true,
                    _ => false,
                };
                if same {
                    return (None, state);
                }
                (Some(state), GlowView::new(geometry))
            } else {
                (None, GlowView::new(geometry))
            }
        })
    });
    drop(previous);
    paint::release_retired_later(cx);
}

#[cfg(test)]
mod tests;
