use super::callout_layout::{CalloutLayout, CardRect, callout_layout, side_bands_width};
use super::key_points::{KeyPoint, key_slots, photo_keypad_render};
use super::*;
use crate::ui::callouts::routes_cross;
use gpui::point;
use openlogi_assets::{Assignment, ImageEntry, Metadata, Origin, Point};
use openlogi_core::binding::{ButtonId, Cid, GridKey, WorkflowStep};
use openlogi_core::config::FunctionKey;
use openlogi_core::device::DeviceKind;
use openlogi_core::hid::{DeviceRoute, KeypadDescriptor};
use std::path::PathBuf;

mod dialpad;
mod gaming;
mod key_colors;
mod key_face;
mod key_shortcut;
mod key_symbol;
mod native_function;
fn mx_keypad() -> Option<&'static KeypadDescriptor> {
    DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc354,
    }
    .keypad()
}

const FUNCTION_KEYS: [FunctionKey; 20] = FunctionKey::ALL;

fn key_points(asset: Option<&ResolvedAsset>) -> Vec<KeyPoint> {
    key_slots(asset, None)
        .into_iter()
        .map(|slot| slot.point)
        .collect()
}

fn function_target(index: usize) -> KeyTarget {
    key_slots(None, None)[index].target.clone()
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
fn the_selected_key_stands_apart_from_the_hovered_one() {
    let key = function_target(2);
    let state = |selected: Option<usize>, hovered: Option<usize>| {
        let highlight = KeyHighlight {
            selected: selected.map(function_target),
            hovered: hovered.map(function_target),
        };
        KeyState::of(&key, &highlight)
    };
    assert_eq!(state(Some(2), None), KeyState::Selected);
    assert_eq!(state(None, Some(2)), KeyState::Hovered);
    // Selection wins over hover on the same key, so the key being configured
    // keeps its selected look while the pointer rests on it.
    assert_eq!(state(Some(2), Some(2)), KeyState::Selected);
    assert_eq!(state(Some(1), Some(7)), KeyState::Rest);
    assert!(KeyState::Selected.is_highlighted());
    assert!(KeyState::Hovered.is_highlighted());
    assert!(!KeyState::Rest.is_highlighted());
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
    let slots = key_slots(None, None);
    assert!(matches!(slots[0].target, KeyTarget::FunctionKey(ref t) if t.to_string() == "esc"));
    assert_eq!(slots[1].legend, "F1");
}

/// The F-row belongs to keyboards: a chip of it would write a global binding
/// for a key that exists on neither the device nor the plane.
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
    assert!(slots[9].point.y_frac > slots[6].point.y_frac);
    assert_approx_eq(slots[9].point.x_frac, slots[6].point.x_frac);
    assert_approx_eq(slots[10].point.x_frac, slots[7].point.x_frac);
}

/// The photo path would show two bubbles and hide the nine grid keys the tab
/// exists to bind.
#[test]
fn paging_markers_alone_leave_the_keypad_on_the_keycap_map() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let asset = asset_with_controls(&[(0x01a1, 25.20, 82.04), (0x01a2, 49.91, 82.04)]);

    let marked = key_slots(Some(&asset), mx_keypad());

    assert_eq!(marked, key_slots(None, mx_keypad()));
}

/// The OpenLogi-authored markers name the same keys: two independent
/// measurements of one render.
#[test]
fn the_stock_keypad_render_puts_every_key_on_the_photo() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");

    let KeySurface::Photo(stock) = key_surface(
        Some(&stock_keypad_asset((935, 1105))),
        mx_keypad(),
        None,
        None,
    ) else {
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

#[test]
fn a_restaged_keypad_render_falls_back_to_the_keycap_map() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");

    let surface = key_surface(
        Some(&stock_keypad_asset((1200, 1400))),
        mx_keypad(),
        None,
        None,
    );

    assert!(matches!(surface, KeySurface::Keypad(_)));
}

/// Positions are as authored, since keypad markers need no Logitech canvas
/// correction.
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

