//! Application windows — the main window plus the auxiliary ones (Settings,
//! Add Device, …) — and a registry that keeps each one a singleton. About and
//! Updates are pages inside Settings, not their own windows.
//!
//! macOS apps open exactly one Settings window: re-triggering the menu item, ⌘,
//! or a footer link focuses the existing window rather than stacking a second
//! copy. [`WindowRegistry`] holds a [`WindowSlot`] per window;
//! [`open_or_focus`] activates the window when it is still open, otherwise
//! opens a fresh one wired for per-window light/dark tracking via
//! [`crate::ui::theme::apply_from_settings`].
//!
//! Every window opens through a [`WindowFit`], which shrinks its authored size
//! and floor to the display's work area so none starts with its titlebar or
//! lower edge off-screen.

pub mod add_device;
pub mod flow;
pub mod main_window;
pub mod settings;
pub mod unpair_failed;
pub mod update_consent;

#[cfg(test)]
mod tests;

use crate::ui::theme::Typography as _;
use gpui::{
    App, AppContext as _, Bounds, Context, Decorations, Entity, Global, IntoElement,
    ParentElement as _, Pixels, Point, Render, SharedString, Size, Styled as _, Subscription,
    TitlebarOptions, Window, WindowBounds, WindowHandle, WindowOptions, div, px,
};
use gpui_kit::component::{ActiveTheme as _, Root, TitleBar};
use openlogi_core::brand::APP_ID;
use tracing::warn;

/// Logical room kept around a window's client area for the native frame, so
/// the *outer* window fits the work area and not just its content.
///
/// gpui treats [`WindowBounds`] and `window_min_size` as the client area and
/// grows the frame outside it. Windows splits its frame (about 39 × 16 px at
/// 100 % and 150 % scaling) evenly around the client, so a client as tall as
/// the work area pushes the titlebar off the top. macOS pins the frame's
/// top-left to the client origin, so its 28 pt titlebar hangs below the
/// client instead. A centred client fits on both while each side keeps half
/// of this allowance.
const FRAME_ALLOWANCE: Size<Pixels> = Size {
    width: px(24.),
    height: px(56.),
};

/// Where a new window opens and how far the user may shrink it, fitted to the
/// work area of the display it opens on.
///
/// Each window is authored for a preferred size and a content floor. When the
/// work area — the display less the taskbar, dock or menu bar — cannot hold
/// them with the native frame, both shrink to what fits, centred in that area.
/// A 1920×1080 laptop at 150 % scaling offers only 1280×680 logical px above
/// the Windows taskbar, and a window opened taller than that has its titlebar
/// and lower edge off-screen, so it can be neither moved nor resized (#2169).
/// Below the authored floor the content may crowd, which still beats a window
/// the user cannot reach.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowFit {
    bounds: Bounds<Pixels>,
    min_size: Size<Pixels>,
}

impl WindowFit {
    /// Fit a window authored for `preferred`, with a floor of `min_size`, onto
    /// the primary display — where gpui opens a window that names no display.
    /// With no display reported, the window keeps its authored geometry.
    pub fn on_primary_display(preferred: Size<Pixels>, min_size: Size<Pixels>, cx: &App) -> Self {
        match cx.primary_display() {
            Some(display) => Self::within(display.visible_bounds(), preferred, min_size),
            None => Self {
                bounds: Bounds::new(Point::default(), preferred),
                min_size,
            },
        }
    }

    /// Fit a window authored for `preferred`, with a floor of `min_size`, into
    /// `work_area`.
    fn within(work_area: Bounds<Pixels>, preferred: Size<Pixels>, min_size: Size<Pixels>) -> Self {
        let room = Size {
            width: (work_area.size.width - FRAME_ALLOWANCE.width).max(Pixels::ZERO),
            height: (work_area.size.height - FRAME_ALLOWANCE.height).max(Pixels::ZERO),
        };
        let size = preferred.min(&room);
        Self {
            bounds: Bounds::centered_at(work_area.center(), size),
            min_size: min_size.min(&size),
        }
    }
}

