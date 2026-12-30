use super::callout_layout::{CalloutLayout, CardRect, callout_layout};
use super::key_points::{KeyPoint, key_slots, photo_key_shape};
use super::*;
use crate::ui::callouts::routes_cross;
use openlogi_assets::{Assignment, ImageEntry, Metadata, Origin, Point};
use openlogi_core::binding::{ButtonId, Cid, GridKey};
use openlogi_core::config::FunctionKey;
use openlogi_core::device::DeviceKind;
use openlogi_core::hid::{DeviceRoute, KeypadDescriptor};
use std::path::PathBuf;

mod gaming;
mod native_function;
/// The MX Creative Keypad, as its wired route names it.
fn mx_keypad() -> Option<&'static KeypadDescriptor> {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc354,
    }
    .keypad()
}

/// The F-row the fallback shows: Esc then F1–F19.
const FUNCTION_KEYS: [FunctionKey; 20] = FunctionKey::ALL;

fn key_points(asset: Option<&ResolvedAsset>) -> Vec<KeyPoint> {
    key_slots(asset, None)
        .into_iter()
        .map(|slot| slot.point)
        .collect()
}

#[test]
fn clicking_the_selected_key_closes_the_panel() {
    assert_eq!(next_selection_after_click(None, 3), Some(3));
    assert_eq!(next_selection_after_click(Some(3), 3), None);
    assert_eq!(next_selection_after_click(Some(3), 4), Some(4));
}

#[test]
fn picking_the_current_action_clears_the_binding() {
    assert_eq!(binding_after_pick(Some(&Action::Copy), Action::Copy), None);
}

#[test]
fn picking_an_action_sets_or_replaces_the_binding() {
    assert_eq!(binding_after_pick(None, Action::Copy), Some(Action::Copy));
    assert_eq!(
        binding_after_pick(Some(&Action::Paste), Action::Copy),
        Some(Action::Copy)
    );
}

#[test]
fn hover_or_selection_highlights_a_key() {
    assert!(key_is_highlighted(2, Some(2), None));
    assert!(key_is_highlighted(2, None, Some(2)));
    assert!(key_is_highlighted(2, Some(2), Some(7)));
    assert!(!key_is_highlighted(2, Some(1), Some(7)));
}

#[test]
fn function_row_covers_esc_through_f19() {
    let labels: Vec<&str> = FUNCTION_KEYS.iter().map(|key| key.label()).collect();

    assert_eq!(FUNCTION_KEYS.len(), 20);
    assert_eq!(labels.first(), Some(&"Esc"));
    assert_eq!(labels.last(), Some(&"F19"));
    assert!(labels.contains(&"F13"));
    assert!(labels.contains(&"F19"));
}

#[test]
fn fallback_key_positions_cover_the_full_top_row() {
    let positions = key_x_fractions(None);

    assert_eq!(positions.len(), 20);
    assert_eq!(positions.first().copied(), Some(EVEN_SPACING_START));
    assert_eq!(positions.last().copied(), Some(EVEN_SPACING_END));
    // Without markers the tab falls back to the OS-hook F-row.
    let slots = key_slots(None, None);
    assert!(matches!(slots[0].target, KeyTarget::FunctionKey(ref t) if t.to_string() == "esc"));
    assert_eq!(slots[1].legend, "F1");
}

/// A keypad has no F-row to bind — that row belongs to keyboards, and a
/// chip of it would write a global binding for a key that exists on neither
/// the device nor the plane. What a markerless keypad shows is what it has:
/// its nine grid keys, then the paging controls OpenLogi catalogued.
#[test]
fn a_keypad_without_markers_gets_keycaps_not_the_global_f_row() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let slots = key_slots(None, mx_keypad());

    assert_eq!(slots.len(), 11, "nine grid keys and two paging keys");
    assert!(
        !slots
            .iter()
            .any(|slot| matches!(slot.target, KeyTarget::FunctionKey(_))),
        "no keypad key binds to the global keyboard plane"
    );
    assert_eq!(slots[0].target, KeyTarget::grid(GridKey::TopLeft));
    assert_eq!(slots[0].legend, "Grid Key (Top Left)");
    assert_eq!(slots[4].target, KeyTarget::grid(GridKey::Middle));
    assert_eq!(slots[4].legend, "Grid Key (Middle)");
    assert_eq!(
        slots[9].target,
        KeyTarget::Control(ButtonId::control(0x01a1)),
        "the paging row follows the grid, in left-to-right order"
    );
    assert_eq!(slots[9].legend, "Left Paging Button");
    assert_eq!(
        slots[10].target,
        KeyTarget::Control(ButtonId::control(0x01a2))
    );
}

/// Where the keycaps sit comes from the device model: the grid fills three
/// rows in the same row-major order the firmware reports, and the paging row
/// lies under the first two columns as it does on the chassis.
#[test]
fn keypad_keycaps_follow_the_device_layout() {
    let slots = key_slots(None, mx_keypad());

    for row in 0..3 {
        let y = slots[row * 3].point.y_frac;
        for col in 0..3 {
            let slot = &slots[row * 3 + col];
            assert_approx_eq(slot.point.y_frac, y);
            if col > 0 {
                let left = &slots[row * 3 + col - 1];
                assert!(left.point.x_frac < slot.point.x_frac, "left to right");
            }
        }
        if row > 0 {
            assert!(slots[row * 3].point.y_frac > slots[row * 3 - 3].point.y_frac);
        }
    }
    // Paging: below the grid, lined up under columns one and two.
    assert!(slots[9].point.y_frac > slots[6].point.y_frac);
    assert_approx_eq(slots[9].point.x_frac, slots[6].point.x_frac);
    assert_approx_eq(slots[10].point.x_frac, slots[7].point.x_frac);
}

/// A keypad depot that marks only its paging keys has not answered what the
/// tab asks: the photo path would show two bubbles and hide the nine grid
/// keys it exists to bind. The device-model keycap map — every key, always —
/// stays until the grid is marked too.
#[test]
fn paging_markers_alone_leave_the_keypad_on_the_keycap_map() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let asset = asset_with_controls(&[(0x01a1, 25.20, 82.04), (0x01a2, 49.91, 82.04)]);

    let marked = key_slots(Some(&asset), mx_keypad());

    assert_eq!(marked, key_slots(None, mx_keypad()));
}

/// Logi's own keypad depot marks no key, so the stock render carries the
/// centres OpenLogi measured off it: every key the schematic shows, in the
/// same order and binding the same targets, but on the photo — and on the
/// keys the OpenLogi-authored markers name, two independent measurements of
/// one render.
#[test]
fn the_stock_keypad_render_puts_every_key_on_the_photo() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");

    let KeySurface::Photo(stock) =
        key_surface(Some(&stock_keypad_asset((935, 1105))), mx_keypad(), None)
    else {
        panic!("the stock render maps the keys onto the photo");
    };

    let schematic = key_slots(None, mx_keypad());
    assert_eq!(
        stock.iter().map(|slot| &slot.target).collect::<Vec<_>>(),
        schematic
            .iter()
            .map(|slot| &slot.target)
            .collect::<Vec<_>>(),
    );
    let marked = key_slots(Some(&keypad_marker_asset()), mx_keypad());
    // The draft's right paging marker sits ~6 px left of that key's centre,
    // so the cross-check stops at the left paging key.
    for (stock, marked) in stock.iter().zip(&marked).take(10) {
        assert!(
            (stock.point.x_frac - marked.point.x_frac).abs() < 0.005
                && (stock.point.y_frac - marked.point.y_frac).abs() < 0.005,
            "{} sits off its authored marker",
            stock.legend
        );
    }
}

/// A re-staged render is not the one the keys were measured on: rather than
/// land the keys off the physical ones, the keypad keeps its schematic.
#[test]
fn a_restaged_keypad_render_falls_back_to_the_keycap_map() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");

    let surface = key_surface(Some(&stock_keypad_asset((1057, 1227))), mx_keypad(), None);

    assert!(matches!(surface, KeySurface::Keypad(_)));
}

/// The OpenLogi-authored c354 depot marks every key on the front render:
/// the nine grid keys by `_g<index>` (wire order, row-major) and the two
/// paging controls by their CIDs. Those caps go onto the render — positions
/// as authored, since keypad markers need no Logitech canvas correction —
/// in physical reading order.
#[test]
fn grid_markers_put_the_keypad_caps_on_the_photo() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");

    let slots = key_slots(Some(&keypad_marker_asset()), mx_keypad());

    assert_eq!(
        slots.len(),
        11,
        "the whole device is marked, so no key falls back to the schematic"
    );
    assert!(
        !slots
            .iter()
            .any(|slot| matches!(slot.target, KeyTarget::FunctionKey(_))),
        "a keypad binds its own keys, never the global F-row"
    );
    assert_eq!(slots[0].target, KeyTarget::grid(GridKey::TopLeft));
    assert_eq!(slots[0].legend, "Grid Key (Top Left)");
    assert_approx_eq(slots[0].point.x_frac, 24.92 / 100.);
    assert_approx_eq(slots[0].point.y_frac, 20.77 / 100.);
    assert_eq!(slots[4].target, KeyTarget::grid(GridKey::Middle));
    assert_eq!(slots[8].target, KeyTarget::grid(GridKey::BottomRight));
    assert_eq!(
        slots[9].target,
        KeyTarget::Control(ButtonId::control(0x01a1)),
        "the paging keys join as the controls they are, under the grid"
    );
    assert_eq!(slots[9].legend, "Left Paging Button");
    assert_eq!(
        slots[10].target,
        KeyTarget::Control(ButtonId::control(0x01a2))
    );
    assert!(
        slots[9].point.y_frac > slots[6].point.y_frac,
        "the paging row sits below the grid rows, in left-to-right order"
    );
}

/// The photo keys must keep the render's gaps: at the authored positions
/// and the render they were measured on, no two keys may overlap.
#[test]
fn photo_keys_keep_the_render_gaps_between_them() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let render = (935., 1105.);
    let slots = key_slots(Some(&keypad_marker_asset()), mx_keypad());

    for (a, b) in slots.iter().zip(&slots[1..]) {
        let (one, two) = (
            photo_key_shape(&a.target, render.0),
            photo_key_shape(&b.target, render.0),
        );
        let (w1, h1, w2, h2) = (one.w, one.h, two.w, two.h);
        let dx = (b.point.x_frac - a.point.x_frac).abs() * render.0;
        let dy = (b.point.y_frac - a.point.y_frac).abs() * render.1;
        assert!(
            2. * dx >= w1 + w2 || 2. * dy >= h1 + h2,
            "caps for {} and {} overlap",
            a.legend,
            b.legend
        );
    }
}

