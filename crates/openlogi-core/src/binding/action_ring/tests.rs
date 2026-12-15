use super::*;

fn ring_action(action: Action) -> RingAction {
    RingAction::new(action).expect("a valid ring action")
}

fn layout_of(actions: impl IntoIterator<Item = Action>) -> ActionRingLayout {
    ActionRingLayout {
        items: actions
            .into_iter()
            .map(|action| ActionRingItem::new(ring_action(action)))
            .collect(),
    }
}

#[test]
fn default_layout_holds_eight_actions() {
    let layout = ActionRingLayout::default();
    assert_eq!(layout.items.len(), 8);
    assert_eq!(layout.items[0].action(), Some(&Action::Cut));
}

#[test]
fn each_item_owns_the_sector_around_its_own_direction() {
    for count in 1..=MAX_RING_ITEMS {
        let spokes = RingSpokes::new(count);
        for index in 0..count {
            let (x, y) = spokes.unit_offset(index);
            assert_eq!(spokes.toward(x, y), Some(index), "{index} of {count}");
        }
    }
    assert_eq!(RingSpokes::new(0).toward(1.0, 0.0), None);
}

#[test]
fn the_first_item_sits_at_twelve_and_the_rest_follow_clockwise() {
    let spokes = RingSpokes::new(4);
    let near = |(x, y): (f32, f32), (ex, ey): (f32, f32)| {
        assert!((x - ex).abs() < 1e-5 && (y - ey).abs() < 1e-5, "{x},{y}");
    };
    near(spokes.unit_offset(0), (0.0, -1.0));
    near(spokes.unit_offset(1), (1.0, 0.0));
    near(spokes.unit_offset(2), (0.0, 1.0));
    near(spokes.unit_offset(3), (-1.0, 0.0));
    // Sector edges fall halfway: 44° from twelve is still the top item.
    let at = |degrees: f32| {
        let radians = degrees.to_radians();
        spokes.toward(radians.sin(), -radians.cos())
    };
    assert_eq!(at(44.0), Some(0));
    assert_eq!(at(46.0), Some(1));
    assert_eq!(at(-44.0), Some(0));
    assert_eq!(at(-46.0), Some(3));
}

#[test]
fn a_crowded_ring_grows_its_radius() {
    let few = RingSpokes::new(4).radius_for(76.0, 44.0, 8.0);
    let many = RingSpokes::new(16).radius_for(76.0, 44.0, 8.0);
    assert!((few - 76.0).abs() < f32::EPSILON);
    assert!(many > 76.0);
}

#[test]
fn ring_size_is_a_snake_case_key_that_defaults_to_medium() {
    let config: ActionRingConfig =
        toml::from_str("size = \"large\"").expect("could not parse ring size");
    assert_eq!(config.size, ActionRingSize::Large);
    let config: ActionRingConfig = toml::from_str("").expect("could not parse empty ring");
    assert_eq!(config.size, ActionRingSize::Medium);
}

#[test]
fn invalid_ring_actions_are_rejected() {
    assert_eq!(
        RingAction::new(Action::None),
        Err(RingActionError::EmptyAction)
    );
    assert_eq!(
        RingAction::new(Action::ShowActionsRing),
        Err(RingActionError::RecursiveTrigger)
    );
    assert_eq!(
        RingAction::new(Action::ShowNamedActionsRing("Browser".into())),
        Err(RingActionError::RecursiveTrigger)
    );
}

#[test]
fn a_schema_12_layout_loads_its_slots_in_clockwise_order() {
    let layout: ActionRingLayout = toml::from_str(
        r#"
        [slots]
        Left = { action = "Undo" }
        Top = { action = "Copy", label = "Copy Invoice" }
        Bottom = { action = { CustomShortcut = "Cmd+Shift+P" }, icon = "Keyboard" }
        "#,
    )
    .expect("could not read a v12 layout");
    let actions: Vec<_> = layout
        .items
        .iter()
        .filter_map(ActionRingItem::action)
        .collect();
    assert_eq!(actions.len(), 3);
    assert_eq!(actions[0], &Action::Copy);
    assert!(matches!(actions[1], Action::CustomShortcut(_)));
    assert_eq!(actions[2], &Action::Undo);
    assert_eq!(layout.items[0].custom_label(), Some("Copy Invoice"));
    assert_eq!(
        layout.items[1].custom_icon(),
        Some(ActionRingIcon::Keyboard)
    );

    // It saves in the new shape and reads back the same.
    let encoded = toml::to_string(&layout).expect("could not write the layout");
    assert!(!encoded.contains("slots"), "{encoded}");
    let decoded: ActionRingLayout = toml::from_str(&encoded).expect("could not read it back");
    assert_eq!(decoded, layout);
}

