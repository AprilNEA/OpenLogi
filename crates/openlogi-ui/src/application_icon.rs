//! Installed applications' own icons, resolved once per process for the
//! settings app and the Actions Ring overlay.

use std::collections::HashMap;
use std::f32::consts::FRAC_1_SQRT_2;
use std::path::Path;
use std::sync::Arc;

use appcatalog::{ApplicationIdentity, IdentityKind};
use gpui::{AnyElement, App, Global, IntoElement, Pixels, RenderImage, Styled as _, img};
use openlogi_core::binding::ApplicationTarget;
use openlogi_core::paths::bundle_identifier;

// The profile picker's 32 pt row icon tiles at 2x.
const PROFILE_ICON_EDGE: u32 = 64;
// The Large ring's hovered 62 pt slot, inscribed, at 2x.
const RING_ICON_EDGE: u32 = 88;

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
    icon(Subject::Target(target.launch_path().into_owned()), cx)
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum Subject {
    Profile(String),
    Target(String),
}

impl Subject {
    const fn edge(&self) -> u32 {
        match self {
            Self::Profile(_) => PROFILE_ICON_EDGE,
            Self::Target(_) => RING_ICON_EDGE,
        }
    }
}

#[derive(Default)]
struct Icons(HashMap<Subject, ApplicationIcon>);

impl Global for Icons {}

fn icon(subject: Subject, cx: &mut App) -> ApplicationIcon {
    if let Some(icon) = cx
        .try_global::<Icons>()
        .and_then(|icons| icons.0.get(&subject))
    {
        return icon.clone();
    }
    if !cfg!(target_os = "macos") {
        return ApplicationIcon::Missing;
    }
    cx.default_global::<Icons>()
        .0
        .insert(subject.clone(), ApplicationIcon::Loading);
    let lookup = cx.background_executor().spawn({
        let subject = subject.clone();
        async move { resolve(&subject) }
    });
    cx.spawn(async move |cx| {
        let icon = lookup
            .await
            .map_or(ApplicationIcon::Missing, ApplicationIcon::Ready);
        cx.update(|cx| arrive(subject, icon, cx));
    })
    .detach();
    ApplicationIcon::Loading
}

fn arrive(subject: Subject, icon: ApplicationIcon, cx: &mut App) {
    cx.default_global::<Icons>().0.insert(subject, icon);
    cx.refresh_windows();
}

fn resolve(subject: &Subject) -> Option<Arc<RenderImage>> {
    let identifier = match subject {
        Subject::Profile(identifier) => identifier.clone(),
        Subject::Target(path) => bundle_identifier(Path::new(path))?,
    };
    render(
        &ApplicationIdentity::new(IdentityKind::MacBundleIdentifier, identifier),
        subject.edge(),
    )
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
    // RenderImage frames hold BGRA, so red and blue swap in place first.
    let (pixels, _) = rgba.as_chunks_mut::<4>();
    for pixel in pixels {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, rgba)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::f32::consts::FRAC_1_SQRT_2;
    use std::rc::Rc;

    use gpui::{
        Context, InteractiveElement as _, IntoElement, ParentElement as _, Render, Styled as _,
        TestAppContext, Window, div, px,
    };
    use openlogi_core::binding::ApplicationTarget;

    use super::{
        ApplicationIcon, Icons, Subject, arrive, image_from_rgba, ring_slot_image, target_icon,
    };

    #[test]
    fn an_rgba_icon_becomes_a_bgra_frame_of_its_own_size() {
        let image = image_from_rgba(1, 1, vec![1, 2, 3, 4]).expect("a 1×1 frame");
        assert_eq!(image.as_bytes(0), Some([3, 2, 1, 4].as_slice()));
        assert!(
            image_from_rgba(2, 1, vec![1, 2, 3, 4]).is_none(),
            "a buffer shorter than its size is rejected"
        );
    }

    const SLOT: f32 = 44.0;

    struct Slot(ApplicationTarget);

    impl Render for Slot {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .child(
                    div()
                        .absolute()
                        .debug_selector(|| "slot".into())
                        .child(ring_slot_image(
                            Some(&self.0),
                            px(SLOT),
                            div().size(px(20.0)).debug_selector(|| "glyph".into()),
                            cx,
                        )),
                )
        }
    }

    #[gpui::test]
    fn a_missing_application_keeps_the_glyph(cx: &mut TestAppContext) {
        let missing = ApplicationTarget::new("/nonexistent/Missing.app", "Missing").unwrap();
        cx.update(|cx| target_icon(&missing, cx));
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

    #[gpui::test]
    fn a_resolved_application_replaces_the_glyph_inside_the_slot(cx: &mut TestAppContext) {
        let icon = image_from_rgba(1, 1, vec![0; 4]).expect("a 1×1 frame");
        cx.update(|cx| {
            cx.default_global::<Icons>().0.insert(
                Subject::Target("/Applications/Example.app".to_owned()),
                ApplicationIcon::Ready(icon),
            );
        });
        let notified = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let notified = Rc::clone(&notified);
            cx.observe_global::<Icons>(move |_| notified.set(notified.get() + 1))
                .detach();
        });
        let renamed = ApplicationTarget::new("/Applications/Example.app", "Renamed").unwrap();

        let (_, cx) = cx.add_window_view(|_, _| Slot(renamed));
        cx.run_until_parked();
        cx.update(|window, cx| drop(window.draw(cx)));
        assert!(
            cx.debug_bounds("glyph").is_none(),
            "the icon is cached by path, whatever the target is called"
        );
        assert_eq!(
            notified.get(),
            0,
            "drawing a cached icon leaves the cache unchanged"
        );
        let drawn = cx.debug_bounds("slot").expect("the slot is drawn").size;
        for side in [drawn.width, drawn.height] {
            assert!(
                (f32::from(side) - SLOT * FRAC_1_SQRT_2).abs() < 1.0,
                "the icon is inscribed in the round slot, drew {drawn:?}"
            );
        }
    }

    #[gpui::test]
    fn an_icon_that_arrives_later_replaces_the_glyph(cx: &mut TestAppContext) {
        let target = ApplicationTarget::new("/Applications/Example.app", "Example").unwrap();
        let subject = Subject::Target(target.launch_path().into_owned());
        cx.update(|cx| {
            cx.default_global::<Icons>()
                .0
                .insert(subject.clone(), ApplicationIcon::Loading);
        });

        let (_, cx) = cx.add_window_view(|_, _| Slot(target));
        cx.update(|window, cx| drop(window.draw(cx)));
        assert!(
            cx.debug_bounds("glyph").is_some(),
            "the glyph shows while loading"
        );

        let icon = image_from_rgba(1, 1, vec![0; 4]).expect("a 1×1 frame");
        cx.update(|_, cx| arrive(subject, ApplicationIcon::Ready(icon), cx));
        cx.run_until_parked();
        assert!(
            cx.debug_bounds("glyph").is_none(),
            "the arriving icon repaints the slot by itself"
        );
        let drawn = cx.debug_bounds("slot").expect("the slot is drawn").size;
        assert!(
            (f32::from(drawn.width) - SLOT * FRAC_1_SQRT_2).abs() < 1.0,
            "the slot draws the icon, drew {drawn:?}"
        );
    }
}