/// A Logi depot with control markers shows the keyboard's own controls —
/// one per marked control, named by the catalog, in physical reading order —
/// and never the OS-hook F-row. This is the MX Keys Mini: Easy-Switch takes
/// F1–F3, so the first marked key is F4's backlight control (#711).
#[test]
fn control_markers_become_control_slots_in_reading_order() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let asset = asset_with_controls(&[
        (0x00e2, 27.9, 13.8),
        (0x00e3, 34.3, 13.8),
        (0x0103, 40.75, 13.8),
        (0x0108, 47.1, 13.8),
        (0x010a, 53.5, 13.8),
        (0x011c, 59.9, 13.8),
        (0x00e5, 66.3, 13.8),
        (0x00e7, 72.7, 13.8),
        (0x00e8, 79.1, 13.8),
        (0x00e9, 85.5, 13.8),
    ]);

    let slots = key_slots(Some(&asset), None);

    assert_eq!(slots.len(), 10, "every marked control, no phantom F-keys");
    let targets: Vec<_> = slots.iter().map(|slot| slot.target.clone()).collect();
    assert_eq!(
        targets[0],
        KeyTarget::Control(ButtonId::control(0x00e2)),
        "the first marked key is the backlight control, not F1"
    );
    assert_eq!(targets[4], KeyTarget::Control(ButtonId::control(0x010a)));
    assert_eq!(slots[4].legend, "Screen Capture Key");
    assert_approx_eq(slots[4].point.x_frac, 0.535 + 0.02);
    assert_approx_eq(slots[4].point.y_frac, 0.138 + 0.023);
    assert!(
        slots
            .windows(2)
            .all(|pair| pair[0].point.x_frac < pair[1].point.x_frac),
        "one row stays in physical left-to-right order"
    );
}

/// Keys down the right edge (Home/End/PgUp/PgDn on an MX Mechanical Mini)
/// follow the top row, and a control OpenLogi has no catalog row for is
/// still a key, named by its number.
#[test]
fn control_slots_read_row_by_row_and_name_unknown_controls_by_number() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let asset = asset_with_controls(&[
        (0x0118, 93.6, 25.3),
        (0x0119, 93.6, 39.7),
        (0x01f3, 93.6, 54.0),
        (0x011c, 56.7, 11.0),
        (0x00d4, 63.0, 11.0),
    ]);

    let slots = key_slots(Some(&asset), None);

    let legends: Vec<&str> = slots.iter().map(|slot| slot.legend.as_str()).collect();
    assert_eq!(
        legends,
        [
            "Mic Mute Key",
            "Search Key",
            "Home Key",
            "End Key",
            "Control 0x01f3",
        ]
    );
}

/// The same control marked twice at the same spot is one slot; Easy-Switch
/// host keys are not keys.
#[test]
fn control_slots_dedupe_repeats_and_skip_easy_switch() {
    let mut asset = asset_with_controls(&[(0x010a, 53.5, 13.8), (0x010a, 53.5, 13.8)]);
    asset.metadata.images.push(ImageEntry {
        key: "device_easyswitch_image".to_string(),
        origin: Origin {
            width: 1872,
            height: 728,
        },
        assignments: vec![control_assignment(0x00d1, 8.65, 13.8)],
    });

    let slots = key_slots(Some(&asset), None);

    assert_eq!(slots.len(), 1);
    assert_eq!(
        slots[0].target,
        KeyTarget::Control(ButtonId::control(0x010a))
    );
}

/// A control marked in both image groups is one slot wherever the copies
/// land after sorting, and the `device_keys_image` position wins even when
/// the `device_buttons_image` copy would sort first.
#[test]
fn control_slots_dedupe_across_image_groups_keeping_the_keys_image_position() {
    let mut asset = asset_with_controls(&[(0x010a, 53.5, 13.8), (0x0141, 30.0, 13.8)]);
    asset.metadata.images.push(ImageEntry {
        key: "device_buttons_image".to_string(),
        origin: Origin {
            width: 1872,
            height: 728,
        },
        // Earlier in reading order (further left) and on another row.
        assignments: vec![
            control_assignment(0x010a, 5.0, 13.8),
            control_assignment(0x010a, 53.5, 40.0),
        ],
    });

    let slots = key_slots(Some(&asset), None);

    let screen_capture: Vec<_> = slots
        .iter()
        .filter(|slot| slot.target == KeyTarget::Control(ButtonId::control(0x010a)))
        .collect();
    assert_eq!(slots.len(), 2);
    assert_eq!(screen_capture.len(), 1);
    assert_approx_eq(screen_capture[0].point.x_frac, 0.535 + 0.02);
    assert_approx_eq(screen_capture[0].point.y_frac, 0.138 + 0.023);
}

/// The G513 family's `metadata_full.json`: `device_image` markers in
/// absolute pixels of the authored canvas, which matches the cached
/// render. F1-F12 come from the markers; Esc is synthesized one chassis
/// offset left of F1.
#[test]
fn g513_pixel_markers_resolve_esc_plus_f1_to_f12() {
    let marker_xs = [
        285., 405., 525., 645., 840., 960., 1080., 1200., 1395., 1515., 1635., 1755.,
    ];
    let asset = legacy_asset(&marker_xs, 290., (2760, 1600), (2760, 1600));

    let points = key_points(Some(&asset));

    assert_eq!(points.len(), 13, "Esc + F1-F12, no phantom F13-F19");
    assert_approx_eq(points[1].x_frac, 285. / 2760.);
    assert_approx_eq(points[12].x_frac, 1755. / 2760.);
    // Esc: 1.55 key pitches (median gap 120px) left of F1.
    assert_approx_eq(points[0].x_frac, (285. - 1.55 * 120.) / 2760.);
    for point in &points {
        assert_approx_eq(point.y_frac, 290. / 1600.);
    }
    assert!(
        points
            .windows(2)
            .all(|pair| pair[0].x_frac < pair[1].x_frac),
        "points stay in physical left-to-right order"
    );
}

/// The same depot's `metadata.json` is authored against a *different*
/// render (the G512 banner). Its origin doesn't match the cached PNG, so
/// the markers must be rejected in favour of the even-spacing fallback
/// rather than misplacing every callout.
#[test]
fn pixel_markers_for_a_different_render_fall_back_to_even_spacing() {
    let marker_xs = [370., 525., 680., 835., 1090., 1250., 1400., 1555.];
    let asset = legacy_asset(&marker_xs, 300., (3598, 1315), (2760, 1600));

    let points = key_points(Some(&asset));

    assert_eq!(points.len(), FUNCTION_KEYS.len());
    assert_approx_eq(points[0].x_frac, EVEN_SPACING_START);
    assert_approx_eq(points[19].x_frac, EVEN_SPACING_END);
}

#[test]
fn render_size_follows_the_png_aspect_up_to_the_width_cap() {
    // MX Keys-class render (1872x728): width-bound at a roomy viewport.
    let mx = legacy_asset(&[], 0., (1872, 728), (1872, 728));
    let (w, h) = keyboard_render_size(Some(&mx), 900., KEYBOARD_W);
    assert_approx_eq(w, 700.);
    assert!((h - 700. * 728. / 1872.).abs() < 0.01);

    // G513 render (2760x1600) is far taller at the same width.
    let g513 = legacy_asset(&[], 0., (2760, 1600), (2760, 1600));
    let (w, h) = keyboard_render_size(Some(&g513), 900., KEYBOARD_W);
    assert_approx_eq(w, 700.);
    assert!((h - 700. * 1600. / 2760.).abs() < 0.01);

    // A short viewport shrinks the render instead of overflowing it.
    let (w, h) = keyboard_render_size(Some(&g513), 450., KEYBOARD_W);
    assert_approx_eq(h, KEYBOARD_MIN_IMG_H);
    assert!((w - KEYBOARD_MIN_IMG_H * 2760. / 1600.).abs() < 0.01);

    assert_eq!(
        keyboard_render_size(None, 900., KEYBOARD_W),
        FALLBACK_KEYBOARD_SIZE
    );
}

/// A card's box as `(left, top, right, bottom)`, grown by `margin`.
fn card_box(card: &CardRect, margin: f32) -> (f32, f32, f32, f32) {
    (
        card.left - margin,
        card.top - margin,
        card.left + card.width + margin,
        card.top + KEY_CALLOUT_H + margin,
    )
}

#[test]
fn the_board_keeps_the_inspector_beside_it_while_the_window_has_room() {
    let side = 72.;
    // A roomy window keeps the full pane beside the inspector; cards beside
    // the board take their room from the render, never from the inspector.
    assert_approx_eq(keyboard_max_width(1400., 0., PANEL_W), KEYBOARD_W);
    assert_approx_eq(keyboard_max_width(1400., side, PANEL_W) + side, KEYBOARD_W);
    // Narrower, the render shrinks so the pane and the inspector still fit.
    let w = keyboard_max_width(1100., side, PANEL_W);
    assert_approx_eq(w + side + INSPECTOR_W, 1100. - KEYS_HORIZONTAL_RESERVE);
    // Too narrow for a usable board beside it, the inspector wraps under
    // the board, which keeps its full width.
    assert_approx_eq(keyboard_max_width(1000., side, PANEL_W) + side, KEYBOARD_W);
}

/// Points sampled along each leader segment when checking it against cards.
const SAMPLES: u16 = 400;

