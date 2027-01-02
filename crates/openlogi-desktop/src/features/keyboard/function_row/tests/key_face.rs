//! The key-face editor's rules: how a label splits into the two lines the
//! editor shows and joins back, which pictures the keypad can draw, and that
//! the panel's Appearance tab saves through the device's config.

use std::path::Path;

use super::super::key_colors::ColorField;
use super::super::key_face::{
    AppearanceFeedback, FacePick, KeyPanelTab, is_key_face_image, joined_label, label_lines,
};
use super::*;
use gpui_kit::component::input::{InputEvent, InputState};
use openlogi_core::binding::{GridSlot, KeypadPage};
use openlogi_core::config::KeyFaceStyle;

fn labelled(label: Option<&str>) -> KeyFaceStyle {
    KeyFaceStyle {
        label: label.map(str::to_owned),
        ..KeyFaceStyle::default()
    }
}

#[test]
fn a_label_splits_into_the_two_lines_the_key_draws() {
    assert_eq!(label_lines(&labelled(None)), [String::new(), String::new()]);
    assert_eq!(
        label_lines(&labelled(Some("Export"))),
        ["Export".to_owned(), String::new()]
    );
    assert_eq!(
        label_lines(&labelled(Some("Export\nPNG"))),
        ["Export".to_owned(), "PNG".to_owned()]
    );
    // The key draws two lines at most: a third joins the second.
    assert_eq!(
        label_lines(&labelled(Some("a\nb\nc"))),
        ["a".to_owned(), "b c".to_owned()]
    );
}

#[test]
fn two_lines_join_into_one_label_and_blanks_into_none() {
    assert_eq!(joined_label("", "  "), None);
    assert_eq!(joined_label(" Export ", ""), Some("Export".to_owned()));
    assert_eq!(joined_label("", "PNG"), Some("PNG".to_owned()));
    assert_eq!(
        joined_label("Export", "PNG"),
        Some("Export\nPNG".to_owned())
    );
    // What the editor splits, it joins back unchanged.
    let [first, second] = label_lines(&labelled(Some("Export\nPNG")));
    assert_eq!(
        joined_label(&first, &second),
        Some("Export\nPNG".to_owned())
    );
}

#[test]
fn only_png_and_jpeg_pictures_go_on_a_key() {
    for drawable in ["a.png", "b.PNG", "c.jpg", "d.JPEG", "dir.v2/e.jpeg"] {
        assert!(is_key_face_image(Path::new(drawable)), "{drawable}");
    }
    for other in ["a.gif", "b.svg", "c", "png", "d.png.txt"] {
        assert!(!is_key_face_image(Path::new(other)), "{other}");
    }
}

/// On the Appearance tab, the icon toggle saves the face of the grid key on
/// the page being edited — the page-2 key, not page 1's.
#[gpui::test]
fn the_appearance_tab_styles_the_key_on_the_edited_page(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, size};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let second = KeypadPage::new(2).unwrap();
    let _ = state.commit_keypad_pages(second);
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(size(px(1400.), px(1000.)));
    let middle = GridSlot {
        page: second,
        key: GridKey::Middle,
    };
    view.update(cx, |view, cx| {
        view.set_keypad_page(second, cx);
        view.select_key(Some(KeyTarget::Grid(middle)), cx);
        view.set_panel_tab(KeyPanelTab::Appearance, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |view, _| {
        assert!(
            view.appearance.draft().is_some(),
            "the label inputs edit the key"
        );
    });

    let toggle = cx.debug_bounds("key-face-icon").expect("the icon toggle");
    cx.simulate_click(toggle.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));

    cx.update(|_, cx| {
        let state = AppState::try_read(cx).unwrap();
        assert!(
            !state.current_key_face(middle).icon,
            "the icon is turned off"
        );
        assert!(
            state
                .current_key_face(GridSlot {
                    page: KeypadPage::FIRST,
                    ..middle
                })
                .is_default(),
            "page 1's key keeps its own face"
        );
    });

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A key whose face already carries a Lucide icon opens its Symbol section
/// on the icon picker, the grid listing the catalog.
#[gpui::test]
fn a_key_with_a_lucide_symbol_opens_the_icon_picker(cx: &mut gpui::TestAppContext) {
    use gpui::size;
    use openlogi_core::config::KeySymbol;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let top_left = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::TopLeft,
    };
    let _ = state.commit_key_face(
        top_left,
        KeyFaceStyle {
            symbol: Some(KeySymbol::Lucide("camera".into())),
            ..KeyFaceStyle::default()
        },
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(size(px(1400.), px(1000.)));
    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::TopLeft)), cx);
        view.set_panel_tab(KeyPanelTab::Appearance, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        cx.debug_bounds("key-symbol-grid").is_some(),
        "the icon grid shows"
    );
    assert!(cx.debug_bounds("key-symbol-emoji-presets").is_none());

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The Appearance tab of the top-left key, whose saved face is `face`.
fn appearance_tab(
    cx: &mut gpui::TestAppContext,
    face: KeyFaceStyle,
) -> (Entity<FunctionRowView>, &mut gpui::VisualTestContext) {
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let _ = state.commit_key_face(TOP_LEFT, face);
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(gpui::size(px(1400.), px(1000.)));
    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::TopLeft)), cx);
        view.set_panel_tab(KeyPanelTab::Appearance, cx);
    });
    // Only an active window reports focus changes.
    cx.update(|window, _| window.activate_window());
    settle(cx);
    (view, cx)
}

