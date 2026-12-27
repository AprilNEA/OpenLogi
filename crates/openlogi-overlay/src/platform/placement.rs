//! GPUI placement on macOS and Linux.

use gpui::{
    Bounds, DisplayId, Pixels, PlatformDisplay, Point, Size, WindowBounds, WindowOptions, point, px,
};
use tracing::warn;

use crate::notice::{bottom_centre, notice_window_options};
use crate::ring::{Placement, clamp_window_origin, ring_window_options};

/// Captured placement for one invocation, before its windows are opened.
pub(crate) struct RingPlacement {
    alternatives: Vec<Vec<(WindowOptions, Placement)>>,
    #[cfg(target_os = "macos")]
    cocoa_frame: Option<CocoaRect>,
}

impl RingPlacement {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the Windows placement capture is fallible"
    )]
    /// Where to open a ring whose window is `edge` across.
    pub(crate) fn capture(cx: &mut gpui::App, edge: Pixels) -> anyhow::Result<Self> {
        if on_wayland() {
            let displays = cx.displays();
            if !displays.is_empty() {
                // A layer surface names its display. An ordinary window goes
                // where the compositor puts it, and GNOME, which has no layer
                // shell, stacks every display's window on one (#1901).
                let layer_shell = displays
                    .iter()
                    .filter_map(|display| layer_shell_ring(display.as_ref()))
                    .map(|options| (options, Placement::AtPointer))
                    .collect();
                let covering = displays
                    .iter()
                    .map(|display| {
                        (
                            covering_window_options(display.as_ref()),
                            Placement::AtPointer,
                        )
                    })
                    .collect();
                return Ok(Self {
                    alternatives: [layer_shell, covering]
                        .into_iter()
                        .filter(|windows: &Vec<_>| !windows.is_empty())
                        .collect(),
                    #[cfg(target_os = "macos")]
                    cocoa_frame: None,
                });
            }
            warn!("no displays reported; falling back to a positioned Actions Ring window");
        }
        let positioned = positioned_window(cx, edge);
        Ok(Self {
            alternatives: vec![vec![(positioned.options, Placement::Window)]],
            #[cfg(target_os = "macos")]
            cocoa_frame: positioned.cocoa_frame,
        })
    }

    /// Sets of windows to try in order, each window's options paired with how
    /// its view places the panel. The first set that opens a window is the ring.
    #[cfg(not(target_os = "macos"))]
    pub(crate) fn openings(&mut self) -> Vec<Vec<(WindowOptions, Placement)>> {
        std::mem::take(&mut self.alternatives)
    }

    /// Initial hidden `WindowOptions` for opening the reusable macOS ring
    /// window on demand if startup warm-up has not created one yet.
    #[cfg(target_os = "macos")]
    pub(crate) fn hidden_options(&mut self) -> Option<WindowOptions> {
        let mut options = self.alternatives.pop()?.pop()?.0;
        options.show = false;
        Some(options)
    }

    /// Target AppKit frame for repositioning the reused macOS ring window.
    #[cfg(target_os = "macos")]
    pub(crate) const fn cocoa_frame(&self) -> Option<CocoaRect> {
        self.cocoa_frame
    }

    #[cfg(not(target_os = "macos"))]
    #[expect(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "the Windows implementation consumes the captured geometry and can fail"
    )]
    pub(crate) fn show(self, _window: &mut gpui::Window) -> anyhow::Result<()> {
        super::configure_windows();
        Ok(())
    }
}

/// Captured placement for the notice window, before it opens.
pub(crate) struct NoticePlacement {
    attempts: Vec<WindowOptions>,
}

impl NoticePlacement {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the Windows placement capture is fallible"
    )]
    pub(crate) fn capture(cx: &mut gpui::App, size: Size<Pixels>) -> anyhow::Result<Self> {
        let attempts = if on_wayland() {
            wayland_notice_windows(size)
        } else {
            vec![positioned_notice(cx, size)]
        };
        Ok(Self { attempts })
    }

    /// Window options to try in order; the first that opens is the notice.
    pub(crate) fn openings(&mut self) -> Vec<WindowOptions> {
        std::mem::take(&mut self.attempts)
    }

    #[expect(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "the Windows implementation consumes the captured geometry and can fail"
    )]
    pub(crate) fn show(self, _window: &mut gpui::Window) -> anyhow::Result<()> {
        super::configure_windows();
        Ok(())
    }
}