#[test]
fn folders_and_pictures_roundtrip() {
    let mut layout = layout_of([Action::Copy]);
    let folder = layout
        .push(&[], ActionRingItem::folder("Browser".into()))
        .expect("room for a folder");
    assert_eq!(folder, vec![1]);
    let inner = layout
        .push(&folder, ActionRingItem::new(ring_action(Action::NewTab)))
        .expect("room inside the folder");
    assert_eq!(inner, vec![1, 0]);
    layout.set_image(&inner, Some("C:/icons/tab.png".into()));
    layout.set_label(&inner, Some("Tab".into()));

    let encoded = toml::to_string(&layout).expect("could not write the layout");
    let decoded: ActionRingLayout = toml::from_str(&encoded).expect("could not read it back");
    assert_eq!(decoded, layout);
    let item = decoded.item(&inner).expect("the nested item");
    assert_eq!(item.action(), Some(&Action::NewTab));
    assert_eq!(item.custom_image(), Some("C:/icons/tab.png"));
    assert!(decoded.item(&folder).is_some_and(ActionRingItem::is_folder));
    assert_eq!(
        decoded.item(&folder).map(ActionRingItem::icon),
        Some(ActionRingIcon::Folder)
    );
}

#[test]
fn an_item_is_an_action_or_a_folder_never_both_or_neither() {
    let neither = toml::from_str::<ActionRingItem>("label = \"x\"");
    assert!(
        neither
            .expect_err("an item with nothing to do")
            .to_string()
            .contains(&ActionRingItemError::Empty.to_string())
    );
    let both = toml::from_str::<ActionRingItem>("action = \"Copy\"\nfolder = []");
    assert!(
        both.expect_err("an item with two jobs")
            .to_string()
            .contains(&ActionRingItemError::Ambiguous.to_string())
    );
}

#[test]
fn recursive_action_fails_deserialization() {
    let error = match toml::from_str::<ActionRingItem>("action = \"ShowActionsRing\"") {
        Ok(item) => panic!("a ring item must not open a ring, got {item:?}"),
        Err(error) => error,
    };
    assert!(
        error
            .to_string()
            .contains(&RingActionError::RecursiveTrigger.to_string()),
        "expected the recursion guard to reject the item, got: {error}"
    );
}

#[test]
fn a_level_stops_taking_items_at_its_limit_and_folders_at_the_depth_limit() {
    let mut layout = ActionRingLayout::empty();
    for _ in 0..MAX_RING_ITEMS {
        assert!(
            layout
                .push(&[], ActionRingItem::new(ring_action(Action::Copy)))
                .is_some()
        );
    }
    assert_eq!(
        layout.push(&[], ActionRingItem::new(ring_action(Action::Copy))),
        None
    );

    let mut layout = ActionRingLayout::empty();
    let one = layout
        .push(&[], ActionRingItem::folder("1".into()))
        .expect("a top-level folder");
    let two = layout
        .push(&one, ActionRingItem::folder("2".into()))
        .expect("a folder in a folder");
    assert_eq!(layout.push(&two, ActionRingItem::folder("3".into())), None);
    assert!(
        layout
            .push(&two, ActionRingItem::new(ring_action(Action::Copy)))
            .is_some()
    );
}

