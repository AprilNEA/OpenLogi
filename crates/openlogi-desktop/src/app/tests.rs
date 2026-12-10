use super::home::{ConnectionGlyph, connection_glyph, ordered_device_indices};
use super::{DetailTab, DeviceKind, DeviceRecord};
use crate::services::assets::{AssetResolver, ResolvedAsset};
use crate::state::{Link, Presence};
use crate::ui::battery::battery_charging_no_reading;
use openlogi_core::device::DeviceInventory;
use openlogi_core::device::{
    BatteryInfo, BatteryLevel, BatteryStatus, Capabilities, DeviceModelInfo, DeviceTransports,
    LightCapabilities, LightValueRange, LightValueUnit,
};
use openlogi_core::hid::{DeviceRoute, ReceiverBrand};

#[gpui::test]
fn config_error_folder_button_opens_from_the_active_window(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, Modifiers};
    use gpui_kit::component::Root;

    use super::{AppView, menu};
    use crate::services::{assets::AssetResolver, i18n::LOCALE_LOCK};
    use crate::state::{AppState, ConfigPersistence, Sources};

    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let state = cx.new(|_| {
            AppState::new(Sources {
                persistence: ConfigPersistence::ReadOnly("invalid config".into()),
                ..Sources::in_memory(
                    openlogi_core::config::Config::ephemeral(),
                    &resolver,
                    commands,
                )
            })
        });
        AppState::set_global(state, cx);
        menu::install(cx);
    });
    let (_, visual) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        Root::new(view, window, cx)
    });
    visual.update(|window, cx| {
        window.activate_window();
        window.draw(cx).clear(cx);
        assert_eq!(cx.active_window(), Some(window.window_handle()));
    });
    let button = visual.debug_bounds("open-config-folder").unwrap();
    assert_eq!(visual.opened_url(), None);

    visual.simulate_click(button.center(), Modifiers::default());

    let path = openlogi_core::paths::config_dir().unwrap();
    let expected_url = menu::file_url(&path).unwrap();
    assert_eq!(
        visual.opened_url(),
        Some(expected_url),
        "the config-error button must open the folder while its window handles the click"
    );
}

#[gpui::test]
fn main_window_renders_profile_confirmation_dialogs(cx: &mut gpui::TestAppContext) {
    use std::{cell::Cell, rc::Rc};

    use gpui::{AppContext as _, InteractiveElement as _, ParentElement as _, div};
    use gpui_kit::component::{Root, WindowExt as _};

    use super::AppView;
    use crate::services::assets::AssetResolver;
    use crate::state::{AppState, Sources};

    cx.update(gpui_kit::init);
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
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        Root::new(view, window, cx)
    });
    let dialog_renders = Rc::new(Cell::new(0));
    cx.update(|window, cx| {
        let renders = dialog_renders.clone();
        window.open_alert_dialog(cx, move |alert, _, _| {
            renders.set(renders.get() + 1);
            alert.confirm().title(
                div()
                    .debug_selector(|| "profile-confirmation".into())
                    .child("Remove Safari profile?"),
            )
        });
        dialog_renders.set(0);
        window.draw(cx).clear(cx);
        assert_eq!(dialog_renders.get(), 1, "mount the dialog once per frame");
    });
    assert!(
        cx.debug_bounds("profile-confirmation").is_some(),
        "the production AppView must paint the dialog, even before the agent connects"
    );
    cx.simulate_keystrokes("escape");
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("profile-confirmation").is_none());
}

/// The device rename dialog must paint its own Save and Cancel buttons: a
/// plain gpui-component dialog draws only the footer it is given.
#[gpui::test]
fn the_device_rename_dialog_offers_save_and_cancel(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, Modifiers};
    use gpui_kit::component::Root;

    use super::{AppView, home::open_rename_dialog};
    use crate::services::{assets::AssetResolver, i18n::LOCALE_LOCK};
    use crate::state::{AppState, Sources};

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    // The dialog slides in on the wall clock, so on a slow runner a redraw
    // between measuring Cancel and clicking it moves the button away from
    // the click. Reduced motion draws the dialog where it comes to rest.
    cx.update(|cx| cx.set_reduce_motion(true));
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
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        Root::new(view, window, cx)
    });
    cx.update(|window, cx| {
        open_rename_dialog(
            window,
            cx,
            "direct:046d:b35b:unit:a393cae0".to_owned(),
            String::new(),
            "MX Keys".to_owned(),
        );
        window.draw(cx).clear(cx);
    });
    assert!(
        cx.debug_bounds("dialog-save").is_some(),
        "the dialog can be saved"
    );
    let cancel = cx
        .debug_bounds("dialog-cancel")
        .expect("the dialog can be cancelled");

    cx.simulate_click(cancel.center(), Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(
        cx.debug_bounds("dialog-save").is_none(),
        "Cancel closes the dialog"
    );
}

/// Open the main window on the detail screen of `inventory`'s first device,
/// past the connecting frame and the accessibility gate, and return its root
/// view. Callers hold `LOCALE_LOCK`.
fn open_device_detail(
    cx: &mut gpui::TestAppContext,
    inventory: openlogi_core::device::DeviceInventory,
    config: openlogi_core::config::Config,
) -> (gpui::Entity<super::AppView>, &mut gpui::VisualTestContext) {
    use std::{cell::RefCell, rc::Rc};

    use gpui::AppContext as _;
    use gpui_kit::component::Root;

    use super::AppView;
    use crate::services::assets::AssetResolver;
    use crate::state::{AgentLink, AppState, Sources};

    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let state = cx.new(|_| {
            let mut state = AppState::new(Sources {
                inventories: &[inventory],
                ..Sources::in_memory(config, &resolver, commands)
            });
            let _ = state.set_agent_link(AgentLink::Ready(status_with(
                openlogi_ipc::SecureInput::Off,
            )));
            state
        });
        AppState::set_global(state, cx);
    });
    let hosted = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&hosted);
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        *slot.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app_view = hosted
        .borrow_mut()
        .take()
        .expect("the window hosts the app view");
    cx.update(|window, cx| {
        let record_key = AppState::try_read(cx)
            .expect("state is installed")
            .devices()[0]
            .record_key()
            .clone();
        app_view.update(cx, |view, cx| view.open_device(record_key, cx));
        window.draw(cx).clear(cx);
    });
    (app_view, cx)
}

/// The Pointer tab's Scrolling card carries the smooth-wheel switch, shows the
/// saved setting (a smooth wheel turned on earlier switches off) and knows this
/// link has `0x2121` (so it switches back on).
#[gpui::test]
fn the_pointer_tab_offers_the_smooth_wheel(cx: &mut gpui::TestAppContext) {
    use gpui::{Modifiers, px, size};

    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::AppState;
    use crate::state::tests::{KNOWN_MOUSE_KEY, direct_inventory};

    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut inventory = direct_inventory([0xa3, 0x93, 0xca, 0xe0]);
    inventory.paired[0]
        .capabilities
        .as_mut()
        .expect("the fixture mouse has capabilities")
        .hires_wheel = true;
    let mut config = openlogi_core::config::Config::ephemeral();
    config.set_smooth_wheel(KNOWN_MOUSE_KEY, true);
    let (app_view, cx) = open_device_detail(cx, inventory, config);
    cx.simulate_resize(size(px(1280.), px(900.)));
    cx.update(|window, cx| {
        app_view.update(cx, |view, cx| {
            view.active_tab = DetailTab::Pointer;
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });

    let switch = cx
        .debug_bounds("smooth-wheel-row-control")
        .expect("the Scrolling card offers the smooth wheel");
    let mut click_and_read = || {
        cx.simulate_click(switch.center(), Modifiers::none());
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            AppState::try_read(cx)
                .expect("state is installed")
                .current_smooth_wheel()
        })
    };
    assert!(
        !click_and_read(),
        "the switch shows the saved setting, so a click turns it off"
    );
    assert!(
        click_and_read(),
        "this link has 0x2121, so it turns back on"
    );
}

