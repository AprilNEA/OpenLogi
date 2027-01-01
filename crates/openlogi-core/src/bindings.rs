//! Binding-map construction: overlay the stored per-device (and per-app)
//! bindings on top of the built-in defaults.
//!
//! Keyed by `config_key` (`Option<&ConfigKey>`) rather than any UI device record so
//! both the agent and the GUI can build the effective map from a [`Config`].

use std::collections::BTreeMap;

use crate::app::AppContext;
use crate::binding::{
    Action, Binding, ButtonId, Cid, GKeyProfile, GKeySlot, GamingLayout, GestureDirection,
    KeypadPage, default_binding_for, default_binding_on,
};
use crate::config::{Config, ConfigKey, GamingKeyMode};

/// For one-shot consumers such as thumb-wheel rotation and the GUI.
/// Lifecycle-aware button paths use [`button_bindings_for`] so a long press
/// keeps both actions; per-direction swipes are dispatched via the separate
/// [`hidpp_gesture_maps_for`] / [`oshook_gestures_for`] maps.
///
/// `layout` is `None` for a device without a dumped G-series layout.
#[must_use]
pub fn bindings_for(
    config: &Config,
    config_key: Option<&ConfigKey>,
    app_bundle: Option<AppContext<'_>>,
    layout: Option<&GamingLayout>,
) -> BTreeMap<ButtonId, Action> {
    button_bindings_for(config, config_key, app_bundle, layout)
        .into_iter()
        .map(|(button, binding)| (button, binding.click_action()))
        .collect()
}

/// Unlike [`bindings_for`], this preserves threshold-based long presses. A
/// sparse gesture map receives only its missing `Click` default so it keeps its
/// gesture identity while retaining the same plain-click fallback.
///
/// A keypad grid slot that shows a live value
/// ([`DeviceConfig::live_keys`](crate::config::DeviceConfig::live_keys))
/// runs [`Action::ActivateLiveKey`] whatever it stores, and the keypad's
/// paging buttons are seeded when they can adjust one.
#[must_use]
pub fn button_bindings_for(
    config: &Config,
    config_key: Option<&ConfigKey>,
    app_bundle: Option<AppContext<'_>>,
    layout: Option<&GamingLayout>,
) -> BTreeMap<ButtonId, Binding> {
    let stored = config_key.map_or_else(Default::default, |key| {
        config.effective_bindings(key, app_bundle)
    });
    let mut bindings: BTreeMap<ButtonId, Binding> = ButtonId::ALL
        .iter()
        .chain(&ButtonId::G_BUTTONS)
        .copied()
        .map(|button| (button, Binding::Single(default_binding_on(layout, button))))
        .collect();
    let device = config_key.map(|key| config.device(key));
    if device.as_ref().is_some_and(|device| {
        device.keypad_pages > KeypadPage::FIRST
            || device.live_grid_keys().any(|(_, key)| key.is_adjustable())
    }) {
        bindings.extend(keypad_paging_defaults());
    }
    for (button, mut binding) in stored {
        if let Binding::Gesture(map) = &mut binding {
            map.entry(GestureDirection::Click)
                .or_insert_with(|| default_binding_on(layout, button));
        }
        bindings.insert(button, binding);
    }
    for (slot, _) in device.iter().flat_map(|device| device.live_grid_keys()) {
        bindings.insert(slot, Binding::Single(Action::ActivateLiveKey(slot)));
    }
    bindings
}

/// Seeded only once a device has more than one page, or a live key whose
/// value the paging buttons can adjust — both per-device
/// config facts, so no device kind or model stands in for them. Otherwise
/// there is nothing to page through and the buttons stay native; seeding them
/// for every device would make every keyboard look bound and start a capture
/// session for it.
fn keypad_paging_defaults() -> [(ButtonId, Binding); 2] {
    let [left, right] = Cid::PAGING;
    [
        (
            ButtonId::Control(left),
            Binding::Single(Action::PreviousKeypadPage),
        ),
        (
            ButtonId::Control(right),
            Binding::Single(Action::NextKeypadPage),
        ),
    ]
}

