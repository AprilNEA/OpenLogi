//! Installed applications' own icons, resolved once per process for the
//! settings app and the Actions Ring overlay.

use std::collections::HashMap;
use std::f32::consts::FRAC_1_SQRT_2;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use appcatalog::{Application, ApplicationIdentity, IdentityKind};
use gpui::{AnyElement, App, Global, IntoElement, Pixels, RenderImage, Styled as _, img};
use openlogi_core::binding::ApplicationTarget;

/// An application's icon as a frontend sees it right now.
#[derive(Clone)]
pub enum ApplicationIcon {
    /// Resolved and ready to draw.
    Ready(Arc<RenderImage>),
    /// Still resolving in the background.
    Loading,
    /// Nothing to draw: the application is not installed, or this platform
    /// renders no application icons.
    Missing,
}

/// The icon of the application a per-application profile names. Only macOS
/// bundle identifiers resolve.
pub fn profile_icon(identifier: &str, cx: &mut App) -> ApplicationIcon {
    icon(Subject::Profile(identifier.to_owned()), cx)
}

/// What an Actions Ring slot draws: `application`'s own icon, inscribed in
/// the round slot, once it has resolved; `glyph` until then and when it
/// cannot.
pub fn ring_slot_image(
    application: Option<&ApplicationTarget>,
    slot: Pixels,
    glyph: impl IntoElement,
    cx: &mut App,
) -> AnyElement {
    match application.map(|target| target_icon(target, cx)) {
        Some(ApplicationIcon::Ready(icon)) => img(icon)
            .size(slot * FRAC_1_SQRT_2)
            .flex_none()
            .into_any_element(),
        _ => glyph.into_any_element(),
    }
}

fn target_icon(target: &ApplicationTarget, cx: &mut App) -> ApplicationIcon {
    icon(Subject::Target(target.path().to_owned()), cx)
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Subject {
    Profile(String),
    Target(String),
}

impl Subject {
    const fn edge(&self) -> u32 {
        match self {
            Self::Profile(_) => 64,
            Self::Target(_) => 128,
        }
    }
}

#[derive(Default)]
struct Icons(HashMap<Subject, ApplicationIcon>);

impl Global for Icons {}

fn icon(subject: Subject, cx: &mut App) -> ApplicationIcon {
    let icons = &mut cx.default_global::<Icons>().0;
    if let Some(icon) = icons.get(&subject) {
        return icon.clone();
    }
    icons.insert(subject.clone(), ApplicationIcon::Loading);
    let lookup = cx.background_executor().spawn({
        let subject = subject.clone();
        async move { resolve(&subject) }
    });
    cx.spawn(async move |cx| {
        let icon = lookup
            .await
            .map_or(ApplicationIcon::Missing, ApplicationIcon::Ready);
        cx.update(|cx| {
            cx.default_global::<Icons>().0.insert(subject, icon);
            cx.refresh_windows();
        });
    })
    .detach();
    ApplicationIcon::Loading
}

fn resolve(subject: &Subject) -> Option<Arc<RenderImage>> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let identities = match subject {
        Subject::Profile(identifier) => vec![ApplicationIdentity::new(
            IdentityKind::MacBundleIdentifier,
            identifier.as_str(),
        )],
        Subject::Target(path) => application_at(Path::new(path), installed()?)?
            .identities
            .clone(),
    };
    identities
        .iter()
        .find_map(|identity| render(identity, subject.edge()))
}

fn installed() -> Option<&'static [Application]> {
    static INSTALLED: OnceLock<Option<Vec<Application>>> = OnceLock::new();
    INSTALLED
        .get_or_init(|| {
            appcatalog::applications()
                .inspect_err(
                    |error| tracing::warn!(%error, "could not list installed applications"),
                )
                .ok()
        })
        .as_deref()
}

fn application_at<'a>(path: &Path, applications: &'a [Application]) -> Option<&'a Application> {
    applications.iter().find(|application| {
        application.registration == path || application.executable.as_deref() == Some(path)
    })
}

fn render(identity: &ApplicationIdentity, edge: u32) -> Option<Arc<RenderImage>> {
    let icon = match appcatalog::application_icon(identity, edge) {
        Ok(icon) => icon?,
        Err(error) => {
            tracing::warn!(
                identity = identity.value(),
                %error,
                "could not render the application icon"
            );
            return None;
        }
    };
    image_from_rgba(icon.width(), icon.height(), icon.into_rgba())
}

fn image_from_rgba(width: u32, height: u32, mut rgba: Vec<u8>) -> Option<Arc<RenderImage>> {
    let (pixels, _) = rgba.as_chunks_mut::<4>();
    for pixel in pixels {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, rgba)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use appcatalog::{Application, ApplicationIdentity, IdentityKind};
    use gpui::{
        Context, InteractiveElement as _, IntoElement, Render, Styled as _, TestAppContext, Window,
        div, px,
    };
    use openlogi_core::binding::ApplicationTarget;

    use super::{ApplicationIcon, application_at, ring_slot_image, target_icon};

    #[test]
    fn a_target_finds_its_application_by_bundle_or_executable() {
        let applications = [Application {
            name: "Safari".into(),
            identities: vec![ApplicationIdentity::new(
                IdentityKind::MacBundleIdentifier,
                "com.apple.Safari",
            )],
            executable: Some("/Applications/Safari.app/Contents/MacOS/Safari".into()),
            registration: "/Applications/Safari.app".into(),
            icon: None,
        }];
        let found = |path: &str| {
            application_at(Path::new(path), &applications).map(|app| app.name.as_str())
        };

        assert_eq!(found("/Applications/Safari.app"), Some("Safari"));
        assert_eq!(found("/Applications/Safari.app/"), Some("Safari"));
        assert_eq!(
            found("/Applications/Safari.app/Contents/MacOS/Safari"),
            Some("Safari")
        );
        assert_eq!(found("/Applications/Notes.app"), None);
    }

    struct Slot(ApplicationTarget);

    impl Render for Slot {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            ring_slot_image(
                Some(&self.0),
                px(44.0),
                div().size(px(20.0)).debug_selector(|| "glyph".into()),
                cx,
            )
        }
    }

    #[gpui::test]
    fn an_application_without_an_icon_keeps_the_glyph(cx: &mut TestAppContext) {
        let missing = ApplicationTarget::new("/nonexistent/Missing.app", "Missing").unwrap();
        cx.update(|cx| {
            assert!(matches!(
                target_icon(&missing, cx),
                ApplicationIcon::Loading
            ));
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(
                matches!(target_icon(&missing, cx), ApplicationIcon::Missing),
                "a failed lookup is remembered, not started again"
            );
        });

        let (_, cx) = cx.add_window_view(|_, _| Slot(missing));
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));
        assert!(cx.debug_bounds("glyph").is_some());
    }
}