#[test]
fn photo_keys_keep_the_render_gaps_between_them() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let render = (935., 1105.);
    let slots = key_slots(Some(&keypad_marker_asset()), mx_keypad());

    for (a, b) in slots.iter().zip(&slots[1..]) {
        let (one, two) = (
            photo_keypad_render(None).key_shape(&a.target, render.0),
            photo_keypad_render(None).key_shape(&b.target, render.0),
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

/// This is the MX Keys Mini: Easy-Switch takes F1–F3, so the first marked key
/// is F4's backlight control (#711).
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

/// The keys down the right edge are Home/End/PgUp/PgDn on an MX Mechanical
/// Mini.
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

#[test]
fn control_slots_dedupe_repeats_and_skip_easy_switch() {
    let mut asset = asset_with_controls(&[(0x010a, 53.5, 13.8), (0x010a, 53.5, 13.8)]);
    asset.metadata.images.push(ImageEntry {
        key: "device_easyswitch_image".to_string(),
        origin: Some(Origin {
            width: 1872.,
            height: 728.,
        }),
        assignments: vec![control_assignment(0x00d1, 8.65, 13.8)],
    });

    let slots = key_slots(Some(&asset), None);

    assert_eq!(slots.len(), 1);
    assert_eq!(
        slots[0].target,
        KeyTarget::Control(ButtonId::control(0x010a))
    );
}

#[test]
fn control_slots_dedupe_across_image_groups_keeping_the_keys_image_position() {
    let mut asset = asset_with_controls(&[(0x010a, 53.5, 13.8), (0x0141, 30.0, 13.8)]);
    asset.metadata.images.push(ImageEntry {
        key: "device_buttons_image".to_string(),
        origin: Some(Origin {
            width: 1872.,
            height: 728.,
        }),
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

/// The G513 family's `metadata_full.json`.
#[test]
fn g513_pixel_markers_resolve_esc_plus_f1_to_f12() {
    let marker_xs = [
        285., 405., 525., 645., 840., 960., 1080., 1200., 1395., 1515., 1635., 1755.,
    ];
    let asset = legacy_asset(&marker_xs, 290., (2760., 1600.), (2760, 1600));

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

/// The G915 TKL's canvas is fractional and 1.5 px taller than its render.
#[test]
fn pixel_markers_apply_when_the_canvas_is_the_render_give_or_take_a_pixel() {
    let marker_xs = [292., 408., 524., 640.];
    let asset = legacy_asset(&marker_xs, 218., (2226.25, 901.5), (2226, 900));

    let points = key_points(Some(&asset));

    assert_eq!(points.len(), marker_xs.len() + 1, "Esc + the marked keys");
    assert_approx_eq(points[1].x_frac, 292. / 2226.25);
    assert_approx_eq(points[1].y_frac, 218. / 901.5);
}

/// The same depot's `metadata.json` is authored against a *different* render
/// (the G512 banner).
#[test]
fn pixel_markers_for_a_different_render_fall_back_to_even_spacing() {
    let marker_xs = [370., 525., 680., 835., 1090., 1250., 1400., 1555.];
    let asset = legacy_asset(&marker_xs, 300., (3598., 1315.), (2760, 1600));

    let points = key_points(Some(&asset));

    assert_eq!(points.len(), FUNCTION_KEYS.len());
    assert_approx_eq(points[0].x_frac, EVEN_SPACING_START);
    assert_approx_eq(points[19].x_frac, EVEN_SPACING_END);
}

#[test]
fn render_size_follows_the_png_aspect_up_to_the_width_cap() {
    // MX Keys-class render (1872x728): width-bound at a roomy viewport.
    let mx = legacy_asset(&[], 0., (1872., 728.), (1872, 728));
    let (w, h) = keyboard_render_size(Some(&mx), 900., KEYBOARD_W);
    assert_approx_eq(w, 700.);
    assert!((h - 700. * 728. / 1872.).abs() < 0.01);

    // G513 render (2760x1600) is far taller at the same width.
    let g513 = legacy_asset(&[], 0., (2760., 1600.), (2760, 1600));
    let (w, h) = keyboard_render_size(Some(&g513), 900., KEYBOARD_W);
    assert_approx_eq(w, 700.);
    assert!((h - 700. * 1600. / 2760.).abs() < 0.01);

    let (w, h) = keyboard_render_size(Some(&g513), 450., KEYBOARD_W);
    assert_approx_eq(h, KEYBOARD_MIN_IMG_H);
    assert!((w - KEYBOARD_MIN_IMG_H * 2760. / 1600.).abs() < 0.01);

    assert_eq!(
        keyboard_render_size(None, 900., KEYBOARD_W),
        FALLBACK_KEYBOARD_SIZE
    );
}

/// `(left, top, right, bottom)`.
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
    // Cards beside the board take their room from the render, never from the
    // inspector.
    assert_approx_eq(keyboard_max_width(1400., 0., PANEL_W), KEYBOARD_W);
    assert_approx_eq(keyboard_max_width(1400., side, PANEL_W) + side, KEYBOARD_W);
    let w = keyboard_max_width(1100., side, PANEL_W);
    assert_approx_eq(w + side + INSPECTOR_W, 1100. - KEYS_HORIZONTAL_RESERVE);
    // Too narrow for a usable board beside the inspector.
    assert_approx_eq(keyboard_max_width(1000., side, PANEL_W) + side, KEYBOARD_W);
    // At the narrowest window the board shrinks instead of running off it.
    let room = MIN_WINDOW_W - KEYS_HORIZONTAL_RESERVE;
    assert_approx_eq(keyboard_max_width(MIN_WINDOW_W, side, PANEL_W) + side, room);
    let (w, _) = keyboard_render_size(None, 680., keyboard_max_width(MIN_WINDOW_W, 0., PANEL_W));
    assert_approx_eq(w, room);
}

/// The main window gets no narrower.
const MIN_WINDOW_W: f32 = 720.;

/// Per leader segment.
const SAMPLES: u16 = 400;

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
        assert!(
            layout.leaders[i]
                .iter()
                .all(|corner| (corner.0 - x * img_w).abs() < 0.5),
            "leader {i} is not straight"
        );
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

fn distance(p: (f32, f32), segment: &[(f32, f32)]) -> f32 {
    let [a, b] = segment else {
        panic!("a segment has two ends");
    };
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let along = ((p.0 - a.0) * dx + (p.1 - a.1) * dy) / (dx * dx + dy * dy);
    let t = along.clamp(0., 1.);
    (a.0 + t * dx - p.0).hypot(a.1 + t * dy - p.1)
}

/// The key markers of the K650, whose 24 top-row and media keys hardly fit the
/// band, of the K370, whose media keys sit right above the F keys, and of the
/// K620, which marks one key twice.
#[test]
fn a_full_size_board_keeps_cards_on_screen_and_leaders_off_other_keys() {
    let row = |y: f32, xs: &[f32]| -> Vec<(f32, f32)> {
        xs.iter().map(|x| (x / 100., y / 100.)).collect()
    };
    let k650 = [
        row(4.6, &[20.9, 25.2, 29.5, 67.5, 71.65, 75.9]),
        row(
            14.6,
            &[
                11.4, 15.7, 20., 24.3, 29.7, 34.15, 38.5, 42.8, 48.2, 52.6, 57., 61.3, 70.9, 75.1,
                80.3, 84.5, 88.75, 93.,
            ],
        ),
        row(23.5, &[66.45, 70.9, 75.]),
        row(33.5, &[70.8, 75.]),
    ]
    .concat();
    let k620 = [
        row(
            20.6,
            &[
                9.1, 13.6, 18., 22.4, 26.84, 31.25, 35.65, 40.1, 44.5, 48.95, 53.35, 57.75, 62.2,
                67.3, 71.7, 76.2, 81.3, 85.7, 90.1, 94.55,
            ],
        ),
        row(30.8, &[67.3, 71.7, 76.15]),
        row(43.95, &[71.7, 76.15]),
        row(83.5, &[60.2, 60.2]),
    ]
    .concat();
    let k370 = [
        row(3.8, &[11.3, 16.5, 21.5, 26.5, 32.3, 37.3, 42.3, 47.3]),
        row(
            13.5,
            &[
                9., 13.3, 17.6, 21.9, 29.1, 33.4, 37.7, 42.1, 49.2, 53.6, 57.9, 62.3, 72., 76.4,
            ],
        ),
    ]
    .concat();
    for markers in [k650, k620, k370] {
        for pane_w in [MIN_WINDOW_W - KEYS_HORIZONTAL_RESERVE, KEYBOARD_W] {
            let img_w = pane_w - side_bands_width(&markers);
            let img_h = img_w * 728. / 1872.;
            let layout = callout_layout(&markers, img_w, img_h);

            assert_clean_callouts(&layout);
            for (own, leader) in markers.iter().zip(&layout.leaders) {
                for other in markers.iter().filter(|&other| other != own) {
                    let key = (
                        layout.image_left + other.0 * img_w,
                        CALLOUT_BAND_H + other.1 * img_h,
                    );
                    assert!(
                        leader.windows(2).all(|part| distance(key, part) > 5.),
                        "the leader to {own:?} runs over the key at {other:?}: {leader:?}"
                    );
                }
            }
            for card in &layout.cards {
                let (left, top, right, bottom) = card_box(card, -0.01);
                assert!(
                    left >= 0. && top >= 0. && right <= pane_w && bottom <= layout.pane_h,
                    "{card:?} leaves the {pane_w} px pane"
                );
            }
        }
    }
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

/// Assignments are in absolute pixels of the `origin` canvas; `png` is the
/// render's size.
fn legacy_asset(
    marker_xs: &[f32],
    marker_y: f32,
    origin: (f32, f32),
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
                origin: Some(Origin {
                    width: origin.0,
                    height: origin.1,
                }),
                assignments,
            }],
        },
        image_size: crate::services::assets::ImageSize::new(png.0, png.1),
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

/// `controls` are `(cid, marker x %, marker y %)`.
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
                origin: Some(Origin {
                    width: 1872.,
                    height: 728.,
                }),
                assignments: controls
                    .iter()
                    .map(|&(cid, x, y)| control_assignment(cid, x, y))
                    .collect(),
            }],
        },
        image_size: crate::services::assets::ImageSize::new(1872, 728),
        side_view: None,
    }
}