/// Moves every grid slot on `page` onto its physical key ([`ButtonId::grid`]),
/// the identity a capture session reports a press as.
#[must_use]
pub fn bindings_on_page(
    bindings: &BTreeMap<ButtonId, Binding>,
    page: KeypadPage,
) -> BTreeMap<ButtonId, Binding> {
    bindings
        .iter()
        .filter_map(|(button, binding)| match button.grid_slot() {
            None => Some((*button, binding.clone())),
            Some(slot) if slot.page == page => Some((ButtonId::grid(slot.key), binding.clone())),
            Some(_) => None,
        })
        .collect()
}

/// What a press on a G-series keyboard's gaming cluster does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GamingPress {
    /// Make `profile` the one G1–G5 run from now on; nothing dispatches.
    SelectProfile(GKeyProfile),
    /// Dispatch the binding stored under this button.
    Dispatch(ButtonId),
}

/// `active` is the profile M1–M3 last selected. A capture session reports every
/// G-key as its M1 slot ([`ButtonId::g_key`]).
#[must_use]
pub fn gaming_press(button: ButtonId, mode: GamingKeyMode, active: GKeyProfile) -> GamingPress {
    match (mode, button) {
        (GamingKeyMode::Profiles, ButtonId::GKey(slot)) => {
            GamingPress::Dispatch(ButtonId::GKey(GKeySlot {
                profile: active,
                ..slot
            }))
        }
        (GamingKeyMode::Profiles, ButtonId::ModeKey(key)) => key
            .profile()
            .map_or(GamingPress::Dispatch(button), GamingPress::SelectProfile),
        _ => GamingPress::Dispatch(button),
    }
}

/// Each map is seeded via [`Binding::fill_gesture_defaults`] — the one
/// canonical seeding rule — so the watcher always dispatches the full
/// five-direction set the GUI shows.
#[must_use]
pub fn hidpp_gesture_maps_for(
    config: &Config,
    config_key: Option<&ConfigKey>,
    app_bundle: Option<AppContext<'_>>,
) -> BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>> {
    let Some(key) = config_key else {
        return BTreeMap::new();
    };
    let stored = config.effective_bindings(key, app_bundle);
    ButtonId::ALL
        .iter()
        .copied()
        .filter(|button| button.is_hidpp_gesture_source())
        .filter_map(|button| {
            let mut binding = stored
                .get(&button)
                .cloned()
                .unwrap_or_else(|| default_binding_for(button));
            binding.fill_gesture_defaults();
            match binding {
                Binding::Gesture(map) => Some((button, map)),
                Binding::Single(_)
                | Binding::LongPress(_)
                | Binding::WheelHold(_)
                | Binding::DragHold(_) => None,
            }
        })
        .collect()
}