#[test]
fn items_move_within_their_level_and_removal_takes_the_contents() {
    let mut layout = layout_of([Action::Cut, Action::Copy, Action::Paste]);
    assert_eq!(layout.shift(&[0], true), Some(vec![1]));
    assert_eq!(layout.items[1].action(), Some(&Action::Cut));
    assert_eq!(layout.shift(&[2], true), None);
    assert_eq!(layout.shift(&[0], false), None);
    assert_eq!(layout.shift(&[2], false), Some(vec![1]));
    assert_eq!(layout.items[1].action(), Some(&Action::Paste));

    let folder = layout
        .push(&[], ActionRingItem::folder("f".into()))
        .expect("a folder");
    layout.push(&folder, ActionRingItem::new(ring_action(Action::Undo)));
    assert!(layout.remove(&folder).is_some_and(|item| item.is_folder()));
    assert_eq!(layout.items.len(), 3);
    assert_eq!(layout.remove(&[7]), None);
}

#[test]
fn a_dragged_item_lands_where_it_is_dropped_and_the_rest_close_up() {
    let actions = |layout: &ActionRingLayout| {
        layout
            .items
            .iter()
            .map(|item| item.action().cloned())
            .collect::<Vec<_>>()
    };
    let mut layout = layout_of([Action::Cut, Action::Copy, Action::Paste, Action::Undo]);
    assert_eq!(layout.move_to(&[0], 2), Some(vec![2]));
    assert_eq!(
        actions(&layout),
        [Action::Copy, Action::Paste, Action::Cut, Action::Undo].map(Some)
    );
    assert_eq!(layout.move_to(&[3], 0), Some(vec![0]));
    assert_eq!(
        actions(&layout),
        [Action::Undo, Action::Copy, Action::Paste, Action::Cut].map(Some)
    );
    // Past the end moves it last; a missing item moves nothing.
    assert_eq!(layout.move_to(&[0], 99), Some(vec![3]));
    assert_eq!(layout.move_to(&[4], 0), None);
    assert_eq!(layout.move_to(&[], 0), None);

    let folder = layout
        .push(&[], ActionRingItem::folder("f".into()))
        .expect("a folder");
    let mut first = folder.clone();
    first.push(0);
    layout.push(&folder, ActionRingItem::new(ring_action(Action::Redo)));
    layout.push(&folder, ActionRingItem::new(ring_action(Action::Cut)));
    let mut moved = folder.clone();
    moved.push(1);
    assert_eq!(layout.move_to(&first, 1), Some(moved));
    assert_eq!(
        layout.item(&first).and_then(ActionRingItem::action),
        Some(&Action::Cut)
    );
}

#[test]
fn every_size_widens_to_fit_a_full_ring_and_keeps_a_sparse_one() {
    for size in ActionRingSize::ALL {
        let metrics = size.metrics();
        assert_eq!(metrics.for_items(3), metrics);
        assert!(metrics.for_items(crate::binding::MAX_RING_ITEMS).radius > metrics.radius);
    }
    assert!(ActionRingSize::Small.metrics().radius < ActionRingSize::Large.metrics().radius);
}

#[test]
fn replacing_an_action_keeps_the_items_name_and_icon() {
    let mut layout = layout_of([Action::Copy]);
    layout.set_label(&[0], Some("Copy Invoice".into()));
    layout.set_icon(&[0], Some(ActionRingIcon::Star));
    layout.set_action(&[0], ring_action(Action::Paste));
    assert_eq!(layout.items[0].action(), Some(&Action::Paste));
    assert_eq!(layout.items[0].custom_label(), Some("Copy Invoice"));
    assert_eq!(layout.items[0].custom_icon(), Some(ActionRingIcon::Star));
}

#[test]
fn unlabelled_items_serialize_without_optional_keys() {
    let encoded = toml::to_string(&ActionRingLayout::default()).expect("could not write");
    for key in ["label", "icon", "image", "folder"] {
        assert!(!encoded.contains(key), "{key} in {encoded}");
    }
}