impl WindowFit {
    /// The clamped window bounds for this fit.
    pub(crate) const fn bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    /// Fit a remembered `saved` frame into `work_area` while preserving
    /// [`FRAME_ALLOWANCE`] margins for the native window chrome and lowering
    /// `min_size` to what this display can hold.
    pub(crate) fn saved_within(
        work_area: Bounds<Pixels>,
        saved: Bounds<Pixels>,
        min_size: Size<Pixels>,
    ) -> Self {
        let room = Size {
            width: (work_area.size.width - FRAME_ALLOWANCE.width).max(Pixels::ZERO),
            height: (work_area.size.height - FRAME_ALLOWANCE.height).max(Pixels::ZERO),
        };
        let floor = min_size.min(&room);
        let size =
            Size {
                width: px(f32::from(saved.size.width)
                    .clamp(f32::from(floor.width), f32::from(room.width))),
                height: px(f32::from(saved.size.height)
                    .clamp(f32::from(floor.height), f32::from(room.height))),
            };
        let half_w = (FRAME_ALLOWANCE.width / 2.).min(work_area.size.width / 2.);
        let half_h = (FRAME_ALLOWANCE.height / 2.).min(work_area.size.height / 2.);
        let min_x = f32::from(work_area.origin.x + half_w);
        let min_y = f32::from(work_area.origin.y + half_h);
        let max_x =
            f32::from(work_area.origin.x + work_area.size.width - half_w - size.width).max(min_x);
        let max_y =
            f32::from(work_area.origin.y + work_area.size.height - half_h - size.height).max(min_y);
        let origin = Point::new(
            px(f32::from(saved.origin.x).clamp(min_x, max_x)),
            px(f32::from(saved.origin.y).clamp(min_y, max_y)),
        );
        Self {
            bounds: Bounds::new(origin, size),
            min_size: floor,
        }
    }
}

impl From<WindowFit> for WindowOptions {
    fn from(fit: WindowFit) -> Self {
        Self {
            window_bounds: Some(WindowBounds::Windowed(fit.bounds)),
            window_min_size: Some(fit.min_size),
            ..Self::default()
        }
    }
}

/// Something to do once a window is open; see [`when_open`].
type OnOpen = Box<dyn FnOnce(&mut App)>;

/// One singleton window's place in the [`WindowRegistry`].
#[derive(Default)]
pub enum WindowSlot {
    #[default]
    Closed,
    /// GPUI has been asked for the window and has not opened it yet. Holds
    /// what [`when_open`] runs once it is up.
    Opening(Vec<OnOpen>),
    /// The window opened. The user may have closed it since.
    Open(WindowHandle<Root>),
}

impl WindowSlot {
    /// The window, once it has opened.
    #[must_use]
    pub fn handle(&self) -> Option<WindowHandle<Root>> {
        match self {
            Self::Open(handle) => Some(*handle),
            Self::Closed | Self::Opening(_) => None,
        }
    }
}

/// Names one window's slot in the registry.
type SlotOf = fn(&mut WindowRegistry) -> &mut WindowSlot;

/// One slot per singleton window, stored as a GPUI global so the menu actions
/// and footer links can find an already-open window and focus it.
#[derive(Default)]
pub struct WindowRegistry {
    /// The primary app window. Held so the dock-icon reopen handler can bring
    /// it back after the user closes it while the app keeps running in the
    /// background (mouse hook + watchers).
    pub main: WindowSlot,
    pub(crate) last_saved_main_frame: Option<main_window::WindowState>,
    pub settings: WindowSlot,
    pub add_device: WindowSlot,
    pub flow: WindowSlot,
    pub update_consent: WindowSlot,
}

impl Global for WindowRegistry {}