/// The c354 depot as authored, at centres measured off the render.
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
                origin: Some(Origin {
                    width: 935.,
                    height: 1105.,
                }),
                assignments,
            }],
        },
        image_size: crate::services::assets::ImageSize::new(935, 1105),
        side_view: None,
    }
}

/// As Logi ships it: no key markers.
fn stock_keypad_asset(png: (u32, u32)) -> ResolvedAsset {
    ResolvedAsset {
        metadata: Metadata { images: Vec::new() },
        image_size: crate::services::assets::ImageSize::new(png.0, png.1),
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

/// No device, so the fallback F-row shows.
fn keys_tab(
    cx: &mut gpui::TestAppContext,
) -> (Entity<FunctionRowView>, &mut gpui::VisualTestContext) {
    install_state(cx);
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(gpui::size(px(1280.), px(820.)));
    settle(cx);
    (view, cx)
}

/// Motion is reduced so a frame shows the settled layout.
fn install_state(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let resolver = crate::services::assets::AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let state = cx.new(|_| {
            AppState::new(crate::state::Sources::in_memory(
                openlogi_core::config::Config::default(),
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

/// The first frame measures the room the window leaves the inspector column and
/// what the key overview needs; the second is laid out in it.
fn settle(cx: &mut gpui::VisualTestContext) {
    redraw(cx);
    redraw(cx);
}

fn open_key_editor(
    view: &Entity<FunctionRowView>,
    kind: PowerUserKind,
    cx: &mut gpui::VisualTestContext,
) {
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            let target = view.highlight.selected.clone().expect("a selected key");
            view.open_editor_for_target(kind, target, window, cx);
        });
    });
}

/// The board used to slide half a panel to the left, out from under the click.
#[gpui::test]
fn selecting_a_key_leaves_the_board_where_it_was(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    let f1 = cx.debug_bounds("key-target-1").expect("F1 is on the board");
    assert!(cx.debug_bounds("key-overview").is_some());

    cx.simulate_click(f1.center(), gpui::Modifiers::default());
    redraw(cx);

    view.read_with(cx, |view, _| {
        assert_eq!(view.highlight.selected, Some(function_target(1)));
    });
    assert!(
        cx.debug_bounds("key-panel-native").is_some(),
        "panel is open"
    );
    assert!(cx.debug_bounds("key-overview").is_none());
    assert_eq!(cx.debug_bounds("key-target-1"), Some(f1));

    cx.simulate_click(f1.center(), gpui::Modifiers::default());
    redraw(cx);
    assert!(cx.debug_bounds("key-overview").is_some());
    view.read_with(cx, |view, _| assert_eq!(view.highlight.selected, None));
}

#[gpui::test]
fn a_saved_workflow_exposes_editable_step_fields(cx: &mut gpui::TestAppContext) {
    fn click(cx: &mut gpui::VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        redraw(cx);
    }

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    let target = function_target(1);
    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            commit_key_action(
                state,
                &target,
                Some(Action::Workflow(vec![
                    WorkflowStep::TypeText("first".into()),
                    WorkflowStep::Delay { millis: 137 },
                    WorkflowStep::RunShellCommand("echo third".into()),
                ])),
            )
        });
    });
    view.update(cx, |view, cx| view.select_key(Some(target.clone()), cx));
    open_key_editor(&view, PowerUserKind::Workflow, cx);
    redraw(cx);

    click(cx, "workflow-step-input-0");
    cx.simulate_input(" edited");
    cx.simulate_keystrokes("enter");
    cx.simulate_input("second");
    redraw(cx);
    assert!(cx.debug_bounds("workflow-step-input-0").is_some());
    click(cx, "workflow-up-1");
    assert!(
        cx.debug_bounds("workflow-step-input-1").unwrap().top()
            < cx.debug_bounds("workflow-step-input-0").unwrap().top()
    );
    click(cx, "workflow-remove-2");
    assert!(cx.debug_bounds("workflow-step-input-2").is_none());
    click(cx, "workflow-save");
    let expected = Some(Action::Workflow(vec![
        WorkflowStep::Delay { millis: 137 },
        WorkflowStep::TypeText("first edited\nsecond".into()),
    ]));
    cx.update(|_, cx| {
        assert_eq!(
            bound_action(AppState::try_read(cx).unwrap(), &target),
            expected
        );
    });
    view.read_with(cx, |view, _| assert_eq!(view.active_editor_kind(), None));

    open_key_editor(&view, PowerUserKind::Workflow, cx);
    redraw(cx);
    click(cx, "workflow-remove-0");
    click(cx, "workflow-cancel");
    cx.update(|_, cx| {
        assert_eq!(
            bound_action(AppState::try_read(cx).unwrap(), &target),
            expected
        );
    });
    view.read_with(cx, |view, _| assert_eq!(view.active_editor_kind(), None));
}

