//! GPUI `Application` bootstrap for the desktop process.

use std::rc::Rc;

use gpui_kit::Application;

/// Whether the desktop build must call `Application::new_inaccessible` at startup.
#[cfg(target_os = "macos")]
const DESKTOP_USES_INACCESSIBLE_GPUI: bool = true;
#[cfg(not(target_os = "macos"))]
const DESKTOP_USES_INACCESSIBLE_GPUI: bool = false;

/// Single owner of the macOS Touch Bar crash workaround vs the default desktop path.
pub(crate) fn desktop_uses_inaccessible_gpui() -> bool {
    DESKTOP_USES_INACCESSIBLE_GPUI
}

/// Construct the desktop `Application` and register embedded assets.
pub fn new_desktop_application<A: gpui::AssetSource>(assets: A) -> Application {
    build_application(
        gpui_kit::platform::current_platform(false),
        desktop_uses_inaccessible_gpui(),
        assets,
    )
}

/// Build an `Application` on `platform`, with AccessKit forced off when `inaccessible`.
fn build_application<A: gpui::AssetSource>(
    platform: Rc<dyn gpui::Platform>,
    inaccessible: bool,
    assets: A,
) -> Application {
    if inaccessible {
        Application::new_inaccessible(platform).with_assets(assets)
    } else {
        Application::with_platform(platform).with_assets(assets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_bar_workaround_keeps_macos_desktop_inaccessible() {
        assert_eq!(
            desktop_uses_inaccessible_gpui(),
            cfg!(target_os = "macos"),
            "counter-proof: restoring `gpui_kit::application()` on macOS re-enables \
             accesskit_macos::SubclassingAdapter and the Touch Bar SIGABRT"
        );
    }

    #[test]
    fn main_bootstraps_through_desktop_application_owner() {
        let main_rs = include_str!("../main.rs");
        assert!(
            main_rs.contains("platform::application::new_desktop_application"),
            "main.rs must construct GPUI only through platform::application"
        );
    }

    /// The macOS platform must be created on the process main thread, which libtest never
    /// provides, so the window lifecycle proof runs on the headless Linux/Windows platforms.
    #[cfg(not(target_os = "macos"))]
    mod lifecycle {
        use std::sync::mpsc;
        use std::time::Duration;

        use gpui::AppContext as _;

        use super::super::build_application;
        use crate::app_assets::AppAssets;

        struct Probe;
        impl gpui::Render for Probe {
            fn render(
                &mut self,
                _: &mut gpui::Window,
                _: &mut gpui::Context<Self>,
            ) -> impl gpui::IntoElement {
                gpui::div()
            }
        }

        /// Open one window through `build_application` and report whether AccessKit is on.
        fn first_window_a11y_enabled(inaccessible: bool) -> bool {
            let (tx, rx) = mpsc::sync_channel::<bool>(1);
            std::thread::spawn(move || {
                let app = build_application(
                    gpui_kit::platform::current_platform(true),
                    inaccessible,
                    AppAssets,
                );
                app.run(move |cx| {
                    let bounds = gpui::Bounds::maximized(None, cx);
                    let window = cx
                        .open_window(
                            gpui::WindowOptions {
                                window_bounds: Some(gpui::WindowBounds::Windowed(bounds)),
                                ..Default::default()
                            },
                            |_, cx| cx.new(|_| Probe),
                        )
                        .expect("open window");
                    let _ = window.update(cx, |_, window, _| {
                        let _ = tx.send(window.is_a11y_enabled());
                    });
                    cx.quit();
                });
            });
            rx.recv_timeout(Duration::from_secs(60))
                .expect("desktop bootstrap must reach the first window")
        }

        #[test]
        fn inaccessible_bootstrap_opens_windows_without_accesskit() {
            assert!(
                !first_window_a11y_enabled(true),
                "counter-proof: replacing `Application::new_inaccessible` in build_application \
                 leaves window AccessKit enabled, re-arming the macOS Touch Bar SIGABRT"
            );
        }

        #[test]
        fn default_bootstrap_keeps_accesskit() {
            assert!(
                first_window_a11y_enabled(false),
                "non-macOS desktops must keep AccessKit"
            );
        }
    }
}
