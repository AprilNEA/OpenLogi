use std::path::PathBuf;

use gpui::{
    AppContext as _, Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    Render, Styled as _, Window, div, px, size,
};
use openlogi_core::config::Config;
use openlogi_core::device::DeviceKind;

use super::DeviceRecord;
use crate::services::assets::{AssetResolver, GalleryRender, ResolvedAsset};
use crate::state::{AppState, Sources};

/// Tests that paint from the process-wide glow cache run one at a time, since a
/// download refresh clears every render's measurement.
pub(super) static GLOBAL_GLOW: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Stage {
    state: Entity<AppState>,
    record: DeviceRecord,
    glow: Option<PathBuf>,
    height: f32,
}

impl Render for Stage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let inner = if let Some(path) = &self.glow {
            crate::app::home::test_keyboard_glow(path.clone())
        } else {
            crate::app::home::device_photo(
                self.state.read(cx),
                &self.record,
                crate::ui::theme::palette(cx),
            )
            .into_any_element()
        };
        div()
            .debug_selector(|| "test-stage".into())
            .relative()
            .ml(px(10.))
            .mt(px(10.))
            .w(px(if self.height < 210. { 120. } else { 600. }))
            .h(px(self.height))
            .child(inner)
    }
}

fn state(cx: &mut gpui::TestAppContext, root: &std::path::Path) -> Entity<AppState> {
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        crate::ui::theme::register_builtin_themes(cx);
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::isolated(root);
        let state =
            cx.new(|_| AppState::new(Sources::in_memory(Config::default(), &resolver, commands)));
        AppState::set_global(state.clone(), cx);
        state
    })
}

fn write_keyboard(path: &std::path::Path, hole: Option<u32>) {
    image::RgbaImage::from_fn(100, 50, |x, y| {
        let lit =
            hole.is_some_and(|start| (start..start + 8).contains(&x) && (20..28).contains(&y));
        image::Rgba([30, 30, 30, if lit { 0 } else { 255 }])
    })
    .save_with_format(path, image::ImageFormat::Png)
    .expect("write render");
}

#[gpui::test]
fn light_list_thumbnail_stays_centered(cx: &mut gpui::TestAppContext) {
    let dir = tempfile::tempdir().expect("tempdir");
    let render = dir.path().join("light.png");
    write_keyboard(&render, None);
    let state = state(cx, dir.path());
    let light = super::record(DeviceKind::Light, None);
    let (view, cx) = cx.add_window_view({
        let light = light.clone();
        move |_, _| Stage {
            state,
            record: light,
            glow: None,
            height: 68.,
        }
    });
    for scale in [1., 1.25, 2.] {
        cx.simulate_scale_factor_change(scale);
        for product in [false, true] {
            for height in [68., 180., 320.] {
                let asset = product.then(|| ResolvedAsset {
                    depot: "litra".into(),
                    display_name: "Litra".into(),
                    kind: Some(DeviceKind::Light),
                    image_path: render.clone(),
                    gallery: GalleryRender::SameAsDetail,
                    metadata: openlogi_assets::Metadata::default(),
                    image_size: crate::services::assets::ImageSize::new(100, 50),
                    side_view: None,
                });
                cx.update(|window, cx| {
                    view.update(cx, |view, cx| {
                        view.record.asset = asset;
                        view.height = height;
                        cx.notify();
                    });
                    window.draw(cx).clear(cx);
                });
                cx.run_until_parked();
                cx.update(|window, cx| window.draw(cx).clear(cx));

                let outer = cx.debug_bounds("test-stage").expect("stage");
                assert!((f32::from(outer.size.height) - height).abs() <= 1.);
                let mut contents = vec![
                    cx.debug_bounds(if product {
                        "light-gallery-product"
                    } else {
                        "light-gallery-generated"
                    })
                    .expect("light content"),
                ];
                if !product {
                    contents.push(
                        cx.debug_bounds("light-generated-face")
                            .expect("generated light face"),
                    );
                }
                for content in &contents {
                    let above = f32::from(outer.top() - content.top());
                    let below = f32::from(content.bottom() - outer.bottom());
                    let left = f32::from(outer.left() - content.left());
                    let right = f32::from(content.right() - outer.right());
                    assert!(
                        (above - below).abs() <= 1. && (left - right).abs() <= 2.,
                        "light off centre at scale {scale}, height {height}, product {product}: {content:?} in {outer:?}"
                    );
                }
                if height < 180. {
                    let content = contents[0];
                    // The 180 px light extends past both edges of the list stage.
                    assert!(
                        content.size.height > px(179.)
                            && content.top() < outer.top() - px(54.)
                            && content.bottom() > outer.bottom() + px(54.),
                        "the 180 px light must straddle the {height} px stage: {content:?} in {outer:?}"
                    );
                }
            }
        }
    }
}

