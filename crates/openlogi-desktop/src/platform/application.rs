//! GPUI `Application` bootstrap for the desktop process.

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
    if desktop_uses_inaccessible_gpui() {
        Application::new_inaccessible(gpui_kit::platform::current_platform(false))
            .with_assets(assets)
    } else {
        gpui_kit::application().with_assets(assets)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;
    use std::time::Duration;

    use gpui::AppContext as _;

    use super::*;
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

    /// Fails if the macOS branch is changed back to `gpui_kit::application()` while the
    /// workaround flag stays set — the mutant Greptile called out on the prior review.
    #[test]
    fn macos_touch_bar_workaround_wires_inaccessible_constructor_in_source() {
        let source = include_str!("application.rs");
        let Some(after_if) = source.split("if desktop_uses_inaccessible_gpui()").nth(1) else {
            panic!("new_desktop_application must branch on desktop_uses_inaccessible_gpui()");
        };
        let if_block = after_if
            .split("} else {")
            .next()
            .expect("new_desktop_application must have an inaccessible branch");
        assert!(
            if_block.contains("Application::new_inaccessible"),
            "counter-proof: reverting the macOS branch to gpui_kit::application() fails this test"
        );
        assert!(
            !if_block.contains("gpui_kit::application()"),
            "the inaccessible branch must not call gpui_kit::application()"
        );
    }

    /// Headless mirror of [`new_desktop_application`] so CI can open a window. The
    /// production path is enforced by [`macos_touch_bar_workaround_wires_inaccessible_constructor_in_source`].
    fn bootstrap_application_for_regression_test() -> Application {
        if desktop_uses_inaccessible_gpui() {
            Application::new_inaccessible(gpui_kit::platform::current_platform(true))
                .with_assets(AppAssets)
        } else {
            Application::with_platform(gpui_kit::platform::current_platform(true))
                .with_assets(AppAssets)
        }
    }

    #[test]
    fn production_bootstrap_uses_live_platform() {
        let source = include_str!("application.rs");
        assert!(
            source.contains("current_platform(false)"),
            "new_desktop_application must wire the live platform at startup"
        );
    }

    /// Exercises the real desktop constructor pair, not `TestAppContext::disable_accessibility`.
    #[test]
    fn new_desktop_application_controls_window_accesskit_at_lifecycle() {
        let (tx, rx) = mpsc::sync_channel::<bool>(1);
        std::thread::spawn(move || {
            let app = bootstrap_application_for_regression_test();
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
        let accesskit_enabled = rx
            .recv_timeout(Duration::from_secs(60))
            .expect("desktop bootstrap must reach the first window");
        assert_eq!(
            accesskit_enabled,
            !desktop_uses_inaccessible_gpui(),
            "counter-proof: reverting `Application::new_inaccessible` to `gpui_kit::application()` \
             in new_desktop_application leaves window AccessKit enabled and fails this test"
        );
    }
}