const TOP_LEFT: GridSlot = GridSlot {
    page: KeypadPage::FIRST,
    key: GridKey::TopLeft,
};

fn saved_face(cx: &mut gpui::VisualTestContext) -> KeyFaceStyle {
    cx.read(|cx| AppState::try_read(cx).unwrap().current_key_face(TOP_LEFT))
}

fn click_on(cx: &mut gpui::VisualTestContext, selector: &'static str) {
    let bounds = cx
        .debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} shows"));
    cx.simulate_click(bounds.center(), gpui::Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
}

fn focus_field(cx: &mut gpui::VisualTestContext, input: &Entity<InputState>) {
    cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
    settle(cx);
}

fn leave_field(cx: &mut gpui::VisualTestContext) {
    cx.update(gpui::Window::blur);
    settle(cx);
}

/// Focus changes are reported when the next frame is drawn.
fn settle(cx: &mut gpui::VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
}

/// Visiting the emoji field without typing saves nothing, so a preset picked
/// after the field was filled stays the key's symbol.
#[gpui::test]
fn emoji_preset_survives_untouched_field_blur(cx: &mut gpui::TestAppContext) {
    use super::super::key_symbol::emoji_presets;
    use openlogi_core::config::KeySymbol;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let picked = KeySymbol::Emoji(emoji_presets().next().unwrap().to_owned());
    let (view, cx) = appearance_tab(
        cx,
        KeyFaceStyle {
            symbol: Some(KeySymbol::Emoji("🎨".into())),
            ..KeyFaceStyle::default()
        },
    );
    let field = view.read_with(cx, |view, _| view.appearance.draft().unwrap().emoji.clone());

    click_on(cx, "key-symbol-emoji-0");
    assert_eq!(saved_face(cx).symbol, Some(picked.clone()));
    focus_field(cx, &field);
    leave_field(cx);
    assert_eq!(saved_face(cx).symbol, Some(picked.clone()));

    // Typing still saves when the field is left.
    cx.update(|window, cx| field.update(cx, |input, cx| input.set_value("", window, cx)));
    focus_field(cx, &field);
    cx.simulate_input("🚀");
    leave_field(cx);
    assert_eq!(
        saved_face(cx).symbol,
        Some(KeySymbol::Emoji("🚀".into())),
        "typed text is saved"
    );

    // Typed text does not replace a preset clicked straight after it.
    focus_field(cx, &field);
    cx.simulate_input("🌙");
    click_on(cx, "key-symbol-emoji-0");
    leave_field(cx);
    assert_eq!(saved_face(cx).symbol, Some(picked), "the click came last");

    drop((view, field));
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The same for a custom colour: the text of an earlier one does not replace
/// a swatch picked since.
#[gpui::test]
fn colour_swatch_survives_untouched_hex_blur(cx: &mut gpui::TestAppContext) {
    use openlogi_core::color::Rgb;

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = appearance_tab(cx, KeyFaceStyle::default());
    let field = view.read_with(cx, |view, _| {
        view.appearance.draft().unwrap().hex[ColorField::Background.index()].clone()
    });

    focus_field(cx, &field);
    cx.simulate_input("#ff8800");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    assert_eq!(saved_face(cx).background, Some(Rgb::new(0xff, 0x88, 0)));

    click_on(cx, "key-face-background-ffffff");
    assert_eq!(saved_face(cx).background, Some(Rgb::WHITE));
    focus_field(cx, &field);
    leave_field(cx);
    assert_eq!(saved_face(cx).background, Some(Rgb::WHITE));

    drop((view, field));
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A key with a gradient background opens its background section on the
/// gradient: the presets and both ends' choosers show.
#[gpui::test]
fn a_gradient_key_opens_the_gradient_chooser(cx: &mut gpui::TestAppContext) {
    use gpui::size;
    use openlogi_core::color::Rgb;
    use openlogi_core::config::{GradientDirection, KeyGradient};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let top_left = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::TopLeft,
    };
    let _ = state.commit_key_face(
        top_left,
        KeyFaceStyle {
            gradient: Some(KeyGradient {
                from: Rgb::new(0xff, 0x5a, 0x00),
                to: Rgb::new(0x78, 0x00, 0xc8),
                direction: GradientDirection::Diagonal,
            }),
            ..KeyFaceStyle::default()
        },
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(size(px(1400.), px(1000.)));
    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::TopLeft)), cx);
        view.set_panel_tab(KeyPanelTab::Appearance, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(cx.debug_bounds("key-face-gradient-presets").is_some());
    assert!(cx.debug_bounds("key-face-gradient-from-swatches").is_some());
    assert!(cx.debug_bounds("key-face-gradient-to-swatches").is_some());
    assert!(
        cx.debug_bounds("key-face-background-swatches").is_none(),
        "the solid chooser gives way to the gradient's"
    );
    assert!(cx.debug_bounds("key-face-icon-color-swatches").is_some());

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A live key opens its Live tab on the live-key editor, its fields made
/// for that key; leaving for another tab drops them.
#[gpui::test]
fn the_live_tab_edits_the_live_key(cx: &mut gpui::TestAppContext) {
    use gpui::size;
    use openlogi_core::config::{LiveKey, LiveSource};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let top_left = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::TopLeft,
    };
    let _ = state.commit_live_key(
        top_left,
        Some(LiveKey::new(LiveSource::Command("date +%H:%M".into()))),
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(size(px(1400.), px(1000.)));
    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::TopLeft)), cx);
        view.set_panel_tab(KeyPanelTab::Live, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    assert!(
        cx.debug_bounds("live-key").is_some(),
        "the live editor shows"
    );
    view.read_with(cx, |view, _| {
        assert!(view.live.is_some(), "the command fields edit the key");
    });

    view.update(cx, |view, cx| view.set_panel_tab(KeyPanelTab::Action, cx));
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("live-key").is_none());
    view.read_with(cx, |view, _| assert!(view.live.is_none()));

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// A command live key with its action fields, in the shortest window the
/// app allows and at the largest interface scale: the Live panel stays in
/// its column and scrolls, so the increment field can be reached.
#[gpui::test]
fn the_live_tab_scrolls_to_its_last_field_in_a_short_window(cx: &mut gpui::TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, size};
    use openlogi_core::config::{LiveKey, LiveSource, UiScale};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let top_left = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::TopLeft,
    };
    let _ = state.commit_live_key(
        top_left,
        Some(LiveKey::new(LiveSource::Command("date +%H:%M".into()))),
    );
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    // The device page's share of the main window at its minimum size.
    let window_h = px(520.);
    cx.simulate_resize(size(px(1280.), window_h));
    cx.update(|window, _| crate::ui::theme::apply_scale(window, UiScale::ExtraLarge));
    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::TopLeft)), cx);
        view.set_panel_tab(KeyPanelTab::Live, cx);
    });
    let draw = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    draw(cx);

    let panel = cx
        .debug_bounds("live-key-panel")
        .expect("the Live panel shows");
    assert!(
        panel.bottom() <= window_h,
        "the panel ends inside the window: {panel:?}"
    );
    let viewport = cx
        .debug_bounds("scrollbar-overlay")
        .expect("the Live fields scroll");
    assert!(
        viewport.bottom() <= panel.bottom(),
        "the fields end inside the panel: {viewport:?} in {panel:?}"
    );

    for _ in 0..3 {
        cx.simulate_event(ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))),
            ..Default::default()
        });
        draw(cx);
    }
    let increment = cx
        .debug_bounds("live-key-increment")
        .expect("the increment field is laid out");
    assert!(
        increment.top() >= viewport.top() && increment.bottom() <= viewport.bottom(),
        "scrolling reaches the increment field: {increment:?} in {viewport:?}"
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The file chooser answers after the user may have moved on: its picture
/// is applied only to the device, profile and key it was asked for. Another
/// selected device, another open app profile, another key, or a closed editor
/// drops it.
#[test]
fn key_image_pick_rejects_changed_device() {
    let slot = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::Middle,
    };
    let other_slot = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::TopLeft,
    };
    let target = |device: &str, profile: Option<&str>| {
        (
            openlogi_core::config::ConfigKey::legacy_model(device),
            profile.map(Into::into),
        )
    };
    let pick = FacePick::new(target("keypad-a", None), slot);

    assert!(pick.is_current(Some(&target("keypad-a", None)), Some(slot)));
    assert!(
        !pick.is_current(Some(&target("keypad-b", None)), Some(slot)),
        "another device was selected while the chooser was open"
    );
    assert!(
        !pick.is_current(
            Some(&target("keypad-a", Some("com.example.App"))),
            Some(slot)
        ),
        "an app profile was opened while the chooser was open"
    );
    assert!(!pick.is_current(None, Some(slot)), "no device is selected");
    assert!(
        !pick.is_current(Some(&target("keypad-a", None)), Some(other_slot)),
        "another key is being edited"
    );
    assert!(
        !pick.is_current(Some(&target("keypad-a", None)), None),
        "the editor was closed"
    );
}

