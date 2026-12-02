//! The G913 / G915 and G815 renders' keys and the gaming cluster on them.

use super::*;
use crate::state::GamingKeys;
use openlogi_core::binding::{GKey, GKeySlot, ModeKey};

fn g913_asset(depot: &str, display_name: &str) -> ResolvedAsset {
    ResolvedAsset {
        depot: depot.to_string(),
        display_name: display_name.to_string(),
        kind: Some(DeviceKind::Keyboard),
        image_path: PathBuf::from("/tmp/g913.png"),
        hero_image_path: None,
        glow: None,
        metadata: Metadata { images: Vec::new() },
        png_width: 3600,
        png_height: 1125,
        side_view: None,
    }
}

/// The G815's render, under either depot its model ID is listed in.
fn g815_asset(depot: &str) -> ResolvedAsset {
    ResolvedAsset {
        image_path: PathBuf::from("/tmp/g815.png"),
        png_height: 1374,
        ..g913_asset(depot, "G815")
    }
}

fn run_by_openlogi(mode: GamingKeyMode) -> GamingKeys {
    GamingKeys {
        m_keys: true,
        macro_record: true,
        software_control: true,
        mode,
    }
}

fn targets(asset: &ResolvedAsset, gaming: Option<GamingKeys>) -> Vec<KeyTarget> {
    key_surface(Some(asset), None, gaming)
        .slots()
        .into_iter()
        .map(|slot| slot.target)
        .collect()
}

fn g_key(key: GKey) -> KeyTarget {
    KeyTarget::GKey(GKeySlot {
        profile: GKeyProfile::M1,
        key,
    })
}

#[test]
fn a_render_shows_its_f_row_and_the_gaming_cluster_only_once_taken_over() {
    for asset in [g913_asset("g913", "G913"), g815_asset("g815")] {
        shows_its_f_row_and_the_gaming_cluster_only_once_taken_over(&asset);
    }
}

fn shows_its_f_row_and_the_gaming_cluster_only_once_taken_over(asset: &ResolvedAsset) {
    let targets = |gaming| targets(asset, gaming);
    let f_row: Vec<KeyTarget> = FunctionKey::ALL[..13]
        .iter()
        .map(|key| {
            KeyTarget::FunctionKey(openlogi_core::config::KeyTrigger {
                keycode: key.keycode(),
                modifiers: openlogi_core::config::KeyModifiers::default(),
            })
        })
        .collect();
    assert_eq!(targets(None), f_row, "Esc and F1–F12, measured");
    let onboard = GamingKeys {
        software_control: false,
        ..run_by_openlogi(GamingKeyMode::Profiles)
    };
    assert_eq!(
        targets(Some(onboard)),
        f_row,
        "the onboard actions own G1–G5 until the user hands them over"
    );

    let profiles = targets(Some(run_by_openlogi(GamingKeyMode::Profiles)));
    let cluster: Vec<_> = [
        KeyTarget::ModeKey(ModeKey::M1),
        KeyTarget::ModeKey(ModeKey::M2),
        KeyTarget::ModeKey(ModeKey::M3),
    ]
    .into_iter()
    .chain(GKey::ALL.map(g_key))
    .collect();
    assert_eq!(profiles[13..], cluster, "MR keeps recording macros");

    let nine = targets(Some(run_by_openlogi(GamingKeyMode::NineButtons)));
    assert!(nine.contains(&KeyTarget::ModeKey(ModeKey::MacroRecord)));
    assert_eq!(nine.len(), 13 + 9);
}

/// The depots mark G1–G5 and light Esc and F1–F12 as zones on the render
/// they ship, so the keys land on those centres; M1–M3 and MR are measured.
#[test]
fn the_g815_keys_sit_where_its_depot_draws_them() {
    let gaming = Some(run_by_openlogi(GamingKeyMode::NineButtons));
    for depot in ["g815", "g813"] {
        let centres: Vec<(f32, f32)> = key_surface(Some(&g815_asset(depot)), None, gaming)
            .slots()
            .iter()
            .map(|slot| {
                (
                    (slot.point.x_frac * 3600.).round(),
                    (slot.point.y_frac * 1374.).round(),
                )
            })
            .collect();
        let f_row = [
            326., 566., 710., 854., 999., 1239., 1384., 1528., 1672., 1913., 2058., 2203., 2346.,
        ];
        let m_keys = [577., 714., 850., 987.];
        let g_keys = [708., 853., 996., 1140., 1283.];
        let expected: Vec<(f32, f32)> = f_row
            .map(|x| (x, 523.))
            .into_iter()
            .chain(m_keys.map(|x| (x, 348.)))
            .chain(g_keys.map(|y| (145., y)))
            .collect();
        assert_eq!(centres, expected, "{depot}");
    }
}