/// Ask GPUI for the window of `slot` and activate it once it is up.
///
/// GPUI opens a window after this returns, so the slot reads
/// [`WindowSlot::Opening`] until then: a second request in between must not
/// open a duplicate.
fn open_in_slot(
    slot: SlotOf,
    options: WindowOptions,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<Root> + 'static,
    cx: &mut App,
) {
    *slot(cx.default_global()) = WindowSlot::Opening(Vec::new());
    let opened = cx.open_window(options, build);
    cx.spawn(async move |cx| {
        let opened = opened.await;
        cx.update(|cx| {
            let entry = slot(cx.default_global());
            match opened {
                Ok(handle) => {
                    let requested = std::mem::replace(entry, WindowSlot::Open(handle));
                    let _ = handle.update(cx, |_, window, _| window.activate_window());
                    if let WindowSlot::Opening(waiting) = requested {
                        for run in waiting {
                            run(cx);
                        }
                    }
                }
                Err(error) => {
                    *entry = WindowSlot::Closed;
                    warn!(%error, "could not open a window");
                }
            }
        });
    })
    .detach();
}

/// Run `then` once the window of `slot` is open: now if it is, or after the
/// opening already under way. A window that fails to open drops `then`.
fn when_open(slot: SlotOf, then: impl FnOnce(&mut App) + 'static, cx: &mut App) {
    match slot(cx.default_global()) {
        WindowSlot::Closed => {}
        WindowSlot::Opening(waiting) => waiting.push(Box::new(then)),
        WindowSlot::Open(_) => then(cx),
    }
}

/// Whether this window has to draw its own titlebar.
///
/// Only when the compositor actually declined server-side decorations. GNOME's
/// Mutter does not implement `xdg-decoration`, so gpui falls back to
/// client-side and nothing paints the chrome unless we do — which is why the
/// titlebar used to be drawn on Linux unconditionally. KWin *does* implement
/// it and hands back a real server-side titlebar, so that blanket rule put a
/// second one underneath it (#890).
///
/// macOS and Windows always report `Server` here, so the single check covers
/// every platform without a `cfg`.
#[must_use]
pub fn needs_client_titlebar(window: &Window) -> bool {
    matches!(window.window_decorations(), Decorations::Client { .. })
}

/// Titlebar options for an app window.
///
/// Every platform carries `title`, so the window is named before it first
/// maps. A Wayland compositor answers the initial commit with a configure
/// built from the window rules that match at that moment: niri sizes a new
/// window by its `default-*` rules then, and a title set only after
/// `open_window` returns misses them (#2342).
///
/// On Linux the options are also transparent so the view *can* draw a
/// client-side [`TitleBar`] (see [`aux_title_bar`]) on the compositors that
/// leave it to the app. Whether it actually does is
/// [`needs_client_titlebar`]'s call, made per window from what the compositor
/// negotiated. On macOS / Windows the native titlebar shows `title`.
pub fn titlebar_options(title: impl Into<SharedString>) -> TitlebarOptions {
    let title = Some(title.into());
    if cfg!(target_os = "linux") {
        TitlebarOptions {
            title,
            ..TitleBar::title_bar_options()
        }
    } else {
        TitlebarOptions {
            title,
            appears_transparent: false,
            traffic_light_position: None,
        }
    }
}

/// Whether the main window draws its caption inside its own top bar instead of
/// under a native one. Windows only: the native bar there is a plain strip the
/// top bar can replace, and [`crate::ui::caption`] gives the OS its controls.
pub const CAPTION_IN_HEADER: bool = cfg!(target_os = "windows");

/// Titlebar options for the main window; see [`CAPTION_IN_HEADER`]. The title
/// stays set so the taskbar and Alt-Tab keep naming the window.
pub fn main_titlebar_options(title: impl Into<SharedString>) -> TitlebarOptions {
    TitlebarOptions {
        appears_transparent: CAPTION_IN_HEADER || cfg!(target_os = "linux"),
        ..titlebar_options(title)
    }
}