#[gpui::test]
fn changing_devices_drops_selection_even_when_the_key_still_exists(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    let (first, _commands) = crate::state::tests::state_with_inventory(
        openlogi_core::config::Config::default(),
        &[crate::state::tests::direct_inventory([1, 2, 3, 4].into())],
    );
    cx.update(|_, cx| {
        let state = cx.new(|_| first);
        AppState::set_global(state, cx);
    });
    settle(cx);
    let target = function_target(1);
    view.update(cx, |view, cx| {
        view.select_key(Some(target.clone()), cx);
        view.set_hovered_key(Some(target.clone()), cx);
    });
    open_key_editor(&view, PowerUserKind::TypeText, cx);
    redraw(cx);
    assert!(cx.debug_bounds("key-editor-text-input").is_some());

    let (second, _commands) = crate::state::tests::state_with_inventory(
        openlogi_core::config::Config::default(),
        &[crate::state::tests::direct_inventory([5, 6, 7, 8].into())],
    );
    cx.update(|_, cx| {
        let state = cx.new(|_| second);
        AppState::set_global(state, cx);
    });
    settle(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.highlight.selected, None);
        assert_eq!(view.highlight.hovered, None);
        assert_eq!(view.active_editor_kind(), None);
    });
    assert!(cx.debug_bounds("key-overview").is_some());
}