#[test]
fn only_the_g913_and_g815_renders_are_measured() {
    let gaming = Some(run_by_openlogi(GamingKeyMode::Profiles));
    for (depot, name) in [("g915", "G915"), ("g915_lightspeed", "G915")] {
        let g915 = g913_asset(depot, name);
        assert!(
            key_surface(Some(&g915), None, gaming)
                .slots()
                .iter()
                .any(|slot| matches!(slot.target, KeyTarget::GKey(_))),
            "a G915 ({depot}) shows the same render"
        );
    }
    // The G915 X places its keys from its own depot.
    let g915_x = g913_asset("g915_x_ls", "G915 X LS");
    assert!(
        !key_surface(Some(&g915_x), None, gaming)
            .slots()
            .iter()
            .any(|slot| matches!(slot.target, KeyTarget::GKey(_)))
    );
}

#[test]
fn g_key_cards_sit_beside_the_board_and_the_top_rows_above_it() {
    for asset in [g913_asset("g913", "G913"), g815_asset("g815")] {
        g_key_cards_sit_beside_the_board(&asset);
    }
}

/// The size the board draws `asset`'s render at.
#[expect(
    clippy::cast_precision_loss,
    reason = "render dimensions are a few thousand pixels at most"
)]
fn drawn_size(asset: &ResolvedAsset) -> (f32, f32) {
    let (w, h) = (asset.png_width as f32, asset.png_height as f32);
    (KEYBOARD_W, KEYBOARD_W * h / w)
}

fn g_key_cards_sit_beside_the_board(asset: &ResolvedAsset) {
    let slots = key_surface(
        Some(asset),
        None,
        Some(run_by_openlogi(GamingKeyMode::NineButtons)),
    )
    .slots();
    let markers: Vec<(f32, f32)> = slots
        .iter()
        .map(|slot| (slot.point.x_frac, slot.point.y_frac))
        .collect();
    let (img_w, img_h) = drawn_size(asset);
    let layout = callout_layout(&markers, img_w, img_h);
    for (slot, card) in slots.iter().zip(&layout.cards) {
        let beside = card.top >= CALLOUT_BAND_H;
        assert_eq!(
            beside,
            matches!(slot.target, KeyTarget::GKey(_)),
            "{}: {card:?}",
            slot.legend
        );
    }
    assert!(
        layout.image_left > 0.,
        "the G-key column gets a band on the left"
    );
}

/// M1–M3 and MR sit right above F1–F4. Their cards read as one row of their
/// own — one lane, in key order — and the F-keys under them take the other
/// lane, so neither row's cards interleave with the other's.
#[test]
fn the_m_key_row_takes_a_lane_of_its_own_above_the_f_keys() {
    for asset in [g913_asset("g913", "G913"), g815_asset("g815")] {
        for mode in [GamingKeyMode::Profiles, GamingKeyMode::NineButtons] {
            m_key_row_takes_a_lane_of_its_own(&asset, mode);
        }
    }
}

