//! Pre-warmed hidden ring window, opened once when the macOS overlay starts
//! and reused across every Actions Ring invocation.
//!
//! On macOS, creating a fresh GPUI window (`NSPanel` + `CAMetalLayer` + Metal
//! renderer) cost ~81 ms on the first invocation and ~19 ms on every steady-state
//! invocation thereafter. Opening the single reusable `RingView` window hidden at
//! startup, running one off-screen draw to compile Metal pipelines and prime the
//! glyph atlas, and parking it off screen (`orderOut:`) lets every invocation
//! reposition, redraw, and order front the same panel without creating a window.
//!
//! Only macOS pre-creates and reuses a hidden window. Windows starts headless
//! to avoid `DwmFlush` wakeups while the display is off (#1603), and on Linux
//! hidden-window placement is controlled by the compositor.

use gpui::{AppContext as _, AsyncApp, Bounds, WindowBounds, WindowOptions, point, px, size};
use openlogi_core::binding::ActionRingSize;
use tracing::debug;

use crate::platform;
use crate::ring::{Geometry, RingPointer, RingView, ring_window_options, window_title};

/// The reusable ring window, sized like a medium ring, opened hidden and
/// non-focusing.
fn options() -> WindowOptions {
    let edge = px(Geometry::of(ActionRingSize::Medium).window);
    WindowOptions {
        show: false,
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.0), px(0.0)),
            size(edge, edge),
        ))),
        ..ring_window_options()
    }
}

/// Pre-create the single parked `RingView` window if one does not already
/// exist, warm its Metal renderer off screen, and leave it parked for reuse.
///
/// Await it before presenting a ring: an invocation that came while the window
/// was still opening would not find it, and would open a second one.
pub(crate) async fn warm_up(cx: &mut AsyncApp) {
    let exists = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .any(|handle| handle.downcast::<RingView>().is_some())
    });
    if exists {
        return;
    }
    let pointer = cx.new(|_| RingPointer::default());
    let title = window_title();
    let opened = cx.open_window(options(), move |window, cx| {
        window.set_window_title(&title);
        cx.new(|cx| RingView::new_warming(pointer, window, cx))
    });
    let handle = match opened.await {
        Ok(handle) => handle,
        Err(error) => {
            debug!(%error, "could not pre-create the reusable ring window");
            return;
        }
    };
    let mac_window = handle
        .update(cx, |_, window, _| platform::mac_ring_window(window))
        .ok()
        .flatten();
    if let Some(mac_window) = mac_window {
        // Run outside `App::update` so GPUI's `displayLayer:` callback can
        // borrow `App` cleanly for the off-screen warm-up draw.
        mac_window.warm_up();
    }
    let _ = handle.update(cx, |view, _, cx| view.finish_warm_up(cx));
}

#[cfg(test)]
mod tests;