/// Cards never overlap, a leader keeps clear of every other card, and no two
/// leaders cross.
fn assert_clean_callouts(layout: &CalloutLayout) {
    for (a, card) in layout.cards.iter().enumerate() {
        for other in &layout.cards[a + 1..] {
            let (l1, t1, r1, b1) = card_box(card, -0.01);
            let (l2, t2, r2, b2) = card_box(other, -0.01);
            assert!(
                !(l1 < r2 && l2 < r1 && t1 < b2 && t2 < b1),
                "cards overlap: {card:?} / {other:?}"
            );
        }
    }
    for (i, leader) in layout.leaders.iter().enumerate() {
        for (j, card) in layout.cards.iter().enumerate() {
            if i == j {
                continue;
            }
            let (left, top, right, bottom) = card_box(card, 6.);
            for segment in leader.windows(2) {
                let ((x0, y0), (x1, y1)) = (segment[0], segment[1]);
                for step in 0..=SAMPLES {
                    let t = f32::from(step) / f32::from(SAMPLES);
                    let (x, y) = (x0 + (x1 - x0) * t, y0 + (y1 - y0) * t);
                    assert!(
                        !(x > left && x < right && y > top && y < bottom),
                        "leader {i} runs through card {j} at ({x}, {y})"
                    );
                }
            }
        }
        for other in &layout.leaders[i + 1..] {
            assert!(
                !routes_cross(leader, other),
                "leaders cross: {leader:?} / {other:?}"
            );
        }
    }
}

#[test]
fn the_fallback_f_row_fits_its_callouts_without_overlap_or_crossing() {
    let markers: Vec<(f32, f32)> = key_points(None)
        .into_iter()
        .map(|point| (point.x_frac, point.y_frac))
        .collect();
    let layout = callout_layout(&markers, KEYBOARD_W, 272.);

    assert_eq!(layout.pane_w, KEYBOARD_W);
    assert_clean_callouts(&layout);
    for card in &layout.cards {
        assert!(card.left >= -0.01 && card.left + card.width <= KEYBOARD_W + 0.01);
    }
}

/// The MX Mechanical Mini's depot marks twelve top-row keys and the four
/// navigation keys down the right edge.
#[test]
fn cards_sit_straight_above_or_beside_their_keys_when_there_is_room() {
    let top_xs = [
        25.9, 32., 38.15, 44.4, 50.5, 56.7, 63., 69., 75.2, 81.3, 87.35, 93.6,
    ];
    let mut markers: Vec<(f32, f32)> = top_xs.iter().map(|x| (x / 100. + 0.02, 0.133)).collect();
    markers.extend([25.3, 39.7, 54., 68.7].map(|y| (0.956, y / 100. + 0.023)));
    let (img_w, img_h) = (700., 270.);
    let layout = callout_layout(&markers, img_w, img_h);

    assert_clean_callouts(&layout);
    for (i, &(x, _)) in markers.iter().enumerate().take(top_xs.len()) {
        let card = layout.cards[i];
        assert!(
            (card.left + card.width / 2. - x * img_w).abs() < 0.5,
            "card {i} is not above its key"
        );
        assert_eq!(layout.leaders[i].len(), 2, "leader {i} is not straight");
    }
    assert_eq!(layout.cards.len(), markers.len(), "every key needs a card");
    for (i, card) in layout
        .cards
        .iter()
        .enumerate()
        .take(markers.len())
        .skip(top_xs.len())
    {
        assert!(card.left >= img_w, "card {i} is not beside the board");
    }
    assert!(layout.pane_w > img_w);
    assert_eq!(layout.image_left, 0.);
}

#[test]
fn a_crowded_row_pushes_cards_apart_without_crossing() {
    // A G513-class render packs Esc–F12 into the left half of the image.
    let markers: Vec<(f32, f32)> = (0..13u8)
        .map(|i| (0.05 + f32::from(i) * 0.035, 0.12))
        .collect();
    let layout = callout_layout(&markers, KEYBOARD_W, 400.);

    assert_clean_callouts(&layout);
}

#[test]
fn a_key_down_the_left_edge_moves_the_board_right_for_its_card() {
    let markers = [(0.3, 0.1), (0.5, 0.1), (0.04, 0.5)];
    let layout = callout_layout(&markers, 600., 240.);

    assert!(layout.image_left > 0.);
    assert_eq!(layout.cards[2].left, 0.);
    assert!(layout.pane_w > 600. + layout.image_left - 0.01);
    assert_clean_callouts(&layout);
}

/// A legacy pixel-marker asset: `device_image` assignments in absolute
/// pixels of an `origin` canvas, over a render of `png` dimensions.
fn legacy_asset(
    marker_xs: &[f32],
    marker_y: f32,
    origin: (u32, u32),
    png: (u32, u32),
) -> ResolvedAsset {
    let assignments = marker_xs
        .iter()
        .map(|x| Assignment {
            slot_id: String::new(),
            slot_name: String::new(),
            marker: Point { x: *x, y: marker_y },
        })
        .collect();
    ResolvedAsset {
        depot: "g513".to_string(),
        display_name: "G513".to_string(),
        kind: Some(DeviceKind::Keyboard),
        image_path: PathBuf::from("/tmp/g513.png"),
        hero_image_path: None,
        glow: None,
        metadata: Metadata {
            images: vec![ImageEntry {
                key: "device_image".to_string(),
                origin: Origin {
                    width: origin.0,
                    height: origin.1,
                },
                assignments,
            }],
        },
        png_width: png.0,
        png_height: png.1,
        side_view: None,
    }
}

fn control_assignment(cid: u16, x: f32, y: f32) -> Assignment {
    Assignment {
        slot_id: format!("test-2b369_c{cid}"),
        slot_name: String::new(),
        marker: Point { x, y },
    }
}

/// An MX Keys-class asset whose `device_keys_image` marks `controls` as
/// `(cid, marker x %, marker y %)`.
fn asset_with_controls(controls: &[(u16, f32, f32)]) -> ResolvedAsset {
    ResolvedAsset {
        depot: "mx_keys_mini".to_string(),
        display_name: "MX Keys Mini".to_string(),
        kind: Some(DeviceKind::Keyboard),
        image_path: PathBuf::from("/tmp/mx-keys-mini.png"),
        hero_image_path: None,
        glow: None,
        metadata: Metadata {
            images: vec![ImageEntry {
                key: "device_keys_image".to_string(),
                origin: Origin {
                    width: 1872,
                    height: 728,
                },
                assignments: controls
                    .iter()
                    .map(|&(cid, x, y)| control_assignment(cid, x, y))
                    .collect(),
            }],
        },
        png_width: 1872,
        png_height: 728,
        side_view: None,
    }
}

/// The c354 depot as authored: `device_keys_image` marks the nine grid keys
/// row-major (`_g1`…`_g9`, at centres measured off the render) and the two
/// paging controls by CID.
fn keypad_marker_asset() -> ResolvedAsset {
    let mut assignments: Vec<Assignment> = [
        (1, 24.92, 20.77),
        (2, 50.33, 20.77),
        (3, 75.73, 20.77),
        (4, 24.92, 42.27),
        (5, 50.33, 42.27),
        (6, 75.73, 42.27),
        (7, 24.92, 63.84),
        (8, 50.33, 63.84),
        (9, 75.73, 63.84),
    ]
    .into_iter()
    .map(|(index, x, y)| Assignment {
        slot_id: format!("mx-creative-keypad-c354_g{index}"),
        slot_name: String::new(),
        marker: Point { x, y },
    })
    .collect();
    assignments.push(control_assignment(0x01a1, 25.20, 82.05));
    assignments.push(control_assignment(0x01a2, 49.91, 82.04));
    ResolvedAsset {
        depot: "mx_creative_keypad".to_string(),
        display_name: "MX Creative Keypad".to_string(),
        kind: Some(DeviceKind::Numpad),
        image_path: PathBuf::from("/tmp/mx-creative-keypad.png"),
        hero_image_path: None,
        glow: None,
        metadata: Metadata {
            images: vec![ImageEntry {
                key: "device_keys_image".to_string(),
                origin: Origin {
                    width: 935,
                    height: 1105,
                },
                assignments,
            }],
        },
        png_width: 935,
        png_height: 1105,
        side_view: None,
    }
}

/// The keypad depot as Logi ships it: the front render, no key markers.
fn stock_keypad_asset(png: (u32, u32)) -> ResolvedAsset {
    ResolvedAsset {
        metadata: Metadata { images: Vec::new() },
        png_width: png.0,
        png_height: png.1,
        ..keypad_marker_asset()
    }
}

fn assert_approx_eq(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.0001,
        "expected {expected}, got {actual}"
    );
}

#[test]
fn an_open_application_binding_selects_its_power_user_row() {
    let open = Action::OpenApplication(
        openlogi_core::binding::ApplicationTarget::new("/Applications/Calculator.app", "")
            .expect("non-empty path"),
    );
    assert!(power_user_selected(
        Some(&open),
        PowerUserKind::OpenApplication
    ));
    assert!(!power_user_selected(Some(&open), PowerUserKind::TypeText));
    assert!(!power_user_selected(
        Some(&Action::Copy),
        PowerUserKind::OpenApplication
    ));
}

#[test]
fn a_custom_shortcut_binding_selects_its_power_user_row() {
    let shortcut = Action::CustomShortcut("Ctrl+Alt+T".parse().expect("a valid chord"));
    assert!(power_user_selected(
        Some(&shortcut),
        PowerUserKind::CustomShortcut
    ));
    assert!(!power_user_selected(
        Some(&shortcut),
        PowerUserKind::TypeText
    ));
    assert!(!power_user_selected(
        Some(&Action::Copy),
        PowerUserKind::CustomShortcut
    ));
}

/// The Keys tab body in a main-window-sized window, with no device: the
/// fallback F-row, motion reduced so a frame shows the settled layout.
fn keys_tab(
    cx: &mut gpui::TestAppContext,
) -> (Entity<FunctionRowView>, &mut gpui::VisualTestContext) {
    install_state(cx);
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(gpui::size(px(1280.), px(820.)));
    settle(cx);
    (view, cx)
}

/// An app with no devices and motion reduced, so a frame shows the settled
/// layout.
fn install_state(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let resolver = crate::services::assets::AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let state = cx.new(|_| {
            AppState::new(crate::state::Sources::in_memory(
                openlogi_core::config::Config::ephemeral(),
                &resolver,
                commands,
            ))
        });
        AppState::set_global(state, cx);
    });
}

