//! The dialog that merges the old copies of a keyboard into the one online.
//!
//! An earlier connection of a Bluetooth keyboard can leave a copy of it behind
//! that still holds settings. The Device tab offers the merge only while such a
//! copy exists. A refresh can add, change or remove a copy while the dialog is
//! open: the choice stays on its copy, and confirming merges only what the
//! dialog showed.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    App, InteractiveElement as _, IntoElement, ParentElement as _, SharedString, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};
use gpui_kit::component::{
    Sizable as _, WindowExt as _,
    radio::{Radio, RadioGroup},
    scroll::ScrollableElement as _,
    v_flex,
};
use openlogi_core::config::{DeviceConfig, Leftover, LeftoverWinner};

use crate::state::{AppState, DeviceKey};
use crate::ui::action::localized_action_label;
use crate::ui::components::confirm_cancel_footer;
use crate::ui::theme::{self, Palette, Typography as _};

/// Tallest the list of copies gets before it scrolls. It leaves room for the
/// dialog's text and buttons in the minimum window at the largest scale.
const COPIES_MAX_H: f32 = 260.;

/// What the dialog shows and what the user picked in it.
struct Review {
    copies: Vec<Leftover>,
    /// The key of the picked copy; `None` is this keyboard.
    chosen: Option<String>,
    /// Whether the copies were replaced after a confirmation was refused.
    changed: bool,
}

impl Review {
    fn new(copies: Vec<Leftover>) -> Self {
        Self {
            copies,
            chosen: None,
            changed: false,
        }
    }

    /// The picked radio: 0 is this keyboard, n is `copies[n - 1]`.
    fn selected_index(&self) -> usize {
        self.chosen
            .as_ref()
            .and_then(|chosen| self.copies.iter().position(|copy| copy.key == *chosen))
            .map_or(0, |position| position + 1)
    }

    fn select(&mut self, index: usize) {
        self.chosen = index
            .checked_sub(1)
            .and_then(|position| self.copies.get(position))
            .map(|copy| copy.key.clone());
    }

    /// The winner to merge with, given the copies saved right now.
    ///
    /// `None` when the merge would take settings the dialog did not show, or
    /// when the picked copy is gone while others remain. The dialog then shows
    /// `current`, and the user has to confirm again.
    fn confirm(&mut self, current: Vec<Leftover>) -> Option<LeftoverWinner> {
        let unseen = current.iter().any(|copy| !self.copies.contains(copy));
        let chosen_is_gone = self
            .chosen
            .as_ref()
            .is_some_and(|chosen| !current.iter().any(|copy| copy.key == *chosen));
        if current.is_empty() || !(unseen || chosen_is_gone) {
            return Some(match &self.chosen {
                Some(key) if !chosen_is_gone => LeftoverWinner::Leftover(key.clone()),
                _ => LeftoverWinner::ThisKeyboard,
            });
        }
        if chosen_is_gone {
            self.chosen = None;
        }
        self.copies = current;
        self.changed = true;
        None
    }
}

/// Open the merge dialog for the keyboard `key`, named `name`, whose `copies`
/// hold settings. The default choice is this keyboard, so confirming without
/// picking keeps its own settings.
pub(super) fn open_merge_dialog(
    window: &mut Window,
    cx: &mut App,
    key: DeviceKey,
    name: SharedString,
    copies: Vec<Leftover>,
) {
    let review = Rc::new(RefCell::new(Review::new(copies)));
    window.open_dialog(cx, move |dialog, _, cx| {
        let pal = theme::palette(cx);
        let changed = review.borrow().changed;
        dialog
            .w(px(420.))
            .title(tr!("device.merge_copies_title", name => name.to_string()))
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        div()
                            .text_caption()
                            .text_color(pal.text_muted)
                            .child(tr!("device.merge_copies_text")),
                    )
                    .when(changed, |this| {
                        this.child(
                            div()
                                .text_caption()
                                .text_color(pal.text_danger)
                                .debug_selector(|| "merge-copies-changed".into())
                                .child(tr!("device.merge_copies_changed")),
                        )
                    })
                    .child(copies_list(&review, pal)),
            )
            .footer(confirm_cancel_footer(
                "dialog-merge",
                tr!("device.merge_confirm"),
            ))
            .on_ok({
                let key = key.clone();
                let review = review.clone();
                move |_, window, cx| {
                    let current =
                        AppState::try_read(cx).map_or_default(|state| state.device_leftovers(&key));
                    let winner = review.borrow_mut().confirm(current);
                    let Some(winner) = winner else {
                        window.refresh();
                        return false;
                    };
                    AppState::apply(cx, |state| state.commit_merge_leftovers(&key, &winner));
                    true
                }
            })
    });
}