/// Each detail tab opens at its top. One call site builds every tab's
/// scrolling body, so with a shared scroll position the Actions Ring opened
/// as far down as the Pointer tab had been scrolled, its title hidden under
/// the profile bar.
#[gpui::test]
fn a_tab_opens_at_its_top_after_another_tab_scrolled(cx: &mut gpui::TestAppContext) {
    use gpui::{Bounds, Modifiers, Pixels, ScrollDelta, ScrollEvent, point, px, size};

    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::direct_inventory;

    let _locale = LOCALE_LOCK.lock().unwrap();
    let (_view, cx) = open_device_detail(
        cx,
        direct_inventory([0xa3, 0x93, 0xca, 0xe0]),
        openlogi_core::config::Config::ephemeral(),
    );
    // Short enough that both tabs scroll: a tab that fits clamps any offset
    // to zero and would hide a shared one.
    cx.simulate_resize(size(px(1280.), px(600.)));
    let open_tab = |cx: &mut gpui::VisualTestContext, rail: &'static str| -> Bounds<Pixels> {
        let item = cx.debug_bounds(rail).expect("the rail lists the tab");
        cx.simulate_click(item.center(), Modifiers::none());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.debug_bounds("detail-tab-body")
            .expect("the tab has a scrolling body")
    };

    let ring_top = open_tab(cx, "detail-navigation-ActionsRing").top();
    let pointer = open_tab(cx, "detail-navigation-Pointer");
    cx.simulate_event(ScrollEvent {
        position: point(pointer.left() + px(8.), px(300.)),
        delta: ScrollDelta::Pixels(point(px(0.), px(-5000.))),
        ..Default::default()
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let scrolled = cx
        .debug_bounds("detail-tab-body")
        .expect("the Pointer tab still shows");
    assert!(
        scrolled.top() < pointer.top(),
        "the Pointer tab scrolled: {scrolled:?} from {pointer:?}"
    );

    assert_eq!(
        open_tab(cx, "detail-navigation-ActionsRing").top(),
        ring_top,
        "the Actions Ring opens at its top"
    );
}

/// #2506: a profile strip wider than the window scrolls inside its bar. With
/// the Buttons tab at its automatic minimum width, the strip's full width
/// became the tab's, which ran past the window's right edge and cut off the
/// inspector and the Add app button.
#[gpui::test]
fn a_long_profile_strip_keeps_the_buttons_inspector_in_the_window(cx: &mut gpui::TestAppContext) {
    use gpui::{px, size};
    use openlogi_core::binding::{Action, ButtonId};

    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::tests::{KNOWN_MOUSE_KEY, direct_inventory};

    let _locale = LOCALE_LOCK.lock().unwrap();
    let mut config = openlogi_core::config::Config::ephemeral();
    for index in 0..30 {
        config.set_per_app_binding(
            KNOWN_MOUSE_KEY,
            &format!("com.example.Application{index:02}"),
            ButtonId::Back,
            Some(Action::Undo),
        );
    }
    let (app_view, cx) = open_device_detail(cx, direct_inventory([0xa3, 0x93, 0xca, 0xe0]), config);
    let window_w = px(1280.);
    cx.simulate_resize(size(window_w, px(900.)));
    cx.update(|window, cx| {
        app_view.update(cx, |view, cx| {
            view.active_tab = DetailTab::Buttons;
            cx.notify();
        });
        window.draw(cx).clear(cx);
    });

    let bar = cx
        .debug_bounds("button-profile:bar")
        .expect("the Buttons tab shows its profile bar");
    let tabs = cx
        .debug_bounds("button-profile:tabs-scroll")
        .expect("the bar holds the profile tabs");
    let inspector = cx
        .debug_bounds("binding-inspector")
        .expect("the Buttons tab shows its inspector");
    assert!(
        bar.right() <= window_w,
        "the profile bar {bar:?} must end inside the {window_w:?} window"
    );
    assert!(
        tabs.right() < bar.right(),
        "the tabs {tabs:?} must scroll inside the bar {bar:?}, leaving Add app its room"
    );
    assert!(
        inspector.right() <= window_w,
        "the inspector {inspector:?} must end inside the {window_w:?} window"
    );
}

/// "Charging" replaces the bogus percentage only when charging *and* the
/// reading is still 0% or absent with no level (cold start, no cached
/// pre-charge value). A non-zero charge, a real 0% while discharging, or a
/// level-only reading keeps something to show.
#[test]
fn charging_without_reading_suppresses_percentage() {
    let b = |percentage, status| BatteryInfo {
        percentage,
        level: BatteryLevel::Good,
        status,
    };
    assert!(battery_charging_no_reading(&b(
        Some(0),
        BatteryStatus::Charging
    )));
    assert!(battery_charging_no_reading(&b(
        Some(0),
        BatteryStatus::ChargingSlow
    )));
    assert!(!battery_charging_no_reading(&b(
        Some(40),
        BatteryStatus::Charging
    )));
    assert!(!battery_charging_no_reading(&b(
        Some(0),
        BatteryStatus::Discharging
    )));
    // A level-only device that is charging still has its level to show.
    assert!(!battery_charging_no_reading(&b(
        None,
        BatteryStatus::Charging
    )));
    assert!(battery_charging_no_reading(&BatteryInfo {
        percentage: None,
        level: BatteryLevel::Unknown,
        status: BatteryStatus::Charging,
    }));
}

/// Builds a [`DeviceModelInfo`] with `transports` and the packed per-transport
/// PIDs a real device would report for them (ascending bit order: Bluetooth,
/// BTLE, eQuad, USB — see [`DeviceModelInfo::model_ids`]), so tests can probe
/// `connection_glyph` with a `Direct` route's product id matching one of
/// the live slots.
fn model_with_pids(transports: DeviceTransports, pids: &[u16]) -> DeviceModelInfo {
    let mut model_ids = [0u16; 3];
    model_ids[..pids.len()].copy_from_slice(pids);
    DeviceModelInfo {
        entity_count: 1,
        serial_number: None,
        unit_id: [0, 0, 0, 0],
        transports,
        model_ids,
        extended_model_id: 0,
    }
}

/// Nano and Lightspeed receivers ride the Unifying route but are not
/// Unifying receivers, so they never wear the Unifying logo.
#[test]
fn nano_and_lightspeed_receivers_get_the_dongle_icon() {
    let route = DeviceRoute::Unifying {
        receiver_uid: "r".into(),
        slot: 1,
    };
    for (brand, glyph) in [
        (Some(ReceiverBrand::Lightspeed), ConnectionGlyph::Dongle),
        (Some(ReceiverBrand::Nano), ConnectionGlyph::Dongle),
        (Some(ReceiverBrand::Unifying), ConnectionGlyph::Unifying),
        (None, ConnectionGlyph::Unifying),
    ] {
        assert_eq!(
            connection_glyph(Some(&route), brand, None, None),
            glyph,
            "{brand:?}"
        );
    }
}

#[test]
fn connection_icon_matches_route() {
    let bolt = DeviceRoute::Bolt {
        receiver_uid: "r".into(),
        slot: 1,
    };
    let uni = DeviceRoute::Unifying {
        receiver_uid: "r".into(),
        slot: 1,
    };
    // Firmware transport tables (HID++ 0x0003): a wired-only device (G513),
    // a Bluetooth-capable one (MX Master on a cable or BT), and BLE-direct.
    let wired = DeviceTransports {
        usb: true,
        ..DeviceTransports::default()
    };
    let bt = DeviceTransports {
        usb: true,
        bluetooth: true,
        ..DeviceTransports::default()
    };
    let btle = DeviceTransports {
        btle: true,
        ..DeviceTransports::default()
    };
    assert_eq!(
        connection_glyph(Some(&bolt), None, None, None),
        ConnectionGlyph::Bolt
    );
    assert_eq!(
        connection_glyph(Some(&uni), None, None, None),
        ConnectionGlyph::Unifying
    );
    // The matching USB PID selects the cable icon.
    let direct_wired_pid = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb019,
    };
    assert_eq!(
        connection_glyph(
            Some(&direct_wired_pid),
            None,
            Some(&model_with_pids(wired, &[0xb019])),
            None
        ),
        ConnectionGlyph::Cable
    );
    // eQuad is receiver-only, so an equad-only table on a *direct* route
    // still means a cable — not Bluetooth.
    let equad_only = DeviceTransports {
        equad: true,
        ..DeviceTransports::default()
    };
    let direct_equad_pid = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb01a,
    };
    assert_eq!(
        connection_glyph(
            Some(&direct_equad_pid),
            None,
            Some(&model_with_pids(equad_only, &[0xb01a])),
            None
        ),
        ConnectionGlyph::Cable
    );
    // An all-false table is "unknown", not "wired".
    let direct_unknown_pid = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xffff,
    };
    assert_eq!(
        connection_glyph(
            Some(&direct_unknown_pid),
            None,
            Some(&model_with_pids(DeviceTransports::default(), &[])),
            None
        ),
        ConnectionGlyph::Bluetooth
    );
    // Product id doesn't match a live slot (stale/unknown info): falls back
    // to guessing from the static flags, same as before this fix.
    assert_eq!(
        connection_glyph(
            Some(&direct_unknown_pid),
            None,
            Some(&model_with_pids(bt, &[0xb019])),
            None
        ),
        ConnectionGlyph::Bluetooth
    );
    assert_eq!(
        connection_glyph(
            Some(&direct_unknown_pid),
            None,
            Some(&model_with_pids(btle, &[0xb01b])),
            None
        ),
        ConnectionGlyph::Bluetooth
    );
    // Unknown transports (no 0x0003 snapshot) keep the old default.
    assert_eq!(
        connection_glyph(Some(&direct_unknown_pid), None, None, None),
        ConnectionGlyph::Bluetooth
    );
    // No route and no model information means the default icon.
    assert_eq!(
        connection_glyph(None, None, None, None),
        ConnectionGlyph::Unknown
    );
}

#[test]
fn connection_icon_preserves_saved_wired_device_without_live_route() {
    use openlogi_core::config::{Config, DeviceIdentity};

    use crate::services::assets::AssetResolver;
    use crate::state::{AppState, Sources};

    let mut config = Config::ephemeral();
    config.set_device_identity(
        "unit:01020304",
        DeviceIdentity {
            display_name: "Wired keyboard".into(),
            model_info: Some(model_with_pids(
                DeviceTransports {
                    usb: true,
                    ..DeviceTransports::default()
                },
                &[0xc33a],
            )),
            codename: None,
            kind: DeviceKind::Keyboard,
            capabilities: Capabilities::presumed_from_kind(DeviceKind::Keyboard),
            light_capabilities: None,
            driver_id: None,
            registry_model_id: None,
        },
    );
    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let state = AppState::new(Sources::in_memory(config, &resolver, commands));
    let record = state
        .current_record()
        .expect("saved keyboard must remain visible");

    assert!(!record.is_online());
    assert!(record.route.is_none());
    assert_eq!(
        connection_glyph(
            record.route.as_ref(),
            record.receiver_brand,
            record.model_info.as_ref(),
            state.offline_connection(record)
        )
        .path(),
        "action-icons/usb.svg",
        "a saved wired-only keyboard must not acquire a Bluetooth icon while offline"
    );
}

/// Regression for issue #1218: a G915 X LS reports all three transports
/// (USB, eQuad, BTLE) as supported, so the static flags alone can't tell
/// which one is live. The `Direct` route's product id — the HID node this
/// session actually enumerated — must pick the icon instead.
#[test]
fn connection_icon_follows_live_route_on_multi_transport_device() {
    let model = model_with_pids(
        DeviceTransports {
            usb: true,
            equad: true,
            btle: true,
            bluetooth: false,
        },
        &[0xb38a, 0x40b5, 0xc356], // BTLE, eQuad, USB — ascending bit order
    );
    let usb_direct = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc356,
    };
    let btle_direct = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb38a,
    };
    assert_eq!(
        connection_glyph(Some(&usb_direct), None, Some(&model), None).path(),
        "action-icons/usb.svg",
        "plugged in over USB must show the USB glyph even though the same \
         device also supports Bluetooth/BTLE"
    );
    assert_eq!(
        connection_glyph(Some(&btle_direct), None, Some(&model), None).path(),
        "action-icons/bluetooth.svg",
        "the same device connected over BTLE must show the Bluetooth glyph"
    );
}