/// How far a window placed at the pointer sits from the cursor's hotspot.
const POINTER_GAP: f32 = 24.0;

/// Captured placement for a small window that sits at the pointer, before it
/// opens.
pub(crate) struct PointerPlacement {
    attempts: Vec<WindowOptions>,
}

impl PointerPlacement {
    #[expect(
        clippy::unnecessary_wraps,
        reason = "the Windows placement capture is fallible"
    )]
    pub(crate) fn capture(
        cx: &mut gpui::App,
        size: Size<Pixels>,
        anchor: super::PointerAnchor,
        base: WindowOptions,
    ) -> anyhow::Result<Self> {
        let attempts = if on_wayland() {
            // Wayland lets no client place its own window: the indicator
            // takes the same screen-edge surface as the other indicators.
            let plain = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::new(Point::default(), size))),
                ..base
            };
            super::IndicatorBackend::current().windows(plain)
        } else {
            vec![positioned_at_pointer(cx, size, anchor, base)]
        };
        Ok(Self { attempts })
    }

    /// Window options to try in order; the first that opens is the window.
    pub(crate) fn openings(&mut self) -> Vec<WindowOptions> {
        std::mem::take(&mut self.attempts)
    }

    #[expect(
        clippy::unnecessary_wraps,
        clippy::unused_self,
        reason = "the Windows implementation consumes the captured geometry and can fail"
    )]
    pub(crate) fn show(self, window: &mut gpui::Window) -> anyhow::Result<()> {
        super::configure_windows();
        super::let_pointer_through(window);
        Ok(())
    }
}

/// `size` placed at the cursor as `anchor` says, kept on the cursor's
/// display.
fn positioned_at_pointer(
    cx: &gpui::App,
    size: Size<Pixels>,
    anchor: super::PointerAnchor,
    base: WindowOptions,
) -> WindowOptions {
    let screen = cursor_screen(cx);
    let area = screen.usable.or(screen.bounds);
    let origin = screen.cursor.map_or_else(
        || area.map_or_else(Point::default, |area| bottom_centre(area, size)),
        |cursor| {
            let gap = px(POINTER_GAP);
            let above = cursor.y - gap - size.height;
            let top = match (anchor, area) {
                (super::PointerAnchor::Centred, _) => cursor.y - size.height / 2.0,
                (super::PointerAnchor::Above, Some(area)) if above < area.origin.y => {
                    cursor.y + gap
                }
                (super::PointerAnchor::Above, _) => above,
            };
            let desired = point(cursor.x - size.width / 2.0, top);
            area.map_or(desired, |area| clamp_window_origin(desired, size, area))
        },
    );
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size))),
        display_id: screen.display_id,
        ..base
    }
}

/// The display under the cursor, in the space GPUI positions its windows in.
struct CursorScreen {
    display_id: Option<DisplayId>,
    /// CoreGraphics global top-left origin of the display (macOS).
    #[cfg(target_os = "macos")]
    display_origin: (f64, f64),
    /// The cursor, when it could be read.
    cursor: Option<Point<Pixels>>,
    /// The whole display.
    bounds: Option<Bounds<Pixels>>,
    /// The part of the display free of the menu bar and the Dock, where the
    /// platform reports it (macOS).
    usable: Option<Bounds<Pixels>>,
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "native cursor coordinates are screen-sized and exactly usable as GPUI f32 pixels"
)]
fn cursor_screen(cx: &gpui::App) -> CursorScreen {
    let cursor = openlogi_hook::cursor_position();
    // macOS GPUI bounds are display-relative; translate the global cursor
    // into the native display's space.
    let native_display = cursor
        .as_ref()
        .and_then(|cursor| super::display_containing(cursor.x, cursor.y));
    if let (Some(cursor), Some(display)) = (&cursor, native_display) {
        return CursorScreen {
            display_id: Some(DisplayId::from(display.id)),
            #[cfg(target_os = "macos")]
            display_origin: display.origin,
            cursor: Some(point(
                px((cursor.x - display.origin.0) as f32),
                px((cursor.y - display.origin.1) as f32),
            )),
            bounds: Some(Bounds::new(
                Point::default(),
                Size::new(px(display.size.0 as f32), px(display.size.1 as f32)),
            )),
            usable: super::usable_area(&display),
        };
    }
    // Linux, or a failed macOS lookup: preserve the GPUI fallback.
    #[cfg(target_os = "linux")]
    let root_size = openlogi_hook::x11_root_size();
    #[cfg(not(target_os = "linux"))]
    let root_size = None;
    let screen = |display: std::rc::Rc<dyn PlatformDisplay>| (display.id(), display.bounds());
    gpui_screen(
        cursor,
        root_size,
        cx.displays().into_iter().map(screen).collect(),
        cx.primary_display().map(screen),
    )
}