fn redraw(cx: &mut gpui::VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

/// Draw the frame that measures the room the window leaves the inspector
/// column and what the key overview needs, then the frame laid out in it.
fn settle(cx: &mut gpui::VisualTestContext) {
    redraw(cx);
    redraw(cx);
}

/// Selecting a key swaps the inspector's overview for that key's panel in
/// place: the board under the pointer stays where it was (it used to slide
/// half a panel to the left, out from under the click).
#[gpui::test]
fn selecting_a_key_leaves_the_board_where_it_was(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    let f1 = cx.debug_bounds("key-target-1").expect("F1 is on the board");
    assert!(cx.debug_bounds("key-overview").is_some());

    cx.simulate_click(f1.center(), gpui::Modifiers::default());
    redraw(cx);

    view.read_with(cx, |view, _| assert_eq!(view.selected_key, Some(1)));
    assert!(
        cx.debug_bounds("key-panel-native").is_some(),
        "panel is open"
    );
    assert!(cx.debug_bounds("key-overview").is_none());
    assert_eq!(cx.debug_bounds("key-target-1"), Some(f1));
}

/// With no key selected the inspector lists every key by name; a row
/// highlights its key on the board and opens it like a click on the key.
#[gpui::test]
fn an_overview_row_points_at_its_key_and_opens_it(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    let row = cx.debug_bounds("key-overview-row-3").expect("F3 is listed");

    cx.simulate_mouse_move(row.center(), None, gpui::Modifiers::default());
    redraw(cx);
    view.read_with(cx, |view, _| assert_eq!(view.hovered_key, Some(3)));

    cx.simulate_click(row.center(), gpui::Modifiers::default());
    redraw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.selected_key, Some(3));
        // The row left with the overview; nothing stays hovered behind it.
        assert_eq!(view.hovered_key, None);
    });
}

#[gpui::test]
fn global_function_keys_do_not_offer_keypad_page_turns(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_, cx) = keys_tab(cx);
    let f1 = cx.debug_bounds("key-target-1").unwrap();
    cx.simulate_click(f1.center(), gpui::Modifiers::default());
    redraw(cx);
    assert!(cx.debug_bounds("panel-action-Copy").is_some());
    assert!(cx.debug_bounds("panel-action-PreviousKeypadPage").is_none());
    assert!(cx.debug_bounds("panel-action-NextKeypadPage").is_none());
}

/// A key's action list is taller than its cap. It must show the app's
/// scrollbar over a viewport of exactly the cap, and the wheel must scroll
/// the rows under it; without a scrollbar nothing says the list goes on.
#[gpui::test]
fn the_key_panel_list_scrolls_under_a_scrollbar(cx: &mut gpui::TestAppContext) {
    use crate::features::binding_editor::EDITOR_LIST_MAX_H;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    view.update(cx, |view, cx| view.select_key(Some(1), cx));
    redraw(cx);

    let viewport = cx
        .debug_bounds("scrollbar-overlay")
        .expect("the key panel list has a scrollbar");
    assert_eq!(viewport.size.height, px(EDITOR_LIST_MAX_H));
    let copy = cx
        .debug_bounds("panel-action-Copy")
        .expect("the panel lists Copy");
    assert!(viewport.contains(&copy.center()), "Copy starts in view");

    cx.simulate_event(gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-60.))),
        ..Default::default()
    });
    redraw(cx);

    let scrolled = cx
        .debug_bounds("panel-action-Copy")
        .expect("the panel still lists Copy");
    assert!(
        scrolled.origin.y < copy.origin.y,
        "the wheel scrolls the list: {copy:?} -> {scrolled:?}"
    );
}

/// The key overview lists every key in the same column. In a window too
/// short for the column to grow to all of them, the list needs the same
/// scrollbar. The scroll viewport must keep the rows' height: collapsed, it
/// clips every row and no pointer reaches them. Scrolled to the end, the
/// last key is in view and opens like any other row.
#[gpui::test]
fn the_key_overview_list_has_a_scrollbar(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    cx.simulate_resize(gpui::size(px(1280.), px(520.)));
    settle(cx);

    let overview = cx.debug_bounds("key-overview").expect("overview is shown");
    let viewport = cx
        .debug_bounds("scrollbar-overlay")
        .expect("the key overview list has a scrollbar");
    assert!(overview.contains(&viewport.center()));
    let row = cx.debug_bounds("key-overview-row-3").expect("F3 is listed");
    assert!(
        viewport.contains(&row.center()),
        "F3 sits inside the scroll viewport: {viewport:?}"
    );

    cx.simulate_event(gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-2000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    redraw(cx);
    let last = cx
        .debug_bounds("key-overview-row-19")
        .expect("F19 is listed");
    assert!(
        viewport.contains(&last.center()),
        "the wheel brings F19 into view: {last:?} in {viewport:?}"
    );
    cx.simulate_click(last.center(), gpui::Modifiers::default());
    redraw(cx);
    view.read_with(cx, |view, _| assert_eq!(view.selected_key, Some(19)));
}

/// The fallback F-row lists twenty keys, Esc and F1 to F19: more than the
/// fixed 540 px column held, which cut F19 off. With room the column grows to
/// show every row; in a window too short for that it stays inside the
/// window, scrolls, and fades its cut-off edge, and the last row scrolls
/// clear of the fade.
#[gpui::test]
fn the_key_overview_grows_to_its_rows_or_scrolls_within_the_window(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_view, cx) = keys_tab(cx);
    let card = cx.debug_bounds("key-overview").expect("the overview shows");
    let last = cx
        .debug_bounds("key-overview-row-19")
        .expect("F19 is listed");
    assert!(
        last.bottom() <= card.bottom(),
        "F19 {last:?} runs past the card {card:?}"
    );
    assert!(cx.debug_bounds("key-overview-fade").is_none());

    cx.simulate_resize(gpui::size(px(1280.), px(520.)));
    settle(cx);
    let card = cx.debug_bounds("key-overview").expect("the overview shows");
    assert!(
        card.bottom() <= px(520.),
        "the card {card:?} runs past the window"
    );
    let fade = cx
        .debug_bounds("key-overview-fade")
        .expect("the cut-off edge fades");
    cx.simulate_event(gpui::ScrollEvent {
        position: card.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-2000.))),
        ..Default::default()
    });
    cx.run_until_parked();
    redraw(cx);
    let last = cx
        .debug_bounds("key-overview-row-19")
        .expect("F19 is listed");
    assert!(
        last.bottom() <= fade.top() + px(0.5),
        "F19 {last:?} stays under the fade {fade:?}"
    );
}

/// The overview of `slots` in a column as wide as [`inspector_width`] makes
/// it, as the Keys tab lays it out.
struct OverviewOf {
    slots: Vec<KeySlot>,
    keys: Entity<FunctionRowView>,
}

impl Render for OverviewOf {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pal = theme::palette(cx);
        let overview = key_overview(
            &self.slots,
            None,
            &ScrollHandle::new(),
            INSPECTOR_H,
            &self.keys,
            &pal,
        );
        InspectorRow::new(
            div().into_any_element(),
            Inspector::Overview(overview),
            (inspector_width(&self.slots, window), INSPECTOR_H),
        )
    }
}

/// MX Keys' seventeen controls in Russian, the language with the longest
/// key names, plus the longest name any shipped catalog has — the K380's
/// "Клавиша переключения приложений (мультиплатформенная)". Every row shows
/// its whole key name and binding: the column widens for them, and a name
/// too long for its widest wraps onto a second line instead of losing its
/// end (the column used to cut every one of these names off).
#[gpui::test]
fn every_key_name_shows_whole_in_the_longest_translation(cx: &mut gpui::TestAppContext) {
    const CONTROLS: [u16; 18] = [
        0x00c7, 0x00c8, 0x00e0, 0x00e1, 0x006e, 0x00e2, 0x00e3, 0x00e4, 0x00e5, 0x00e6, 0x00e7,
        0x00e8, 0x00e9, 0x000a, 0x00bf, 0x00ea, 0x006f, 0x00ba,
    ];
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("ru");
    let markers: Vec<(u16, f32, f32)> = CONTROLS
        .iter()
        .zip((0_u8..).map(f32::from))
        .map(|(&cid, column)| (cid, 4. + 5. * column, 10.))
        .collect();
    let slots = key_slots_from_layouts(
        key_surface(Some(&asset_with_controls(&markers)), None, None).slots(),
        None,
        KeyEditScope {
            page: KeypadPage::FIRST,
            g_profile: GKeyProfile::M1,
            gaming_mode: GamingKeyMode::default(),
        },
    );
    assert_eq!(slots.len(), CONTROLS.len());
    install_state(cx);
    let (_view, cx) = cx.add_window_view(|_, cx| OverviewOf {
        slots: slots.clone(),
        keys: cx.new(FunctionRowView::new),
    });
    cx.simulate_resize(gpui::size(px(1280.), px(820.)));
    redraw(cx);

    for slot in &slots {
        let idx = slot.idx;
        for (part, text) in [("name", &slot.label), ("binding", &slot.binding)] {
            let shown = cx
                .debug_bounds(format!("key-overview-{part}-{idx}").leak())
                .expect("the row shows its texts");
            // The lines the text wraps to at the width it was given.
            let lines: u16 = cx.update(|window, _| {
                window
                    .text_system()
                    .shape_text(
                        text.clone(),
                        px(12.),
                        &[window.text_style().to_run(text.len())],
                        Some(shown.size.width),
                        None,
                    )
                    .expect("the text shapes")
                    .iter()
                    .map(|line| u16::try_from(line.wrap_boundaries().len()).unwrap() + 1)
                    .sum()
            });
            assert!(
                px(16.8) * f32::from(lines) <= shown.size.height + px(0.5),
                "{text}: {lines} lines cut to {shown:?}"
            );
        }
    }
    rust_i18n::set_locale("en");
}

/// An unbound keyboard key does what it always did — "Off" read as though
/// every key were switched off. Only a keypad grid key, which has no
/// function of its own, is off until something is bound to it.
#[test]
fn an_unbound_key_reads_as_its_native_function() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let f1 = key_slots(None, None)[1].target.clone();

    assert_eq!(unbound_binding(&f1).0, "Native function");
    assert_eq!(
        unbound_binding(&KeyTarget::Control(ButtonId::control(0x000a))).0,
        "Native function"
    );
    assert_eq!(unbound_binding(&KeyTarget::grid(GridKey::TopLeft)).0, "Off");
}