/// The choices, in a scroll region so the dialog's buttons stay on screen.
fn copies_list(review: &Rc<RefCell<Review>>, pal: Palette) -> impl IntoElement {
    let shown = review.borrow();
    let group = RadioGroup::vertical("merge-copies-winner")
        .child(
            Radio::new("merge-copies-this-keyboard")
                .small()
                .label(tr!("device.merge_this_keyboard"))
                .debug_selector(|| "merge-copies-this-keyboard".into()),
        )
        .children(
            shown
                .copies
                .iter()
                .enumerate()
                .map(|(position, copy)| copy_radio(position + 1, &copy.settings, pal)),
        )
        .selected_index(Some(shown.selected_index()))
        .on_change({
            let review = review.clone();
            move |index, window, _| {
                review.borrow_mut().select(*index);
                window.refresh();
            }
        });
    // The cap sits on a wrapper: the scrolled element keeps its full height.
    v_flex()
        .max_h(px(COPIES_MAX_H))
        .debug_selector(|| "merge-copies-list".into())
        .child(
            div()
                .overflow_y_scrollbar()
                .id("merge-copies-scroll")
                .child(group),
        )
}

fn copy_radio(number: usize, settings: &DeviceConfig, pal: Palette) -> Radio {
    let count = settings.bindings.len();
    let label = if count > 0 {
        tr!("device.merge_copy_shortcuts", number => number, count => count)
    } else {
        tr!("device.merge_copy_other", number => number)
    };
    let summary = copy_summary(settings);
    Radio::new(format!("merge-copies-{number}"))
        .small()
        .label(label)
        .debug_selector(move || format!("merge-copies-{number}"))
        .when(!summary.is_empty(), |this| {
            this.child(
                div()
                    .text_caption()
                    .text_color(pal.text_muted)
                    .child(summary),
            )
        })
}

/// The Fn lock and shortcuts a copy holds, so two copies with the same number
/// of shortcuts can be told apart.
fn copy_summary(settings: &DeviceConfig) -> String {
    let fn_lock = settings.fn_lock.map(|on| {
        let value = if on {
            tr!("common.on")
        } else {
            tr!("common.off")
        };
        format!("{}: {value}", tr!("device.fn_lock"))
    });
    let shortcuts = settings.bindings.iter().map(|(button, binding)| {
        format!(
            "{}: {}",
            tr!(button.translation_key()),
            localized_action_label(&binding.click_action())
        )
    });
    fn_lock
        .into_iter()
        .chain(shortcuts)
        .collect::<Vec<_>>()
        .join(" · ")
}

#[cfg(test)]
mod tests {
    use gpui::{
        AppContext as _, Context, Modifiers, Render, ScrollDelta, ScrollEvent, Styled as _,
        TestAppContext, VisualTestContext, Window, div, point, prelude::FluentBuilder as _, px,
        size,
    };
    use openlogi_core::binding::{Action, Binding, ButtonId};
    use openlogi_core::config::{Config, DeviceConfig, Leftover, UiScale};
    use openlogi_core::device::DeviceInventory;

    use super::{copy_summary, open_merge_dialog};
    use crate::services::assets::AssetResolver;
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::leftovers::{
        CANONICAL, COPY, SERIAL, bluetooth, config_with_copy, keyboard,
    };
    use crate::state::{AppState, DeviceKey, Sources};
    use crate::ui::theme;

    /// A second copy of the keyboard: the same entry as `COPY`, but it pins a
    /// different binding and Fn lock, so the two copies conflict.
    const OTHER_COPY: &str = "unit:9b000000";

    fn two_copies() -> Config {
        let mut config = config_with_copy();
        let mut other = config.devices[COPY].clone();
        other.fn_lock = Some(true);
        other
            .bindings
            .insert(ButtonId::Back, Binding::Single(Action::Paste));
        config.devices.insert(OTHER_COPY.to_string(), other);
        config
    }

    struct RowHost;