/// The panel called a grid key's resting state "Native function" while its
/// callout said "Off".
#[gpui::test]
fn the_panel_of_an_unbound_grid_key_rests_on_off(cx: &mut gpui::TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(gpui::size(px(1280.), px(820.)));
    settle(cx);

    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::TopLeft)), cx);
    });
    redraw(cx);

    cx.update(|window, _| {
        assert_eq!(window.find("panel-native").label(), Some("Off"));
    });
}

#[gpui::test]
fn an_overview_row_points_at_its_key_and_opens_it(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    let row = cx.debug_bounds("key-overview-row-3").expect("F3 is listed");

    cx.simulate_mouse_move(row.center(), None, gpui::Modifiers::default());
    redraw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.highlight.hovered, Some(function_target(3)));
    });

    cx.simulate_click(row.center(), gpui::Modifiers::default());
    redraw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.highlight.selected, Some(function_target(3)));
        // The row left with the overview; nothing stays hovered behind it.
        assert_eq!(view.highlight.hovered, None);
    });
}

/// Without a scrollbar nothing says the list goes on.
#[gpui::test]
fn the_key_panel_list_scrolls_under_a_scrollbar(cx: &mut gpui::TestAppContext) {
    use crate::features::binding_editor::EDITOR_LIST_MAX_H;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    view.update(cx, |view, cx| view.select_key(Some(function_target(1)), cx));
    redraw(cx);

    let viewport = cx
        .debug_bounds("scrollbar-overlay")
        .expect("the key panel list has a scrollbar");
    assert_eq!(viewport.size.height, px(EDITOR_LIST_MAX_H));
    let row = cx
        .debug_bounds("panel-action-MiddleClick")
        .expect("the panel lists Middle Click");
    assert!(
        viewport.contains(&row.center()),
        "Middle Click starts in view"
    );

    cx.simulate_event(gpui::ScrollEvent {
        position: viewport.center(),
        delta: gpui::ScrollDelta::Pixels(point(px(0.), px(-60.))),
        ..Default::default()
    });
    redraw(cx);

    let scrolled = cx
        .debug_bounds("panel-action-MiddleClick")
        .expect("the panel still lists Middle Click");
    assert!(
        scrolled.origin.y < row.origin.y,
        "the wheel scrolls the list: {row:?} -> {scrolled:?}"
    );
}