#[gpui::test]
fn open_application_editor_binds_the_selected_key(cx: &mut gpui::TestAppContext) {
    use crate::services::i18n::LOCALE_LOCK;
    use gpui::{Modifiers, VisualTestContext};
    use openlogi_core::binding::ApplicationTarget;

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Modifiers::default());
        redraw(cx);
    }
    fn f1_binding(cx: &mut VisualTestContext, trigger: &KeyTarget) -> Option<Action> {
        cx.update(|_, cx| bound_action(AppState::try_read(cx).unwrap(), trigger))
    }

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = keys_tab(cx);
    // Slot 1 of the fallback F-row is F1.
    let f1 = key_slots(None, None)[1].target.clone();
    view.update(cx, |view, cx| {
        view.select_key(Some(1), cx);
        view.open_editor(PowerUserKind::OpenApplication, cx);
    });
    redraw(cx);

    // A blank path is rejected in place and binds nothing.
    click(cx, "key-editor-custom-application-add");
    view.read_with(cx, |view, _| {
        assert!(view.is_editor_invalid());
        assert_eq!(
            view.active_editor_kind(),
            Some(PowerUserKind::OpenApplication)
        );
    });
    assert!(
        cx.debug_bounds("key-editor-custom-application-error")
            .is_some()
    );
    assert_eq!(f1_binding(cx, &f1), None);

    click(cx, "key-editor-custom-application-input");
    cx.simulate_input("/Applications/Calculator.app");
    click(cx, "key-editor-custom-application-add");
    let expected = Action::OpenApplication(
        ApplicationTarget::new("/Applications/Calculator.app", "").expect("non-empty path"),
    );
    assert_eq!(f1_binding(cx, &f1), Some(expected));
    view.read_with(cx, |view, _| {
        assert_eq!(view.active_editor_kind(), None);
        assert!(!view.is_editor_invalid());
    });

    // Reopening the editor seeds the bound path.
    view.update(cx, |view, cx| {
        view.open_editor(PowerUserKind::OpenApplication, cx);
    });
    redraw(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(
            view.text_state().expect("editor input").read(cx).value(),
            "/Applications/Calculator.app"
        );
    });

    // Re-adding the unchanged path keeps a saved display name.
    let named = Action::OpenApplication(
        ApplicationTarget::new("/Applications/Calculator.app", "My calculator").expect("valid"),
    );
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            commit_key_action(state, &f1, Some(named.clone()))
        });
    });
    click(cx, "key-editor-custom-application-add");
    assert_eq!(f1_binding(cx, &f1), Some(named));

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn custom_shortcut_editor_binds_the_selected_key(cx: &mut gpui::TestAppContext) {
    use crate::services::i18n::LOCALE_LOCK;
    use gpui::{Modifiers, VisualTestContext};

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Modifiers::default());
        redraw(cx);
    }
    fn f1_binding(cx: &mut VisualTestContext, trigger: &KeyTarget) -> Option<Action> {
        cx.update(|_, cx| bound_action(AppState::try_read(cx).unwrap(), trigger))
    }

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = keys_tab(cx);
    // Slot 1 of the fallback F-row is F1.
    let f1 = key_slots(None, None)[1].target.clone();
    view.update(cx, |view, cx| {
        view.select_key(Some(1), cx);
        view.open_editor(PowerUserKind::CustomShortcut, cx);
    });
    redraw(cx);

    // A blank chord is rejected in place and binds nothing.
    click(cx, "key-editor-save");
    view.read_with(cx, |view, _| {
        assert!(view.is_editor_invalid());
        assert_eq!(
            view.active_editor_kind(),
            Some(PowerUserKind::CustomShortcut)
        );
    });
    assert!(cx.debug_bounds("key-editor-text-error").is_some());
    assert_eq!(f1_binding(cx, &f1), None);

    click(cx, "key-editor-text-input");
    cx.simulate_input("Ctrl+Alt+T");
    click(cx, "key-editor-save");
    let expected = Action::CustomShortcut("Ctrl+Alt+T".parse().expect("a valid chord"));
    assert_eq!(f1_binding(cx, &f1), Some(expected));
    view.read_with(cx, |view, _| {
        assert_eq!(view.active_editor_kind(), None);
        assert!(!view.is_editor_invalid());
    });

    // Reopening the editor seeds the bound chord.
    view.update(cx, |view, cx| {
        view.open_editor(PowerUserKind::CustomShortcut, cx);
    });
    redraw(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(
            view.text_state().expect("editor input").read(cx).value(),
            "Ctrl+Alt+T"
        );
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn custom_shortcut_save_reports_missing_key(cx: &mut gpui::TestAppContext) {
    use crate::services::i18n::LOCALE_LOCK;
    use gpui::{Modifiers, VisualTestContext};

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), Modifiers::default());
        redraw(cx);
    }

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = keys_tab(cx);
    let f1 = key_slots(None, None)[1].target.clone();
    view.update(cx, |view, cx| {
        view.select_key(Some(1), cx);
        view.open_editor(PowerUserKind::CustomShortcut, cx);
    });
    redraw(cx);

    click(cx, "key-editor-text-input");
    cx.simulate_input("Ctrl+Shift");
    click(cx, "key-editor-save");

    assert!(cx.debug_bounds("key-editor-text-error").is_some());
    view.read_with(cx, |view, cx| {
        assert!(view.is_editor_invalid());
        assert_eq!(
            view.active_editor_kind(),
            Some(PowerUserKind::CustomShortcut)
        );
        assert_eq!(
            view.text_state().expect("draft preserved").read(cx).value(),
            "Ctrl+Shift"
        );
        assert_eq!(bound_action(AppState::try_read(cx).unwrap(), &f1), None);
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

#[gpui::test]
fn editor_refuses_saving_without_target_or_after_key_or_scope_changes(
    cx: &mut gpui::TestAppContext,
) {
    let (state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    cx.update(|cx| {
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
        let view = cx.new(FunctionRowView::new);
        let f1 = key_slots(None, None)[1].target.clone();
        let f2 = key_slots(None, None)[2].target.clone();

        view.update(cx, |view, cx| {
            view.sync_edit_scope(AppState::try_read(cx));

            // 1. Without a selected key target, opening and saving are refused.
            assert_eq!(
                view.transition_editor(EditorTransition::Open {
                    kind: PowerUserKind::CustomShortcut,
                    key_target: None,
                }),
                EditorOutcome::Refused
            );
            assert_eq!(
                view.transition_editor(EditorTransition::CommitText {
                    expected_target: &f1,
                    raw_text: "Ctrl+Alt+T".into(),
                }),
                EditorOutcome::Refused
            );
            assert_eq!(view.active_editor_kind(), None);

            // 2. Open an editor on slot 1 without SyncSlot binding `key_target` yet:
            // saving before a concrete KeyTarget is bound is refused.
            view.select_key(Some(1), cx);
            view.open_editor(PowerUserKind::CustomShortcut, cx);
            assert_eq!(
                view.transition_editor(EditorTransition::CommitText {
                    expected_target: &f1,
                    raw_text: "Ctrl+Alt+T".into(),
                }),
                EditorOutcome::Refused
            );
            assert_eq!(view.active_editor_kind(), None);

            // 3. Open for F1 explicitly, then switch selected key to F2 (slot 2):
            // the draft is dropped and saving against F1 or F2 is refused.
            view.open_editor_for_target(PowerUserKind::CustomShortcut, f1.clone(), cx);
            view.select_key(Some(2), cx);
            assert_eq!(view.active_editor_kind(), None);
            assert_eq!(
                view.transition_editor(EditorTransition::CommitText {
                    expected_target: &f1,
                    raw_text: "Ctrl+Alt+T".into(),
                }),
                EditorOutcome::Refused
            );
            assert_eq!(
                view.transition_editor(EditorTransition::CommitText {
                    expected_target: &f2,
                    raw_text: "Ctrl+Alt+T".into(),
                }),
                EditorOutcome::Refused
            );

            // 4. Open for F2, then change app profile scope before sync_edit_scope runs
            // or after sync_edit_scope runs: saving the old-scope draft is refused.
            view.open_editor_for_target(PowerUserKind::CustomShortcut, f2.clone(), cx);
        });

        AppState::global(cx).update(cx, |state, _| {
            let _ = state.set_editing_app(Some("com.apple.Safari".into()));
        });
        view.update(cx, |view, cx| {
            view.sync_edit_scope(AppState::try_read(cx));
            assert_eq!(view.active_editor_kind(), None);
            assert_eq!(
                view.transition_editor(EditorTransition::CommitText {
                    expected_target: &f2,
                    raw_text: "Ctrl+Alt+T".into(),
                }),
                EditorOutcome::Refused
            );
        });
    });
}

/// The view edits grid keys on its chosen page by moving their targets there;
/// the paging buttons and F-row keys have no pages and stay as they are.
#[test]
fn only_grid_targets_move_to_the_edited_page() {
    use openlogi_core::binding::{GridSlot, KeypadPage};
    let second = KeypadPage::new(2).unwrap();

    assert_eq!(
        KeyTarget::grid(GridKey::Middle).on_page(second),
        KeyTarget::Grid(GridSlot {
            page: second,
            key: GridKey::Middle,
        })
    );
    let paging = KeyTarget::Control(ButtonId::Control(Cid::RIGHT_PAGING));
    assert_eq!(paging.clone().on_page(second), paging);
    // Every keypad layout slot starts on page 1, whatever page is edited.
    let keypad = key_surface(None, mx_keypad(), None).slots();
    assert!(
        keypad
            .iter()
            .filter_map(|slot| match &slot.target {
                KeyTarget::Grid(grid) => Some(grid.page),
                _ => None,
            })
            .all(|page| page == KeypadPage::FIRST)
    );
}

/// A key-row view whose workflow editor has a draft open on keypad page 2.
fn view_with_a_draft_on_page_two(cx: &mut gpui::TestAppContext) -> Entity<FunctionRowView> {
    use crate::services::assets::AssetResolver;
    use crate::state::Sources;

    cx.update(|cx| {
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let state = cx.new(|_| {
            AppState::new(Sources::in_memory(
                openlogi_core::config::Config::ephemeral(),
                &resolver,
                commands,
            ))
        });
        AppState::set_global(state, cx);
        cx.new(|cx| {
            let mut view = FunctionRowView::new(cx);
            view.set_keypad_page(KeypadPage::new(2).unwrap(), cx);
            view.select_key(Some(0), cx);
            view.open_editor(PowerUserKind::Workflow, cx);
            view.push_workflow_step(WorkflowStep::Delay { millis: 50 }, cx);
            view
        })
    })
}

#[gpui::test]
fn turning_the_page_drops_a_draft_for_the_old_page(cx: &mut gpui::TestAppContext) {
    let view = view_with_a_draft_on_page_two(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.set_keypad_page(KeypadPage::FIRST, cx);
            assert_eq!(view.active_editor_kind(), None);
            assert!(view.workflow_draft().is_empty());
        });
    });
}

