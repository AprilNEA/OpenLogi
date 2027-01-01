//! Native window policy for the standalone overlay: the Actions Ring and its
//! notices.

#[cfg(not(target_os = "windows"))]
mod placement;
// Keep Windows geometry tests runnable on the host; only native.rs needs Win32.
#[cfg(any(target_os = "windows", test))]
mod windows;

#[cfg(not(target_os = "windows"))]
pub(crate) use placement::{NoticePlacement, RingPlacement};
#[cfg(target_os = "windows")]
pub(crate) use windows::{NoticePlacement, RingPlacement};

#[cfg(target_os = "linux")]
use std::sync::atomic::{AtomicBool, Ordering};

use tracing::{debug, warn};

pub(crate) fn window_options(app_id: &str) -> gpui::WindowOptions {
    gpui::WindowOptions {
        titlebar: None,
        focus: false,
        show: true,
        kind: gpui::WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: gpui::WindowBackgroundAppearance::Transparent,
        app_id: Some(app_id.to_owned()),
        ..gpui::WindowOptions::default()
    }
}

#[derive(Clone, Copy)]
pub(crate) enum IndicatorBackend {
    /// The compositor places the surface, so it needs the margin itself.
    #[cfg(target_os = "linux")]
    WaylandLayerShell {
        bottom_margin: gpui::Pixels,
    },
    Plain,
}

impl IndicatorBackend {
    #[cfg_attr(
        not(target_os = "linux"),
        expect(
            unused_variables,
            reason = "only a layer-shell surface is placed by its margin"
        )
    )]
    pub(crate) fn current(bottom_margin: gpui::Pixels) -> Self {
        #[cfg(target_os = "linux")]
        if placement::on_wayland() && !layer_shell_refused() {
            return Self::WaylandLayerShell { bottom_margin };
        }
        Self::Plain
    }

    /// In preference order, retaining the original as fallback.
    pub(crate) fn windows(self, plain: gpui::WindowOptions) -> Vec<gpui::WindowOptions> {
        match self {
            #[cfg(target_os = "linux")]
            Self::WaylandLayerShell { bottom_margin } => {
                placement::wayland_indicator_windows(plain, bottom_margin)
            }
            Self::Plain => vec![plain],
        }
    }

    pub(crate) async fn open<H>(
        self,
        options: gpui::WindowOptions,
        open: impl AsyncFnMut(gpui::WindowOptions) -> anyhow::Result<H>,
    ) -> Option<H> {
        let alternatives = self
            .windows(options)
            .into_iter()
            .map(|options| vec![options])
            .collect();
        open_first(alternatives, open).await
    }
}

/// Await each presentation so the next observation can find every window opened here.
pub(crate) async fn present_indicator<V: gpui::Render + Clone + 'static>(
    cx: &mut gpui::AsyncApp,
    shown: Option<V>,
    options: fn(&mut gpui::App) -> gpui::WindowOptions,
    title: String,
) {
    use gpui::{AnyWindowHandle, AppContext as _, WindowHandle};

    let open: Vec<WindowHandle<V>> = cx.update(|cx| {
        cx.windows()
            .iter()
            .filter_map(AnyWindowHandle::downcast)
            .collect()
    });
    let Some(shown) = shown else {
        for view in open {
            let _ = view.update(cx, |_, window, _| window.remove_window());
        }
        return;
    };
    if open.is_empty() {
        let (options, backend) = cx.update(|cx| {
            let backend = IndicatorBackend::current(crate::notice::indicator_margin(cx));
            (options(cx), backend)
        });
        backend
            .open(options, async |options| {
                let shown = shown.clone();
                let title = title.clone();
                cx.open_window(options, move |window, cx| {
                    window.set_window_title(&title);
                    #[cfg(target_os = "windows")]
                    if let Err(error) = windows::configure_indicator(window) {
                        warn!(%error, "could not configure the indicator window");
                    }
                    cx.new(|_| shown)
                })
                .await
            })
            .await;
        return;
    }
    for view in open {
        let _ = view.update(cx, |view, window, cx| {
            window.set_window_title(&title);
            *view = shown.clone();
            cx.notify();
        });
    }
}

/// Each alternative is a whole set of windows, best first. Within a set, one
/// window that fails to open must not sink the others; a set that opens none
/// gives way to the next. A refusal the compositor repeats for the rest of the
/// process ends its set at once.
pub(crate) async fn open_first<W, H>(
    alternatives: Vec<Vec<W>>,
    open: impl AsyncFnMut(W) -> anyhow::Result<H>,
) -> Option<H> {
    open_first_with(alternatives, open, refused_for_good).await
}

