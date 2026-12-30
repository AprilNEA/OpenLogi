//! The primary application window.
//!
//! Kept a singleton through the same [`WindowRegistry`] slot the auxiliary
//! windows use, so the dock-icon reopen handler, the tray's "Show Main Window"
//! and any repeat call all land on the live window instead of stacking a
//! duplicate — and a window closed while the app kept running in the menu bar
//! can be brought back.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    App, AppContext as _, Bounds, Context, Pixels, Point, Size, Styled as _, Window, WindowBounds,
    WindowOptions, px, size,
};
use gpui_kit::component::{ActiveTheme as _, Root};
use openlogi_core::brand::APP_ID;
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::app::AppView;
use crate::ui::theme;
use crate::windows::{
    SlotOf, WindowFit, WindowRegistry, WindowSlot, main_titlebar_options, open_in_slot, when_open,
};

const SLOT: SlotOf = |registry| &mut registry.main;

/// The client size a fresh main window opens at when the work area holds it.
pub(super) const PREFERRED_SIZE: Size<Pixels> = Size {
    width: px(1280.),
    height: px(820.),
};

/// How far the user may shrink the main window. The height keeps the buttons
/// tab's mouse model above its scale floor (`MODEL_MIN_H` + the chrome/padding
/// reserve) so its side labels never overlap; below this the model can't
/// shrink further without crowding. [`WindowFit`] lowers it only on a work
/// area too small to hold it.
pub(super) const MIN_SIZE: Size<Pixels> = Size {
    width: px(720.),
    height: px(680.),
};