#[gpui::test]
fn removing_the_edited_page_drops_its_draft(cx: &mut gpui::TestAppContext) {
    let view = view_with_a_draft_on_page_two(cx);
    cx.update(|cx| {
        view.update(cx, |view, _| {
            // No device has a second page, so the edited page clamps to 1.
            view.sync_edit_scope(None);
            assert_eq!(view.keypad_page, KeypadPage::FIRST);
            assert_eq!(view.active_editor_kind(), None);
            assert!(view.workflow_draft().is_empty());
        });
    });
}

#[gpui::test]
fn keypad_removal_requires_the_reviewed_profile_and_last_page(cx: &mut gpui::TestAppContext) {
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::AppContext as _;
    use gpui_kit::component::{Root, WindowExt};
    use openlogi_core::binding::GridSlot;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut state, _commands) = keypad_state();
    let second = KeypadPage::new(2).unwrap();
    let third = KeypadPage::new(3).unwrap();
    let button = ButtonId::Grid(GridSlot {
        page: second,
        key: GridKey::Middle,
    });
    let _ = state.commit_keypad_pages(second);
    let _ = state.commit_binding(button, Action::Copy);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(FunctionRowView::new);
        Root::new(view, window, cx)
    });
    cx.simulate_resize(gpui::size(px(1296.), px(828.)));
    let ask = |cx: &mut gpui::VisualTestContext| {
        settle(cx);
        let remove = cx.debug_bounds("keypad-remove-page").unwrap();
        cx.simulate_click(remove.center(), gpui::Modifiers::default());
        settle(cx);
        assert!(cx.update(WindowExt::has_active_dialog));
    };
    let confirm = |cx: &mut gpui::VisualTestContext, expected| {
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        settle(cx);
        assert!(!cx.update(WindowExt::has_active_dialog));
        cx.update(|_, cx| {
            let state = AppState::try_read(cx).unwrap();
            assert_eq!(state.current_keypad_pages(), expected);
            assert_eq!(state.button_bindings().get(&button), Some(&Action::Copy));
        });
    };

    ask(cx);
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_editing_app(Some("com.apple.Safari".into()))
        });
    });
    confirm(cx, second);

    ask(cx);
    cx.update(|_, cx| {
        AppState::apply(cx, |state| state.commit_keypad_pages(third));
    });
    confirm(cx, third);

    // A fresh click removes the new empty last page without touching the bound one.
    let remove = cx.debug_bounds("keypad-remove-page").unwrap();
    cx.simulate_click(remove.center(), gpui::Modifiers::default());
    ask(cx);
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    cx.update(|_, cx| {
        let state = AppState::try_read(cx).unwrap();
        assert_eq!(state.current_keypad_pages(), KeypadPage::FIRST);
        assert!(!state.button_bindings().contains_key(&button));
    });
}

/// Removing the edited page must clamp before the profile panel schedules
/// previews; otherwise the first frame after removal loads the removed page.
#[gpui::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Locale must stay fixed across awaits to serialize parallel tests"
)]
async fn removing_the_edited_page_loads_previews_for_the_clamped_page(
    cx: &mut gpui::TestAppContext,
) {
    use crate::app_assets::KEYPAD_PRESETS;
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::AppContext as _;
    use openlogi_core::binding::GridSlot;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let second = KeypadPage::new(2).unwrap();
    let first_button = ButtonId::Grid(GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::TopLeft,
    });
    let second_button = ButtonId::Grid(GridSlot {
        page: second,
        key: GridKey::TopLeft,
    });
    let (mut state, _commands) = keypad_state();
    let _ = state.commit_keypad_pages(second);
    let _ = state.commit_binding(first_button, Action::Copy);
    let _ = state.commit_binding(second_button, Action::Copy);
    let directory = tempfile::tempdir().unwrap();
    let relative = PathBuf::from("page-one.png");
    std::fs::write(directory.path().join(&relative), KEYPAD_PRESETS[0].bytes).unwrap();
    let _ =
        state.commit_keypad_key_image(first_button, Some(KeyImageSource::Custom(relative.clone())));
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    let panel = view.read_with(cx, |view, _| view.profile_panel.clone());
    panel.update(cx, |panel, _| {
        panel.set_config_root(directory.path().to_path_buf());
    });
    view.update(cx, |view, cx| {
        view.sync_edit_scope(AppState::try_read(cx));
        view.set_keypad_page(second, cx);
    });
    cx.simulate_resize(gpui::size(px(1296.), px(828.)));
    settle(cx);

    cx.update(|_, cx| {
        AppState::apply(cx, |state| state.commit_keypad_pages(KeypadPage::FIRST));
    });
    // This is deliberately the first frame after removal. A second frame would
    // hide the old ordering bug because the view has then clamped its page.
    redraw(cx);
    let tile_size = mx_keypad().unwrap().key_display.key_size;
    cx.cx
        .condition(&panel, |panel, _| {
            !matches!(panel.preview(&relative, tile_size), Preview::Loading)
        })
        .await;

    let preview = view.read_with(cx, |view, cx| {
        view.profile_panel.read(cx).preview(&relative, tile_size)
    });
    assert!(
        matches!(preview, Preview::Ready(_)),
        "the clamped page's preview was not loaded"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.keypad_page),
        KeypadPage::FIRST
    );
    redraw(cx);
    assert!(cx.debug_bounds("keypad-custom-image-0").is_some());
}

#[gpui::test]
fn switching_the_app_profile_drops_a_draft_for_the_old_one(cx: &mut gpui::TestAppContext) {
    let (state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    cx.update(|cx| {
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
        let view = cx.new(FunctionRowView::new);
        view.update(cx, |view, cx| {
            view.sync_edit_scope(AppState::try_read(cx));
            view.select_key(Some(0), cx);
            view.open_editor(PowerUserKind::Workflow, cx);
            view.push_workflow_step(WorkflowStep::Delay { millis: 50 }, cx);
        });

        AppState::global(cx).update(cx, |state, _| {
            let _ = state.set_editing_app(Some("com.apple.Safari".into()));
        });
        view.update(cx, |view, cx| {
            view.sync_edit_scope(AppState::try_read(cx));
            assert_eq!(view.active_editor_kind(), None);
            assert!(view.workflow_draft().is_empty());
            // The key stays selected: only the draft belonged to the profile.
            assert_eq!(view.selected_key, Some(0));
        });
    });
}

struct NarrowKeypadPaneHarness {
    view: Entity<FunctionRowView>,
    slots: Vec<KeySlot>,
}

impl Render for NarrowKeypadPaneHarness {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        use super::keypad::KeypadPane;

        theme::apply_scale(window, openlogi_core::config::UiScale::ExtraLarge);
        keypad_test_body(
            KeypadPane::new(
                self.slots.clone(),
                Some(PathBuf::from("missing-keypad.png")),
                (204., 286.),
                self.view.clone(),
            )
            .selected(2),
        )
    }
}

/// The real Keys view inside the main window's rail and scrolling tab body.
struct MinimumWindowKeypadHarness {
    view: Entity<FunctionRowView>,
}

impl Render for MinimumWindowKeypadHarness {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::apply_ui_scale(window, cx);
        keypad_test_body(self.view.clone())
    }
}

fn keypad_test_body(content: impl IntoElement) -> impl IntoElement {
    use gpui_kit::component::scroll::ScrollableElement as _;

    h_flex()
        .size_full()
        .child(div().w(px(theme::DETAIL_RAIL_W)).flex_shrink_0())
        .child(
            // Scrollable forwards debug selectors to the moving content,
            // which can extend below the window. Measure its fixed parent.
            div()
                .debug_selector(|| "keypad-min-window-body".into())
                .flex_1()
                .h_full()
                .min_w_0()
                .child(
                    v_flex()
                        .size_full()
                        .items_center()
                        .overflow_y_scrollbar()
                        .id("keypad-body-scroll")
                        .p(theme::SCREEN_PAD.rems())
                        .child(
                            div()
                                .w_full()
                                .max_w(theme::ContentWidth::DoubleExtraLarge.rems())
                                .child(content),
                        ),
                ),
        )
}

fn scroll_keypad_control_into_view(
    cx: &mut gpui::VisualTestContext,
    viewport_selector: &'static str,
    control_selector: &'static str,
) {
    let viewport = cx
        .debug_bounds(viewport_selector)
        .unwrap_or_else(|| panic!("missing viewport {viewport_selector}"));
    let control = cx.debug_bounds(control_selector).expect("scroll target");
    let margin = cx.update(|window, _| window.rem_size());
    let delta = if control.top() < viewport.top() {
        viewport.top() - control.top() + margin
    } else if control.bottom() > viewport.bottom() {
        viewport.bottom() - control.bottom() - margin
    } else {
        px(0.)
    };
    if delta != px(0.) {
        cx.simulate_event(gpui::ScrollEvent {
            position: viewport.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), delta)),
            ..Default::default()
        });
        settle(cx);
    }
}

fn assert_inside(outer: Bounds<gpui::Pixels>, inner: Bounds<gpui::Pixels>) {
    assert!(
        inner.size.width > px(0.)
            && inner.size.height > px(0.)
            && inner.left() >= outer.left() - px(1.)
            && inner.right() <= outer.right() + px(1.)
            && inner.top() >= outer.top() - px(1.)
            && inner.bottom() <= outer.bottom() + px(1.),
        "{inner:?} outside {outer:?}"
    );
}