async fn open_first_with<W, H>(
    alternatives: Vec<Vec<W>>,
    mut open: impl AsyncFnMut(W) -> anyhow::Result<H>,
    refused_for_good: impl Fn(&anyhow::Error) -> bool,
) -> Option<H> {
    let last = alternatives.len().saturating_sub(1);
    for (index, windows) in alternatives.into_iter().enumerate() {
        let mut first = None;
        for window in windows {
            match open(window).await {
                Ok(handle) => {
                    first.get_or_insert(handle);
                }
                Err(error) if refused_for_good(&error) => {
                    debug!(%error, "the compositor refuses this kind of overlay window");
                    break;
                }
                Err(error) if index == last => warn!(%error, "could not open an overlay window"),
                Err(error) => debug!(%error, "could not open a preferred overlay window"),
            }
        }
        if first.is_some() {
            return first;
        }
    }
    None
}

/// GPUI binds the compositor's globals once, when it connects, so a refusal
/// holds for the life of the process. Asking again would only be refused
/// again, and each refused request leaves behind the `wl_surface` GPUI
/// created for it.
#[cfg(target_os = "linux")]
static LAYER_SHELL_REFUSED: AtomicBool = AtomicBool::new(false);

/// The compositor then refuses for the rest of the process, so a refusal is
/// remembered.
#[cfg(target_os = "linux")]
fn refused_for_good(error: &anyhow::Error) -> bool {
    let refused = error
        .downcast_ref::<gpui::layer_shell::LayerShellNotSupportedError>()
        .is_some();
    if refused {
        LAYER_SHELL_REFUSED.store(true, Ordering::Relaxed);
    }
    refused
}

/// Only a Wayland compositor refuses a kind of window for good.
#[cfg(not(target_os = "linux"))]
const fn refused_for_good(_error: &anyhow::Error) -> bool {
    false
}

#[cfg(target_os = "linux")]
pub(crate) fn layer_shell_refused() -> bool {
    LAYER_SHELL_REFUSED.load(Ordering::Relaxed)
}

/// Keep the overlay out of the Dock and app switcher.
#[cfg(target_os = "macos")]
pub fn configure_application() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    if let Some(marker) = MainThreadMarker::new() {
        NSApplication::sharedApplication(marker)
            .setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    }
}

#[cfg(target_os = "macos")]
fn configure_ns_window(window: &objc2_app_kit::NSWindow) {
    use objc2_app_kit::{NSPanel, NSWindowStyleMask};

    // Only write styleMask when it differs: rewriting an identical style mask
    // forces AppKit to rebuild window chrome/backing state on reused panels.
    if window.styleMask() != NSWindowStyleMask::NonactivatingPanel {
        window.setStyleMask(NSWindowStyleMask::NonactivatingPanel);
    }
    if window.hasShadow() {
        window.setHasShadow(false);
    }
    if let Some(panel) = window.downcast_ref::<NSPanel>() {
        panel.setBecomesKeyOnlyIfNeeded(true);
    }
}

#[cfg(target_os = "macos")]
fn configure_ring_ns_window(window: &objc2_app_kit::NSWindow) {
    use objc2_app_kit::NSWindowAnimationBehavior;

    configure_ns_window(window);
    // Disable AppKit's utility-window fade on orderOut/orderFront so hiding
    // clears NSWindowOcclusionState::Visible immediately (stopping GPUI's
    // CVDisplayLink) and rapid re-invocations never collide with a fade-out.
    if window.animationBehavior() != NSWindowAnimationBehavior::None {
        window.setAnimationBehavior(NSWindowAnimationBehavior::None);
    }
}

/// A panel becomes key when it is clicked unless it becomes key only if
/// needed, and a key non-activating panel takes the keyboard from the
/// frontmost app. The agent posts a slot's shortcut while the clicked ring is
/// still closing, so the keys reached the ring, which beeped, instead of the
/// app (#1625). The overlay reads no keyboard input, and GPUI's view does not
/// claim `needsPanelToBecomeKey`, so the panel never becomes key.
#[cfg(target_os = "macos")]
pub fn configure_windows() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSApplication;

    if let Some(marker) = MainThreadMarker::new() {
        for window in NSApplication::sharedApplication(marker).windows() {
            configure_ns_window(&window);
        }
    }
}