/// The main window's last frame, beside the config file.
const STATE_FILE: &str = "window-state.json";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) struct WindowState {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl WindowState {
    fn is_valid(self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
            && self.width > 0.
            && self.height > 0.
    }

    fn from_bounds(bounds: Bounds<Pixels>) -> Option<Self> {
        let state = Self {
            x: f32::from(bounds.origin.x),
            y: f32::from(bounds.origin.y),
            width: f32::from(bounds.size.width),
            height: f32::from(bounds.size.height),
        };
        state.is_valid().then_some(state)
    }

    fn to_bounds(self) -> Bounds<Pixels> {
        Bounds::new(
            Point::new(px(self.x), px(self.y)),
            size(px(self.width), px(self.height)),
        )
    }

    fn parse(encoded: &str) -> Option<Self> {
        let state: Self = serde_json::from_str(encoded).ok()?;
        state.is_valid().then_some(state)
    }
}

/// Wayland lets the compositor place a toplevel; the GNOME extension owns that
/// session's placement. Everywhere else the app can restore its own frame.
/// Tests skip disk I/O so they never read or overwrite a developer's saved
/// window state.
fn persistence_supported() -> bool {
    #[cfg(target_os = "linux")]
    {
        !cfg!(test) && gpui::guess_compositor() != "Wayland"
    }
    #[cfg(not(target_os = "linux"))]
    {
        !cfg!(test)
    }
}

fn state_path() -> Option<PathBuf> {
    openlogi_core::paths::config_dir()
        .ok()
        .map(|directory| directory.join(STATE_FILE))
}

fn load_state() -> Option<WindowState> {
    let path = state_path()?;
    let body = std::fs::read_to_string(path).ok()?;
    WindowState::parse(&body)
}

fn staging_path(path: &Path) -> PathBuf {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(STATE_FILE);
    let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    path.with_file_name(format!(".{file_name}.{pid}.{seq}.tmp"))
}

fn write_staged_to(staging: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(staging)?;
    file.write_all(bytes)?;
    file.sync_all()
}

fn write_staged_with(
    path: &Path,
    bytes: &[u8],
    write_fn: impl FnOnce(&Path, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let staging = staging_path(path);
    let result = write_fn(&staging, bytes).and_then(|()| std::fs::rename(&staging, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    result
}

fn save_state_to(path: &Path, state: WindowState) -> bool {
    let body = match serde_json::to_string(&state) {
        Ok(body) => body,
        Err(error) => {
            warn!(%error, "could not serialize the window state");
            return false;
        }
    };
    if let Err(error) = write_staged_with(path, body.as_bytes(), write_staged_to) {
        warn!(path = %path.display(), %error, "could not save the window state");
        return false;
    }
    true
}

pub(super) fn target_display_area(
    saved: Bounds<Pixels>,
    displays: &[Bounds<Pixels>],
    primary: Option<Bounds<Pixels>>,
) -> Option<Bounds<Pixels>> {
    let center = saved.center();
    displays
        .iter()
        .copied()
        .find(|area| area.contains(&center))
        .or(primary)
}

/// The saved frame fitted into the display that held its center (or the
/// primary display if that monitor went away), preserving native frame margins
/// and deriving the display's `window_min_size`.
fn saved_fit(cx: &App) -> Option<(WindowState, WindowFit)> {
    let state = load_state()?;
    let displays: Vec<_> = cx
        .displays()
        .into_iter()
        .map(|display| display.visible_bounds())
        .collect();
    let primary = cx.primary_display().map(|display| display.visible_bounds());
    let saved = state.to_bounds();
    let area = target_display_area(saved, &displays, primary)?;
    Some((state, WindowFit::saved_within(area, saved, MIN_SIZE)))
}

fn save_if_changed(bounds: Bounds<Pixels>, cx: &mut App) {
    let Some(state) = WindowState::from_bounds(bounds) else {
        return;
    };
    if cx.default_global::<WindowRegistry>().last_saved_main_frame == Some(state) {
        return;
    }
    let Some(path) = state_path() else {
        return;
    };
    if save_state_to(&path, state) {
        cx.default_global::<WindowRegistry>().last_saved_main_frame = Some(state);
    }
}

fn persist_window_bounds(window: &Window, cx: &mut App) {
    if !persistence_supported() {
        return;
    }
    // `window_bounds()` carries the platform's own client placement (`Windowed`
    // only; `Maximized` and `Fullscreen` keep the last normal frame).
    if let WindowBounds::Windowed(bounds) = window.window_bounds() {
        save_if_changed(bounds, cx);
    }
}

/// Save the live main window's frame if it changed since the last write. Called
/// once a second by the GUI runtime; closing the window also flushes via
/// `on_window_should_close`.
pub fn persist_bounds(cx: &mut App) {
    if !persistence_supported() {
        return;
    }
    let Some(handle) = cx.default_global::<WindowRegistry>().main.handle() else {
        return;
    };
    let Ok(WindowBounds::Windowed(bounds)) =
        handle.update(cx, |_, window, _| window.window_bounds())
    else {
        return;
    };
    save_if_changed(bounds, cx);
}

fn window_options(cx: &App) -> (WindowOptions, Option<WindowState>) {
    // A fresh window opens at the authored size fitted to this display; a
    // remembered frame takes precedence, fitted into the selected display's
    // work area with native frame margins and its matching minimum size.
    let (fit, seeded) = match persistence_supported().then(|| saved_fit(cx)).flatten() {
        Some((loaded, fit)) => {
            let seeded = (WindowState::from_bounds(fit.bounds()) == Some(loaded)).then_some(loaded);
            (fit, seeded)
        }
        None => (
            WindowFit::on_primary_display(PREFERRED_SIZE, MIN_SIZE, cx),
            None,
        ),
    };
    let options = WindowOptions {
        // Advertise a Wayland xdg-toplevel app_id (and X11 WM_CLASS). Without it
        // the window ships no app_id, so GNOME's `get_wm_class()` returns empty
        // and our own `gnome_shell` frontmost backend reports OpenLogi as `None`
        // (and the dash can't group the window under its launcher icon). The id
        // is the shared `brand::APP_ID`, matching the desktop file's
        // `StartupWMClass` and the macOS bundle-id family.
        app_id: Some(APP_ID.into()),
        // Linux: transparent chrome so `AppView::render` can draw a client-side
        // `TitleBar` (the compositor declines server-side decorations and gpui's
        // fallback is unpainted). Windows: transparent so the top bar carries
        // the window controls. macOS keeps its native titlebar.
        titlebar: Some(main_titlebar_options("OpenLogi")),
        ..WindowOptions::from(fit)
    };
    (options, seeded)
}

/// Open the main window — or focus the one already open.
pub fn open(cx: &mut App) {
    let entry = &cx.default_global::<WindowRegistry>().main;
    if matches!(entry, WindowSlot::Opening(_)) {
        return;
    }
    if let Some(handle) = entry.handle()
        && handle
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
    {
        cx.activate(true);
        return;
    }

    let (options, seeded) = window_options(cx);
    if let Some(state) = seeded {
        cx.default_global::<WindowRegistry>().last_saved_main_frame = Some(state);
    }
    let build = |window: &mut Window, cx: &mut App| {
        theme::apply_from_settings(Some(window), cx);

        let view = cx.new(|cx| AppView::new(window, cx));

        let appearance_obs = window.observe_window_appearance(|window, cx| {
            theme::apply_from_settings(Some(window), cx);
        });
        view.update(cx, |v, _| v.set_appearance_obs(appearance_obs));

        window.on_window_should_close(cx, |window, cx| {
            persist_window_bounds(window, cx);
            true
        });

        cx.new(|cx| Root::new(view, window, cx).bg(cx.theme().background))
    };
    open_in_slot(SLOT, options, build, cx);
    when_open(SLOT, |cx| cx.activate(true), cx);
}

/// Open the main window as the session anchor when no window is currently open.
///
/// The auxiliary windows are standalone, so opening one with no main window up
/// would leave the app quitting the moment that window closes.
pub fn ensure(cx: &mut App) {
    if cx.windows().is_empty() {
        open(cx);
    }
}

/// Focus or create the main window, then let its root view move to another
/// page.
pub(crate) fn navigate(
    cx: &mut App,
    to: impl FnOnce(&mut AppView, &mut Context<AppView>) + 'static,
) {
    open(cx);
    when_open(SLOT, move |cx| show_page(to, cx), cx);
}

fn show_page(to: impl FnOnce(&mut AppView, &mut Context<AppView>), cx: &mut App) {
    let Some(handle) = cx.default_global::<WindowRegistry>().main.handle() else {
        return;
    };
    let navigated = handle.update(cx, |root, _, cx| {
        if let Ok(view) = root.view().clone().downcast::<AppView>() {
            view.update(cx, to);
        }
    });
    if let Err(error) = navigated {
        warn!(%error, "could not navigate the main window");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, size};

    #[test]
    fn a_saved_frame_is_clamped_within_display_margins() {
        let area = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));
        let state = WindowState {
            x: 5000.0,
            y: 5000.0,
            width: 1240.0,
            height: 780.0,
        };

        let fit = WindowFit::saved_within(area, state.to_bounds(), MIN_SIZE);
        assert_eq!(
            fit.bounds(),
            Bounds::new(point(px(668.0), px(272.0)), size(px(1240.0), px(780.0)))
        );
    }

    #[test]
    fn a_negative_frame_is_clamped_and_the_minimum_size_is_kept() {
        let area = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1080.0)));
        let state = WindowState {
            x: -50.0,
            y: -50.0,
            width: 100.0,
            height: 100.0,
        };

        let fit = WindowFit::saved_within(area, state.to_bounds(), MIN_SIZE);
        assert_eq!(
            fit.bounds(),
            Bounds::new(point(px(12.0), px(28.0)), size(px(720.0), px(680.0)))
        );
    }

    #[test]
    fn target_display_area_picks_matching_monitor_or_falls_back_to_primary() {
        let primary = Bounds::new(point(px(0.0), px(0.0)), size(px(1920.0), px(1040.0)));
        let secondary = Bounds::new(point(px(1920.0), px(0.0)), size(px(2560.0), px(1440.0)));
        let displays = [primary, secondary];

        let on_secondary = WindowState {
            x: 2100.0,
            y: 120.0,
            width: 1200.0,
            height: 800.0,
        };
        assert_eq!(
            target_display_area(on_secondary.to_bounds(), &displays, Some(primary)),
            Some(secondary)
        );

        let disconnected = WindowState {
            x: -1500.0,
            y: 100.0,
            width: 1200.0,
            height: 800.0,
        };
        assert_eq!(
            target_display_area(disconnected.to_bounds(), &displays, Some(primary)),
            Some(primary)
        );
    }

    #[test]
    fn the_saved_state_roundtrips_and_rejects_invalid_entries() {
        let state = WindowState {
            x: 42.5,
            y: -7.25,
            width: 1240.0,
            height: 780.0,
        };
        let encoded = serde_json::to_string(&state).unwrap();
        assert_eq!(WindowState::parse(&encoded), Some(state));
        assert_eq!(
            WindowState::parse(r#"{"x":0,"y":0,"width":0,"height":400}"#),
            None
        );
        assert_eq!(
            WindowState::parse(r#"{"x":0,"y":0,"width":400,"height":-1}"#),
            None
        );
        assert_eq!(WindowState::parse("not json"), None);
    }

    #[test]
    fn save_state_to_creates_missing_parent_directories() {
        let dir = tempfile::tempdir().unwrap();
        let nested = dir.path().join("nested").join("openlogi").join(STATE_FILE);
        let state = WindowState {
            x: 10.0,
            y: 20.0,
            width: 1280.0,
            height: 820.0,
        };
        assert!(save_state_to(&nested, state));
        let body = std::fs::read_to_string(&nested).unwrap();
        assert_eq!(WindowState::parse(&body), Some(state));
    }

    #[test]
    fn failed_save_preserves_existing_state_and_cleans_staging() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STATE_FILE);
        let original = WindowState {
            x: 100.0,
            y: 200.0,
            width: 1000.0,
            height: 700.0,
        };
        assert!(save_state_to(&path, original));

        let err = write_staged_with(&path, b"corrupted", |staging, _| {
            std::fs::write(staging, b"{\"partial\":").unwrap();
            Err(io::Error::other("simulated disk full"))
        })
        .expect_err("failed staging write must surface an error");
        assert_eq!(err.kind(), io::ErrorKind::Other);

        let body = std::fs::read_to_string(&path).unwrap();
        assert_eq!(WindowState::parse(&body), Some(original));

        let leftover_tmp = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| {
                entry
                    .path()
                    .extension()
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("tmp"))
            })
            .count();
        assert_eq!(leftover_tmp, 0, "staging file must be removed on failure");
    }
}