fn exercise_keypad_pages(cx: &mut gpui::VisualTestContext, view: &Entity<FunctionRowView>) {
    let body = "keypad-min-window-body";
    // End on the first page, where the stencil test's binding lives.
    for page in KeypadPage::MAX.through().skip(1).chain([KeypadPage::FIRST]) {
        let selector: &'static str = format!("keypad-page-{page}").leak();
        scroll_keypad_control_into_view(cx, body, selector);
        let button = cx.debug_bounds(selector).unwrap();
        assert_inside(cx.debug_bounds(body).unwrap(), button);
        assert_inside(cx.debug_bounds("keypad-page-bar").unwrap(), button);
        cx.simulate_click(button.center(), gpui::Modifiers::default());
        settle(cx);
        assert_eq!(view.read_with(cx, |view, _| view.keypad_page), page);
    }
    for selector in [
        "keypad-add-page",
        "keypad-remove-page",
        "keypad-import-profile",
        "keypad-export-profile",
    ] {
        scroll_keypad_control_into_view(cx, body, selector);
        let button = cx.debug_bounds(selector).unwrap();
        assert_inside(cx.debug_bounds(body).unwrap(), button);
        assert_inside(cx.debug_bounds("keypad-page-bar").unwrap(), button);
    }
}

async fn confirm_then_cancel_export(
    cx: &mut gpui::VisualTestContext,
    panel: &Entity<ProfilesPanel>,
) {
    let export = cx.debug_bounds("keypad-export-profile").unwrap();
    cx.simulate_click(export.center(), gpui::Modifiers::default());
    settle(cx);
    assert!(cx.debug_bounds("keypad-export-warning").is_some());
    assert!(panel.read_with(cx, |panel, _| panel.is_busy()));
    assert!(!cx.did_prompt_for_new_path());
    cx.simulate_keystrokes("enter");
    let test_cx = cx.cx.clone();
    cx.cx
        .condition(panel, move |_, _| test_cx.did_prompt_for_new_path())
        .await;
    assert!(cx.did_prompt_for_new_path());
    cx.simulate_new_path_selection(|_| None);
    cx.cx.condition(panel, |panel, _| !panel.is_busy()).await;
    settle(cx);
    assert!(cx.debug_bounds("keypad-export-warning").is_none());
    assert!(!cx.did_prompt_for_new_path());
    assert!(!panel.read_with(cx, |panel, _| panel.is_busy()));
}

#[gpui::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Locale must stay fixed across awaits to serialize parallel tests"
)]
async fn keypad_export_and_last_stencil_are_reachable_at_125_percent_in_the_minimum_window(
    cx: &mut gpui::TestAppContext,
) {
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::{AppContext as _, Modifiers};
    use openlogi_core::config::UiScale;

    // The authored main-window floor in windows/main_window.rs.
    const MIN_WINDOW: gpui::Size<gpui::Pixels> = gpui::size(px(720.), px(680.));

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = keypad_state();
    let button = ButtonId::grid(GridKey::TopLeft);
    let _ = state.commit_binding(button, Action::Copy);
    let _ = state.commit_keypad_pages(KeypadPage::MAX);
    let _ = state.commit_ui_scale(UiScale::ExtraLarge);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let view = cx.update(|cx| cx.new(FunctionRowView::new));
    let (_, cx) = cx.add_window_view(|window, cx| {
        let host = cx.new(|_| MinimumWindowKeypadHarness { view: view.clone() });
        gpui_kit::component::Root::new(host, window, cx)
    });
    let panel = view.read_with(cx, |view, _| view.profile_panel.clone());
    let directory = tempfile::tempdir().unwrap();
    panel.update(cx, |panel, _| {
        panel.set_config_root(directory.path().to_path_buf());
    });
    view.update(cx, |view, cx| {
        view.sync_edit_scope(AppState::try_read(cx));
        view.select_key(Some(0), cx);
    });
    cx.simulate_resize(MIN_WINDOW);
    // ExtraLarge is the app's 125% interface scale; also cover GPUI's display scale.
    cx.simulate_scale_factor_change(1.25);
    settle(cx);
    redraw(cx);
    assert_eq!(cx.update(|window, _| window.rem_size()), px(20.));
    assert_approx_eq(cx.update(|window, _| window.scale_factor()), 1.25);

    exercise_keypad_pages(cx, &view);
    confirm_then_cancel_export(cx, &panel).await;

    assert_eq!(view.read_with(cx, |view, _| view.selected_key), Some(0));
    scroll_keypad_control_into_view(cx, "keypad-min-window-body", "keypad-use-action-icon");
    let action = cx.debug_bounds("keypad-use-action-icon").unwrap();
    assert_inside(cx.debug_bounds("keypad-min-window-body").unwrap(), action);
    cx.simulate_click(action.center(), Modifiers::default());
    settle(cx);
    scroll_keypad_control_into_view(cx, "keypad-stencil-panel", "keypad-stencil-Channel3");

    let viewport = cx.debug_bounds("keypad-stencil-panel").unwrap();
    let last = cx.debug_bounds("keypad-stencil-Channel3").unwrap();
    assert_inside(viewport, last);
    assert!(
        last.top() >= px(0.)
            && last.bottom() <= MIN_WINDOW.height
            && last.left() >= px(0.)
            && last.right() <= MIN_WINDOW.width,
        "the final stencil is clipped by the minimum window: {last:?}"
    );
    let initial_source = cx.update(|_, cx| {
        let state = AppState::global(cx);
        state.read(cx).stored_keypad_key_image_source(button)
    });
    assert!(
        !matches!(initial_source, Some(KeyImageSource::Custom(_))),
        "the test must start without custom art"
    );
    cx.simulate_click(last.center(), Modifiers::default());
    cx.cx.condition(&panel, |panel, _| !panel.is_busy()).await;
    redraw(cx);
    let source = cx.update(|_, cx| {
        let state = AppState::global(cx);
        state.read(cx).stored_keypad_key_image_source(button)
    });
    assert!(
        matches!(source, Some(KeyImageSource::Custom(_))),
        "clicking the final stencil did not store its image"
    );
    settle(cx);
    exercise_keypad_action_list(cx);
}

fn exercise_keypad_action_list(cx: &mut gpui::VisualTestContext) {
    scroll_keypad_control_into_view(cx, "keypad-min-window-body", "key-inspector-card");
    let card = cx.debug_bounds("key-inspector-card").unwrap();
    assert_inside(cx.debug_bounds("keypad-min-window-body").unwrap(), card);
    let viewport = cx.debug_bounds("key-panel-scroll").unwrap();
    assert_inside(card, viewport);
    for selector in [
        "keypad-choose-image",
        "keypad-use-action-icon",
        "keypad-clear-image",
    ] {
        let control = cx.debug_bounds(selector).unwrap();
        assert_inside(card, control);
        assert!(control.bottom() <= viewport.top());
    }

    assert!(cx.debug_bounds("panel-action-PreviousKeypadPage").is_some());
    assert!(cx.debug_bounds("panel-action-NextKeypadPage").is_some());
    let copy = cx.debug_bounds("panel-action-Copy").unwrap();
    assert!(copy.bottom() > viewport.bottom());
    for selector in ["panel-action-MiddleClick", "panel-action-Copy"] {
        scroll_keypad_control_into_view(cx, "key-panel-scroll", selector);
        assert_eq!(cx.debug_bounds("key-panel-scroll").unwrap(), viewport);
        assert_inside(viewport, cx.debug_bounds(selector).unwrap());
    }
}

#[gpui::test]
fn keypad_keycap_map_wraps_within_narrow_content(cx: &mut gpui::TestAppContext) {
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::{Image, ImageFormat};

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = keypad_state();
    let _ = state.commit_keypad_pages(KeypadPage::MAX);
    for (key, action) in [
        (GridKey::TopLeft, Action::PreviousKeypadPage),
        (GridKey::TopMiddle, Action::LeftClick),
        (GridKey::TopRight, Action::NextKeypadPage),
        (GridKey::MiddleLeft, Action::LeftClick),
        (GridKey::MiddleRight, Action::LeftClick),
    ] {
        let _ = state.commit_binding(ButtonId::grid(key), action);
    }
    let mut slots = key_slots_from_layouts(
        key_slots(None, mx_keypad()),
        Some(&state),
        KeyEditScope {
            page: KeypadPage::FIRST,
            g_profile: GKeyProfile::M1,
            gaming_mode: GamingKeyMode::default(),
        },
    );
    slots[3].binding = "A long custom action label that cannot fit on one key".into();
    slots[1].lcd_preview = Some(Preview::Ready(Arc::new(Image::from_bytes(
        ImageFormat::Png,
        KEYPAD_PRESETS[0].bytes.to_vec(),
    ))));
    for idx in [0, 9] {
        assert_eq!(slots[idx].binding, tr!("actions.previous_keypad_page"));
        assert_eq!(slots[idx].cap_caption.as_deref(), Some("Previous page"));
    }
    for idx in [2, 10] {
        assert_eq!(slots[idx].binding, tr!("actions.next_keypad_page"));
        assert_eq!(slots[idx].cap_caption.as_deref(), Some("Next page"));
    }
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (_host, cx) = cx.add_window_view(|_, cx| {
        let view = cx.new(FunctionRowView::new);
        NarrowKeypadPaneHarness { view, slots }
    });
    cx.simulate_resize(gpui::size(px(720.), px(680.)));
    cx.simulate_scale_factor_change(1.25);
    settle(cx);

    assert_keypad_geometry(cx);
}

