use gpui::{Bounds, Pixels, TestAppContext, VisualTestContext, point, px, size};
use openlogi_core::device::{BatteryInfo, BatteryLevel, BatteryStatus, DeviceKind};
use openlogi_ipc::{Notice, NoticeKind};

use super::*;

/// The bounds of the card, the device name, and the charge.
fn drawn_card(cx: &mut TestAppContext, name: &str) -> [Bounds<Pixels>; 3] {
    let view = NoticeView {
        cards: vec![low_battery(1, Some(name), Some(15))],
        shelf: Rc::new(RefCell::new(NoticeShelf::default())),
    };
    let window = cx.open_window(stack_size(1), |_, _| view);
    let mut visual = VisualTestContext::from_window(window.into(), cx);
    visual.update(|window, cx| window.draw(cx).clear(cx));
    ["notice-1", "notice-1-device", "notice-1-charge"].map(|selector| {
        visual
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("`{selector}` is drawn"))
    })
}

fn low_battery(id: u64, name: Option<&str>, percentage: Option<u8>) -> Notice {
    Notice {
        id,
        kind: NoticeKind::LowBattery {
            name: name.map(str::to_owned),
            kind: DeviceKind::Mouse,
            battery: BatteryInfo {
                percentage,
                level: BatteryLevel::Low,
                status: BatteryStatus::Discharging,
            },
        },
    }
}

fn ids(cards: &[Notice]) -> Vec<u64> {
    cards.iter().map(|notice| notice.id).collect()
}

#[test]
fn the_first_list_is_shown_and_an_unchanged_one_is_not_redrawn() {
    let mut shelf = NoticeShelf::default();
    let list = vec![low_battery(1, Some("MX Master 3S"), Some(15))];
    assert_eq!(
        shelf.observe(list.clone()).as_deref().map(ids),
        Some(vec![1])
    );
    assert_eq!(
        shelf.observe(list),
        None,
        "a repeat of what is on screen must not reopen the window"
    );
}

#[test]
fn the_last_notice_ending_clears_the_screen() {
    let mut shelf = NoticeShelf::default();
    shelf.observe(vec![low_battery(1, None, Some(15))]);
    assert_eq!(shelf.observe(Vec::new()), Some(Vec::new()));
    assert_eq!(shelf.observe(Vec::new()), None);
}

#[test]
fn a_dismissed_card_stays_away_while_the_agent_still_lists_it() {
    let mut shelf = NoticeShelf::default();
    shelf.observe(vec![
        low_battery(1, None, Some(15)),
        low_battery(2, None, Some(9)),
    ]);
    assert_eq!(ids(&shelf.dismiss(1)), vec![2]);
    // The agent's next list still carries notice 1 until its time is up.
    assert_eq!(
        shelf.observe(vec![
            low_battery(1, None, Some(15)),
            low_battery(2, None, Some(9))
        ]),
        None,
        "the dismissed card must not come back"
    );
    assert_eq!(ids(&shelf.dismiss(2)), Vec::<u64>::new());
}

#[test]
fn a_dismissal_is_forgotten_once_the_agent_drops_the_notice() {
    let mut shelf = NoticeShelf::default();
    shelf.observe(vec![low_battery(1, None, Some(15))]);
    shelf.dismiss(1);
    shelf.observe(Vec::new());
    // Ids are unique within an agent run; a replacement agent numbers its own
    // notices from the start, so a remembered id would hide a new notice.
    assert_eq!(
        shelf
            .observe(vec![low_battery(1, None, Some(12))])
            .as_deref()
            .map(ids),
        Some(vec![1])
    );
}

#[test]
fn only_the_newest_cards_show_when_too_many_are_current() {
    let mut shelf = NoticeShelf::default();
    let list = (1..=5).map(|id| low_battery(id, None, Some(10))).collect();
    assert_eq!(
        shelf.observe(list).as_deref().map(ids),
        Some(vec![3, 4, 5]),
        "oldest first, capped at MAX_CARDS"
    );
}

#[test]
fn a_dismissed_card_makes_room_for_one_that_was_waiting() {
    let mut shelf = NoticeShelf::default();
    let list: Vec<Notice> = (1..=4).map(|id| low_battery(id, None, Some(10))).collect();
    assert_eq!(
        shelf.observe(list.clone()).as_deref().map(ids),
        Some(vec![2, 3, 4])
    );
    // A click brings no new list from the agent, so the dismissal itself must
    // reveal the notice that was waiting.
    assert_eq!(ids(&shelf.dismiss(3)), vec![1, 2, 4]);
    assert_eq!(
        shelf.observe(list),
        None,
        "the agent repeating its list must not redraw the revealed card"
    );
    assert_eq!(ids(&shelf.dismiss(4)), vec![1, 2]);
}

#[cfg(not(target_os = "windows"))]
fn on_screen(cx: &mut TestAppContext) -> Vec<Vec<u64>> {
    cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter_map(|window| window.downcast::<NoticeView>())
            .filter_map(|window| window.read(cx).ok().map(|view| ids(&view.cards)))
            .collect()
    })
}