/// The cursor's GPUI display among `displays` (id and bounds), with an X11
/// root-window cursor (`root_size` is `Some`) brought into GPUI's logical
/// pixels first.
#[expect(
    clippy::cast_possible_truncation,
    reason = "native cursor coordinates are screen-sized and exactly usable as GPUI f32 pixels"
)]
fn gpui_screen(
    cursor: Option<openlogi_hook::CursorPosition>,
    root_size: Option<(f64, f64)>,
    displays: Vec<(DisplayId, Bounds<Pixels>)>,
    primary: Option<(DisplayId, Bounds<Pixels>)>,
) -> CursorScreen {
    let cursor = cursor.map(|cursor| {
        root_size
            .zip(primary)
            .map_or(cursor, |((root_width, _), (_, bounds))| {
                x11_logical(cursor, root_width, bounds.size.width)
            })
    });
    let cursor_point = cursor
        .as_ref()
        .map(|cursor| point(px(cursor.x as f32), px(cursor.y as f32)));
    let display = cursor_point
        .and_then(|cursor| {
            displays
                .into_iter()
                .find(|(_, bounds)| bounds.contains(&cursor))
        })
        .or(primary);
    CursorScreen {
        display_id: display.map(|(id, _)| id),
        #[cfg(target_os = "macos")]
        display_origin: (0.0, 0.0),
        cursor: cursor_point,
        bounds: display.map(|(_, bounds)| bounds),
        usable: None,
    }
}

/// X11 root coordinates are physical pixels, while GPUI sizes the X screen's
/// display as its physical size divided by GPUI's scale factor (#2833). The
/// ratio of the two is that factor, whichever source GPUI read it from.
fn x11_logical(
    cursor: openlogi_hook::CursorPosition,
    root_width: f64,
    display_width: Pixels,
) -> openlogi_hook::CursorPosition {
    let logical_width = f64::from(display_width.as_f32());
    if root_width <= 0.0 || logical_width <= 0.0 {
        return cursor;
    }
    let scale = root_width / logical_width;
    openlogi_hook::CursorPosition {
        x: cursor.x / scale,
        y: cursor.y / scale,
    }
}

struct PositionedRing {
    options: WindowOptions,
    #[cfg(target_os = "macos")]
    cocoa_frame: Option<CocoaRect>,
}

fn positioned_window(cx: &gpui::App, edge: Pixels) -> PositionedRing {
    ring_on(&cursor_screen(cx), edge)
}

fn ring_on(screen: &CursorScreen, edge: Pixels) -> PositionedRing {
    let size = Size::new(edge, edge);
    let center = screen
        .cursor
        .or_else(|| screen.bounds.map(|bounds| bounds.center()))
        .unwrap_or_default();
    let desired_origin = point(center.x - size.width / 2.0, center.y - size.height / 2.0);
    let origin = screen.bounds.map_or(desired_origin, |display_bounds| {
        clamp_window_origin(desired_origin, size, display_bounds)
    });
    let local_bounds = Bounds::new(origin, size);
    #[cfg(target_os = "macos")]
    let cocoa_frame = super::primary_screen_height().map(|primary_height| {
        cocoa_frame_from_cg(screen.display_origin, local_bounds, primary_height)
    });
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(local_bounds)),
        display_id: screen.display_id,
        ..ring_window_options()
    };
    PositionedRing {
        options,
        #[cfg(target_os = "macos")]
        cocoa_frame,
    }
}

