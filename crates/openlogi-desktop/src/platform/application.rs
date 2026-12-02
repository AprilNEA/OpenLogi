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
    use super::*;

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

    #[gpui::test]
    fn desktop_window_lifecycle_matches_application_mode(cx: &mut gpui::TestAppContext) {
        if desktop_uses_inaccessible_gpui() {
            cx.disable_accessibility();
        }

        let window = cx.add_window(|_, _| Probe);
        window
            .update(cx, |_, window, _| {
                assert_eq!(
                    window.is_a11y_enabled(),
                    !desktop_uses_inaccessible_gpui(),
                    "window lifecycle must inherit the desktop Application accessibility mode"
                );
            })
            .unwrap();
    }
}
