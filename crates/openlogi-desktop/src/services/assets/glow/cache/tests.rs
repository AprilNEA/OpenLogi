use super::super::{GlowGeometry, GlowRequest, GlowSeg, GlowSlot, GlowSlots, Measurement, lock};
use super::*;

fn geometry(extra: usize) -> GlowGeometry {
    let mut geometry = GlowGeometry::new(
        2.,
        vec![GlowSeg {
            x: 0.2,
            y: 0.2,
            w: 0.2,
            h: 0.2,
        }],
    );
    geometry.legend = vec![false; extra];
    geometry
}

fn start(slots: &mut GlowSlots, path: &str) -> u64 {
    match slots.request(Path::new(path)) {
        GlowRequest::Spawn { ticket } => ticket,
        GlowRequest::Settled(_) | GlowRequest::InFlight => panic!("{path} did not start"),
    }
}

fn add(slots: &mut GlowSlots, path: &str, geometry: GlowGeometry) {
    let ticket = start(slots, path);
    assert!(slots.finish(
        Path::new(path),
        ticket,
        Measurement::Lit(Box::new(geometry))
    ));
}

fn get(slots: &mut GlowSlots, path: &str) -> Arc<GlowGeometry> {
    match slots.request(Path::new(path)) {
        GlowRequest::Settled(Some(geometry)) => geometry,
        _ => panic!("{path} is not cached"),
    }
}

fn cached(slots: &GlowSlots, path: &str) -> bool {
    matches!(
        slots.slots.get(Path::new(path)),
        Some(GlowSlot::Ready { .. })
    )
}

fn three_entry_cache() -> GlowSlots {
    GlowSlots {
        // Exactly three geometries of the size used below.
        budget: geometry(1000).bytes() * 3,
        ..GlowSlots::default()
    }
}

#[test]
fn glow_cache_evicts_unused_renders() {
    let mut slots = three_entry_cache();
    for path in ["a", "b", "c"] {
        add(&mut slots, path, geometry(1000));
        drop(get(&mut slots, path));
    }
    assert_eq!(slots.total_bytes(), slots.budget, "the exact budget fits");

    // Touching the oldest render makes b the least recently used.
    drop(get(&mut slots, "a"));
    add(&mut slots, "d", geometry(1000));
    assert!(cached(&slots, "a"));
    assert!(!cached(&slots, "b"));
    assert!(cached(&slots, "c"));
    assert!(cached(&slots, "d"));
    assert!(slots.total_bytes() <= slots.budget);

    // A live view keeps even the oldest render; unused renders go instead.
    let live = get(&mut slots, "a");
    let second_view = get(&mut slots, "a");
    drop(get(&mut slots, "d"));
    drop(second_view);
    add(&mut slots, "e", geometry(1000));
    assert!(cached(&slots, "a"));
    assert!(!cached(&slots, "c"));
    assert!(!live.test_paint_retired());

    let live_e = get(&mut slots, "e");
    let live_d = get(&mut slots, "d");
    add(&mut slots, "f", geometry(1000));
    let live_f = get(&mut slots, "f");
    assert!(slots.total_bytes() > slots.budget);
    for path in ["a", "d", "e", "f"] {
        assert!(cached(&slots, path), "{path} is still displayed");
    }

    // Once views release their renders, the next operation restores the budget.
    drop(live);
    drop(live_d);
    drop(live_e);
    slots.trim(None);
    assert!(!cached(&slots, "a"));
    assert!(cached(&slots, "f"));
    assert!(slots.total_bytes() <= slots.budget);
    drop(live_f);
}

#[test]
fn glow_cache_keeps_running_builds_and_evicts_after_they_finish() {
    let mut slots = three_entry_cache();
    let measuring = start(&mut slots, "measuring");

    add(&mut slots, "painting", geometry(1000));
    let painting = Arc::downgrade(&get(&mut slots, "painting"));
    {
        let geometry = painting.upgrade().expect("cached");
        geometry.test_start_paint(100., 50.);
    }

    // Even when only the running build remains, eviction must not cancel it.
    for i in 0..4 {
        let path = format!("other-{i}");
        add(&mut slots, &path, geometry(1000));
        drop(get(&mut slots, &path));
    }
    assert!(matches!(
        slots.request(Path::new("measuring")),
        GlowRequest::InFlight
    ));
    assert!(cached(&slots, "painting"));

    let geometry_painting = painting.upgrade().expect("building render stays cached");
    geometry_painting.test_finish_paint(100., 50.);
    assert_eq!(geometry_painting.test_image_bytes(), 100 * 50 * 4);
    drop(geometry_painting);

    assert!(slots.finish(
        Path::new("measuring"),
        measuring,
        Measurement::Lit(Box::new(geometry(1000)))
    ));
    assert!(cached(&slots, "measuring"));
    assert!(
        !cached(&slots, "painting"),
        "the completed unused render is evicted"
    );
    assert!(painting.upgrade().is_none(), "eviction frees the render");
    assert!(slots.total_bytes() <= slots.budget);
}