/// Client-side window titlebar for auxiliary windows: window controls
/// (minimize / maximize / close on Linux + Windows), the drag region, and the
/// window `title` centred. Each auxiliary view renders this as the top of its
/// layout so the window has a titlebar and controls on Linux, where the
/// compositor declines server-side decorations and gpui's client-side fallback
/// is otherwise unpainted. On macOS the widget reserves the traffic-light space.
pub fn aux_title_bar(title: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    let title = title.into();
    TitleBar::new().child(
        div()
            .flex_1()
            .flex()
            .items_center()
            .justify_center()
            .text_body()
            .text_color(cx.theme().muted_foreground)
            .child(title),
    )
}

/// Restamp the native titles of the open auxiliary windows after a live
/// language switch. The Linux client-side titlebar re-renders with the window
/// refresh, but the macOS / Windows native titlebar keeps the string stamped
/// at open. The main and update-consent windows are titled with the product
/// name, which never changes.
pub fn retitle_open(cx: &mut App) {
    let registry = cx.default_global::<WindowRegistry>();
    let retitles = [
        (registry.settings.handle(), settings::window_title()),
        (registry.add_device.handle(), add_device::window_title()),
        (registry.flow.handle(), flow::window_title()),
    ];
    for (handle, title) in retitles {
        if let Some(handle) = handle {
            let _ = handle.update(cx, |_, window, _| window.set_window_title(&title));
        }
    }
}

/// Implemented by every auxiliary root view so [`open_or_focus`] can hand it
/// the appearance observer to hold onto — dropping the [`Subscription`] would
/// detach the OS light/dark tracking and leave the window stuck on one theme.
pub trait AuxWindow: Render + Sized {
    fn set_appearance_obs(&mut self, sub: Subscription);
}

/// Focus the window stored in `slot` if it's still open, otherwise open a new
/// one and record it there. One already opening is left to finish.
///
/// `build_view` constructs the root view inside the freshly opened window; the
/// helper wraps it in [`Root`], installs the same OS-appearance observer the
/// main window uses, and stores the handle so the next call focuses instead of
/// duplicating.
pub fn open_or_focus<V: AuxWindow + 'static>(
    slot: SlotOf,
    title: impl Into<SharedString>,
    size: Size<Pixels>,
    build_view: impl FnOnce(&mut gpui::Window, &mut Context<V>) -> V + 'static,
    cx: &mut App,
) {
    // An action dispatched from this window temporarily takes it out of GPUI's
    // storage, so a failed update does not mean it closed. Check the live handles
    // and activate after dispatch returns the borrowed window.
    let entry = slot(cx.default_global());
    if matches!(entry, WindowSlot::Opening(_)) {
        return;
    }
    if let Some(handle) = entry.handle()
        && cx.windows().contains(&handle.into())
    {
        cx.defer(move |cx| {
            let _ = handle.update(cx, |_, window, _| window.activate_window());
        });
        return;
    }

    // Aux windows are fixed-content dialogs authored for `size`; that makes it
    // the floor too, the way the main window sets one in `main_window` — below
    // it rows clip their trailing controls. Only a work area too small to hold
    // `size` lowers it.
    let fit = WindowFit::on_primary_display(size, size, cx);
    let options = WindowOptions {
        // Same identity as the main window (see `main_window`): a Wayland
        // app_id that doesn't match the desktop file's `StartupWMClass` leaves
        // the window ungrouped under the launcher icon and unrecognized by our
        // own `gnome_shell` frontmost backend.
        app_id: Some(APP_ID.into()),
        titlebar: Some(titlebar_options(title)),
        ..WindowOptions::from(fit)
    };

    let build = |window: &mut Window, cx: &mut App| {
        crate::ui::theme::apply_from_settings(Some(window), cx);
        let view = cx.new(|cx| build_view(window, cx));
        let appearance_obs = window.observe_window_appearance(|window, cx| {
            crate::ui::theme::apply_from_settings(Some(window), cx);
        });
        view.update(cx, |v, _| v.set_appearance_obs(appearance_obs));
        cx.new(|cx| Root::new(view, window, cx).bg(cx.theme().background))
    };
    open_in_slot(slot, options, build, cx);
}