#[test]
fn disconnected_gaming_keyboards_keep_the_observed_usb_icon() {
    use openlogi_core::config::Config;
    use openlogi_core::device::{PairedDevice, ReceiverInfo};

    use crate::services::assets::AssetResolver;
    use crate::state::{AppState, Sources};

    for (name, pids) in [
        ("G915 X LS", [0xb38a, 0x40b5, 0xc356]),
        ("G515 LS TKL", [0xb389, 0x40b4, 0xc355]),
    ] {
        let mut model = model_with_pids(
            DeviceTransports {
                usb: true,
                equad: true,
                btle: true,
                bluetooth: false,
            },
            &pids,
        );
        model.unit_id = [1, 2, 3, 4];
        let inventory = openlogi_core::device::DeviceInventory {
            receiver: ReceiverInfo {
                name: name.into(),
                vendor_id: 0x046d,
                product_id: pids[2],
                unique_id: None,
            },
            paired: vec![PairedDevice {
                slot: openlogi_core::hid::DIRECT_DEVICE_INDEX,
                codename: Some(name.into()),
                wpid: None,
                kind: DeviceKind::Keyboard,
                online: true,
                battery: None,
                model_info: Some(model),
                capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Keyboard)),
                settings_revision: 0,
                hidpp10: false,
            }],
        };
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut state = AppState::new(Sources {
            inventories: std::slice::from_ref(&inventory),
            ..Sources::in_memory(Config::ephemeral(), &resolver, commands)
        });
        let record = state.current_record().expect("connected keyboard");
        assert!(record.is_online());
        assert_eq!(
            connection_glyph(
                record.route.as_ref(),
                record.receiver_brand,
                record.model_info.as_ref(),
                state.offline_connection(record)
            )
            .path(),
            "action-icons/usb.svg"
        );

        let _ = state.refresh_inventories(&[], &[], &resolver, &[]);
        let record = state.current_record().expect("saved disconnected keyboard");
        assert!(!record.is_online());
        assert!(
            record.route.is_none(),
            "offline writes must remain disabled"
        );
        assert_eq!(
            connection_glyph(
                record.route.as_ref(),
                record.receiver_brand,
                record.model_info.as_ref(),
                state.offline_connection(record)
            )
            .path(),
            "action-icons/usb.svg",
            "{name} must not acquire a Bluetooth icon when its USB node disappears"
        );
    }
}

#[test]
fn disconnected_multi_transport_keyboard_without_history_is_unknown() {
    let model = model_with_pids(
        DeviceTransports {
            usb: true,
            equad: true,
            btle: true,
            bluetooth: false,
        },
        &[0xb38a, 0x40b5, 0xc356],
    );
    assert_eq!(
        connection_glyph(None, None, Some(&model), None).path(),
        "action-icons/circle-dot.svg"
    );
}

#[test]
fn disconnected_keyboard_icon_uses_only_unambiguous_saved_links() {
    use openlogi_core::config::{Config, DeviceIdentity};
    use openlogi_core::device_order::PhysicalDeviceKey;

    use crate::services::assets::AssetResolver;
    use crate::state::{AppState, Sources};

    let cases: &[(&[&str], &str)] = &[
        (&["direct:046d:c355"], "action-icons/usb.svg"),
        (&["direct:046d:b389"], "action-icons/bluetooth.svg"),
        (
            &["direct:046d:c355", "direct:046d:b389"],
            "action-icons/circle-dot.svg",
        ),
        (&["direct:046d:ffff"], "action-icons/circle-dot.svg"),
        (&["direct:invalid:c355"], "action-icons/circle-dot.svg"),
        (&["direct:046d:c355:extra"], "action-icons/circle-dot.svg"),
    ];
    for (links, expected) in cases {
        let mut config = Config::ephemeral();
        let key = PhysicalDeviceKey::parse("unit:01020304").expect("synthetic identity");
        config.set_device_identity(
            key.as_str(),
            DeviceIdentity {
                display_name: "G515 LS TKL".into(),
                model_info: Some(model_with_pids(
                    DeviceTransports {
                        usb: true,
                        equad: true,
                        btle: true,
                        bluetooth: false,
                    },
                    &[0xb389, 0x40b4, 0xc355],
                )),
                codename: None,
                kind: DeviceKind::Keyboard,
                capabilities: Capabilities::presumed_from_kind(DeviceKind::Keyboard),
                light_capabilities: None,
                driver_id: None,
                registry_model_id: None,
            },
        );
        for link in *links {
            config.adopt_route(&key, link, None);
        }
        let resolver = AssetResolver::new();
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let state = AppState::new(Sources::in_memory(config, &resolver, commands));
        let record = state
            .current_record()
            .expect("saved keyboard after restart");
        assert!(!record.is_online());
        assert!(record.route.is_none());
        assert_eq!(
            connection_glyph(
                record.route.as_ref(),
                record.receiver_brand,
                record.model_info.as_ref(),
                state.offline_connection(record),
            )
            .path(),
            *expected,
            "saved links: {links:?}"
        );
    }
}

#[test]
fn live_bluetooth_icon_does_not_use_a_saved_usb_transport() {
    use openlogi_core::device::ModelTransport;

    let model = model_with_pids(
        DeviceTransports {
            usb: true,
            equad: true,
            btle: true,
            bluetooth: false,
        },
        &[0xb389, 0x40b4, 0xc355],
    );
    let route = DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb389,
    };
    assert_eq!(
        connection_glyph(
            Some(&route),
            None,
            Some(&model),
            Some(crate::state::ObservedConnection::Direct(
                ModelTransport::Usb
            ))
        )
        .path(),
        "action-icons/bluetooth.svg"
    );
}

fn keyboard_inventory_for_mode(
    model: &DeviceModelInfo,
    transport: openlogi_core::device::ModelTransport,
    product_id: u16,
) -> openlogi_core::device::DeviceInventory {
    use openlogi_core::device::{DeviceInventory, ModelTransport, PairedDevice, ReceiverInfo};

    let receiver = transport == ModelTransport::Equad;
    DeviceInventory {
        receiver: ReceiverInfo {
            name: "Synthetic mode-switch keyboard".into(),
            vendor_id: 0x046d,
            product_id: if receiver { 0xc52b } else { product_id },
            unique_id: receiver.then(|| "synthetic-receiver".into()),
        },
        paired: vec![PairedDevice {
            slot: if receiver {
                1
            } else {
                openlogi_core::hid::DIRECT_DEVICE_INDEX
            },
            codename: Some("Synthetic mode-switch keyboard".into()),
            wpid: receiver.then_some(product_id),
            kind: DeviceKind::Keyboard,
            online: true,
            battery: None,
            model_info: Some(model.clone()),
            capabilities: Some(Capabilities {
                buttons: true,
                ..Capabilities::default()
            }),
            settings_revision: 0,
            hidpp10: false,
        }],
    }
}

fn assert_keyboard_profile(state: &crate::state::AppState, key: &str, icon: &str) {
    use openlogi_core::binding::{Action, ButtonId};

    assert_eq!(state.devices().len(), 1, "one gallery card");
    assert_eq!(state.config_summary().1, 1, "one saved device profile");
    let record = state.current_record().expect("selected keyboard");
    assert_eq!(record.record_key(), key);
    assert_eq!(record.display_name, "My keyboard");
    assert_eq!(
        state.button_bindings().get(&ButtonId::control(0x00c0)),
        Some(&Action::Screenshot)
    );
    assert_eq!(
        connection_glyph(
            record.route.as_ref(),
            record.receiver_brand,
            record.model_info.as_ref(),
            state.offline_connection(record)
        )
        .path(),
        icon,
    );
}