/// The notice at the bottom centre of the cursor's display, above the Dock
/// where the platform reports it.
fn positioned_notice(cx: &gpui::App, size: Size<Pixels>) -> WindowOptions {
    let screen = cursor_screen(cx);
    let origin = screen
        .usable
        .or(screen.bounds)
        .map_or_else(Point::default, |area| bottom_centre(area, size));
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(origin, size))),
        display_id: screen.display_id,
        ..notice_window_options()
    }
}

/// Wayland lets no client place its own window. A layer-shell surface is the
/// sanctioned way to put one at a screen edge, so try that first; a
/// compositor without `wlr-layer-shell` gets an ordinary window it places
/// itself.
fn wayland_notice_windows(size: Size<Pixels>) -> Vec<WindowOptions> {
    let bounds = Some(WindowBounds::Windowed(Bounds::new(Point::default(), size)));
    let plain = WindowOptions {
        window_bounds: bounds,
        ..notice_window_options()
    };
    super::IndicatorBackend::current().windows(plain)
}

/// A backend choice captured before opening preserves both the preferred
/// surface and the ordinary window for compositors that reject layer-shell.
#[cfg(target_os = "linux")]
pub(super) fn wayland_indicator_windows(plain: WindowOptions) -> Vec<WindowOptions> {
    let layer = layer_shell_indicator(plain.window_bounds, plain.app_id.as_deref());
    vec![layer, plain]
}

/// Shared non-focusing layer policy for notices and backlight indicators.
#[cfg(target_os = "linux")]
fn layer_shell_indicator(bounds: Option<WindowBounds>, app_id: Option<&str>) -> WindowOptions {
    use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};

    WindowOptions {
        kind: gpui::WindowKind::LayerShell(LayerShellOptions {
            namespace: app_id.unwrap_or(crate::notice::NOTICE_APP_ID).to_string(),
            layer: Layer::Overlay,
            anchor: Anchor::BOTTOM,
            margin: Some((px(0.0), px(0.0), px(crate::notice::BOTTOM_MARGIN), px(0.0))),
            keyboard_interactivity: KeyboardInteractivity::None,
            ..LayerShellOptions::default()
        }),
        window_bounds: bounds,
        app_id: app_id.map(str::to_string),
        ..notice_window_options()
    }
}

/// The ring's window on `display` as a layer-shell surface over the whole
/// display, above every window and never taking the keyboard, unless the
/// compositor refused one.
///
/// Anchored to all four edges with no size of its own, the surface takes
/// whatever size the compositor gives that display. Display bounds would not
/// do: GPUI derives them from an integer scale, which is wrong under
/// fractional scaling.
#[cfg(target_os = "linux")]
fn layer_shell_ring(display: &dyn PlatformDisplay) -> Option<WindowOptions> {
    use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};

    if super::layer_shell_refused() {
        return None;
    }
    Some(WindowOptions {
        kind: gpui::WindowKind::LayerShell(LayerShellOptions {
            namespace: crate::ring::RING_APP_ID.to_string(),
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
            // Cover the panels too, rather than the area they leave free.
            exclusive_zone: Some(px(-1.0)),
            keyboard_interactivity: KeyboardInteractivity::None,
            ..LayerShellOptions::default()
        }),
        window_bounds: Some(WindowBounds::Windowed(Bounds::default())),
        display_id: Some(display.id()),
        ..ring_window_options()
    })
}

#[cfg(not(target_os = "linux"))]
const fn layer_shell_ring(_display: &dyn PlatformDisplay) -> Option<WindowOptions> {
    None
}

/// Transparent maximized window covering `display`; fullscreen would composite it against black.
fn covering_window_options(display: &dyn PlatformDisplay) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Maximized(display.bounds())),
        display_id: Some(display.id()),
        window_decorations: Some(gpui::WindowDecorations::Client),
        ..ring_window_options()
    }
}