/// In a window too short for the panel's header, shortcut section and the
/// list's full cap, the list gives up height and scrolls inside the panel.
/// Capped only at its own height, it ran past the panel's bottom edge and
/// drew its rows over the page: a keypad key's tab strip was enough.
#[gpui::test]
fn the_key_panel_list_stays_inside_its_panel_in_a_short_window(cx: &mut gpui::TestAppContext) {
    use crate::features::binding_editor::EDITOR_LIST_MAX_H;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = keys_tab(cx);
    view.update(cx, |view, cx| view.select_key(Some(function_target(1)), cx));
    cx.simulate_resize(gpui::size(px(1280.), px(520.)));
    settle(cx);

    let panel = cx.debug_bounds("key-panel").expect("the key panel shows");
    let viewport = cx
        .debug_bounds("scrollbar-overlay")
        .expect("the key panel list has a scrollbar");
    assert!(
        viewport.bottom() <= panel.bottom(),
        "the list ends inside the panel: {viewport:?} in {panel:?}"
    );
    assert!(
        viewport.size.height < px(EDITOR_LIST_MAX_H),
        "the list shrank below its cap: {viewport:?}"
    );
}

#[gpui::test]
fn the_key_panel_only_offers_executable_power_user_actions(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = keys_tab(cx);
    view.update(cx, |view, cx| view.select_key(Some(function_target(1)), cx));
    redraw(cx);
    assert!(
        cx.debug_bounds("panel-power-2").is_some(),
        "Type Text stays available"
    );
    assert!(
        cx.debug_bounds("panel-power-4").is_some(),
        "shell commands stay available"
    );
    assert_eq!(
        cx.debug_bounds("panel-power-3").is_some(),
        cfg!(target_os = "macos")
    );
}

/// The scroll viewport must keep the rows' height: collapsed, it clips every
/// row and no pointer reaches them.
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
    view.read_with(cx, |view, _| {
        assert_eq!(view.highlight.selected, Some(function_target(19)));
    });
}