/// GPUI opens a window after `present` returns, so newer cards can arrive
/// while the window for the older ones is still on its way.
///
/// Placing a notice on Windows needs an HWND, which a test window does not
/// have, so `present` would close every window there.
#[cfg(not(target_os = "windows"))]
#[gpui::test]
fn newer_cards_replace_a_window_that_is_still_opening(cx: &mut TestAppContext) {
    let _locale = crate::tests::LOCALE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let shelf = Rc::new(RefCell::new(NoticeShelf::default()));
    let [older, newer] = [1, 2].map(|id| vec![low_battery(id, None, Some(15))]);

    cx.update(|cx| present(cx, &shelf, older.clone()));
    assert!(
        on_screen(cx).is_empty(),
        "the older window is still opening"
    );
    cx.update(|cx| present(cx, &shelf, newer));
    cx.run_until_parked();
    assert_eq!(on_screen(cx), [[2]], "only the newer cards show");

    cx.update(|cx| present(cx, &shelf, older));
    cx.update(|cx| present(cx, &shelf, Vec::new()));
    cx.run_until_parked();
    assert!(on_screen(cx).is_empty(), "no cards leave no window behind");
}

#[test]
fn the_window_fits_its_cards_and_their_shadow() {
    assert_eq!(stack_size(1), size(px(344.0), px(88.0)));
    assert_eq!(stack_size(3), size(px(344.0), px(232.0)));
    assert_eq!(
        stack_size(7),
        stack_size(MAX_CARDS),
        "more notices than cards never grow the window"
    );
    assert_eq!(
        stack_size(0),
        stack_size(1),
        "a window is never sized for less than one card"
    );
}

#[test]
fn the_stack_sits_centred_above_the_bottom_edge() {
    let area = Bounds::new(point(px(0.0), px(37.0)), size(px(1512.0), px(875.0)));
    let origin = bottom_centre(area, stack_size(1), px(BOTTOM_MARGIN));
    // (1512 - 344) / 2 = 584; 37 + 875 - 88 - 48 = 776.
    assert_eq!(origin, point(px(584.0), px(776.0)));
}

/// The test display is 1920×1080.
#[gpui::test]
fn indicators_open_at_the_notices_place_and_above_them_while_they_show(cx: &mut TestAppContext) {
    let origins = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            [
                crate::lock_key::window_options(cx),
                crate::backlight::window_options(cx),
            ]
            .map(|options| {
                options
                    .window_bounds
                    .map(|bounds| bounds.get_bounds().origin)
            })
        })
    };
    // Centred: (1920 - 360) / 2 = 780 and (1920 - 280) / 2 = 820. With no notice
    // the bottom edges sit 48 px up: 1080 - 48 - 72 = 960 and 1080 - 48 - 88 = 944.
    assert_eq!(
        origins(cx),
        [
            Some(point(px(780.0), px(960.0))),
            Some(point(px(820.0), px(944.0)))
        ]
    );

    let cards = vec![
        low_battery(1, None, Some(15)),
        low_battery(2, None, Some(9)),
    ];
    let notice = cx.open_window(stack_size(2), |_, _| NoticeView {
        cards,
        shelf: Rc::new(RefCell::new(NoticeShelf::default())),
    });
    // Two cards make a window of 2 × 64 + 8 + 2 × 12 = 160 px.
    assert_eq!(
        origins(cx),
        [
            Some(point(px(780.0), px(800.0))),
            Some(point(px(820.0), px(784.0)))
        ]
    );

    notice
        .update(cx, |_, window, _| window.remove_window())
        .expect("the notice window is open");
    assert_eq!(
        origins(cx),
        [
            Some(point(px(780.0), px(960.0))),
            Some(point(px(820.0), px(944.0)))
        ],
        "an indicator returns to the bottom once the notices are gone"
    );
}

#[test]
fn the_stack_stays_inside_an_area_too_small_for_it() {
    let area = Bounds::new(point(px(100.0), px(50.0)), size(px(200.0), px(60.0)));
    assert_eq!(
        bottom_centre(area, stack_size(1), px(BOTTOM_MARGIN)),
        point(px(100.0), px(50.0))
    );
}

#[test]
fn a_low_battery_card_names_the_device_and_its_charge() {
    let _locale = crate::tests::LOCALE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let notice = low_battery(1, Some("MX Master 3S"), Some(15));
    assert_eq!(
        notice_text(&notice.kind),
        NoticeText {
            title: "Low battery".into(),
            device: "MX Master 3S".into(),
            charge: Some("15%".into()),
        }
    );
}

#[gpui::test]
fn a_name_wider_than_the_card_gives_way_to_the_charge(cx: &mut TestAppContext) {
    let _locale = crate::tests::LOCALE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let [card, short_name, charge] = drawn_card(cx, "MX Master 3S");
    let [_, long_name, crowded_charge] = drawn_card(cx, &"MX Master 3S ".repeat(20));
    assert!(
        short_name.right() < charge.left() && charge.right() < card.right(),
        "a short name and the charge sit side by side inside the card"
    );
    assert_eq!(
        crowded_charge.size, charge.size,
        "the charge neither shrinks nor wraps beside a long name"
    );
    assert!(
        crowded_charge.right() <= card.right(),
        "the charge stays inside the card"
    );
    assert!(
        long_name.right() <= crowded_charge.left(),
        "the name stops short of the charge"
    );
    assert!(
        long_name.size.width > short_name.size.width,
        "the name fills the room the charge leaves"
    );
}

#[test]
fn a_nameless_device_is_named_by_its_kind_and_a_level_only_reading_shows_no_percentage() {
    let _locale = crate::tests::LOCALE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let notice = low_battery(1, None, None);
    let text = notice_text(&notice.kind);
    assert_eq!(text.device, SharedString::from("Mouse"));
    assert_eq!(text.charge, None);
}