/// Report whether GPUI's own backend selection is Wayland.
pub(super) fn on_wayland() -> bool {
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        gpui::guess_compositor() == "Wayland"
    }
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        false
    }
}

/// A rectangle in AppKit's global space: the origin is the primary display's
/// bottom-left corner, and `y` grows upwards.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CocoaRect {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

/// The usable part of a screen in its display's own top-left-origin space,
/// when the screen with `frame` is the display at `display_origin`.
///
/// `display_origin` is in CoreGraphics' global space, whose origin is the
/// primary display's top-left corner and whose `y` grows downwards. A
/// screen's frame lands there once flipped against the primary display's
/// height; two displays never share an origin, so a match is the display.
#[cfg(any(target_os = "macos", test))]
#[expect(
    clippy::cast_possible_truncation,
    reason = "screen geometry is a few thousand points, exactly usable as GPUI f32 pixels"
)]
pub(crate) fn usable_in_display(
    frame: CocoaRect,
    visible: CocoaRect,
    primary_height: f64,
    display_origin: (f64, f64),
) -> Option<Bounds<Pixels>> {
    let frame_top = frame.y + frame.height;
    let top_left = (frame.x, primary_height - frame_top);
    let same_display =
        (top_left.0 - display_origin.0).abs() < 0.5 && (top_left.1 - display_origin.1).abs() < 0.5;
    same_display.then(|| {
        Bounds::new(
            point(
                px((visible.x - frame.x) as f32),
                px((frame_top - (visible.y + visible.height)) as f32),
            ),
            Size::new(px(visible.width as f32), px(visible.height as f32)),
        )
    })
}