/// The fallback F-row lists twenty keys, Esc and F1 to F19: more than the fixed
/// 540 px column held, which cut F19 off.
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

/// MX Keys' seventeen controls in Russian, the language with the longest key
/// names, plus the longest name any shipped catalog has — the K380's "Клавиша
/// переключения приложений (мультиплатформенная)". The column used to cut every
/// one of these names off.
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
        key_surface(Some(&asset_with_controls(&markers)), None, None, None).slots(),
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

/// "Off" read as though every key were switched off.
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
    view.update(cx, |view, cx| view.select_key(Some(f1.clone()), cx));
    open_key_editor(&view, PowerUserKind::OpenApplication, cx);
    redraw(cx);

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

    open_key_editor(&view, PowerUserKind::OpenApplication, cx);
    redraw(cx);
    view.read_with(cx, |view, cx| {
        assert_eq!(
            view.text_state().expect("editor input").read(cx).value(),
            "/Applications/Calculator.app"
        );
    });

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
    view.update(cx, |view, cx| view.select_key(Some(f1.clone()), cx));
    open_key_editor(&view, PowerUserKind::CustomShortcut, cx);
    redraw(cx);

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

    open_key_editor(&view, PowerUserKind::CustomShortcut, cx);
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
    view.update(cx, |view, cx| view.select_key(Some(f1.clone()), cx));
    open_key_editor(&view, PowerUserKind::CustomShortcut, cx);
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
        gpui_kit::init(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    let f1 = function_target(1);
    let f2 = function_target(2);
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.sync_edit_scope(AppState::try_read(cx));
            view.open_editor_for_target(PowerUserKind::CustomShortcut, f1.clone(), window, cx);
            assert_eq!(view.active_editor_kind(), None);
            assert_eq!(
                view.transition_editor(EditorTransition::CommitText {
                    expected_target: &f1,
                    raw_text: "Ctrl+Alt+T".into(),
                }),
                EditorOutcome::Refused
            );
            assert_eq!(view.active_editor_kind(), None);

            view.select_key(Some(f1.clone()), cx);
            view.open_editor_for_target(PowerUserKind::CustomShortcut, f1.clone(), window, cx);
            assert_eq!(view.text_state().unwrap().read(cx).value(), "");
            assert_eq!(
                view.transition_editor(EditorTransition::CommitText {
                    expected_target: &f1,
                    raw_text: "Ctrl+Alt+T".into(),
                }),
                EditorOutcome::Commit {
                    target: f1.clone(),
                    action: Action::CustomShortcut("Ctrl+Alt+T".parse().unwrap()),
                }
            );
            assert_eq!(view.active_editor_kind(), None);

            view.open_editor_for_target(PowerUserKind::CustomShortcut, f1.clone(), window, cx);
            view.select_key(Some(f2.clone()), cx);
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

            view.open_editor_for_target(PowerUserKind::CustomShortcut, f2.clone(), window, cx);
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
    let keypad = key_surface(None, mx_keypad(), None, None).slots();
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

fn view_with_a_draft_on_page_two(cx: &mut gpui::TestAppContext) -> Entity<FunctionRowView> {
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let page = KeypadPage::new(2).unwrap();
    let _ = state.commit_keypad_pages(page);
    let _ = commit_key_action(
        &mut state,
        &KeyTarget::grid(GridKey::TopLeft).on_page(page),
        Some(Action::Workflow(vec![WorkflowStep::Delay { millis: 50 }])),
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.sync_edit_scope(AppState::try_read(cx));
            let target = KeyTarget::grid(GridKey::TopLeft).on_page(page);
            view.set_keypad_page(page, cx);
            view.select_key(Some(target.clone()), cx);
            view.open_editor_for_target(PowerUserKind::Workflow, target, window, cx);
            assert_eq!(view.active_editor_kind(), Some(PowerUserKind::Workflow));
        });
    });
    view
}

#[gpui::test]
fn turning_the_page_drops_a_draft_for_the_old_page(cx: &mut gpui::TestAppContext) {
    let view = view_with_a_draft_on_page_two(cx);
    cx.update(|cx| {
        view.update(cx, |view, cx| {
            view.set_keypad_page(KeypadPage::FIRST, cx);
            assert_eq!(view.active_editor_kind(), None);
            assert_eq!(
                view.highlight.selected,
                Some(KeyTarget::grid(GridKey::TopLeft))
            );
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
        });
    });
}