fn assert_keyboard_modes(
    observations: &[(Vec<openlogi_core::device::DeviceInventory>, &'static str)],
    offline_icon: Option<&str>,
) {
    use openlogi_core::binding::{Action, ButtonId};
    use openlogi_core::config::Config;

    use crate::services::assets::AssetResolver;
    use crate::state::{AppState, Sources, StateEvent};

    let resolver = AssetResolver::new();
    let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut state = AppState::new(Sources::in_memory(Config::ephemeral(), &resolver, commands));
    let mut original_key = None;
    for (inventory, icon) in observations.iter().chain(observations.iter()) {
        let before = state
            .current_record()
            .and_then(|record| record.route.clone());
        let events = state.refresh_inventories(inventory, &[], &resolver, &[]);
        let record = state.current_record().expect("mode-switch keyboard");
        let key = record.record_key();
        if before.as_ref() != record.route.as_ref() {
            assert!(
                events.contains(&StateEvent::InventoryChanged),
                "a route change must repaint"
            );
        }
        if original_key.is_none() {
            original_key = Some(key.clone());
            let _ = state.commit_device_custom_name(&key, "My keyboard");
            let _ = state.commit_binding(ButtonId::control(0x00c0), Action::Screenshot);
        }
        assert_keyboard_profile(&state, original_key.as_deref().unwrap(), icon);
    }
    if let Some(icon) = offline_icon {
        let _ = state.refresh_inventories(&[], &[], &resolver, &[]);
        let record = state.current_record().expect("saved keyboard");
        assert!(!record.is_online());
        assert!(
            record.route.is_none(),
            "history must not restore a writable route"
        );
        assert_keyboard_profile(&state, original_key.as_deref().unwrap(), icon);
    }
}

#[test]
fn keyboard_mode_switches_keep_one_profile_and_update_the_icon() {
    use openlogi_core::device::ModelTransport;

    let slots = [
        (
            1,
            ModelTransport::Bluetooth,
            0xb701,
            "action-icons/bluetooth.svg",
        ),
        (
            2,
            ModelTransport::Btle,
            0xb702,
            "action-icons/bluetooth.svg",
        ),
        (
            4,
            ModelTransport::Equad,
            0x4070,
            "action-icons/unifying.svg",
        ),
        (8, ModelTransport::Usb, 0xc370, "action-icons/usb.svg"),
    ];
    // HID++ packs at most three enabled transport slots. Exercise every valid
    // combination, with both serial-backed and unit-only physical identities.
    for mask in (1u8..16).filter(|mask| mask.count_ones() <= 3) {
        let active_slots: Vec<_> = slots.iter().filter(|(bit, ..)| mask & bit != 0).collect();
        let pids: Vec<_> = active_slots.iter().map(|(_, _, pid, _)| *pid).collect();
        for serial in [None, Some("synthetic-keyboard-serial")] {
            let mut model = model_with_pids(
                DeviceTransports {
                    bluetooth: mask & 1 != 0,
                    btle: mask & 2 != 0,
                    equad: mask & 4 != 0,
                    usb: mask & 8 != 0,
                },
                &pids,
            );
            model.unit_id = [1, 2, 3, 4];
            model.serial_number = serial.map(str::to_string);
            let observations: Vec<_> = active_slots
                .iter()
                .map(|(_, transport, pid, icon)| {
                    (
                        vec![keyboard_inventory_for_mode(&model, *transport, *pid)],
                        *icon,
                    )
                })
                .collect();
            let (_, _, _, last_icon) = active_slots.last().unwrap();
            let has_direct_link = active_slots
                .iter()
                .any(|(_, transport, ..)| *transport != ModelTransport::Equad);
            assert_keyboard_modes(&observations, has_direct_link.then_some(*last_icon));
        }
    }
}

#[test]
fn incomplete_keyboard_probes_preserve_the_last_observed_connection() {
    use openlogi_core::device::ModelTransport;

    let mut model = model_with_pids(
        DeviceTransports {
            btle: true,
            usb: true,
            ..DeviceTransports::default()
        },
        &[0xb702, 0xc370],
    );
    model.unit_id = [1, 2, 3, 4];
    let usb = keyboard_inventory_for_mode(&model, ModelTransport::Usb, 0xc370);
    let bluetooth = keyboard_inventory_for_mode(&model, ModelTransport::Btle, 0xb702);

    for (latest, expected) in [
        (&usb, "action-icons/usb.svg"),
        (&bluetooth, "action-icons/bluetooth.svg"),
    ] {
        for missing_model in [true, false] {
            let mut incomplete = latest.clone();
            incomplete.paired[0].capabilities = None;
            incomplete.paired[0].model_info = if missing_model {
                None
            } else {
                // The probe has an identity but cannot resolve the live PID.
                let mut unknown = model.clone();
                unknown.model_ids = [0; 3];
                Some(unknown)
            };
            assert_keyboard_modes(
                &[
                    (vec![usb.clone()], "action-icons/usb.svg"),
                    (vec![bluetooth.clone()], "action-icons/bluetooth.svg"),
                    (vec![latest.clone()], expected),
                    // Keep the existing best-effort live icon; only the
                    // offline observation must survive the incomplete probe.
                    (vec![incomplete], "action-icons/bluetooth.svg"),
                ],
                Some(expected),
            );
        }
    }
}

#[test]
fn keyboard_bolt_and_bluetooth_switch_does_not_duplicate_the_profile() {
    use openlogi_core::device::ModelTransport;

    let mut model = model_with_pids(
        DeviceTransports {
            btle: true,
            usb: true,
            ..DeviceTransports::default()
        },
        &[0xb702, 0xc370],
    );
    model.unit_id = [1, 2, 3, 4];
    let usb = keyboard_inventory_for_mode(&model, ModelTransport::Usb, 0xc370);
    let bluetooth = keyboard_inventory_for_mode(&model, ModelTransport::Btle, 0xb702);
    let mut bolt = bluetooth.clone();
    bolt.receiver.product_id = 0xc548;
    bolt.receiver.unique_id = Some("synthetic-bolt-receiver".into());
    bolt.paired[0].slot = 1;
    bolt.paired[0].wpid = Some(0xb702);
    let mut sleeping_bolt = bolt.clone();
    sleeping_bolt.paired[0].online = false;
    sleeping_bolt.paired[0].model_info = None;
    sleeping_bolt.paired[0].capabilities = None;
    assert_keyboard_modes(
        &[
            (vec![usb.clone()], "action-icons/usb.svg"),
            (vec![bolt.clone()], "action-icons/bolt.svg"),
            (
                vec![sleeping_bolt, bluetooth.clone()],
                "action-icons/bluetooth.svg",
            ),
            (vec![usb.clone()], "action-icons/usb.svg"),
        ],
        Some("action-icons/usb.svg"),
    );
    assert_keyboard_modes(
        &[
            (vec![usb], "action-icons/usb.svg"),
            (vec![bluetooth], "action-icons/bluetooth.svg"),
            (vec![bolt], "action-icons/bolt.svg"),
        ],
        Some("action-icons/bolt.svg"),
    );
}

fn record(kind: DeviceKind, capabilities: Option<Capabilities>) -> DeviceRecord {
    DeviceRecord {
        config_key: "test".to_string(),
        canonical_key: None,
        persistent: true,
        route_key: "test".to_string(),
        model_key: "test".to_string(),
        model_name: "Test".to_string(),
        display_name: "Test".to_string(),
        asset: None,
        model_info: None,
        codename: None,
        wpid: None,
        serial_number: None,
        unit_id: [0; 4],
        driver_id: None,
        registry_model_id: None,
        route: None,
        receiver_brand: None,
        capture_id: None,
        kind,
        capabilities,
        hidpp10: false,
        light_capabilities: None,
        slot: 1,
        presence: Presence::Listed(Link::Online),
        battery: None,
        settings_revision: 0,
        stale_pairings: Vec::new(),
    }
}

/// An `svg` without its own text color paints nothing, which left the list
/// row's transport glyph blank. Every transport must carry the corner color.
#[gpui::test]
fn home_transport_icon_paints_in_its_transport_color(cx: &mut gpui::TestAppContext) {
    use gpui::{Hsla, Styled as _, rgb};

    use super::home::transport_icon;
    use crate::ui::theme;

    cx.update(gpui_kit::init);
    let pal = cx.update(|cx| theme::palette(cx));
    let routed = |route| DeviceRecord {
        route: Some(route),
        ..record(DeviceKind::Mouse, None)
    };
    let bolt = routed(DeviceRoute::Bolt {
        receiver_uid: "r".into(),
        slot: 1,
    });
    let bluetooth = routed(DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xb034,
    });
    let lightspeed = DeviceRecord {
        receiver_brand: Some(ReceiverBrand::Lightspeed),
        ..routed(DeviceRoute::Unifying {
            receiver_uid: "r".into(),
            slot: 1,
        })
    };
    let camera = record(DeviceKind::Camera, None);
    let expected: [(&DeviceRecord, Hsla); 4] = [
        (&bolt, rgb(theme::STATUS_CONNECTED).into()),
        (&lightspeed, rgb(theme::STATUS_CONNECTED).into()),
        (&bluetooth, rgb(theme::ACCENT_BLUE).into()),
        (&camera, pal.text_muted),
    ];
    for (record, color) in expected {
        let mut icon = transport_icon(record, None, pal);
        assert_eq!(
            icon.style().text.color,
            Some(color),
            "{:?} {:?}",
            record.kind,
            record.route
        );
    }
}

/// Every Home grid card takes one column's width, so a short last row lines
/// up under the rows above instead of stretching its cards.
#[gpui::test]
fn home_grid_cards_share_one_column_width(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, px, size};
    use gpui_kit::component::Root;

    use super::AppView;
    use crate::services::{assets::AssetResolver, i18n::LOCALE_LOCK};
    use crate::state::tests::direct_inventory;
    use crate::state::{AgentLink, AppState, Sources};

    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let inventories: Vec<_> = (1..=5)
            .map(|unit| direct_inventory([0xa3, 0x93, 0xca, unit]))
            .collect();
        let state = cx.new(|_| {
            let mut state = AppState::new(Sources {
                inventories: &inventories,
                ..Sources::in_memory(
                    openlogi_core::config::Config::ephemeral(),
                    &resolver,
                    commands,
                )
            });
            let _ = state.set_agent_link(AgentLink::Ready(status_with(
                openlogi_ipc::SecureInput::Off,
            )));
            state
        });
        AppState::set_global(state, cx);
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        Root::new(view, window, cx)
    });

    // Three columns leave two cards on the last row; two leave one.
    for (width, columns) in [(1280., 3), (760., 2)] {
        cx.simulate_resize(size(px(width), px(900.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let cards = [
            "home-grid-card-0",
            "home-grid-card-1",
            "home-grid-card-2",
            "home-grid-card-3",
            "home-grid-card-4",
        ]
        .map(|card| cx.debug_bounds(card).expect("the grid shows five cards"));
        for (position, card) in cards.iter().enumerate() {
            let column = cards[position % columns];
            assert_eq!(
                (card.left(), card.size.width),
                (column.left(), column.size.width),
                "card {position} in a {width}px window"
            );
        }
        assert_eq!(cards[columns - 1].top(), cards[0].top());
        assert!(cards[columns].top() > cards[0].top());
    }
}

#[test]
fn gallery_order_moves_connected_devices_first_stably() {
    let mut records = vec![
        record(DeviceKind::Mouse, None),
        record(DeviceKind::Keyboard, None),
        record(DeviceKind::Trackball, None),
        record(DeviceKind::Light, None),
    ];
    records[0].presence = Presence::Listed(Link::Offline);
    records[2].presence = Presence::Listed(Link::Offline);

    assert_eq!(ordered_device_indices(&records), vec![1, 3, 0, 2]);
}

/// #1699: unlike the #127 scenario below, kind resolution itself can stay
/// wrong (a Bluetooth-direct MX Master 3S kept kind=Keyboard despite
/// measuring real buttons+pointer capabilities) — the panel choice has to
/// tolerate that directly, not just rely on kind having been corrected
/// upstream. A measured pointer capability must win Buttons over Keys even
/// then, and Keys must not also show for the same record.
#[test]
fn tabs_prefer_buttons_when_a_keyboard_kind_measures_a_pointer() {
    let caps = Some(Capabilities {
        buttons: true,
        pointer: true,
        lighting: false,
        scroll_inversion: false,
        hires_wheel: false,
        thumbwheel: false,
        haptic_feedback: false,
        haptic_panel: false,
        dpi_gestures: false,
        fn_lock: false,
        os_layout: false,
        report_rate: false,
        backlight: false,
        easy_switch: false,
        virtual_thumbwheel: false,
        pointer_scaling: false,
        force_sensing: false,
        disable_keys: false,
        onboard_profiles: false,
        button_spy: false,
        sidetone: false,
        g_keys: false,
        m_keys: false,
        macro_record: false,
        change_host: false,
    });
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Keyboard, caps));
    assert!(
        tabs.contains(&DetailTab::Buttons),
        "a measured pointer capability must win Buttons even with kind=Keyboard"
    );
    assert!(
        !tabs.contains(&DetailTab::Keys),
        "the same record must not also show Keys"
    );
}