fn assert_keypad_geometry(cx: &mut gpui::VisualTestContext) {
    assert_eq!(cx.update(|window, _| window.rem_size()), px(20.));
    let caps: [&str; 11] =
        std::array::from_fn(|idx| -> &'static str { format!("keypad-cap-{idx}").leak() });
    let initial = caps.map(|selector| cx.debug_bounds(selector).unwrap());
    for (idx, cap) in initial.iter().enumerate() {
        for other in &initial[..idx] {
            assert!(
                cap.right() <= other.left()
                    || other.right() <= cap.left()
                    || cap.bottom() <= other.top()
                    || other.bottom() <= cap.top(),
                "overlapping keycaps: {cap:?} and {other:?}"
            );
        }
    }
    let mut first_face_offset = None;
    for (idx, cap_selector) in caps.into_iter().enumerate() {
        scroll_keypad_control_into_view(cx, "keypad-min-window-body", cap_selector);
        let selector = |part: &str| -> &'static str { format!("keypad-{part}-{idx}").leak() };
        let cap = cx.debug_bounds(cap_selector).unwrap();
        let label = cx.debug_bounds(selector("caption")).unwrap();
        let face = cx
            .debug_bounds(selector(match idx {
                0 | 2 | 3 | 5 => "action-face",
                1 => "custom-face",
                _ => "legend",
            }))
            .unwrap();
        assert_inside(cx.debug_bounds("keypad-min-window-body").unwrap(), cap);
        assert_inside(cap, face);
        assert_inside(cap, label);
        if idx == 3 {
            assert!(label.size.height > px(20.), "long binding did not wrap");
        }
        if idx >= 9 {
            assert!(face.right() < label.left());
        } else {
            let offset = face.center().y - cap.top();
            assert!(f32::from(offset - *first_face_offset.get_or_insert(offset)).abs() <= 1.);
            assert!(face.bottom() < label.top());
            assert!(f32::from(face.center().x - cap.center().x).abs() <= 1.);
            assert!(f32::from(label.center().x - cap.center().x).abs() <= 1.);
        }
        if idx == 1 {
            assert_eq!(cx.debug_bounds(selector("custom-image")).unwrap(), face);
        } else if matches!(idx, 0 | 2 | 3 | 5) {
            let icon = cx.debug_bounds(selector("action-icon")).unwrap();
            assert_inside(face, icon);
            assert!(f32::from(icon.center().x - face.center().x).abs() <= 1.);
            assert!(f32::from(icon.center().y - face.center().y).abs() <= 1.);
            assert!(icon.bottom() < label.top());
        }
    }
}

#[gpui::test]
fn clearing_the_last_exact_override_keeps_the_draft_on_default(cx: &mut gpui::TestAppContext) {
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::AppContext as _;
    use openlogi_core::config::KeypadProfileMetadata;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = keypad_state();
    let key = state.current_record().unwrap().device_key();
    let button = ButtonId::grid(GridKey::TopLeft);
    let executable = r"c:\apps\editor.exe";
    let _ = state.set_editing_app(Some("exe:editor.exe".into()));
    let _ = state.commit_binding(button, Action::Paste);
    let _ = state.set_editing_app(Some(executable.into()));
    let _ = state.commit_binding(button, Action::Copy);
    let _ = state.clear_app_binding(button);

    assert_eq!(state.editing_app(), Some(executable));
    assert!(!state.button_bindings().contains_key(&button));
    let package = state
        .keypad_export_snapshot(&key)
        .unwrap()
        .export_active(
            &key,
            state.editing_app(),
            KeypadProfileMetadata {
                name: "Editor".into(),
                author: None,
                description: None,
            },
        )
        .unwrap();
    assert_eq!(package.manifest().profile.bindings[&button], Action::None);

    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (_view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(gpui::size(px(1296.), px(828.)));
    settle(cx);
    let shows_icon = |cx: &mut gpui::VisualTestContext| {
        cx.debug_bounds("keypad-action-icon-0").is_some()
            || cx.debug_bounds("keypad-photo-action-icon-0").is_some()
    };
    assert!(
        !shows_icon(cx),
        "the draft must not show the executable's Paste icon"
    );

    // Opening the foreground app, unlike editing a draft, follows the matcher.
    cx.update(|_, cx| AppState::apply(cx, |state| state.open_app_profile(executable)));
    settle(cx);
    assert!(shows_icon(cx));
    cx.update(|_, cx| {
        let state = AppState::global(cx);
        assert_eq!(state.read(cx).keypad_key_actions()[&button], Action::Paste);
    });
}

#[gpui::test]
fn original_keypad_shows_image_and_profile_controls(cx: &mut gpui::TestAppContext) {
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::AppContext as _;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = keypad_state();
    let target = KeyTarget::grid(GridKey::TopLeft);
    let KeyTarget::Grid(grid) = target else {
        unreachable!();
    };
    let _ = state.commit_binding(ButtonId::Grid(grid), Action::Copy);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    view.update(cx, |view, cx| {
        view.sync_edit_scope(AppState::try_read(cx));
        view.select_key(Some(0), cx);
    });
    cx.simulate_resize(gpui::size(gpui::px(1296.), gpui::px(828.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    for selector in [
        "keypad-import-profile",
        "keypad-export-profile",
        "keypad-choose-image",
        "keypad-use-action-icon",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
}

#[gpui::test]
#[expect(
    clippy::await_holding_lock,
    reason = "Locale must stay fixed across awaits to serialize parallel tests"
)]
async fn keypad_import_error_is_visible_in_the_key_overview(cx: &mut gpui::TestAppContext) {
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::{AppContext as _, Modifiers};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (state, _commands) = keypad_state();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    let panel = view.read_with(cx, |view, _| view.profile_panel.clone());
    view.update(cx, |view, cx| {
        view.sync_edit_scope(AppState::try_read(cx));
    });
    cx.simulate_resize(gpui::size(px(1296.), px(828.)));
    settle(cx);
    assert_eq!(view.read_with(cx, |view, _| view.selected_key), None);
    assert!(cx.debug_bounds("key-overview").is_some());

    let import = cx
        .debug_bounds("keypad-import-profile")
        .expect("Import is available without a selected key");
    cx.simulate_click(import.center(), Modifiers::default());
    redraw(cx);
    assert!(
        cx.did_prompt_for_paths(),
        "clicking Import did not open the package picker"
    );
    assert!(panel.read_with(cx, |panel, _| panel.is_busy()));
    let directory = tempfile::tempdir().unwrap();
    let invalid = directory.path().join("invalid.openlogi");
    std::fs::write(&invalid, b"not a keypad package").unwrap();
    cx.simulate_path_prompt_response(|_| Some(vec![invalid]));
    cx.cx.condition(&panel, |panel, _| !panel.is_busy()).await;
    redraw(cx);

    let error = cx
        .debug_bounds("keypad-profile-error")
        .expect("the import error is rendered above the key overview");
    assert!(error.size.width > px(0.) && error.size.height > px(0.));
    assert!(cx.debug_bounds("key-overview").is_some());
    assert_eq!(view.read_with(cx, |view, _| view.selected_key), None);
}

#[gpui::test]
fn original_keypad_opens_image_and_stencil_pickers(cx: &mut gpui::TestAppContext) {
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::{AppContext as _, Modifiers};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = keypad_state();
    let target = KeyTarget::grid(GridKey::TopLeft);
    let KeyTarget::Grid(grid) = target else {
        unreachable!();
    };
    let _ = state.commit_binding(ButtonId::Grid(grid), Action::Copy);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    view.update(cx, |view, cx| {
        view.sync_edit_scope(AppState::try_read(cx));
        view.select_key(Some(0), cx);
    });
    cx.simulate_resize(gpui::size(gpui::px(1296.), gpui::px(828.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let choose = cx.debug_bounds("keypad-choose-image").unwrap();
    cx.simulate_click(choose.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    for selector in ["keypad-preset-1", "keypad-preset-12", "keypad-import-image"] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }

    cx.simulate_click(choose.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let action = cx.debug_bounds("keypad-use-action-icon").unwrap();
    cx.simulate_click(action.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    for selector in [
        "keypad-stencil-Pointer",
        "keypad-stencil-Channel3",
        "keypad-use-bound-action-icon",
    ] {
        assert!(cx.debug_bounds(selector).is_some(), "{selector}");
    }
    assert_eq!(view.read_with(cx, |view, _| view.selected_key), Some(0));
}

#[gpui::test]
fn original_keypad_repaints_images_without_selection_change(cx: &mut gpui::TestAppContext) {
    use crate::app_assets::KEYPAD_PRESETS;
    use crate::state::tests::keypad_pages::keypad_state;
    use gpui::AppContext as _;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = keypad_state();
    let target = KeyTarget::grid(GridKey::TopLeft);
    let KeyTarget::Grid(grid) = target else {
        unreachable!();
    };
    let button = ButtonId::Grid(grid);
    let _ = state.commit_binding(button, Action::Copy);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    let panel = view.read_with(cx, |view, _| view.profile_panel.clone());
    let directory = tempfile::tempdir().unwrap();
    panel.update(cx, |panel, _| {
        panel.set_config_root(directory.path().to_path_buf());
    });
    view.update(cx, |view, cx| {
        view.sync_edit_scope(AppState::try_read(cx));
        view.select_key(Some(0), cx);
    });
    cx.simulate_resize(gpui::size(gpui::px(1296.), gpui::px(828.)));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("keypad-action-icon-0").is_some()
            || cx.debug_bounds("keypad-photo-action-icon-0").is_some(),
        "the original action icon did not render"
    );

    panel.update_in(cx, |panel, window, cx| {
        panel.choose_preset(button, KEYPAD_PRESETS[0].bytes, window, cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        cx.debug_bounds("keypad-custom-image-0").is_some(),
        "the selected key did not repaint after its image changed"
    );
    assert_eq!(view.read_with(cx, |view, _| view.selected_key), Some(0));
    let relative = cx.update(|_, cx| {
        let state = AppState::global(cx);
        let state = state.read(cx);
        match state.stored_keypad_key_image_source(button) {
            Some(KeyImageSource::Custom(path)) => path,
            other => panic!("expected a custom image, got {other:?}"),
        }
    });
    assert!(directory.path().join(relative).is_file());

    cx.update(|_, cx| {
        AppState::apply(cx, |state| state.clear_binding(button));
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let source = cx.update(|_, cx| {
        ProfilesPanel::render_snapshot(KeypadPage::FIRST, cx)
            .and_then(|snapshot| {
                snapshot
                    .keys
                    .into_iter()
                    .find(|key| key.key == GridKey::TopLeft)
            })
            .map(|key| key.source)
            .expect("the selected keypad key has a render snapshot")
    });
    assert_eq!(
        source,
        KeyImageSource::ActionIcon,
        "clearing the action must hide its custom art like the agent does"
    );
    assert!(cx.debug_bounds("keypad-custom-image-0").is_none());
    let clear = cx
        .debug_bounds("keypad-clear-image")
        .expect("the stored override remains clearable while unbound");
    cx.simulate_click(clear.center(), gpui::Modifiers::default());
    cx.run_until_parked();
    cx.update(|_, cx| {
        let state = AppState::global(cx);
        assert_eq!(
            state.read(cx).stored_keypad_key_image_source(button),
            None,
            "the clear control must work without rebinding the key"
        );
    });
}