fn m_key_row_takes_a_lane_of_its_own(asset: &ResolvedAsset, mode: GamingKeyMode) {
    let slots = key_surface(Some(asset), None, Some(run_by_openlogi(mode))).slots();
    let markers: Vec<(f32, f32)> = slots
        .iter()
        .map(|slot| (slot.point.x_frac, slot.point.y_frac))
        .collect();
    let (img_w, img_h) = drawn_size(asset);
    let layout = callout_layout(&markers, img_w, img_h);
    let card = |target: &KeyTarget| {
        let index = slots
            .iter()
            .position(|slot| slot.target == *target)
            .expect("the key shows");
        layout.cards[index]
    };
    let m_row: Vec<CardRect> = ModeKey::ALL
        .iter()
        .filter(|key| mode == GamingKeyMode::NineButtons || key.profile().is_some())
        .map(|key| card(&KeyTarget::ModeKey(*key)))
        .collect();
    assert!(
        m_row.iter().all(|card| card.top == KEY_CALLOUT_TOP_UPPER),
        "M1–M3 and MR share the upper lane: {m_row:?}"
    );
    assert!(
        m_row.windows(2).all(|pair| pair[0].left < pair[1].left),
        "in key order: {m_row:?}"
    );
    // F1–F4 sit under M1–M3 and MR; profile mode shows no MR over F4.
    for f_key in &FunctionKey::ALL[1..=m_row.len()] {
        let target = KeyTarget::FunctionKey(openlogi_core::config::KeyTrigger {
            keycode: f_key.keycode(),
            modifiers: openlogi_core::config::KeyModifiers::default(),
        });
        assert_eq!(
            card(&target).top,
            KEY_CALLOUT_TOP_LOWER,
            "{} sits under the M keys",
            f_key.label()
        );
    }
    assert_clean_callouts(&layout);
}

#[test]
fn the_edited_profile_moves_the_g_keys_and_m_keys_switch_it() {
    let asset = g913_asset("g913", "G913");
    let layouts = key_surface(
        Some(&asset),
        None,
        Some(run_by_openlogi(GamingKeyMode::Profiles)),
    )
    .slots();
    let slots = key_slots_from_layouts(
        layouts,
        None,
        KeyEditScope {
            page: KeypadPage::FIRST,
            g_profile: GKeyProfile::M2,
            gaming_mode: GamingKeyMode::Profiles,
        },
    );
    let g1 = slots
        .iter()
        .find(|slot| matches!(slot.target, KeyTarget::GKey(_)))
        .expect("G1 shows");
    assert_eq!(
        g1.target,
        KeyTarget::GKey(GKeySlot {
            profile: GKeyProfile::M2,
            key: GKey::G1,
        })
    );
    assert_eq!(g1.label.as_ref(), "G1 (M2)");
    let profile_cards: Vec<(ModeKey, bool)> = slots
        .iter()
        .filter_map(|slot| match slot.target {
            KeyTarget::ModeKey(key) => Some((key, slot.bound)),
            _ => None,
        })
        .collect();
    assert_eq!(
        profile_cards,
        [
            (ModeKey::M1, false),
            (ModeKey::M2, true),
            (ModeKey::M3, false)
        ],
        "the profile being edited reads as the active one"
    );
}

#[test]
fn nine_button_mode_edits_the_m1_g_keys_whatever_profile_was_last_edited() {
    let asset = g913_asset("g913", "G913");
    let layouts = key_surface(
        Some(&asset),
        None,
        Some(run_by_openlogi(GamingKeyMode::NineButtons)),
    )
    .slots();
    let slots = key_slots_from_layouts(
        layouts,
        None,
        KeyEditScope {
            page: KeypadPage::FIRST,
            g_profile: GKeyProfile::M3,
            gaming_mode: GamingKeyMode::NineButtons,
        },
    );
    let g_keys: Vec<_> = slots
        .iter()
        .filter_map(|slot| match slot.target {
            KeyTarget::GKey(slot) => Some(slot.profile),
            _ => None,
        })
        .collect();
    assert_eq!(g_keys, [GKeyProfile::M1; 5], "presses run the M1 slots");
}

#[gpui::test]
fn the_profile_picker_wins_over_a_selected_m_key_card(cx: &mut gpui::TestAppContext) {
    use crate::services::assets::AssetResolver;
    use crate::state::Sources;

    let asset = g913_asset("g913", "G913");
    let gaming = Some(run_by_openlogi(GamingKeyMode::Profiles));
    let layouts = || key_surface(Some(&asset), None, gaming).slots();
    let m2_card = layouts()
        .iter()
        .position(|slot| slot.target == KeyTarget::ModeKey(ModeKey::M2))
        .expect("M2 shows");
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
        let view = cx.new(FunctionRowView::new);
        view.update(cx, |view, cx| {
            view.select_key(Some(m2_card), cx);
            view.edited_slots(layouts(), None, gaming);
            assert_eq!(view.g_profile, GKeyProfile::M2, "the card selects M2");

            view.set_g_profile(GKeyProfile::M3, cx);
            view.edited_slots(layouts(), None, gaming);
            assert_eq!(view.g_profile, GKeyProfile::M3, "the picker's choice stays");
            assert_eq!(view.selected_key, None, "the M2 card is deselected");
        });
    });
}