/// In AppKit points. Converts CoreGraphics' global top-left coordinates to
/// AppKit's global bottom-left space.
#[cfg(target_os = "macos")]
pub(crate) fn primary_screen_height() -> Option<f64> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;

    let screens = NSScreen::screens(MainThreadMarker::new()?);
    screens
        .firstObject()
        .map(|screen| screen.frame().size.height)
}

/// Operations that trigger AppKit resize/move/display delegate callbacks
/// (`setFrame:display:`, `display`) run on this handle **outside** `App::update`
/// so GPUI's synchronous callbacks can borrow `App` cleanly to resync scale
/// factor, viewport size, and paint the new frame before `orderFront:`.
#[cfg(target_os = "macos")]
pub(crate) struct MacRingWindow {
    window: objc2::rc::Retained<objc2_app_kit::NSWindow>,
    view: objc2::rc::Retained<objc2_app_kit::NSView>,
}

#[cfg(target_os = "macos")]
impl MacRingWindow {
    /// Place a click-through microphone badge without activating the app.
    pub(crate) fn show_microphone_badge(&self, frame: objc2_foundation::NSRect) {
        use objc2_app_kit::{NSStatusWindowLevel, NSWindowCollectionBehavior};
        configure_ns_window(&self.window);
        self.window.setIgnoresMouseEvents(true);
        self.window.setHidesOnDeactivate(false);
        self.window.setCollectionBehavior(
            NSWindowCollectionBehavior::CanJoinAllSpaces
                | NSWindowCollectionBehavior::FullScreenAuxiliary
                | NSWindowCollectionBehavior::Stationary
                | NSWindowCollectionBehavior::IgnoresCycle,
        );
        self.window.setLevel(NSStatusWindowLevel);
        self.window.setFrame_display(frame, false);
        self.view.setNeedsDisplay(true);
        self.view.display();
        self.window.orderFrontRegardless();
    }

    /// Draws once while ordered out so Metal pipelines and SVG assets are warm
    /// before the first invocation.
    pub(crate) fn warm_up(&self) {
        configure_ring_ns_window(&self.window);
        self.view.setNeedsDisplay(true);
        self.view.display();
        self.window.orderOut(None);
    }

    pub(crate) fn place_and_show(&self, rect: placement::CocoaRect) {
        use objc2_foundation::{NSPoint, NSRect, NSSize};

        // If replacing an already-visible ring, order out first so the prior
        // session cannot flash at the new coordinates before the redraw lands.
        if self.window.isVisible() {
            self.window.orderOut(None);
        }
        configure_ring_ns_window(&self.window);
        let frame = NSRect::new(
            NSPoint::new(rect.x, rect.y),
            NSSize::new(rect.width, rect.height),
        );
        if self.window.frame() != frame {
            self.window.setFrame_display(frame, false);
        }
        self.view.setNeedsDisplay(true);
        self.view.display();
        self.window.orderFront(None);
    }
}

/// `None` for headless test windows or off the main thread.
#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "borrow GPUI's live NSView from AppKitWindowHandle on the main thread"
)]
pub(crate) fn mac_ring_window(window: &gpui::Window) -> Option<MacRingWindow> {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::NSView;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    let _mtm = MainThreadMarker::new()?;
    let RawWindowHandle::AppKit(handle) = HasWindowHandle::window_handle(window).ok()?.as_raw()
    else {
        return None;
    };
    // SAFETY: `window` is borrowed on the main thread, so its `GPUIView`
    // (`NSView`) is alive for the duration of this call; `retain` extends
    // ownership safely via `Retained<NSView>`.
    let view_ref = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
    let ns_window = view_ref.window()?;
    let view = Retained::from(view_ref);
    Some(MacRingWindow {
        window: ns_window,
        view,
    })
}

/// AppKit notifies GPUI's `windowDidChangeOcclusionState:` without `Visible`,
/// which stops `CVDisplayLink` until the panel is ordered front again.
#[cfg(target_os = "macos")]
pub(crate) fn hide_ring_window(window: &gpui::Window) {
    if let Some(mac_window) = mac_ring_window(window) {
        mac_window.window.orderOut(None);
    }
}

/// No native application policy is required away from macOS.
#[cfg(not(target_os = "macos"))]
pub fn configure_application() {}

/// Linux needs no additional native window configuration here.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn configure_windows() {}