/// Tabs follow measured capabilities, not kind — the core of the #127 fix.
/// A device the Bolt register mislabels as Keyboard but whose 0x0005 probe
/// returns Mouse ends up with kind=Mouse; measured caps drive the tabs.
#[test]
fn tabs_follow_capabilities_not_kind() {
    let caps = Some(Capabilities {
        buttons: true,
        pointer: true,
        lighting: false,
        scroll_inversion: false,
        hires_wheel: false,
        thumbwheel: false,
        haptic_feedback: false,
        haptic_panel: false,
        dpi_gestures: false,
        fn_lock: false,
        os_layout: false,
        report_rate: false,
        backlight: false,
        easy_switch: false,
        virtual_thumbwheel: false,
        pointer_scaling: false,
        force_sensing: false,
        disable_keys: false,
        onboard_profiles: false,
        button_spy: false,
        sidetone: false,
        g_keys: false,
        m_keys: false,
        macro_record: false,
        change_host: false,
    });
    // After 0x0005 kind-correction the record has kind=Mouse, not Keyboard.
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Mouse, caps));
    assert!(tabs.contains(&DetailTab::Buttons));
    assert!(tabs.contains(&DetailTab::Pointer));
    assert!(!tabs.contains(&DetailTab::Lighting));
}

#[test]
fn trackball_with_software_scroll_shows_pointer_tab() {
    let caps = Some(Capabilities {
        buttons: true,
        pointer: false,
        scroll_inversion: false,
        hires_wheel: false,
        dpi_gestures: true,
        easy_switch: true,
        ..Capabilities::default()
    });
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Trackball, caps));
    if openlogi_hook::SOFTWARE_SCROLL_INVERSION {
        assert!(tabs.contains(&DetailTab::Pointer));
    } else {
        assert!(!tabs.contains(&DetailTab::Pointer));
    }
}

#[test]
fn wheel_controls_show_pointer_tab_without_adjustable_dpi() {
    for caps in [
        Capabilities {
            scroll_inversion: true,
            ..Capabilities::default()
        },
        Capabilities {
            hires_wheel: true,
            ..Capabilities::default()
        },
    ] {
        assert!(
            DetailTab::tabs_for(&record(DeviceKind::Mouse, Some(caps)))
                .contains(&DetailTab::Pointer)
        );
    }
}

/// The MX Ergo has no adjustable DPI and no high-resolution wheel; its
/// pointer speed (`0x2205`) alone still earns the Pointer tab (#1838).
#[test]
fn pointer_scaling_shows_pointer_tab_without_adjustable_dpi() {
    let caps = Capabilities {
        pointer_scaling: true,
        ..Capabilities::default()
    };
    assert!(
        DetailTab::tabs_for(&record(DeviceKind::Mouse, Some(caps))).contains(&DetailTab::Pointer)
    );
}

/// A keyboard that exposes ReprogControls (buttons=true) but has no resolved
/// asset should not get the mouse-model Buttons panel — the generic mouse
/// hotspot layout (Middle Click, DPI Toggle, …) is wrong for a keyboard.
#[test]
fn keyboard_without_asset_hides_buttons_tab() {
    let caps = Some(Capabilities {
        buttons: true,
        pointer: false,
        lighting: true,
        scroll_inversion: false,
        hires_wheel: false,
        thumbwheel: false,
        haptic_feedback: false,
        haptic_panel: false,
        dpi_gestures: false,
        fn_lock: false,
        os_layout: false,
        report_rate: false,
        backlight: false,
        easy_switch: false,
        virtual_thumbwheel: false,
        pointer_scaling: false,
        force_sensing: false,
        disable_keys: false,
        onboard_profiles: false,
        button_spy: false,
        sidetone: false,
        g_keys: false,
        m_keys: false,
        macro_record: false,
        change_host: false,
    });
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Keyboard, caps));
    assert!(
        !tabs.contains(&DetailTab::Buttons),
        "mouse model shown for keyboard"
    );
    assert!(tabs.contains(&DetailTab::Lighting));
}

#[test]
fn keyboard_with_buttons_shows_keys_tab() {
    let caps = Some(Capabilities {
        buttons: true,
        pointer: false,
        lighting: true,
        scroll_inversion: false,
        hires_wheel: false,
        thumbwheel: false,
        haptic_feedback: false,
        haptic_panel: false,
        dpi_gestures: false,
        fn_lock: false,
        os_layout: false,
        report_rate: false,
        backlight: false,
        easy_switch: false,
        virtual_thumbwheel: false,
        pointer_scaling: false,
        force_sensing: false,
        disable_keys: false,
        onboard_profiles: false,
        button_spy: false,
        sidetone: false,
        g_keys: false,
        m_keys: false,
        macro_record: false,
        change_host: false,
    });
    let keyboard = record(DeviceKind::Keyboard, caps);
    let tabs = DetailTab::tabs_for(&keyboard);
    assert!(tabs.contains(&DetailTab::Keys));
    assert!(!tabs.contains(&DetailTab::Buttons));
    // A key can be bound to the Actions Ring action, so the ring needs its
    // own editor tab even on a keyboard that has no mouse model (#1833).
    assert!(tabs.contains(&DetailTab::ActionsRing));
    // Keys stays the keyboard's opening tab: adding the ring editor must not
    // reassign `default_for` away from the main keyboard screen.
    assert_eq!(DetailTab::default_for(&keyboard), DetailTab::Keys);
}

/// A numpad is keyboard-like: the MX Creative Keypad (kind Numpad, buttons
/// measured from its 0x1b04 table) shows Keys with neither the mouse Buttons
/// panel nor Pointer.
#[test]
fn numpad_with_buttons_shows_keys_tab() {
    let caps = Some(Capabilities {
        buttons: true,
        pointer: false,
        ..Capabilities::default()
    });
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Numpad, caps));
    assert!(tabs.contains(&DetailTab::Keys), "numpad lost its Keys tab");
    assert!(!tabs.contains(&DetailTab::Buttons));
    assert!(!tabs.contains(&DetailTab::Pointer));
}

/// A sleeping keyboard whose slot was never probed has no capability data,
/// but a resolved depot already says which controls it has: the Keys tab
/// shows them so bindings can be set before the keyboard wakes.
#[test]
fn keyboard_with_a_depot_but_no_capabilities_shows_keys_tab() {
    let mut keyboard = record(DeviceKind::Keyboard, None);
    keyboard.asset = Some(ResolvedAsset {
        depot: "mx_keys_mini".to_string(),
        display_name: "MX Keys Mini".to_string(),
        kind: Some(DeviceKind::Keyboard),
        image_path: std::path::PathBuf::from("/tmp/mx-keys-mini.png"),
        gallery_hero: crate::services::assets::GalleryHero::Missing,
        glow: None,
        metadata: openlogi_assets::Metadata::default(),
        png_width: 1872,
        png_height: 728,
        side_view: None,
    });
    assert!(DetailTab::tabs_for(&keyboard).contains(&DetailTab::Keys));
    assert!(!DetailTab::tabs_for(&record(DeviceKind::Keyboard, None)).contains(&DetailTab::Keys));
}

/// Each panel is independent: a lighting-only device (e.g. a keyboard with
/// RGB but no remappable keys yet) shows only Lighting + Device.
#[test]
fn lighting_only_device_shows_only_lighting() {
    let caps = Some(Capabilities {
        lighting: true,
        ..Capabilities::default()
    });
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Keyboard, caps));
    assert_eq!(tabs, vec![DetailTab::Lighting, DetailTab::Device]);
}

#[test]
fn light_tab_follows_light_capabilities() {
    let mut device = record(DeviceKind::Light, None);
    device.light_capabilities = Some(LightCapabilities {
        power: true,
        brightness: Some(
            LightValueRange::new(20, 250, 1, LightValueUnit::Lumens)
                .expect("demo light range is valid"),
        ),
        ..LightCapabilities::default()
    });
    assert_eq!(
        DetailTab::tabs_for(&device),
        vec![DetailTab::Light, DetailTab::Device]
    );
}

/// A G535 measures sidetone and nothing else, so it opens on the Audio tab.
#[test]
fn a_sidetone_headset_opens_on_the_audio_tab() {
    let caps = Some(Capabilities {
        sidetone: true,
        ..Capabilities::default()
    });
    let headset = record(DeviceKind::Headset, caps);
    assert_eq!(
        DetailTab::tabs_for(&headset),
        vec![DetailTab::Audio, DetailTab::Device]
    );
    assert_eq!(DetailTab::default_for(&headset), DetailTab::Audio);
}

/// An unprobed (offline) device has no measured capabilities and falls back
/// to a kind presumption, so a sleeping mouse keeps its button/pointer tabs.
#[test]
fn unprobed_mouse_falls_back_to_presumed_capabilities() {
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Mouse, None));
    assert!(tabs.contains(&DetailTab::Buttons));
    assert!(tabs.contains(&DetailTab::Pointer));
    assert!(!tabs.contains(&DetailTab::Lighting));
}