/// A G915 the desktop knows, with G-keys and M keys, saving to `path`.
fn g915_state(path: &std::path::Path) -> AppState {
    use crate::services::assets::AssetResolver;
    use crate::state::{ConfigPersistence, Sources};
    use openlogi_core::config::ConfigFile;

    let (config, file) = ConfigFile::load_from_path(path).unwrap();
    let resolver = AssetResolver::new();
    let (commands, _) = tokio::sync::mpsc::unbounded_channel();
    let mut inventory = crate::state::tests::direct_inventory([0x4f, 0x4c, 0x44, 0x07]);
    inventory.paired[0].kind = DeviceKind::Keyboard;
    inventory.paired[0].capabilities = Some(openlogi_core::device::Capabilities {
        g_keys: true,
        m_keys: true,
        macro_record: true,
        ..Default::default()
    });
    AppState::new(Sources {
        inventories: &[inventory],
        persistence: ConfigPersistence::UserFile(file),
        ..Sources::in_memory(config, &resolver, commands)
    })
}

#[test]
fn a_named_profile_labels_its_m_key_card_and_a_blank_name_clears_it() {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(openlogi_core::paths::CONFIG_FILE);
    let mut state = g915_state(&path);
    let _ = state.commit_g_key_owner(openlogi_core::config::GKeyOwner::OpenLogi);
    let gaming = state.current_gaming_keys();
    let card = |state: &AppState| {
        let layouts = key_surface(Some(&g913_asset("g915", "G915")), None, gaming).slots();
        key_slots_from_layouts(
            layouts,
            Some(state),
            KeyEditScope {
                page: KeypadPage::FIRST,
                g_profile: GKeyProfile::M1,
                gaming_mode: GamingKeyMode::Profiles,
            },
        )
        .into_iter()
        .find(|slot| slot.target == KeyTarget::ModeKey(ModeKey::M2))
        .expect("M2 shows")
        .binding
    };
    assert_eq!(card(&state).as_ref(), "G1-G5 profile M2");

    let _ = state.commit_g_key_profile_name(GKeyProfile::M2, "  Work ");
    assert_eq!(card(&state).as_ref(), "Work");
    let saved = openlogi_core::config::Config::load_from_path(&path).unwrap();
    let key = "unit:4f4c4407";
    assert_eq!(saved.g_key_profile_name(key, GKeyProfile::M2), Some("Work"));

    let _ = state.commit_g_key_profile_name(GKeyProfile::M2, "   ");
    assert_eq!(card(&state).as_ref(), "G1-G5 profile M2");
    let saved = openlogi_core::config::Config::load_from_path(&path).unwrap();
    assert_eq!(saved.g_key_profile_name(key, GKeyProfile::M2), None);
}

#[gpui::test]
fn a_mode_change_drops_the_selection_and_its_draft(cx: &mut gpui::TestAppContext) {
    use crate::services::assets::AssetResolver;
    use crate::state::Sources;

    let asset = g913_asset("g913", "G913");
    let profiles = Some(run_by_openlogi(GamingKeyMode::Profiles));
    let nine = Some(run_by_openlogi(GamingKeyMode::NineButtons));
    let g1 = key_surface(Some(&asset), None, profiles)
        .slots()
        .iter()
        .position(|slot| matches!(slot.target, KeyTarget::GKey(_)))
        .expect("G1 shows");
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
        let view = cx.new(FunctionRowView::new);
        view.update(cx, |view, cx| {
            view.edited_slots(
                key_surface(Some(&asset), None, profiles).slots(),
                None,
                profiles,
            );
            view.select_key(Some(g1), cx);
            view.open_editor(PowerUserKind::TypeText, cx);

            view.edited_slots(key_surface(Some(&asset), None, nine).slots(), None, nine);
            assert_eq!(view.selected_key, None, "the index no longer names G1");
            assert_eq!(
                view.active_editor_kind(),
                None,
                "the draft can't save to MR"
            );
        });
    });
}