/// Gesture mode is per-button (see [`DeviceConfig::is_gesture_mode`](crate::config::DeviceConfig::is_gesture_mode)), so any number
/// of entries may be live at once — concurrency between them is the hook's
/// first-hold-wins policy, not a config concern.
///
/// Unlike [`hidpp_gesture_maps_for`] (whose maps seed every direction at
/// projection time), this returns each button's raw stored map, so in a
/// hand-edited sparse map the swipe of an unbound direction simply does
/// nothing. The dedicated gesture button has no entry here: it never reaches
/// the OS hook (it's captured over HID++).
///
/// A per-app override of a gesture button turns it into a [`Binding::Single`]
/// for that app, so it stops being a gesture button there and falls through to
/// the single-action path (which applies the override).
#[must_use]
pub fn oshook_gestures_for(
    config: &Config,
    config_key: Option<&ConfigKey>,
    app_bundle: Option<AppContext<'_>>,
) -> BTreeMap<ButtonId, BTreeMap<GestureDirection, Action>> {
    let Some(key) = config_key else {
        return BTreeMap::new();
    };
    config
        .effective_bindings(key, app_bundle)
        .into_iter()
        .filter(|(id, _)| id.is_os_hook_button())
        .filter_map(|(id, binding)| match binding {
            Binding::Gesture(map) => Some((id, map)),
            Binding::Single(_)
            | Binding::LongPress(_)
            | Binding::WheelHold(_)
            | Binding::DragHold(_) => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use crate::binding::{LongPressBinding, default_gesture_binding};

    use super::*;
    use crate::binding::default_binding;

    #[test]
    fn an_unset_g_button_projects_its_layouts_stock_function() {
        use crate::binding::G502_LIGHTSPEED;
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("0407f"), |device| {
            device
                .bindings
                .insert(ButtonId::G7, Binding::Single(Action::None));
        });
        let g502 = bindings_for(
            &cfg,
            Some(&ConfigKey::legacy_model("0407f")),
            None,
            Some(&G502_LIGHTSPEED),
        );
        assert_eq!(g502.get(&ButtonId::G6), Some(&Action::DpiShift));
        assert_eq!(
            g502.get(&ButtonId::G7),
            Some(&Action::None),
            "a stored binding wins over the stock function"
        );
        assert_eq!(g502.get(&ButtonId::G8), Some(&Action::NextDpiPreset));
        let unknown = bindings_for(&cfg, Some(&ConfigKey::legacy_model("0407f")), None, None);
        assert_eq!(unknown.get(&ButtonId::G6), Some(&Action::None));
    }

    #[test]
    fn click_less_gesture_keeps_default_click_in_projection() {
        // A gesture binding with no explicit `Click` (a migrated sparse v1 map or
        // a hand-edited config) must not project to `Action::None` and silently
        // disable the button — the button's default click survives.
        let mut cfg = Config::default();
        let mut map = BTreeMap::new();
        map.insert(GestureDirection::Up, Action::Copy);
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::GestureButton, Binding::Gesture(map));
        });

        let projected = bindings_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None, None);
        assert_eq!(
            projected.get(&ButtonId::GestureButton),
            Some(&default_binding(ButtonId::GestureButton)),
            "a Click-less gesture must keep the default click, not None"
        );
    }

    #[test]
    fn lifecycle_projection_preserves_long_press_while_action_projection_uses_short() {
        let mut cfg = Config::default();
        let binding = Binding::LongPress(LongPressBinding::new(Action::Copy, Action::Paste));
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.bindings.insert(ButtonId::Back, binding.clone());
        });

        let lifecycle =
            button_bindings_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None, None);
        assert_eq!(lifecycle.get(&ButtonId::Back), Some(&binding));
        let actions = bindings_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None, None);
        assert_eq!(actions.get(&ButtonId::Back), Some(&Action::Copy));
    }

    #[test]
    fn a_rotation_rebind_leaves_the_wheels_tap_inert() {
        // Rebinding rotation (or moving the sensitivity slider) diverts the
        // wheel over 0x2150, which is what starts delivering its capacitive
        // taps. Those taps must stay inert until the user binds the tap
        // itself — a seeded action here fires from incidental thumb contact.
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b034"), |device| {
            device
                .bindings
                .insert(ButtonId::ThumbwheelScrollUp, Action::VolumeUp.into());
        });

        let projected = bindings_for(&cfg, Some(&ConfigKey::legacy_model("2b034")), None, None);
        assert_eq!(projected.get(&ButtonId::Thumbwheel), Some(&Action::None));
    }

    #[test]
    fn an_explicitly_bound_tap_survives_the_inert_default() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b034"), |device| {
            device
                .bindings
                .insert(ButtonId::Thumbwheel, Action::AppExpose.into());
        });

        let projected = bindings_for(&cfg, Some(&ConfigKey::legacy_model("2b034")), None, None);
        assert_eq!(
            projected.get(&ButtonId::Thumbwheel),
            Some(&Action::AppExpose)
        );
    }

    #[test]
    fn explicit_gesture_click_overrides_default_in_projection() {
        let mut cfg = Config::default();
        let mut map = BTreeMap::new();
        map.insert(GestureDirection::Click, Action::Paste);
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::GestureButton, Binding::Gesture(map));
        });

        let projected = bindings_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None, None);
        assert_eq!(
            projected.get(&ButtonId::GestureButton),
            Some(&Action::Paste)
        );
    }

    #[test]
    fn oshook_gestures_collects_only_os_hook_gesture_buttons() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.bindings.insert(
                ButtonId::Back,
                Binding::Gesture(BTreeMap::from([(GestureDirection::Up, Action::Copy)])),
            );
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device
                .bindings
                .insert(ButtonId::MiddleClick, Action::MiddleClick.into());
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.bindings.insert(
                ButtonId::GestureButton,
                Binding::Gesture(BTreeMap::from([(
                    GestureDirection::Up,
                    Action::MissionControl,
                )])),
            );
        });

        let oshook = oshook_gestures_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None);
        assert_eq!(oshook.len(), 1, "only the gesture-mode Back belongs here");
        assert_eq!(
            oshook.get(&ButtonId::Back),
            Some(&BTreeMap::from([(GestureDirection::Up, Action::Copy)]))
        );
        assert!(!oshook.contains_key(&ButtonId::MiddleClick));
        assert!(!oshook.contains_key(&ButtonId::GestureButton));
    }

    #[test]
    fn oshook_gestures_includes_new_middle_click_gesture() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::Back, true);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::Forward, true);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::MiddleClick, true);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_direction(ButtonId::MiddleClick, GestureDirection::Up, Action::Copy);
        });

        let oshook = oshook_gestures_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None);
        assert!(oshook.contains_key(&ButtonId::Back), "got: {oshook:?}");
        assert!(oshook.contains_key(&ButtonId::Forward), "got: {oshook:?}");
        assert_eq!(
            oshook
                .get(&ButtonId::MiddleClick)
                .and_then(|map| map.get(&GestureDirection::Click)),
            Some(&Action::MiddleClick),
            "a tap must retain native middle-click behavior"
        );
        assert_eq!(
            oshook
                .get(&ButtonId::MiddleClick)
                .and_then(|map| map.get(&GestureDirection::Up)),
            Some(&Action::Copy),
            "a new Middle Click swipe must reach the OS hook"
        );
    }

    #[test]
    fn hidpp_gesture_maps_includes_every_gesture_mode_source() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::DpiToggle, true);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::HapticPanel, true);
        });

        let maps = hidpp_gesture_maps_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None);
        let dedicated = maps
            .get(&ButtonId::GestureButton)
            .expect("the dedicated button's default gesture mode must survive");
        assert_eq!(
            dedicated.get(&GestureDirection::Up),
            Some(&default_gesture_binding(GestureDirection::Up))
        );
        let panel = maps
            .get(&ButtonId::HapticPanel)
            .expect("a gesture-mode panel must dispatch");
        for dir in GestureDirection::ALL {
            assert!(panel.contains_key(&dir), "unseeded panel arm {dir:?}");
        }
        let dpi = maps
            .get(&ButtonId::DpiToggle)
            .expect("a gesture-mode DPI button must dispatch through HID++");
        for dir in GestureDirection::ALL {
            assert!(dpi.contains_key(&dir), "unseeded DPI arm {dir:?}");
        }
    }

    #[test]
    fn per_app_override_drops_the_owner_from_the_oshook_gesture_set() {
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::Back, true);
        });
        assert!(
            oshook_gestures_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None)
                .contains_key(&ButtonId::Back),
            "Back gestures globally"
        );

        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_per_app_binding(
                &"com.apple.Safari".into(),
                ButtonId::Back,
                Some(Action::NextTab),
            );
        });
        assert!(
            oshook_gestures_for(
                &cfg,
                Some(&ConfigKey::legacy_model("2b042")),
                Some(AppContext::Foreground(&"com.apple.Safari".into()))
            )
            .is_empty(),
            "a per-app override of the owner removes it from the gesture set"
        );
        assert!(
            oshook_gestures_for(
                &cfg,
                Some(&ConfigKey::legacy_model("2b042")),
                Some(AppContext::Foreground(&"com.other.App".into()))
            )
            .contains_key(&ButtonId::Back)
        );
    }

    #[test]
    fn per_app_overrides_replace_hidpp_gestures_and_clearing_restores_them() {
        for button in [
            ButtonId::DpiToggle,
            ButtonId::GestureButton,
            ButtonId::HapticPanel,
        ] {
            let mut cfg = Config::default();
            cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
                device.set_gesture_mode(button, true);
            });
            let global =
                hidpp_gesture_maps_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None);
            assert!(global.contains_key(&button));

            for action in [Action::Paste, Action::None] {
                cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
                    device.set_per_app_binding(
                        &"com.example.Editor".into(),
                        button,
                        Some(action.clone()),
                    );
                });
                let mut expected = global.clone();
                expected.remove(&button);
                assert_eq!(
                    hidpp_gesture_maps_for(
                        &cfg,
                        Some(&ConfigKey::legacy_model("2b042")),
                        Some(AppContext::Foreground(&"com.example.Editor".into()))
                    ),
                    expected
                );
                assert_eq!(
                    bindings_for(
                        &cfg,
                        Some(&ConfigKey::legacy_model("2b042")),
                        Some(AppContext::Foreground(&"com.example.Editor".into())),
                        None
                    )
                    .get(&button),
                    Some(&action)
                );
                assert_eq!(
                    hidpp_gesture_maps_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None),
                    global
                );
                assert_eq!(
                    hidpp_gesture_maps_for(
                        &cfg,
                        Some(&ConfigKey::legacy_model("2b042")),
                        Some(AppContext::Foreground(&"com.example.Other".into()))
                    ),
                    global
                );
            }
            cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
                device.set_per_app_binding(&"com.example.Editor".into(), button, None);
            });
            assert_eq!(
                hidpp_gesture_maps_for(
                    &cfg,
                    Some(&ConfigKey::legacy_model("2b042")),
                    Some(AppContext::Foreground(&"com.example.Editor".into()))
                ),
                global
            );
        }
    }

    #[test]
    fn hidpp_maps_silent_for_a_demoted_dedicated_button() {
        let mut cfg = Config::default();
        let maps = hidpp_gesture_maps_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None);
        assert_eq!(
            maps.get(&ButtonId::GestureButton)
                .and_then(|m| m.get(&GestureDirection::Up)),
            Some(&default_gesture_binding(GestureDirection::Up)),
            "the dedicated button gestures by default, seeded"
        );

        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::GestureButton, false);
        });
        cfg.edit_device(&ConfigKey::legacy_model("2b042"), |device| {
            device.set_gesture_mode(ButtonId::Back, true);
        });
        assert!(
            hidpp_gesture_maps_for(&cfg, Some(&ConfigKey::legacy_model("2b042")), None).is_empty(),
            "a demoted dedicated button must dispatch nothing over HID++"
        );
    }

    fn slot(page: u8, key: crate::binding::GridKey) -> ButtonId {
        ButtonId::Grid(crate::binding::GridSlot {
            page: KeypadPage::new(page).unwrap(),
            key,
        })
    }

    #[test]
    fn paging_buttons_seed_page_actions_only_with_more_than_one_page() {
        let left = ButtonId::Control(Cid::LEFT_PAGING);
        let right = ButtonId::Control(Cid::RIGHT_PAGING);
        let mut cfg = Config::default();
        let single =
            button_bindings_for(&cfg, Some(&ConfigKey::legacy_model("keypad")), None, None);
        assert!(!single.contains_key(&left) && !single.contains_key(&right));

        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.set_keypad_pages(KeypadPage::new(2).unwrap());
        });
        let paged = button_bindings_for(&cfg, Some(&ConfigKey::legacy_model("keypad")), None, None);
        assert_eq!(paged[&left], Binding::Single(Action::PreviousKeypadPage));
        assert_eq!(paged[&right], Binding::Single(Action::NextKeypadPage));
        assert!(
            !button_bindings_for(&cfg, Some(&ConfigKey::legacy_model("other")), None, None)
                .contains_key(&left)
        );

        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.bindings.insert(right, Binding::Single(Action::Copy));
        });
        let rebound =
            button_bindings_for(&cfg, Some(&ConfigKey::legacy_model("keypad")), None, None);
        assert_eq!(rebound[&right], Binding::Single(Action::Copy));
        assert_eq!(rebound[&left], Binding::Single(Action::PreviousKeypadPage));
    }

    #[test]
    fn a_page_resolves_onto_the_physical_keys() {
        use crate::binding::GridKey;
        let bindings = BTreeMap::from([
            (slot(1, GridKey::Middle), Binding::Single(Action::Copy)),
            (slot(2, GridKey::Middle), Binding::Single(Action::Paste)),
            (slot(2, GridKey::TopLeft), Binding::Single(Action::Undo)),
            (ButtonId::MiddleClick, Binding::Single(Action::Redo)),
        ]);

        let second = bindings_on_page(&bindings, KeypadPage::new(2).unwrap());
        assert_eq!(
            second,
            BTreeMap::from([
                (
                    ButtonId::grid(GridKey::Middle),
                    Binding::Single(Action::Paste)
                ),
                (
                    ButtonId::grid(GridKey::TopLeft),
                    Binding::Single(Action::Undo)
                ),
                (ButtonId::MiddleClick, Binding::Single(Action::Redo)),
            ])
        );
        let third = bindings_on_page(&bindings, KeypadPage::new(3).unwrap());
        assert_eq!(third.len(), 1);
    }

    #[test]
    fn shrinking_pages_drops_their_bindings() {
        use crate::binding::GridKey;
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.set_keypad_pages(KeypadPage::new(3).unwrap());
        });
        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device
                .bindings
                .insert(slot(1, GridKey::Middle), Binding::Single(Action::Copy));
        });
        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device
                .bindings
                .insert(slot(3, GridKey::Middle), Binding::Single(Action::Paste));
        });
        cfg.devices
            .get_mut("keypad")
            .unwrap()
            .per_app_bindings
            .insert(
                "app".into(),
                BTreeMap::from([(slot(3, GridKey::TopLeft), Action::Cut)]),
            );

        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.set_keypad_pages(KeypadPage::new(2).unwrap());
        });

        assert_eq!(
            cfg.device(&ConfigKey::legacy_model("keypad")).keypad_pages,
            KeypadPage::new(2).unwrap()
        );
        let device = &cfg.devices["keypad"];
        assert!(device.bindings.contains_key(&slot(1, GridKey::Middle)));
        assert!(!device.bindings.contains_key(&slot(3, GridKey::Middle)));
        assert!(device.per_app_bindings["app"].is_empty());
    }

    /// An app profile's key alone is enough, since shrinking drops it too.
    #[test]
    fn a_page_binds_keys_through_any_profile() {
        use crate::binding::GridKey;
        let page = |number| KeypadPage::new(number).unwrap();
        let mut cfg = Config::default();
        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.set_keypad_pages(page(3));
        });
        assert!(
            !cfg.device(&ConfigKey::legacy_model("keypad"))
                .keypad_page_has_settings(page(2))
        );
        assert!(
            !cfg.device(&ConfigKey::legacy_model("unknown"))
                .keypad_page_has_settings(page(1))
        );

        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device
                .bindings
                .insert(slot(2, GridKey::Middle), Binding::Single(Action::Copy));
        });
        cfg.edit_device(&ConfigKey::legacy_model("keypad"), |device| {
            device.set_per_app_binding(&"app".into(), slot(3, GridKey::TopLeft), Some(Action::Cut));
        });

        assert!(
            cfg.device(&ConfigKey::legacy_model("keypad"))
                .keypad_page_has_settings(page(2))
        );
        assert!(
            cfg.device(&ConfigKey::legacy_model("keypad"))
                .keypad_page_has_settings(page(3))
        );
        assert!(
            !cfg.device(&ConfigKey::legacy_model("keypad"))
                .keypad_page_has_settings(page(1))
        );
    }

    /// A page with no binding but a styled face or a live key still holds
    /// what the user set: removing it drops them, so it asks first.
    #[test]
    fn removing_live_or_styled_page_requires_confirmation() {
        use crate::binding::{GridKey, GridSlot};
        use crate::config::{KeyFaceStyle, LiveKey, LiveSource};
        let page = |number| KeypadPage::new(number).unwrap();
        let keypad = ConfigKey::legacy_model("keypad");
        let mut cfg = Config::default();
        cfg.edit_device(&keypad, |device| {
            device.set_keypad_pages(page(3));
            device.set_key_face_in_profile(
                slot(2, GridKey::Middle),
                None,
                Some(KeyFaceStyle {
                    label: Some("Build".into()),
                    ..KeyFaceStyle::default()
                }),
            );
            device.live_keys.insert(
                ButtonId::Grid(GridSlot {
                    page: page(3),
                    key: GridKey::TopLeft,
                }),
                LiveKey::new(LiveSource::Clock),
            );
        });

        assert!(
            cfg.device(&keypad).keypad_page_has_settings(page(2)),
            "a styled face"
        );
        assert!(
            cfg.device(&keypad).keypad_page_has_settings(page(3)),
            "a live key"
        );
        assert!(!cfg.device(&keypad).keypad_page_has_settings(page(1)));
    }

    /// A live key's slot runs its activation whatever it stores, the paging
    /// buttons are seeded only for a live key they can adjust, and a
    /// `live_keys` entry under a button that is not an LCD key is ignored.
    #[test]
    fn a_live_key_runs_its_activation_and_seeds_the_paging_buttons_to_adjust_it() {
        use crate::binding::{Cid, GridKey};
        use crate::config::{LiveKey, LiveSource};
        let keypad = ConfigKey::legacy_model("keypad");
        let mut cfg = Config::default();
        let middle = slot(1, GridKey::Middle);
        cfg.edit_device(&keypad, |device| {
            device
                .bindings
                .insert(middle, Binding::Single(Action::Copy));
            for button in [middle, ButtonId::Back] {
                device
                    .live_keys
                    .insert(button, LiveKey::new(LiveSource::Volume));
            }
        });
        let [left, right] = Cid::PAGING;

        let bindings = button_bindings_for(&cfg, Some(&keypad), None, None);

        assert_eq!(
            bindings[&middle],
            Binding::Single(Action::ActivateLiveKey(middle))
        );
        assert_ne!(
            bindings[&ButtonId::Back],
            Binding::Single(Action::ActivateLiveKey(ButtonId::Back))
        );
        assert_eq!(
            bindings[&ButtonId::Control(left)],
            Binding::Single(Action::PreviousKeypadPage)
        );
        assert_eq!(
            bindings[&ButtonId::Control(right)],
            Binding::Single(Action::NextKeypadPage)
        );

        cfg.edit_device(&keypad, |device| {
            device
                .live_keys
                .insert(middle, LiveKey::new(LiveSource::Clock));
        });
        let bindings = button_bindings_for(&cfg, Some(&keypad), None, None);
        assert_eq!(
            bindings[&middle],
            Binding::Single(Action::ActivateLiveKey(middle))
        );
        for paging in Cid::PAGING {
            assert_eq!(
                bindings.get(&ButtonId::Control(paging)),
                None,
                "nothing to adjust: {paging:?} stays native"
            );
        }
    }

    /// Removing a page drops the key faces styled on it with its bindings,
    /// in every app profile too, and a profile left with no face goes.
    #[test]
    fn shrinking_the_pages_drops_their_key_faces() {
        use crate::binding::GridKey;
        use crate::config::KeyFaceStyle;
        let page = |number| KeypadPage::new(number).unwrap();
        let keypad = ConfigKey::legacy_model("keypad");
        let mut cfg = Config::default();
        cfg.edit_device(&keypad, |device| device.set_keypad_pages(page(3)));
        let labelled = |label: &str| {
            Some(KeyFaceStyle {
                label: Some(label.into()),
                ..KeyFaceStyle::default()
            })
        };
        cfg.edit_device(&keypad, |device| {
            for (page, label) in [(1, "kept"), (3, "dropped")] {
                let slot = slot(page, GridKey::TopLeft);
                device.set_key_face_in_profile(slot, None, labelled(label));
            }
        });
        let app_face = |app, page, label| {
            Some(KeyFaceStyle {
                image: Some(format!("/pictures/{label}.png").into()),
                ..labelled(label).unwrap()
            })
            .map(|style| (app, slot(page, GridKey::TopLeft), style))
        };
        for (app, button, style) in [
            app_face("com.example.kept", 1, "app-kept"),
            app_face("com.example.kept", 3, "app-dropped"),
            app_face("com.example.gone", 3, "gone"),
        ]
        .into_iter()
        .flatten()
        {
            cfg.edit_device(&keypad, |device| {
                device.set_key_face_in_profile(button, Some(&app.into()), Some(style));
            });
        }
        assert!(cfg.device(&keypad).keypad_page_has_settings(page(3)));
        assert_eq!(cfg.key_picture_paths().len(), 3);

        cfg.edit_device(&keypad, |device| device.set_keypad_pages(page(2)));

        assert!(
            cfg.device(&keypad)
                .key_faces
                .contains_key(&slot(1, GridKey::TopLeft))
        );
        assert!(
            !cfg.device(&keypad)
                .key_faces
                .contains_key(&slot(3, GridKey::TopLeft))
        );
        assert_eq!(
            cfg.device(&keypad).app_profiles().collect::<Vec<_>>(),
            [&"com.example.kept".into()]
        );
        assert_eq!(
            cfg.key_picture_paths(),
            [std::path::PathBuf::from("/pictures/app-kept.png")].into()
        );
    }

    #[test]
    fn gaming_presses_follow_the_cluster_mode() {
        use crate::binding::{GKey, ModeKey};
        let g2 = ButtonId::g_key(GKey::G2);
        let m3 = ButtonId::ModeKey(ModeKey::M3);
        let mr = ButtonId::ModeKey(ModeKey::MacroRecord);
        let on = |profile| {
            GamingPress::Dispatch(ButtonId::GKey(GKeySlot {
                profile,
                key: GKey::G2,
            }))
        };
        assert_eq!(
            gaming_press(g2, GamingKeyMode::Profiles, GKeyProfile::M3),
            on(GKeyProfile::M3)
        );
        assert_eq!(
            gaming_press(m3, GamingKeyMode::Profiles, GKeyProfile::M1),
            GamingPress::SelectProfile(GKeyProfile::M3)
        );
        assert_eq!(
            gaming_press(mr, GamingKeyMode::Profiles, GKeyProfile::M1),
            GamingPress::Dispatch(mr)
        );
        assert_eq!(
            gaming_press(g2, GamingKeyMode::NineButtons, GKeyProfile::M2),
            on(GKeyProfile::M1)
        );
        assert_eq!(
            gaming_press(m3, GamingKeyMode::NineButtons, GKeyProfile::M1),
            GamingPress::Dispatch(m3)
        );
        assert_eq!(
            gaming_press(ButtonId::Back, GamingKeyMode::Profiles, GKeyProfile::M2),
            GamingPress::Dispatch(ButtonId::Back)
        );
    }
}