    impl Render for RowHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
            let pal = theme::palette(cx);
            div().size_full().when_some(
                super::super::leftovers_row_for_current(cx, pal),
                gpui::ParentElement::child,
            )
        }
    }

    struct DialogHost;

    impl Render for DialogHost {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            div().size_full()
        }
    }

    /// A window whose state holds `config` and `inventories`, with `view` as
    /// its root, as `rooted_window` does for the empty state.
    fn window_with<'a, V: Render>(
        cx: &'a mut TestAppContext,
        config: Config,
        inventories: &[DeviceInventory],
        view: impl FnOnce() -> V + 'static,
    ) -> &'a mut VisualTestContext {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
            let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
            let resolver = AssetResolver::new();
            let state = cx.new(|_| {
                AppState::new(Sources {
                    inventories,
                    ..Sources::in_memory(config, &resolver, commands)
                })
            });
            AppState::set_global(state, cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| view());
            gpui_kit::component::Root::new(view, window, cx)
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|_, cx| {
            AppState::apply(cx, |state| {
                let index = state
                    .devices()
                    .iter()
                    .position(crate::state::DeviceRecord::is_online)
                    .expect("the keyboard is online");
                state.select_device(index)
            });
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx
    }

    fn redraw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn press(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} renders"));
        cx.simulate_click(bounds.center(), Modifiers::none());
        redraw(cx);
    }

    /// The online keyboard's key and the copies the Device tab would offer.
    fn online_keyboard(cx: &mut VisualTestContext) -> (DeviceKey, Vec<Leftover>) {
        cx.update(|_, cx| {
            let state = AppState::try_read(cx).expect("state is set");
            let key = state
                .devices()
                .iter()
                .find(|record| record.is_online())
                .expect("the keyboard is online")
                .device_key();
            let copies = state.device_leftovers(&key);
            (key, copies)
        })
    }

    fn open_dialog(cx: &mut VisualTestContext) {
        let (key, copies) = online_keyboard(cx);
        cx.update(|window, cx| {
            open_merge_dialog(window, cx, key, "K380".into(), copies);
        });
        redraw(cx);
    }

    /// The canonical entry's Fn lock and Back binding, once the dialog is done.
    fn merged(cx: &mut VisualTestContext) -> (Option<bool>, Option<Binding>, bool) {
        cx.update(|_, cx| {
            let config = AppState::try_read(cx)
                .expect("state is set")
                .config_for_test();
            let entry = &config.devices[CANONICAL];
            (
                entry.fn_lock,
                entry.bindings.get(&ButtonId::Back).cloned(),
                config.devices.contains_key(COPY),
            )
        })
    }

    fn remove_copy(cx: &mut VisualTestContext, copy: &'static str) {
        cx.update(|_, cx| {
            AppState::apply(cx, |state| state.remove_config_entry_for_test(copy));
        });
    }

    fn insert_copy(cx: &mut VisualTestContext, copy: &'static str, entry: DeviceConfig) {
        cx.update(|_, cx| {
            AppState::apply(cx, |state| state.insert_config_entry_for_test(copy, entry));
        });
    }

    #[gpui::test]
    fn the_row_is_shown_while_a_copy_holds_settings(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let cx = window_with(
            cx,
            config_with_copy(),
            &[keyboard(Some(SERIAL), bluetooth())],
            || RowHost,
        );
        redraw(cx);

        assert!(cx.debug_bounds("device-merge-copies").is_some());
    }

    #[gpui::test]
    fn the_row_is_absent_without_a_copy(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let cx = window_with(
            cx,
            Config::default(),
            &[keyboard(Some(SERIAL), bluetooth())],
            || RowHost,
        );
        redraw(cx);

        assert!(cx.debug_bounds("device-merge-copies").is_none());
    }

    #[gpui::test]
    fn merge_with_the_default_choice_keeps_the_keyboards_setting(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let cx = window_with(
            cx,
            config_with_copy(),
            &[keyboard(Some(SERIAL), bluetooth())],
            || DialogHost,
        );
        open_dialog(cx);

        press(cx, "dialog-merge");

        // The copy's Fn lock conflicts with the keyboard's own, which wins;
        // its non-conflicting binding is taken.
        assert_eq!(
            merged(cx),
            (Some(true), Some(Binding::Single(Action::Copy)), false)
        );
    }

    #[gpui::test]
    fn picking_a_copy_applies_its_value_and_not_the_others(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let cx = window_with(
            cx,
            two_copies(),
            &[keyboard(Some(SERIAL), bluetooth())],
            || DialogHost,
        );
        let (_, copies) = online_keyboard(cx);
        assert_eq!(
            copies
                .iter()
                .map(|copy| copy.key.as_str())
                .collect::<Vec<_>>(),
            [COPY, OTHER_COPY]
        );
        open_dialog(cx);

        press(cx, "merge-copies-1");
        press(cx, "dialog-merge");

        assert_eq!(
            merged(cx),
            (Some(false), Some(Binding::Single(Action::Copy)), false)
        );
        assert!(cx.debug_bounds("dialog-merge").is_none());
    }

    #[gpui::test]
    fn cancel_changes_nothing(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let cx = window_with(
            cx,
            config_with_copy(),
            &[keyboard(Some(SERIAL), bluetooth())],
            || DialogHost,
        );
        open_dialog(cx);
        press(cx, "merge-copies-1");

        press(cx, "dialog-cancel");

        assert_eq!(merged(cx), (Some(true), None, true));
    }

    #[gpui::test]
    fn the_choice_stays_on_its_copy_when_an_earlier_copy_goes(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let cx = window_with(
            cx,
            two_copies(),
            &[keyboard(Some(SERIAL), bluetooth())],
            || DialogHost,
        );
        open_dialog(cx);
        press(cx, "merge-copies-2");
        remove_copy(cx, COPY);

        press(cx, "dialog-merge");

        assert_eq!(merged(cx).1, Some(Binding::Single(Action::Paste)));
    }

    #[gpui::test]
    fn a_chosen_copy_that_disappears_changes_nothing(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let cx = window_with(
            cx,
            two_copies(),
            &[keyboard(Some(SERIAL), bluetooth())],
            || DialogHost,
        );
        open_dialog(cx);
        press(cx, "merge-copies-2");
        remove_copy(cx, OTHER_COPY);
        let before = merged(cx);

        press(cx, "dialog-merge");

        assert_eq!(merged(cx), before);
    }

    /// Open the dialog on `COPY` alone, let a refresh save `entry` under `key`,
    /// and check that the first confirmation only shows the new list.
    fn unseen_settings_need_a_second_confirmation(
        cx: &mut TestAppContext,
        key: &'static str,
        entry: DeviceConfig,
    ) {
        let cx = window_with(
            cx,
            config_with_copy(),
            &[keyboard(Some(SERIAL), bluetooth())],
            || DialogHost,
        );
        open_dialog(cx);
        insert_copy(cx, key, entry);
        let before = merged(cx);
        assert!(cx.debug_bounds("merge-copies-changed").is_none());

        press(cx, "dialog-merge");

        assert_eq!(merged(cx), before);
        assert!(cx.debug_bounds("merge-copies-changed").is_some());

        press(cx, "dialog-merge");

        assert!(!merged(cx).2);
        assert!(cx.debug_bounds("dialog-merge").is_none());
    }

    #[gpui::test]
    fn a_copy_that_appears_while_open_is_shown_before_it_merges(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let added = two_copies().devices[OTHER_COPY].clone();

        unseen_settings_need_a_second_confirmation(cx, OTHER_COPY, added);
    }

    #[gpui::test]
    fn a_copy_that_changes_while_open_is_shown_before_it_merges(cx: &mut TestAppContext) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let changed = two_copies().devices[OTHER_COPY].clone();

        unseen_settings_need_a_second_confirmation(cx, COPY, changed);
    }

    #[test]
    fn copies_with_as_many_shortcuts_read_differently() {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let config = two_copies();

        assert_eq!(
            [COPY, OTHER_COPY].map(|key| copy_summary(&config.devices[key])),
            ["Fn Lock: Off · Back: Copy", "Fn Lock: On · Back: Paste"]
        );
    }

    /// The main window's minimum size.
    const MIN_WINDOW: gpui::Size<gpui::Pixels> = size(px(720.), px(680.));

    #[gpui::test]
    fn the_last_copy_can_be_picked_in_the_minimum_window_at_the_largest_scale(
        cx: &mut TestAppContext,
    ) {
        let _locale = LOCALE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        rust_i18n::set_locale("en");
        let mut config = two_copies();
        config.app_settings.ui_scale = UiScale::ExtraLarge;
        // `OTHER_COPY` sorts after these, so it is the last of 12 choices.
        let copy = config.devices[COPY].clone();
        for index in 0..10 {
            config
                .devices
                .insert(format!("unit:7{index}000000"), copy.clone());
        }
        let cx = window_with(cx, config, &[keyboard(Some(SERIAL), bluetooth())], || {
            DialogHost
        });
        cx.update(|window, _| theme::apply_scale(window, UiScale::ExtraLarge));
        cx.simulate_resize(MIN_WINDOW);
        open_dialog(cx);
        let list = cx.debug_bounds("merge-copies-list").expect("the list");
        let bottom_copy = cx.debug_bounds("merge-copies-12").expect("the last copy");
        assert!(
            bottom_copy.top() > list.bottom(),
            "nothing to scroll: {bottom_copy:?} in {list:?}"
        );

        cx.simulate_event(ScrollEvent {
            position: list.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-4000.))),
            ..Default::default()
        });
        redraw(cx);

        let bottom_copy = cx.debug_bounds("merge-copies-12").expect("the last copy");
        assert!(
            bottom_copy.top() >= list.top() && bottom_copy.bottom() <= list.bottom() + px(1.),
            "the last copy is not in view: {bottom_copy:?} in {list:?}"
        );
        let merge = cx.debug_bounds("dialog-merge").expect("the merge button");
        assert!(merge.bottom() <= MIN_WINDOW.height, "{merge:?}");

        press(cx, "merge-copies-12");
        press(cx, "dialog-merge");

        assert_eq!(merged(cx).1, Some(Binding::Single(Action::Paste)));
    }
}