/// What the Appearance inputs reported belongs to the draft it was reported
/// in: Reset drops both, so the fresh draft opens without the old colour
/// error.
#[gpui::test]
fn resetting_a_face_drops_its_input_feedback(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, ScrollDelta, ScrollEvent, point, size};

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
    cx.simulate_resize(size(px(1400.), px(1000.)));
    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::Middle)), cx);
        view.set_panel_tab(KeyPanelTab::Appearance, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    // A custom colour that is no colour, and a style that can be reset.
    view.update(cx, |view, _| {
        view.appearance.set_hex_invalid(Some(ColorField::ALL[0]));
    });
    let toggle = cx.debug_bounds("key-face-icon").expect("the icon toggle");
    cx.simulate_click(toggle.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.appearance.feedback().hex_invalid,
            Some(ColorField::ALL[0])
        );
    });
    assert!(
        cx.debug_bounds("key-face-color-invalid").is_some(),
        "the colour error shows"
    );

    // The button sits at the end of the scrolling Appearance tab.
    let toggle = cx.debug_bounds("key-face-icon").expect("the icon toggle");
    for _ in 0..3 {
        cx.simulate_event(ScrollEvent {
            position: toggle.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }
    let reset = cx.debug_bounds("key-face-reset").expect("the reset button");
    cx.simulate_click(reset.center(), Modifiers::default());
    cx.update(|window, cx| window.draw(cx).clear(cx));

    view.read_with(cx, |view, _| {
        assert!(
            view.appearance.draft().is_some(),
            "a fresh draft edits the key again"
        );
        assert_eq!(
            view.appearance.feedback(),
            AppearanceFeedback::default(),
            "the old draft's colour error went with it"
        );
    });
    assert!(
        cx.debug_bounds("key-face-color-invalid").is_none(),
        "the fresh draft shows no colour error"
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The Appearance tab in the shortest window the app allows, at the largest
/// interface scale: the panel ends inside the window, and scrolling brings
/// Reset, its last control, into view.
#[gpui::test]
fn appearance_reset_is_reachable_in_a_short_window(cx: &mut gpui::TestAppContext) {
    use gpui::{ScrollDelta, ScrollEvent, point, size};
    use openlogi_core::config::UiScale;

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
    // The device page's share of the main window at its minimum size.
    let window_h = px(520.);
    cx.simulate_resize(size(px(1280.), window_h));
    cx.update(|window, _| crate::ui::theme::apply_scale(window, UiScale::ExtraLarge));
    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::TopLeft)), cx);
        view.set_panel_tab(KeyPanelTab::Appearance, cx);
    });
    let draw = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    draw(cx);

    let panel = cx
        .debug_bounds("key-face-panel")
        .expect("the Appearance panel shows");
    assert!(
        panel.bottom() <= window_h,
        "the panel ends inside the window: {panel:?}"
    );
    let viewport = cx
        .debug_bounds("scrollbar-overlay")
        .expect("the Appearance controls scroll");
    assert!(
        viewport.bottom() <= panel.bottom(),
        "the controls end inside the panel: {viewport:?} in {panel:?}"
    );
    for _ in 0..3 {
        cx.simulate_event(ScrollEvent {
            position: viewport.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-2000.))),
            ..Default::default()
        });
        draw(cx);
    }
    let reset = cx.debug_bounds("key-face-reset").expect("the reset button");
    assert!(
        reset.top() >= viewport.top() && reset.bottom() <= viewport.bottom(),
        "scrolling reaches Reset: {reset:?} in {viewport:?}"
    );

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// Resetting the open app profile removes its faces and keeps the profile
/// open. The label fields then show what the profile inherits, and focusing
/// and leaving one saves nothing.
#[gpui::test]
fn profile_reset_does_not_restore_old_face_label(cx: &mut gpui::TestAppContext) {
    use gpui::size;

    const APP: &str = "com.adobe.Photoshop";
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let slot = GridSlot {
        page: KeypadPage::FIRST,
        key: GridKey::TopLeft,
    };
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let _ = state.set_editing_app(Some(APP.into()));
    let _ = state.commit_key_face(slot, labelled(Some("Export")));
    let device = state
        .current_record()
        .map(DeviceRecord::device_key)
        .expect("the keypad is selected");
    cx.update(|cx| {
        gpui_kit::init(cx);
        cx.set_reduce_motion(true);
        let state = cx.new(|_| state);
        AppState::set_global(state, cx);
    });
    let (view, cx) = cx.add_window_view(|_, cx| FunctionRowView::new(cx));
    cx.simulate_resize(size(px(1400.), px(1000.)));
    view.update(cx, |view, cx| {
        view.select_key(Some(KeyTarget::grid(GridKey::TopLeft)), cx);
        view.set_panel_tab(KeyPanelTab::Appearance, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let first_line = |cx: &mut gpui::VisualTestContext| {
        view.read_with(cx, |view, _| {
            view.appearance.draft().expect("the face is edited").lines[0].clone()
        })
    };
    let old = first_line(cx);
    assert_eq!(old.read_with(cx, |input, _| input.value()), "Export");

    let focus_and_leave = |input: &gpui::Entity<InputState>, cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| input.update(cx, |input, cx| input.focus(window, cx)));
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.update(gpui::Window::blur);
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    };
    let saved_label = |cx: &mut gpui::VisualTestContext| {
        cx.update(|_, cx| {
            AppState::try_read(cx)
                .expect("the state is set")
                .current_key_face(slot)
                .label
        })
    };

    // The old input is left before the panel is drawn again without it.
    cx.update(|_, cx| {
        AppState::apply(cx, |state| state.reset_app_profile(&device, &APP.into()));
        old.update(cx, |_, cx| cx.emit(InputEvent::Blur));
    });
    assert_eq!(saved_label(cx), None, "leaving the old input saved it");
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let fresh = first_line(cx);
    assert_eq!(fresh.read_with(cx, |input, _| input.value()), "");
    focus_and_leave(&fresh, cx);
    assert_eq!(saved_label(cx), None);

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The fields the open tab edits.
fn fields(view: &FunctionRowView, tab: KeyPanelTab) -> Vec<Entity<InputState>> {
    match tab {
        KeyPanelTab::Appearance => {
            let draft = view.appearance.draft().expect("the face is edited");
            let named = draft.lines.iter().chain([&draft.search, &draft.emoji]);
            named.chain(&draft.hex).cloned().collect()
        }
        KeyPanelTab::Live => {
            let draft = view.live.as_ref().expect("the live key is edited");
            draft.fields.to_vec()
        }
        KeyPanelTab::Action => {
            let draft = view.shortcut.as_ref().expect("the shortcut is edited");
            vec![draft.input.clone()]
        }
    }
}

/// Switching the app's language with a key open translates the hints of its
/// fields, and keeps the key and the text typed but not yet saved.
#[gpui::test]
fn key_editor_hints_follow_language(cx: &mut gpui::TestAppContext) {
    use openlogi_core::config::{LiveKey, LiveSource};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let (view, cx) = appearance_tab(cx, labelled(None));

    for tab in [
        KeyPanelTab::Appearance,
        KeyPanelTab::Action,
        KeyPanelTab::Live,
    ] {
        if tab == KeyPanelTab::Live {
            let live = LiveKey::new(LiveSource::Command("date".into()));
            cx.update(|_, cx| {
                AppState::apply(cx, |state| state.commit_live_key(TOP_LEFT, Some(live)));
            });
        }
        view.update(cx, |view, cx| view.set_panel_tab(tab, cx));
        settle(cx);
        let inputs = view.read_with(cx, |view, _| fields(view, tab));
        let hints = |cx: &mut gpui::VisualTestContext| {
            cx.read(|cx| {
                let hint = |input: &Entity<InputState>| {
                    input.read(cx).presentation().placeholder().clone()
                };
                inputs.iter().map(hint).collect::<Vec<_>>()
            })
        };
        let english = hints(cx);
        cx.update(|window, cx| {
            inputs[0].update(cx, |input, cx| input.set_value("typed", window, cx));
        });

        rust_i18n::set_locale("de");
        view.update(cx, |_, cx| cx.notify());
        settle(cx);
        for (english, german) in english.iter().zip(hints(cx)) {
            assert_ne!(*english, german, "a hint of {tab:?} kept the old language");
        }
        view.read_with(cx, |view, cx| {
            assert_eq!(fields(view, tab), inputs, "the same fields are edited");
            assert_eq!(inputs[0].read(cx).value(), "typed");
        });
        rust_i18n::set_locale("en");
    }

    drop(view);
    cx.update(|window, _| window.remove_window());
    cx.run_until_parked();
}

/// The render of a live key says what its value is of, as the key does: the
/// device of a battery, and the icon of a battery or a volume, in place of
/// the activation the key runs.
#[test]
fn the_preview_of_a_live_key_shows_its_source() {
    use openlogi_core::config::{LiveKey, LiveSource};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (mut state, _commands) = crate::state::tests::keypad_pages::keypad_state();
    let (battery_of, name) = state
        .live_battery_devices()
        .pop()
        .expect("the keypad keeps settings");
    let mut shown = |source| {
        let _ = state.commit_live_key(TOP_LEFT, Some(LiveKey::new(source)));
        let slots = key_slots_from_layouts(
            key_surface(None, mx_keypad(), None, None).slots(),
            Some(&state),
            KeyEditScope {
                page: KeypadPage::FIRST,
                g_profile: GKeyProfile::M1,
                gaming_mode: GamingKeyMode::default(),
            },
        );
        let slot = slots
            .into_iter()
            .find(|slot| slot.target == KeyTarget::Grid(TOP_LEFT))
            .expect("the grid key shows");
        (slot.binding, slot.lcd_icon)
    };
    let icon = |name| {
        assert!(openlogi_ui::lucide::svg(name).is_some(), "{name}");
        Some(SharedString::from(openlogi_ui::lucide::asset_path(name)))
    };

    assert_eq!(
        shown(LiveSource::Battery(battery_of)),
        (name.into(), icon("battery-medium"))
    );
    assert_eq!(shown(LiveSource::Volume).1, icon("volume-2"));
}