/// A HID++ 1.0 device has no feature table, and OpenLogi writes none of its
/// registers. It keeps the Buttons tab, which the OS hook drives, but gets no
/// Pointer or Lighting tab whose controls would have no effect (#2161).
#[test]
fn hidpp10_device_gets_only_host_side_tabs() {
    let trackball = DeviceRecord {
        hidpp10: true,
        ..record(DeviceKind::Trackball, None)
    };
    let tabs = DetailTab::tabs_for(&trackball);
    assert!(tabs.contains(&DetailTab::Buttons));
    assert!(!tabs.contains(&DetailTab::Pointer));

    let keyboard = DeviceRecord {
        hidpp10: true,
        ..record(DeviceKind::Keyboard, None)
    };
    assert!(!DetailTab::tabs_for(&keyboard).contains(&DetailTab::Lighting));
}

/// An unprobed, unidentified device presumes nothing — only the info tab,
/// rather than guessing wrong panels (the old Unknown+Direct→lighting bug).
#[test]
fn unprobed_unknown_device_shows_only_device_tab() {
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Unknown, None));
    assert_eq!(tabs, vec![DetailTab::Device]);
}

mod corpus;

/// A receiver-paired card names its slot, as a slot rather than the
/// device's Easy-Switch channel; a direct device has no slot to name.
#[test]
fn receiver_slot_is_named_only_for_receiver_routes() {
    use openlogi_core::hid::ReceiverBrand;

    use super::widgets::{connection_summary, receiver_slot_label};
    use crate::services::i18n::LOCALE_LOCK;

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    let mut bolt = record(DeviceKind::Keyboard, None);
    bolt.route = Some(DeviceRoute::Bolt {
        receiver_uid: "OL-BOLT-UID-0001".to_string(),
        slot: 4,
    });
    bolt.slot = 4;
    assert_eq!(receiver_slot_label(&bolt).as_deref(), Some("Slot 4"));
    assert_eq!(connection_summary(&bolt), "Bolt receiver · Slot 4");

    let mut compatible = bolt.clone();
    compatible.route = Some(DeviceRoute::Unifying {
        receiver_uid: "OL-RECEIVER-UID-0001".to_string(),
        slot: 4,
    });
    for (brand, label) in [
        (ReceiverBrand::Unifying, "Unifying receiver"),
        (ReceiverBrand::Nano, "Nano receiver"),
        (ReceiverBrand::Lightspeed, "Lightspeed receiver"),
    ] {
        compatible.receiver_brand = Some(brand);
        assert_eq!(receiver_slot_label(&compatible).as_deref(), Some("Slot 4"));
        assert_eq!(connection_summary(&compatible), format!("{label} · Slot 4"));
    }

    let mut direct = record(DeviceKind::Mouse, None);
    direct.route = Some(DeviceRoute::Direct {
        vendor_id: 0x046d,
        product_id: 0xc083,
    });
    direct.slot = 0xff;
    assert_eq!(receiver_slot_label(&direct), None);
    assert_eq!(connection_summary(&direct), "Direct connection");
}

/// A healthy status — hook live — with `secure_input` as given.
fn status_with(secure_input: openlogi_ipc::SecureInput) -> openlogi_ipc::AgentStatus {
    openlogi_ipc::AgentStatus {
        accessibility_granted: true,
        hook_installed: true,
        launch_at_login: false,
        inventory: openlogi_ipc::InventoryHealth::Ready,
        protocol_version: openlogi_ipc::PROTOCOL_VERSION,
        agent_version: "secure-input-test".to_string(),
        input_monitoring_granted: true,
        hid_open_failures: false,
        secure_input,
        virtual_keyboard: openlogi_ipc::VirtualKeyboardStatus::Unsupported,
    }
}

fn terminal_holds_secure_input() -> openlogi_ipc::SecureInput {
    openlogi_ipc::SecureInput::On(Some(openlogi_core::app::ForegroundApp {
        id: "com.apple.Terminal".to_string(),
        display_name: "Terminal".to_string(),
    }))
}

#[test]
fn secure_input_needs_attention_only_while_it_pauses_a_key_binding() {
    use super::status::Attention;
    use openlogi_ipc::SecureInput;

    assert_eq!(
        Attention::for_status(&status_with(terminal_holds_secure_input()), true),
        Some(Attention::SecureInput(Some("Terminal".into())))
    );
    assert_eq!(
        Attention::for_status(&status_with(SecureInput::On(None)), true),
        Some(Attention::SecureInput(None)),
        "an unnamed holder still pauses the bindings"
    );
    assert_eq!(
        Attention::for_status(&status_with(terminal_holds_secure_input()), false),
        None,
        "with no OS-hook key binding, Secure Input pauses nothing"
    );
    assert_eq!(
        Attention::for_status(&status_with(SecureInput::Off), true),
        None
    );

    let mut unhooked = status_with(terminal_holds_secure_input());
    unhooked.hook_installed = false;
    assert_eq!(
        Attention::for_status(&unhooked, true),
        None,
        "without the hook no binding fires anyway"
    );

    let mut untrusted = status_with(terminal_holds_secure_input());
    untrusted.accessibility_granted = false;
    assert_eq!(
        Attention::for_status(&untrusted, true),
        Some(Attention::Accessibility),
        "the missing grant comes first"
    );
}

/// Open the main window with Terminal holding Secure Input, F1 bound when
/// `bind_a_key`, and return its root view.
fn open_main_window_with_secure_input(
    cx: &mut gpui::TestAppContext,
    bind_a_key: bool,
) -> (gpui::Entity<super::AppView>, &mut gpui::VisualTestContext) {
    use std::cell::RefCell;
    use std::rc::Rc;

    use gpui::AppContext as _;
    use gpui_kit::component::Root;
    use openlogi_core::binding::Action;

    use super::AppView;
    use crate::services::assets::AssetResolver;
    use crate::state::{AgentLink, AppState, Sources};

    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let mut config = openlogi_core::config::Config::ephemeral();
        if bind_a_key {
            config.keyboard.bindings.insert(f1(), Action::VolumeUp);
        }
        let state = cx.new(|_| {
            let mut state = AppState::new(Sources::in_memory(config, &resolver, commands));
            let _ =
                state.set_agent_link(AgentLink::Ready(status_with(terminal_holds_secure_input())));
            state
        });
        AppState::set_global(state, cx);
    });
    let root_view = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&root_view);
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        *slot.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let view = root_view
        .borrow_mut()
        .take()
        .expect("the window built its root view");
    (view, cx)
}

fn f1() -> openlogi_core::config::KeyTrigger {
    "f1".parse().expect("parse key trigger")
}

/// Draw a frame and report whether the attention bar names Secure Input.
fn secure_input_notice_drawn(cx: &mut gpui::VisualTestContext) -> bool {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.debug_bounds("secure-input-notice").is_some()
}

#[gpui::test]
fn the_main_window_shows_secure_input_while_a_key_is_bound(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_view, cx) = open_main_window_with_secure_input(cx, true);
    assert!(secure_input_notice_drawn(cx));
}

#[gpui::test]
fn the_main_window_hides_secure_input_with_no_key_bound(cx: &mut gpui::TestAppContext) {
    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (_view, cx) = open_main_window_with_secure_input(cx, false);
    assert!(!secure_input_notice_drawn(cx));
}

/// The Keys tab's own view repaints only itself, so binding the first key or
/// clearing the last one must also repaint the root view for the bar to
/// follow while Secure Input stays on.
#[gpui::test]
fn a_key_binding_edit_repaints_the_secure_input_notice(cx: &mut gpui::TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;

    use openlogi_core::binding::Action;

    use crate::state::{AppState, DeviceKey, StateEvent};

    let _locale = crate::services::i18n::LOCALE_LOCK.lock().unwrap();
    let (view, cx) = open_main_window_with_secure_input(cx, false);
    assert!(!secure_input_notice_drawn(cx));
    let repainted = Rc::new(Cell::new(false));
    let _watch = cx.update(|_, cx| {
        let repainted = Rc::clone(&repainted);
        cx.observe(&view, move |_, _| repainted.set(true))
    });
    // What the Keys tab does: commit the binding and report the change
    // against the device on screen.
    let edit_f1 = |cx: &mut gpui::VisualTestContext, action: Option<Action>| {
        cx.update(|_, cx| {
            AppState::apply(cx, |state| {
                let _ = state.commit_keyboard_binding(f1(), action);
                StateEvent::BindingsChanged(DeviceKey::from("unit:00000001")).into()
            });
        });
        cx.run_until_parked();
    };

    edit_f1(cx, Some(Action::VolumeUp));
    assert!(
        repainted.replace(false),
        "binding the first key repaints the window"
    );
    assert!(secure_input_notice_drawn(cx));

    edit_f1(cx, None);
    assert!(
        repainted.replace(false),
        "clearing the last key repaints the window"
    );
    assert!(!secure_input_notice_drawn(cx));
}

/// Whether the menu bar's Add Device can be chosen.
fn menu_offers_add_device(cx: &mut gpui::VisualTestContext) -> bool {
    use gpui::OwnedMenuItem;

    cx.update(|_, cx| {
        let menus = cx.get_menus().expect("the menu bar is published");
        let add_device = menus
            .iter()
            .flat_map(|menu| &menu.items)
            .find_map(|item| match item {
                OwnedMenuItem::Action {
                    action, disabled, ..
                } if action.partial_eq(&super::menu::OpenAddDevice) => Some(!*disabled),
                _ => None,
            });
        add_device.expect("the Device menu lists Add Device")
    })
}