/// Create and drop on the main thread.
#[cfg(target_os = "macos")]
pub struct ClickAwayMonitor(objc2::rc::Retained<objc2::runtime::AnyObject>);

#[cfg(target_os = "macos")]
impl Drop for ClickAwayMonitor {
    #[expect(
        unsafe_code,
        reason = "NSEvent::removeMonitor is plain AppKit FFI; the token is exactly what addGlobalMonitor returned"
    )]
    fn drop(&mut self) {
        // SAFETY: `self.0` is the monitor token returned by
        // `addGlobalMonitorForEventsMatchingMask_handler`, removed only once.
        unsafe { objc2_app_kit::NSEvent::removeMonitor(&self.0) };
    }
}

/// Global `NSEvent` monitors never see events routed to this process's own
/// windows and cannot consume the events they observe — together exactly the
/// ring's click-away contract: clicks on the ring keep hitting the GPUI
/// handlers they always did, while a click anywhere else can dismiss the ring
/// without being swallowed. Must be called on the main thread (returns `None`
/// off it); the handler runs on the main run loop.
#[cfg(target_os = "macos")]
pub fn watch_clicks_outside(on_mouse_down: impl Fn() + 'static) -> Option<ClickAwayMonitor> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSEvent, NSEventMask};

    MainThreadMarker::new()?;
    let handler: block2::RcBlock<dyn Fn(std::ptr::NonNull<NSEvent>)> =
        block2::RcBlock::new(move |_event| on_mouse_down());
    NSEvent::addGlobalMonitorForEventsMatchingMask_handler(
        NSEventMask::LeftMouseDown | NSEventMask::RightMouseDown | NSEventMask::OtherMouseDown,
        &handler,
    )
    .map(ClickAwayMonitor)
}

/// Away from macOS no global click monitor is available; the ring keeps its
/// in-window dismissal paths (center ×, slot activation, timeout).
#[cfg(not(target_os = "macos"))]
pub struct ClickAwayMonitor(());

#[cfg(not(target_os = "macos"))]
pub fn watch_clicks_outside(_on_mouse_down: impl Fn() + 'static) -> Option<ClickAwayMonitor> {
    None
}

/// In the same top-left-origin global point space that
/// `openlogi_hook::cursor_position()` reports.
#[cfg(not(target_os = "windows"))]
pub struct CursorDisplay {
    /// On macOS the `CGDirectDisplayID`, numerically equal to GPUI's `DisplayId`
    /// for the same display.
    pub id: u64,
    /// Global origin (top-left corner) of the display, in points.
    pub origin: (f64, f64),
    /// Display size in points.
    pub size: (f64, f64),
}

/// GPUI's `PlatformDisplay::bounds()` zeroes every display's origin (window
/// bounds are display-relative), so mapping a global cursor position to its
/// display has to go through CoreGraphics.
#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "CGGetActiveDisplayList/CGDisplayBounds are plain C FFI; GPUI exposes no global display bounds"
)]
pub fn display_containing(x: f64, y: f64) -> Option<CursorDisplay> {
    use core_graphics::display::{CGDisplayBounds, CGGetActiveDisplayList};

    const MAX_DISPLAYS: u32 = 32;
    let mut ids = [0u32; MAX_DISPLAYS as usize];
    let mut count = 0u32;
    // SAFETY: the list write is bounded by the capacity we pass; `count`
    // reports how many entries were actually filled.
    let result = unsafe { CGGetActiveDisplayList(MAX_DISPLAYS, ids.as_mut_ptr(), &raw mut count) };
    if result != 0 {
        return None;
    }
    ids.iter().take(count as usize).find_map(|&id| {
        // SAFETY: side-effect-free C getter on an id from the active list.
        let bounds = unsafe { CGDisplayBounds(id) };
        let contains = x >= bounds.origin.x
            && x < bounds.origin.x + bounds.size.width
            && y >= bounds.origin.y
            && y < bounds.origin.y + bounds.size.height;
        contains.then(|| CursorDisplay {
            id: u64::from(id),
            origin: (bounds.origin.x, bounds.origin.y),
            size: (bounds.size.width, bounds.size.height),
        })
    })
}

/// On Linux the GPUI display list already carries global origins, so there is
/// nothing to resolve natively.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn display_containing(_x: f64, _y: f64) -> Option<CursorDisplay> {
    None
}