#[gpui::test]
fn switching_the_app_profile_drops_a_draft_for_the_old_one(cx: &mut gpui::TestAppContext) {
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let target = KeyTarget::grid(GridKey::TopLeft);
    let _ = commit_key_action(
        &mut state,
        &target,
        Some(Action::Workflow(vec![WorkflowStep::Delay { millis: 50 }])),
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.sync_edit_scope(AppState::try_read(cx));
            view.select_key(Some(target.clone()), cx);
            view.open_editor_for_target(PowerUserKind::Workflow, target.clone(), window, cx);
            assert_eq!(view.active_editor_kind(), Some(PowerUserKind::Workflow));
        });

        AppState::global(cx).update(cx, |state, _| {
            let _ = state.set_editing_app(Some("com.apple.Safari".into()));
        });
        view.update(cx, |view, cx| {
            view.sync_edit_scope(AppState::try_read(cx));
            assert_eq!(view.active_editor_kind(), None);
            // The key stays selected: only the draft belonged to the profile.
            assert_eq!(view.highlight.selected, Some(target));
        });
    });
}

/// The coloured configuration render the tab shows is measured too: every
/// key lands on the photo at the centre measured off that render, in the
/// schematic's order.
#[test]
fn the_config_keypad_render_puts_every_key_on_the_photo() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");

    let KeySurface::Photo(config) = key_surface(
        Some(&stock_keypad_asset((1057, 1227))),
        mx_keypad(),
        None,
        None,
    ) else {
        panic!("the config render maps the keys onto the photo");
    };

    let schematic = key_slots(None, mx_keypad());
    assert_eq!(
        config.iter().map(|slot| &slot.target).collect::<Vec<_>>(),
        schematic
            .iter()
            .map(|slot| &slot.target)
            .collect::<Vec<_>>(),
    );
    let at = |slot: &super::key_points::KeySlotLayout| {
        (slot.point.x_frac * 1057., slot.point.y_frac * 1227.)
    };
    let (x, y) = at(&config[0]);
    assert!(
        (x - 263.).abs() < 0.01 && (y - 260.).abs() < 0.01,
        "{x},{y}"
    );
    let (x, y) = at(&config[8]);
    assert!(
        (x - 740.).abs() < 0.01 && (y - 736.).abs() < 0.01,
        "{x},{y}"
    );
    let (x, y) = at(&config[10]);
    assert!(
        (x - 502.).abs() < 0.01 && (y - 937.).abs() < 0.01,
        "{x},{y}"
    );
}

/// Each measured keypad render outlines its keys with its own key size, not
/// one scaled off another render: drawn at its own width, a grid key is the
/// size measured on it, and no two keys overlap.
#[test]
fn each_keypad_render_outlines_its_keys_without_overlap() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    for (size, grid_key) in [((935_u32, 1105_u32), 200.), ((1057, 1227), 208.)] {
        let asset = stock_keypad_asset(size);
        let render = super::key_points::keypad_render(&asset).expect("a measured render");
        #[expect(clippy::cast_precision_loss, reason = "test render sizes are small")]
        let (w, h) = (size.0 as f32, size.1 as f32);
        let slots = key_slots(Some(&asset), mx_keypad());
        assert_eq!(slots.len(), 11);
        assert_approx_eq(render.key_shape(&slots[4].target, w).w, grid_key);
        for (i, a) in slots.iter().enumerate() {
            for b in &slots[i + 1..] {
                let (one, two) = (
                    render.key_shape(&a.target, w),
                    render.key_shape(&b.target, w),
                );
                let dx = (b.point.x_frac - a.point.x_frac).abs() * w;
                let dy = (b.point.y_frac - a.point.y_frac).abs() * h;
                assert!(
                    2. * dx >= one.w + two.w || 2. * dy >= one.h + two.h,
                    "{size:?}: {} and {} overlap",
                    a.legend,
                    b.legend
                );
            }
        }
    }
}