/// A lost agent first marks the window's last state as reconnecting, and
/// every Add Device entry shuts: the header's, the empty state's, and the
/// menu bar's. Once it is unreachable, the notice replaces only the content:
/// the header keeps Settings usable, and Retry asks the IPC client to try
/// again now.
#[gpui::test]
fn an_unreachable_agent_keeps_the_header_and_offers_retry(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, Modifiers};
    use gpui_kit::component::Root;
    use openlogi_ipc::SecureInput;

    use super::{AppView, menu};
    use crate::services::ipc::Command;
    use crate::services::{assets::AssetResolver, i18n::LOCALE_LOCK};
    use crate::state::{AgentLink, AppState, Sources};

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::init);
    let (commands, mut sent) = tokio::sync::mpsc::unbounded_channel();
    cx.update(|cx| {
        let resolver = AssetResolver::new();
        let state = cx.new(|_| {
            let mut state = AppState::new(Sources::in_memory(
                openlogi_core::config::Config::ephemeral(),
                &resolver,
                commands,
            ));
            let _ = state.set_agent_link(AgentLink::Ready(status_with(SecureInput::Off)));
            state
        });
        AppState::set_global(state, cx);
        menu::install(cx);
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        Root::new(view, window, cx)
    });
    let draw = |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| window.draw(cx).clear(cx));

    draw(cx);
    assert!(cx.debug_bounds("agent-reconnecting").is_none());
    assert!(
        menu_offers_add_device(cx),
        "a live agent pairs from the menu"
    );
    cx.update(|_, cx| AppState::apply(cx, AppState::agent_link_lost));
    draw(cx);
    assert!(
        cx.debug_bounds("agent-reconnecting").is_some(),
        "a lost agent's last state is not presented as live"
    );
    let empty_add_device = cx
        .debug_bounds("empty-add-device")
        .expect("the empty state keeps its Add Device");
    let windows = cx.update(|_, cx| cx.windows().len());
    cx.simulate_click(empty_add_device.center(), Modifiers::none());
    assert_eq!(
        cx.update(|_, cx| cx.windows().len()),
        windows,
        "pairing needs the agent, so the empty state's Add Device opens nothing"
    );
    assert!(
        !menu_offers_add_device(cx),
        "nor does the menu bar's, which follows the link"
    );

    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_agent_link(AgentLink::Unreachable { retrying: false })
        });
    });
    draw(cx);
    assert!(
        cx.debug_bounds("home-settings").is_some(),
        "the header stays, so Settings stays reachable without a menu bar"
    );
    let add_device = cx
        .debug_bounds("header-add-device")
        .expect("the header keeps Add Device");
    let windows = cx.update(|_, cx| cx.windows().len());
    cx.simulate_click(add_device.center(), Modifiers::none());
    assert_eq!(
        cx.update(|_, cx| cx.windows().len()),
        windows,
        "pairing needs the agent, so Add Device opens nothing"
    );

    let retry = cx
        .debug_bounds("agent-retry")
        .expect("the notice offers Retry");
    while sent.try_recv().is_ok() {}
    cx.simulate_click(retry.center(), Modifiers::none());
    assert!(matches!(sent.try_recv(), Ok(Command::RetryConnection(_))));
    assert_eq!(
        cx.update(|_, cx| AppState::try_read(cx).unwrap().agent_link().clone()),
        AgentLink::Unreachable { retrying: true },
        "the notice shows the attempt until the IPC client answers it"
    );

    cx.update(|_, cx| {
        AppState::apply(cx, |state| {
            state.set_agent_link(AgentLink::Ready(status_with(SecureInput::Off)))
        });
    });
    assert!(
        menu_offers_add_device(cx),
        "the agent's answer reopens pairing in the menu"
    );
}

/// While the window reconnects, a device the agent last reported connected
/// is shown as reconnecting — on its card in every Home layout and in the
/// detail header — and one it reported offline stays offline.
#[gpui::test]
fn a_lost_agent_marks_connected_devices_as_reconnecting(cx: &mut gpui::TestAppContext) {
    use std::{cell::RefCell, rc::Rc};

    use gpui::{AppContext as _, Modifiers, px, size};
    use gpui_kit::component::Root;
    use openlogi_core::config::DeviceViewMode;

    use super::AppView;
    use crate::services::{assets::AssetResolver, i18n::LOCALE_LOCK};
    use crate::state::tests::direct_inventory;
    use crate::state::{AgentLink, AppState, Sources};

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");
    cx.update(gpui_kit::component::init);
    cx.update(|cx| {
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let mut asleep = direct_inventory([0xa3, 0x93, 0xca, 0xe1]);
        asleep.paired[0].online = false;
        let inventories = [direct_inventory([0xa3, 0x93, 0xca, 0xe0]), asleep];
        let state = cx.new(|_| {
            let mut state = AppState::new(Sources {
                inventories: &inventories,
                ..Sources::in_memory(
                    openlogi_core::config::Config::ephemeral(),
                    &resolver,
                    commands,
                )
            });
            let _ = state.set_agent_link(AgentLink::Ready(status_with(
                openlogi_ipc::SecureInput::Off,
            )));
            state
        });
        AppState::set_global(state, cx);
    });
    let hosted = Rc::new(RefCell::new(None));
    let slot = Rc::clone(&hosted);
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        *slot.borrow_mut() = Some(view.clone());
        Root::new(view, window, cx)
    });
    let app_view = hosted
        .borrow_mut()
        .take()
        .expect("the window hosts the app");
    cx.simulate_resize(size(px(1280.), px(900.)));
    let draw = |cx: &mut gpui::VisualTestContext| cx.update(|window, cx| window.draw(cx).clear(cx));
    let show = |cx: &mut gpui::VisualTestContext, mode: DeviceViewMode| {
        cx.update(|_, cx| {
            AppState::apply(cx, |state| state.commit_device_view_mode(mode));
            app_view.update(cx, |_, cx| cx.notify());
        });
        draw(cx);
    };

    draw(cx);
    assert!(
        cx.debug_bounds("device-reconnecting").is_none(),
        "a live agent confirms the device"
    );
    cx.update(|_, cx| AppState::apply(cx, AppState::agent_link_lost));
    draw(cx);
    let [live_card, _asleep_card] = ["home-grid-card-0", "home-grid-card-1"]
        .map(|card| cx.debug_bounds(card).expect("the grid shows both devices"));
    // The last marker painted wins the selector, and the offline card paints
    // after the connected one: a marker on the first card proves the second
    // carries none.
    let marker = cx
        .debug_bounds("device-reconnecting")
        .expect("the grid card says it is reconnecting");
    assert!(
        live_card.contains(&marker.center()),
        "{marker:?} in {live_card:?}"
    );
    for mode in [DeviceViewMode::List, DeviceViewMode::Carousel] {
        show(cx, mode);
        assert!(
            cx.debug_bounds("device-reconnecting").is_some(),
            "the {mode:?} layout says it is reconnecting"
        );
    }

    show(cx, DeviceViewMode::Grid);
    cx.simulate_click(live_card.center(), Modifiers::none());
    draw(cx);
    assert!(
        cx.debug_bounds("home-grid-card-0").is_none(),
        "the detail screen shows"
    );
    assert!(
        cx.debug_bounds("device-reconnecting").is_some(),
        "the detail header's pill says it is reconnecting"
    );
}

/// The header's Flow button opens the Flow window once; pressing it again
/// focuses that window instead of opening another.
#[gpui::test]
fn the_flow_button_opens_one_flow_window(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, Modifiers};
    use gpui_kit::component::Root;
    use openlogi_ipc::SecureInput;

    use super::AppView;
    use crate::services::{assets::AssetResolver, i18n::LOCALE_LOCK};
    use crate::state::{AgentLink, AppState, Sources};

    // The click lands on the centre measured from the first draw; a locale
    // switched by a parallel test re-lays the header out under it.
    let _locale = LOCALE_LOCK.lock().unwrap();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::ui::theme::register_builtin_themes(cx);
        let (commands, _sent) = tokio::sync::mpsc::unbounded_channel();
        let resolver = AssetResolver::new();
        let state = cx.new(|_| {
            let mut state = AppState::new(Sources::in_memory(
                openlogi_core::config::Config::ephemeral(),
                &resolver,
                commands,
            ));
            let _ = state.set_agent_link(AgentLink::Ready(status_with(SecureInput::Off)));
            state
        });
        AppState::set_global(state, cx);
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        Root::new(view, window, cx)
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));

    let button = cx
        .debug_bounds("home-flow")
        .expect("the header carries the Flow button");
    let windows = cx.update(|_, cx| cx.windows().len());
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| cx.windows().len()), windows + 1);
    cx.simulate_click(button.center(), Modifiers::none());
    cx.run_until_parked();
    assert_eq!(
        cx.update(|_, cx| cx.windows().len()),
        windows + 1,
        "a second press focuses the open Flow window"
    );
}

/// A G-series mouse carries the gaming control tables and no `0x1b04`. The
/// OS hook still remaps its middle/back/forward, so it gets the Buttons panel,
/// with or without a layout for the model (#392, #730, #877). It gets no
/// Actions Ring, so its buttons are not offered one either.
#[test]
fn a_mouse_without_reprogcontrols_gets_buttons_but_no_ring() {
    let caps = Some(Capabilities::from_feature_ids(&[0x2201, 0x8100, 0x8110]));
    let unknown_model = record(DeviceKind::Mouse, caps);
    let g502 = DeviceRecord {
        model_key: "0407f".to_string(),
        ..record(DeviceKind::Mouse, caps)
    };
    for mouse in [unknown_model, g502] {
        let tabs = DetailTab::tabs_for(&mouse);
        assert!(tabs.contains(&DetailTab::Buttons));
        assert!(!tabs.contains(&DetailTab::ActionsRing));
        assert!(!super::offers_actions_ring(&mouse));
        assert!(tabs.contains(&DetailTab::Pointer));
    }
}