#[gpui::test]
fn glow_cache_remeasures_an_evicted_render(cx: &mut gpui::TestAppContext) {
    use super::super::{GlowCache, paint::release_retired_glow, request_from};

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("front.png");
    let write = |hole_start: u32| {
        image::RgbaImage::from_fn(40, 20, |x, y| {
            let hole = (hole_start..hole_start + 8).contains(&x) && (6..14).contains(&y);
            image::Rgba([30, 30, 30, if hole { 0 } else { 255 }])
        })
        .save_with_format(&path, image::ImageFormat::Png)
        .expect("write render");
    };
    write(6);
    let cache: &'static GlowCache = Box::leak(Box::default());
    let take = |cx: &mut gpui::TestAppContext| {
        if cx.update(|cx| request_from(cache, &path, cx)).is_none() {
            cx.run_until_parked();
        }
        cx.update(|cx| request_from(cache, &path, cx))
            .expect("measured render")
    };

    let first = take(cx);
    let first_x = first.segments[0].x;
    cx.update(|cx| first.request_paint(400., 200., [255, 32, 32], 0.84, cx));
    cx.run_until_parked();
    let prepared = cx
        .update(|cx| first.request_paint(400., 200., [255, 32, 32], 0.84, cx))
        .expect("prepared glow");
    let image = Arc::downgrade(prepared.image.as_ref().expect("glow image"));
    drop(prepared);
    let old = Arc::downgrade(&first);
    drop(first);

    {
        let mut slots = lock(cache);
        slots.budget = 1;
        slots.trim(None);
        assert!(slots.slots.is_empty());
        slots.budget = super::MAX_GLOW_CACHE_BYTES;
    }
    cx.update(release_retired_glow);
    assert!(old.upgrade().is_none());
    assert!(image.upgrade().is_none(), "evicted texture is released");

    // The file changed content while evicted; returning reads the current file.
    write(24);
    assert!(cx.update(|cx| request_from(cache, &path, cx)).is_none());
    assert!(cx.update(|cx| request_from(cache, &path, cx)).is_none());
    cx.run_until_parked();
    let second = take(cx);
    assert!(second.segments[0].x > first_x);
    cx.update(|cx| second.request_paint(400., 200., [255, 32, 32], 0.84, cx));
    cx.run_until_parked();
    assert!(
        cx.update(|cx| second.request_paint(400., 200., [255, 32, 32], 0.84, cx))
            .is_some()
    );
}

#[gpui::test]
fn glow_cache_budget_counts_high_dpi_images(cx: &mut gpui::TestAppContext) {
    use super::super::{GlowCache, request_from};

    let dir = tempfile::tempdir().expect("tempdir");
    let cache: &'static GlowCache = Box::leak(Box::default());
    // At 1x, all three 500 x 250 images (1.5 MB together) fit; at 2x one
    // 1000 x 500 image alone is 2 MB.
    lock(cache).budget = 3 * 1024 * 1024;

    let render = |cx: &mut gpui::TestAppContext, name: &str, scale: f32| {
        let path = dir.path().join(name);
        if !path.exists() {
            image::RgbaImage::from_fn(40, 20, |x, y| {
                let hole = (6..14).contains(&x) && (6..14).contains(&y);
                image::Rgba([30, 30, 30, if hole { 0 } else { 255 }])
            })
            .save_with_format(&path, image::ImageFormat::Png)
            .expect("write render");
        }
        if cx.update(|cx| request_from(cache, &path, cx)).is_none() {
            cx.run_until_parked();
        }
        let geometry = cx
            .update(|cx| request_from(cache, &path, cx))
            .expect("measured render");
        cx.update(|cx| geometry.request_paint(500. * scale, 250. * scale, [255, 32, 32], 0.84, cx));
        cx.run_until_parked();
        let prepared = cx
            .update(|cx| {
                geometry.request_paint(500. * scale, 250. * scale, [255, 32, 32], 0.84, cx)
            })
            .expect("prepared glow");
        let image = prepared.image.as_ref().expect("soft glow");
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "test dimensions are small positive integers"
        )]
        let expected = (500. * scale) as u64 * (250. * scale) as u64 * 4;
        assert_eq!(
            image.as_bytes(0).expect("image bytes").len() as u64,
            expected
        );
        assert!(geometry.bytes() >= expected);
        Arc::downgrade(&geometry)
    };

    for name in ["a.png", "b.png", "c.png"] {
        render(cx, name, 1.);
    }
    {
        let slots = lock(cache);
        assert_eq!(slots.slots.len(), 3);
        assert!(slots.total_bytes() <= slots.budget);
    }
    lock(cache).clear();

    let a = render(cx, "a.png", 2.);
    let b = render(cx, "b.png", 2.);
    let live = render(cx, "c.png", 2.)
        .upgrade()
        .expect("latest high-DPI glow");
    assert!(a.upgrade().is_none());
    assert!(b.upgrade().is_none());
    {
        let slots = lock(cache);
        assert_eq!(slots.slots.len(), 1);
        assert!(slots.total_bytes() <= slots.budget);
        assert_eq!(slots.total_bytes(), live.bytes());
    }

    // A live high-DPI view survives another render completing.
    render(cx, "d.png", 2.);
    assert!(live.test_image_bytes() > 0);
    assert!(!live.test_paint_retired());
    assert!(lock(cache).slots.contains_key(&dir.path().join("c.png")));
    drop(live);
    lock(cache).trim(None);
    {
        let slots = lock(cache);
        assert!(slots.total_bytes() <= slots.budget);
    }
    lock(cache).clear();
    cx.update(paint::release_retired_glow);
}

#[test]
fn glow_cache_delivers_one_render_larger_than_the_budget() {
    let mut slots = GlowSlots {
        budget: 1,
        ..GlowSlots::default()
    };
    add(&mut slots, "large", geometry(1000));
    let delivered = get(&mut slots, "large");
    assert!(!delivered.test_paint_retired());
    drop(delivered);
    slots.trim(None);
    assert!(!cached(&slots, "large"));
}