/// Convert display-relative top-left `local_bounds` on a macOS display whose
/// CoreGraphics top-left origin is `display_origin` into an AppKit global
/// bottom-left [`CocoaRect`].
///
/// Matches GPUI's `MacWindow::open` placement algebraically while targeting
/// `NSWindow::setFrame:display:` directly so a reused borderless panel moves
/// cleanly across displays and sizes.
#[cfg(any(target_os = "macos", test))]
pub(crate) fn cocoa_frame_from_cg(
    display_origin: (f64, f64),
    local_bounds: Bounds<Pixels>,
    primary_height: f64,
) -> CocoaRect {
    let x = display_origin.0 + f64::from(local_bounds.origin.x.as_f32());
    let top = display_origin.1 + f64::from(local_bounds.origin.y.as_f32());
    let width = f64::from(local_bounds.size.width.as_f32());
    let height = f64::from(local_bounds.size.height.as_f32());
    CocoaRect {
        x,
        y: primary_height - (top + height),
        width,
        height,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_x11_ring_opens_under_the_pointer_on_a_scaled_screen() {
        // #2833: at 200% the 3840x2160 root is a 1920x1080 GPUI display. The
        // pointer at root (1920, 1080) is GPUI's (960, 540), so a 200 px ring
        // opens at (860, 440). Unscaled, it clamps to the corner (1720, 880).
        let display = (
            DisplayId::from(1),
            Bounds::new(Point::default(), Size::new(px(1920.0), px(1080.0))),
        );
        let cursor = openlogi_hook::CursorPosition {
            x: 1920.0,
            y: 1080.0,
        };
        let screen = gpui_screen(
            Some(cursor),
            Some((3840.0, 2160.0)),
            vec![display],
            Some(display),
        );
        let ring = ring_on(&screen, px(200.0));
        assert_eq!(
            ring.options.window_bounds,
            Some(WindowBounds::Windowed(Bounds::new(
                point(px(860.0), px(440.0)),
                Size::new(px(200.0), px(200.0)),
            )))
        );
        assert_eq!(ring.options.display_id, Some(DisplayId::from(1)));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn notice_layer_surface_keeps_its_own_identity_and_bottom_placement() {
        use gpui::layer_shell::Anchor;

        let size = crate::notice::stack_size(3);
        let bounds = Some(WindowBounds::Windowed(Bounds::new(Point::default(), size)));
        let options = layer_shell_indicator(bounds, Some(crate::notice::NOTICE_APP_ID));
        let gpui::WindowKind::LayerShell(layer) = options.kind else {
            panic!("notices still use layer shell");
        };
        assert_eq!(layer.namespace, crate::notice::NOTICE_APP_ID);
        assert_eq!(layer.anchor, Anchor::BOTTOM);
        assert_eq!(options.window_bounds, bounds);
        assert_eq!(
            options.app_id.as_deref(),
            Some(crate::notice::NOTICE_APP_ID)
        );
    }

    const fn rect(x: f64, y: f64, width: f64, height: f64) -> CocoaRect {
        CocoaRect {
            x,
            y,
            width,
            height,
        }
    }

    #[test]
    fn the_primary_display_loses_its_menu_bar_and_dock() {
        // 1512×982 primary: a 37pt menu bar at the top, a 70pt Dock at the
        // bottom. AppKit's y grows upwards, so the Dock is the low edge.
        let usable = usable_in_display(
            rect(0.0, 0.0, 1512.0, 982.0),
            rect(0.0, 70.0, 1512.0, 875.0),
            982.0,
            (0.0, 0.0),
        );
        assert_eq!(
            usable,
            Some(Bounds::new(
                point(px(0.0), px(37.0)),
                Size::new(px(1512.0), px(875.0)),
            ))
        );
    }

    #[test]
    fn a_secondary_display_is_found_by_its_flipped_origin() {
        // A 1920×1080 display above-right of a 1512×982 primary. CoreGraphics
        // puts its top-left at (1512, -1080); AppKit puts its bottom-left at
        // (1512, 982). Its menu bar is 25pt and it has no Dock.
        let frame = rect(1512.0, 982.0, 1920.0, 1080.0);
        let visible = rect(1512.0, 982.0, 1920.0, 1055.0);
        assert_eq!(
            usable_in_display(frame, visible, 982.0, (1512.0, -1080.0)),
            Some(Bounds::new(
                point(px(0.0), px(25.0)),
                Size::new(px(1920.0), px(1055.0)),
            ))
        );
        assert_eq!(
            usable_in_display(frame, visible, 982.0, (0.0, 0.0)),
            None,
            "a screen is only the display whose origin it shares"
        );
    }

    #[test]
    fn a_dock_on_the_left_moves_the_usable_area_right() {
        let usable = usable_in_display(
            rect(0.0, 0.0, 1440.0, 900.0),
            rect(64.0, 0.0, 1376.0, 875.0),
            900.0,
            (0.0, 0.0),
        );
        assert_eq!(
            usable,
            Some(Bounds::new(
                point(px(64.0), px(25.0)),
                Size::new(px(1376.0), px(875.0)),
            ))
        );
    }

    #[test]
    fn cocoa_frame_matches_primary_and_secondary_displays() {
        // 1512×982 primary: a 360×360 ring placed at top-left (100, 37) lands
        // at AppKit bottom-left (100, 982 - (37 + 360) = 585).
        assert_eq!(
            cocoa_frame_from_cg(
                (0.0, 0.0),
                Bounds::new(point(px(100.0), px(37.0)), Size::new(px(360.0), px(360.0))),
                982.0,
            ),
            rect(100.0, 585.0, 360.0, 360.0)
        );

        // 1920×1080 display above-right of primary: CG origin (1512, -1080),
        // AppKit span y in [982, 2062]. Local (200, 100) with a 400×400 ring
        // sits 100pt below the secondary top -> top = 1962, bottom = 1562.
        assert_eq!(
            cocoa_frame_from_cg(
                (1512.0, -1080.0),
                Bounds::new(point(px(200.0), px(100.0)), Size::new(px(400.0), px(400.0)),),
                982.0,
            ),
            rect(1712.0, 1562.0, 400.0, 400.0)
        );

        // 1440×900 display left-below primary: CG origin (-1440, 982),
        // AppKit span y in [-900, 0]. Local (0, 0) with a 330×330 ring sits
        // flush with the secondary top (y = 0) -> bottom = -330.
        assert_eq!(
            cocoa_frame_from_cg(
                (-1440.0, 982.0),
                Bounds::new(point(px(0.0), px(0.0)), Size::new(px(330.0), px(330.0))),
                982.0,
            ),
            rect(-1440.0, -330.0, 330.0, 330.0)
        );
    }
}