#[gpui::test]
fn same_path_glow_refresh_repaints(cx: &mut gpui::TestAppContext) {
    let _glow = GLOBAL_GLOW
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().expect("tempdir");
    let render = dir.path().join("front.png");
    write_keyboard(&render, Some(20));
    let state = state(cx, dir.path());
    let before = ResolvedAsset {
        depot: "g513".into(),
        display_name: "G513".into(),
        kind: Some(DeviceKind::Keyboard),
        image_path: render.clone(),
        gallery: GalleryRender::SameAsDetail,
        metadata: openlogi_assets::Metadata::default(),
        image_size: crate::services::assets::ImageSize::new(100, 50),
        side_view: None,
    };

    let (_, visual) = cx.add_window_view({
        let render = render.clone();
        move |_, _| Stage {
            state,
            record: super::record(DeviceKind::Keyboard, None),
            glow: Some(render),
            height: 300.,
        }
    });
    visual.simulate_resize(size(px(720.), px(680.)));
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();

    let snapshot = || crate::services::assets::glow_snapshot(&render);
    let (first, painted) = snapshot().expect("initial glow");
    assert!((first.expect("initial hole").x - 0.18).abs() < 0.03);
    assert!(painted, "the detail view prepared its glow");

    // Same path, dimensions and metadata; only the pixels move.
    write_keyboard(&render, Some(70));
    let after = before.clone();
    assert_eq!(before, after);
    let async_cx = visual.update(|_, cx| cx.to_async());
    crate::runtime::on_assets_synced(&async_cx);
    visual.run_until_parked();

    // No simulated input or explicit draw: the refresh itself starts painting.
    let (moved, painted) = snapshot().expect("refresh repainted and remeasured the render");
    let hole = moved.expect("moved hole");
    assert!(hole.x > 0.6 && hole.x < 0.72, "{hole:?}");
    assert!(painted, "the replacement's detail glow is prepared");

    // A replacement without holes removes the glow just as promptly.
    write_keyboard(&render, None);
    crate::runtime::on_assets_synced(&async_cx);
    visual.run_until_parked();
    assert!(matches!(snapshot(), Some((None, false))));
}

#[gpui::test]
fn glow_cache_keeps_renders_while_a_view_draws_them(cx: &mut gpui::TestAppContext) {
    let _glow = GLOBAL_GLOW
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::tempdir().expect("tempdir");
    let render = dir.path().join("front.png");
    write_keyboard(&render, Some(20));
    let state = state(cx, dir.path());
    let (view, visual) = cx.add_window_view({
        let render = render.clone();
        move |_, _| Stage {
            state,
            record: super::record(DeviceKind::Keyboard, None),
            glow: Some(render),
            height: 300.,
        }
    });
    visual.simulate_resize(size(px(720.), px(680.)));
    for _ in 0..3 {
        visual.update(|window, cx| window.draw(cx).clear(cx));
        visual.run_until_parked();
    }
    let weak = crate::services::assets::glow_weak(&render).expect("measured glow");
    crate::services::assets::trim_glow_cache_for_test(0);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    let kept = crate::services::assets::glow_weak(&render).expect("live view keeps its glow");
    assert!(std::sync::Weak::ptr_eq(&weak, &kept));

    visual.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.glow = None;
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });
    visual.run_until_parked();
    visual.update(|window, cx| window.draw(cx).clear(cx));
    visual.run_until_parked();
    crate::services::assets::trim_glow_cache_for_test(0);
    visual.update(|_, cx| crate::services::assets::release_retired_glow(cx));
    assert!(crate::services::assets::glow_snapshot(&render).is_none());
    assert!(weak.upgrade().is_none(), "hidden view releases its glow");
}