/// Without the menu bar and the Dock, in the display's own top-left-origin
/// points. AppKit reports this per `NSScreen`, in its own bottom-left-origin
/// global space.
#[cfg(target_os = "macos")]
pub fn usable_area(display: &CursorDisplay) -> Option<gpui::Bounds<gpui::Pixels>> {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;

    let screens = NSScreen::screens(MainThreadMarker::new()?);
    let primary_height = screens.firstObject()?.frame().size.height;
    screens.to_vec().iter().find_map(|screen| {
        let (frame, visible) = (screen.frame(), screen.visibleFrame());
        placement::usable_in_display(
            placement::CocoaRect {
                x: frame.origin.x,
                y: frame.origin.y,
                width: frame.size.width,
                height: frame.size.height,
            },
            placement::CocoaRect {
                x: visible.origin.x,
                y: visible.origin.y,
                width: visible.size.width,
                height: visible.size.height,
            },
            primary_height,
            display.origin,
        )
    })
}

/// Linux resolves no native display, so there is no usable area to report.
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
pub fn usable_area(_display: &CursorDisplay) -> Option<gpui::Bounds<gpui::Pixels>> {
    None
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use futures_lite::future::block_on;

    use super::*;

    type Attempt = (&'static str, Result<(), &'static str>);

    /// `refusal` is the one failure the compositor repeats for good.
    fn open(
        alternatives: Vec<Vec<Attempt>>,
        refusal: &'static str,
    ) -> (Option<&'static str>, Vec<&'static str>) {
        let tried = RefCell::new(Vec::new());
        let opened = block_on(open_first_with(
            alternatives,
            async |(name, outcome)| {
                tried.borrow_mut().push(name);
                outcome.map(|()| name).map_err(anyhow::Error::msg)
            },
            |error| error.to_string() == refusal,
        ));
        (opened, tried.into_inner())
    }

    #[test]
    fn the_first_set_that_opens_a_window_is_the_only_one_opened() {
        let (opened, tried) = open(
            vec![
                vec![("left", Ok(())), ("right", Ok(()))],
                vec![("fallback", Ok(()))],
            ],
            "refused",
        );
        assert_eq!(opened, Some("left"));
        assert_eq!(tried, ["left", "right"]);
    }

    #[test]
    fn one_window_that_fails_does_not_sink_the_rest_of_its_set() {
        let (opened, tried) = open(
            vec![
                vec![("left", Err("lost its output")), ("right", Ok(()))],
                vec![("fallback", Ok(()))],
            ],
            "refused",
        );
        assert_eq!(opened, Some("right"));
        assert_eq!(tried, ["left", "right"]);
    }

    #[test]
    fn a_set_that_opens_nothing_gives_way_to_the_next() {
        let (opened, tried) = open(
            vec![
                vec![("left", Err("failed")), ("right", Err("failed"))],
                vec![("fallback", Ok(()))],
            ],
            "refused",
        );
        assert_eq!(opened, Some("fallback"));
        assert_eq!(tried, ["left", "right", "fallback"]);
    }

    #[test]
    fn a_refusal_for_good_ends_its_set_at_once() {
        let (opened, tried) = open(
            vec![
                vec![("left", Err("refused")), ("right", Ok(()))],
                vec![("fallback", Ok(()))],
            ],
            "refused",
        );
        assert_eq!(opened, Some("fallback"));
        assert_eq!(
            tried,
            ["left", "fallback"],
            "the rest of the set is not asked for"
        );
    }

    #[test]
    fn nothing_opens_when_every_set_fails() {
        let (opened, tried) = open(
            vec![
                vec![("left", Err("refused"))],
                vec![("fallback", Err("failed"))],
            ],
            "refused",
        );
        assert_eq!(opened, None);
        assert_eq!(tried, ["left", "fallback"]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_layer_shell_refusal_ends_its_set_and_is_remembered() {
        assert!(!refused_for_good(&anyhow::anyhow!("lost its output")));
        let mut tried = Vec::new();
        let opened = block_on(open_first(
            vec![vec!["left", "right"], vec!["fallback"]],
            async |name| {
                tried.push(name);
                if name == "fallback" {
                    Ok(name)
                } else {
                    Err(anyhow::Error::from(
                        gpui::layer_shell::LayerShellNotSupportedError,
                    ))
                }
            },
        ));
        assert_eq!(opened, Some("fallback"));
        assert_eq!(tried, ["left", "fallback"]);
        assert!(layer_shell_refused());
    }
}