#[test]
fn named_rings_resolve_their_own_layouts() {
    let mut config = ActionRingConfig::default();
    let mut browser = NamedActionRing::empty();
    browser.default = layout_of([Action::NewTab]);
    browser
        .per_app
        .insert("com.apple.Safari".into(), layout_of([Action::CloseTab]));
    config.rings.insert("Browser".into(), browser);

    let aliases = AppAliases::default();
    assert_eq!(
        config.effective_ring_layout(Some("Browser"), &aliases, Some("other")),
        Some(layout_of([Action::NewTab]))
    );
    assert_eq!(
        config.effective_ring_layout(Some("Browser"), &aliases, Some("com.apple.Safari")),
        Some(layout_of([Action::CloseTab]))
    );
    assert_eq!(
        config.effective_ring_layout(Some("Missing"), &aliases, None),
        None
    );
    assert_eq!(
        config.effective_ring_layout(None, &aliases, None),
        Some(ActionRingLayout::default())
    );
    assert_eq!(
        config.ring_profile_layout(Some("Missing"), None),
        ActionRingLayout::empty()
    );

    let encoded = toml::to_string(&config).expect("could not write the config");
    let decoded: ActionRingConfig = toml::from_str(&encoded).expect("could not read it back");
    assert_eq!(decoded, config);
}

#[test]
fn an_empty_named_ring_stays_empty_across_a_save() {
    let mut config = ActionRingConfig::default();
    config
        .rings
        .insert("Empty".into(), NamedActionRing::empty());
    let encoded = toml::to_string(&config).expect("could not write the config");
    let decoded: ActionRingConfig = toml::from_str(&encoded).expect("could not read it back");
    assert_eq!(decoded.rings["Empty"].default, ActionRingLayout::empty());
}

#[test]
fn app_layout_replaces_the_default_layout() {
    let mut config = ActionRingConfig::default();
    let safari = layout_of([Action::NewTab]);
    config
        .per_app
        .insert("com.apple.Safari".to_string(), safari.clone());

    let aliases = AppAliases::default();
    assert_eq!(
        config.effective_layout(&aliases, Some("com.apple.Safari")),
        safari
    );
    assert_eq!(
        config.effective_layout(&aliases, Some("other")),
        config.default
    );
    assert_eq!(
        config.profile_for(&aliases, "com.apple.Safari"),
        Some("com.apple.Safari")
    );
    assert_eq!(config.profile_for(&aliases, "other"), None);
}

#[test]
fn a_ring_layout_keyed_by_executable_survives_a_versioned_install_path() {
    let mut config = ActionRingConfig::default();
    let sharex = layout_of([Action::Copy]);
    config
        .per_app
        .insert("exe:sharex.exe".to_string(), sharex.clone());

    let aliases = AppAliases::default();
    assert_eq!(
        config.effective_layout(
            &aliases,
            Some(r"c:\program files\windowsapps\sharex_17.1_x64\sharex.exe")
        ),
        sharex
    );
    assert_eq!(
        config.effective_layout(&aliases, Some("com.getsharex.exe")),
        config.default,
        "a bundle id is never reinterpreted as an executable"
    );
}

#[test]
fn an_editor_sees_only_the_layout_saved_under_its_key() {
    #[derive(Deserialize)]
    struct Apps {
        apps: AppAliases,
    }
    let Apps { apps } = toml::from_str(concat!(
        "[apps.sharex]\n",
        "macos = \"sharex-id\"\nlinux = \"sharex-id\"\nwindows = \"sharex-id\"\n",
    ))
    .expect("alias table");
    let (copy, paste) = (layout_of([Action::Copy]), layout_of([Action::Paste]));
    let mut config = ActionRingConfig::default();
    config
        .per_app
        .insert("exe:sharex.exe".to_string(), copy.clone());
    config
        .per_app
        .insert("app:sharex".to_string(), paste.clone());
    let path = r"c:\tools\sharex.exe";

    assert_eq!(config.effective_layout(&apps, Some(path)), copy);
    assert_eq!(config.effective_layout(&apps, Some("sharex-id")), paste);
    assert_eq!(config.profile_layout(Some(path)), config.default);
    assert_eq!(config.profile_layout(Some("sharex-id")), config.default);
    assert_eq!(config.profile_layout(Some("exe:sharex.exe")), copy);
    assert_eq!(config.profile_layout(Some("app:sharex")), paste);
    assert_eq!(config.profile_layout(None), config.default);
}