/// The function-row remapper has no OS-hook fallback: it diverts every key
/// over `0x1b04`. A gaming keyboard has the gaming tables and no
/// ReprogControls, so Keys would open a panel whose capture session cannot
/// start. The feature list is a real G713 dump (#886).
#[test]
fn a_gaming_keyboard_gets_no_keys_or_mouse_tabs() {
    let g713 = Capabilities::from_feature_ids(&[
        0x0000, 0x0001, 0x0003, 0x0005, 0x0020, 0x8071, 0x8081, 0x1bc0, 0x40a3, 0x4522, 0x4540,
        0x8010, 0x8040, 0x8100, 0x8060, 0x00c2, 0x00d0,
    ]);
    assert_eq!(
        openlogi_core::binding::GamingButtons::for_device("0c339", Some(&g713)),
        Some(openlogi_core::binding::GamingButtons::Standard)
    );
    let tabs = DetailTab::tabs_for(&record(DeviceKind::Keyboard, Some(g713)));
    assert!(!tabs.contains(&DetailTab::Keys));
    assert!(!tabs.contains(&DetailTab::Buttons) && !tabs.contains(&DetailTab::ActionsRing));
    assert!(tabs.contains(&DetailTab::Lighting));
}

const LIT_KEYBOARD_RING_RENDER: &[&[u8]] = &[
    &[0, 0, 0, 0, 0],
    &[0, 1, 1, 1, 0],
    &[0, 1, 0, 1, 0],
    &[0, 1, 1, 1, 0],
    &[0, 0, 0, 0, 0],
];

struct LitKeyboardListThumbFixture {
    _root: tempfile::TempDir,
    resolver: AssetResolver,
    inventory: DeviceInventory,
    lighting_key: String,
}

#[expect(
    clippy::too_many_lines,
    reason = "synthetic depot, resolver, inventory, and lighting identity for one GPUI test"
)]
fn lit_keyboard_list_thumb_fixture() -> LitKeyboardListThumbFixture {
    use std::collections::HashMap;

    use openlogi_assets::{DeviceEntry, Index};
    use openlogi_core::config::{Config, Lighting};
    use openlogi_core::device::{
        Capabilities, DeviceInventory, DeviceKind, DeviceModelInfo, DeviceTransports, PairedDevice,
        ReceiverInfo,
    };
    use openlogi_core::device_order::{DeviceIdentity, DeviceStableId};
    use openlogi_core::hid::DeviceRoute;

    use crate::services::assets::{AssetResolver, glow_geometry_for_test};

    let root = tempfile::tempdir().expect("tempdir");
    let depot = "lit_kbd";
    let dir = root.path().join(depot);
    std::fs::create_dir_all(&dir).expect("depot dir");
    let front = dir.join("front.png");
    let mut img = image::RgbaImage::new(5, 5);
    for (y, row) in LIT_KEYBOARD_RING_RENDER.iter().enumerate() {
        for (x, &cell) in row.iter().enumerate() {
            let alpha = if cell == 1 { 255 } else { 0 };
            img.put_pixel(
                u32::try_from(x).expect("x"),
                u32::try_from(y).expect("y"),
                image::Rgba([30, 30, 30, alpha]),
            );
        }
    }
    img.save(&front).expect("write keyboard render");
    std::fs::write(
        dir.join("metadata.json"),
        r#"{"images":[{"key":"device_image","origin":{"width":5,"height":5}}]}"#,
    )
    .expect("metadata");

    let index = Index {
        schema_version: 1,
        devices: HashMap::from([(
            depot.to_string(),
            DeviceEntry {
                model_id: "b366".to_string(),
                model_ids: vec!["b366".to_string()],
                display_name: "Test Keyboard".to_string(),
                kind: "KEYBOARD".to_string(),
                asset_path: String::new(),
                files: Vec::new(),
            },
        )]),
    };
    let resolver = AssetResolver::isolated_with_index(root.path(), Some(index));
    let model = DeviceModelInfo {
        entity_count: 1,
        serial_number: Some("OLKB00000001".to_string()),
        unit_id: [0x4f, 0x4c, 0x4b, 0x01],
        transports: DeviceTransports::default(),
        model_ids: [0xb366, 0, 0],
        extended_model_id: 0,
    };
    let asset = resolver
        .resolve(&model, Some("MX MCHNCL"))
        .expect("lit keyboard depot resolves");
    let hero = asset
        .hero_image_path()
        .expect("gallery needs a hero render");
    glow_geometry_for_test(hero.parent().unwrap(), hero).expect("glow geometry");

    let inventory = DeviceInventory {
        receiver: ReceiverInfo {
            name: "Bolt Receiver".to_string(),
            vendor_id: 0x046d,
            product_id: 0xc548,
            unique_id: Some("OL-BOLT-TEST".to_string()),
        },
        paired: vec![PairedDevice {
            slot: 4,
            codename: Some("MX MCHNCL".to_string()),
            wpid: Some(0xb366),
            kind: DeviceKind::Keyboard,
            online: true,
            battery: None,
            model_info: Some(model),
            capabilities: Some(Capabilities::presumed_from_kind(DeviceKind::Keyboard)),
            settings_revision: 0,
            hidpp10: false,
        }],
    };

    let mut config = Config::ephemeral();
    let route = DeviceRoute::Bolt {
        receiver_uid: "OL-BOLT-TEST".to_string(),
        slot: 4,
    };
    let stable = DeviceStableId::from_parts(
        Some(&route),
        4,
        Some("OLKB00000001"),
        [0x4f, 0x4c, 0x4b, 0x01],
    );
    let identity = DeviceIdentity::from_parts(Some("OLKB00000001"), [0x4f, 0x4c, 0x4b, 0x01]);
    let lighting_key = config
        .resolve_device_key(&stable, Some(&identity))
        .expect("unit identity")
        .into_string();
    config.set_lighting(
        &lighting_key,
        Lighting {
            enabled: true,
            color: "3366ff".parse().expect("hex color"),
            brightness: 100,
        },
    );

    LitKeyboardListThumbFixture {
        _root: root,
        resolver,
        inventory,
        lighting_key,
    }
}

/// A lit keyboard's list thumbnail keeps the render and glow on the same
/// contain-fit frame at the window minimum and 125% UI scale.
#[gpui::test]
#[expect(
    clippy::too_many_lines,
    reason = "GPUI window setup plus layout assertions for the lit list thumbnail"
)]
fn lit_list_thumbnail_fits_minimum_window_at_125_percent(cx: &mut gpui::TestAppContext) {
    use gpui::{AppContext as _, px, size};
    use gpui_kit::component::Root;
    use openlogi_core::config::{Config, DeviceViewMode, Lighting, UiScale};
    use openlogi_ipc::SecureInput;

    use super::AppView;
    use super::{GlowImage, keyboard_glow_from_inputs, keyboard_glow_inputs};
    use crate::services::i18n::LOCALE_LOCK;
    use crate::state::{AgentLink, AppState, Sources};

    let _locale = LOCALE_LOCK.lock().unwrap();
    rust_i18n::set_locale("en");

    let LitKeyboardListThumbFixture {
        _root,
        resolver,
        inventory,
        lighting_key,
    } = lit_keyboard_list_thumb_fixture();
    let mut config = Config::ephemeral();
    config.set_lighting(
        &lighting_key,
        Lighting {
            enabled: true,
            color: "3366ff".parse().expect("hex color"),
            brightness: 100,
        },
    );

    cx.update(gpui_kit::init);
    cx.update(|cx| {
        let (commands, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let inventories = [inventory];
        let state = cx.new(|_| {
            let mut state = AppState::new(Sources {
                inventories: &inventories,
                config,
                resolver: &resolver,
                ipc_commands: commands,
                persistence: crate::state::ConfigPersistence::MemoryOnly,
                standalone: &[],
                cameras: &[],
            });
            let _ = state.set_agent_link(AgentLink::Ready(status_with(SecureInput::Off)));
            let record = state.devices().first().expect("one keyboard");
            assert!(
                record.asset.is_some(),
                "asset resolves for {:?}",
                record.config_key
            );
            assert_eq!(record.config_key, lighting_key);
            state
        });
        AppState::set_global(state, cx);
    });
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| AppView::new(window, cx));
        Root::new(view, window, cx)
    });
    cx.simulate_resize(size(px(720.), px(680.)));
    cx.update(|window, cx| {
        crate::ui::theme::apply_scale(window, UiScale::ExtraLarge);
        AppState::apply(cx, |state| {
            state.commit_device_view_mode(DeviceViewMode::List)
        });
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let glow_ready = cx.update(|_, cx| {
        let inputs = AppState::try_read(cx).and_then(|state| {
            let record = state.devices().first()?;
            keyboard_glow_inputs(state, record, GlowImage::Gallery)
        });
        inputs.and_then(|inputs| keyboard_glow_from_inputs(inputs, cx))
    });
    assert!(
        glow_ready.is_some(),
        "lit list thumbnail needs resolved glow geometry"
    );

    let viewport = cx.debug_bounds("device-list-row").expect("list row");
    let frame = cx
        .debug_bounds("list-thumb-frame")
        .expect("the lit keyboard exposes its contain-fit frame");
    let image = cx
        .debug_bounds("list-thumb-image")
        .expect("the keyboard image renders in the frame");
    let glow = cx
        .debug_bounds("list-thumb-glow")
        .expect("the glow layer shares the frame");

    assert!(
        frame.top() >= viewport.top() && frame.bottom() <= viewport.bottom(),
        "frame {frame:?} must fit the row {viewport:?}"
    );
    assert!(
        image.size.width <= frame.size.width + px(0.5)
            && image.size.height <= frame.size.height + px(0.5),
        "image {image:?} must sit inside frame {frame:?}"
    );
    assert!(
        (f32::from(image.origin.x) - f32::from(frame.origin.x)).abs() < 1.
            && (f32::from(image.origin.y) - f32::from(frame.origin.y)).abs() < 1.,
        "image and frame must share the same origin"
    );
    assert!(
        (f32::from(glow.origin.x) - f32::from(frame.origin.x)).abs() < 1.
            && (f32::from(glow.origin.y) - f32::from(frame.origin.y)).abs() < 1.
            && (f32::from(glow.size.width) - f32::from(frame.size.width)).abs() < 1.
            && (f32::from(glow.size.height) - f32::from(frame.size.height)).abs() < 1.,
        "glow {glow:?} must match frame {frame:?}"
    );
}
